// SPDX-License-Identifier: AGPL-3.0-only

//! The one writer for a migration. Its rules, in the order they bite:
//!
//! 1. **An erased address is never recreated.** The `gdpr_erasure` tombstones are checked in the
//!    statement itself, by the same HMAC the rest of the product uses.
//! 2. **An unsubscribe is never undone.** A source that says "unsubscribed" writes an
//!    unsubscribed membership, a per-list suppression and an `unsubscribed` consent row. A source
//!    that says "subscribed" for a membership that is already unsubscribed here changes nothing.
//! 3. **Every membership has its consent row, in the same transaction**: `requested` or
//!    `subscribed` at the time and from the address the old system recorded, `confirmed` where it
//!    was, `unsubscribed` where it was. These are historical facts; `created_at` is theirs.
//! 4. **A re-run adds only what is new.** Lists are found by `source_ref`, fields by key,
//!    contacts by address, memberships by their primary key, suppressions by the unique index. An
//!    existing contact's own name and attributes win over the source's.
//!
//! The statements take their locks in ADR 0005's order: `lists`, `suppressions`, `contacts`,
//! `list_memberships`, `consent_log`. The per-address advisory lock is not taken, for the reason
//! the CSV import gives: it is not an option a million times over. A migration is run once, by
//! an operator, at a cutover, and the erasure rule is an anti-join instead.

use std::{
    collections::{BTreeSet, HashMap},
    future::Future,
    net::IpAddr,
    pin::Pin,
};

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::{
    BanKind, Report, SrcAutoresponder, SrcBan, SrcContact, SrcField, SrcList, SrcMember,
    SrcTemplate, Status,
};
use crate::{
    consent::Action,
    crypto::{secrets::Secrets, suppression_hmac},
    users::normalize_email,
};

/// Contacts written per transaction. Large enough that a million rows is a few hundred round
/// trips, small enough that one transaction never holds a minute of locks.
pub const BATCH: usize = 2000;

/// The longest a custom field value may be; longer is cut, and said so in the report.
const MAX_VALUE_CHARS: usize = 1000;

type Fut<'a, T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + Send + 'a>>;

pub struct Applier {
    pool: PgPool,
    workspace_id: Uuid,
    secrets: Secrets,
    /// The system being read, stored as the `source` of every suppression it makes.
    system: &'static str,
    /// Everything runs in this one transaction and is rolled back at the end.
    dry: Option<Transaction<'static, Postgres>>,
    /// Source list key to (list id, list name).
    lists: HashMap<String, (Uuid, String)>,
    pub report: Report,
}

/// One contact after the source's duplicates are folded together.
struct Merged {
    first_name: String,
    last_name: String,
    attributes: Map<String, Value>,
    members: Vec<SrcMember>,
    hard_bounced_at: Option<DateTime<Utc>>,
    complained_at: Option<DateTime<Utc>>,
    created_at: Option<DateTime<Utc>>,
}

impl Applier {
    pub async fn new(
        pool: PgPool,
        workspace_slug: &str,
        secrets: Secrets,
        system: &'static str,
        dry_run: bool,
    ) -> anyhow::Result<Applier> {
        let workspace_id: Uuid = sqlx::query_scalar("select id from workspaces where slug = $1")
            .bind(workspace_slug)
            .fetch_optional(&pool)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no workspace with the slug `{workspace_slug}`"))?;
        let dry = if dry_run {
            Some(pool.begin().await?)
        } else {
            None
        };
        Ok(Applier {
            pool,
            workspace_id,
            secrets,
            system,
            dry,
            lists: HashMap::new(),
            report: Report {
                dry_run,
                ..Report::default()
            },
        })
    }

    /// Ends the run: a dry run is rolled back, a real one has nothing left open.
    pub async fn finish(mut self) -> anyhow::Result<Report> {
        if let Some(tx) = self.dry.take() {
            tx.rollback().await?;
        }
        Ok(self.report)
    }

    /// Runs `f` in this run's transaction (dry) or in a fresh one that is committed after it.
    async fn in_tx<T: Send>(
        &mut self,
        f: impl for<'c> FnOnce(&'c mut PgConnection) -> Fut<'c, T> + Send,
    ) -> anyhow::Result<T> {
        if let Some(tx) = self.dry.as_mut() {
            return f(tx).await;
        }
        let mut tx = self.pool.begin().await?;
        let out = f(&mut tx).await?;
        tx.commit().await?;
        Ok(out)
    }

    pub async fn lists(&mut self, src: Vec<SrcList>) -> anyhow::Result<()> {
        let ws = self.workspace_id;
        let found = self
            .in_tx(move |c| {
                Box::pin(async move {
                    let mut out = Vec::with_capacity(src.len());
                    for l in src {
                        let existing: Option<(Uuid, String)> = sqlx::query_as(
                            "select id, name from lists where workspace_id = $1 and source_ref = $2",
                        )
                        .bind(ws)
                        .bind(&l.key)
                        .fetch_optional(&mut *c)
                        .await?;
                        if let Some((id, name)) = existing {
                            out.push((l.key, id, name, false));
                            continue;
                        }
                        let wanted = crate::lists::validate_name(&l.name)
                            .unwrap_or_else(|_| format!("Imported list {}", l.key));
                        let taken: bool = sqlx::query_scalar(
                            "select exists (select 1 from lists where workspace_id = $1 and name = $2)",
                        )
                        .bind(ws)
                        .bind(&wanted)
                        .fetch_one(&mut *c)
                        .await?;
                        let name = if taken {
                            format!("{wanted} ({})", l.key)
                        } else {
                            wanted
                        };
                        let id = Uuid::now_v7();
                        // Double opt-in stays on: it only governs future sign-ups, and the safe
                        // default for a list whose consent history is a file is to ask again.
                        sqlx::query(
                            "insert into lists (id, workspace_id, name, double_optin, source_ref, created_at) \
                             values ($1, $2, $3, true, $4, coalesce($5, now()))",
                        )
                        .bind(id)
                        .bind(ws)
                        .bind(&name)
                        .bind(&l.key)
                        .bind(l.created_at)
                        .execute(&mut *c)
                        .await?;
                        out.push((l.key, id, name, true));
                    }
                    Ok(out)
                })
            })
            .await?;
        for (key, id, name, created) in found {
            if created {
                self.report.lists_created += 1;
            } else {
                self.report.lists_found += 1;
            }
            self.lists.insert(key, (id, name));
        }
        Ok(())
    }

    pub async fn fields(&mut self, src: Vec<SrcField>) -> anyhow::Result<()> {
        let ws = self.workspace_id;
        let made = self
            .in_tx(move |c| {
                Box::pin(async move {
                    let mut made = 0;
                    for f in src {
                        let label = crate::custom_fields::validate_label(&f.label)
                            .unwrap_or_else(|_| f.key.clone());
                        made += sqlx::query(
                            "insert into custom_fields (id, workspace_id, key, label, kind) \
                             values ($1, $2, $3, $4, 'text') on conflict (workspace_id, key) do nothing",
                        )
                        .bind(Uuid::now_v7())
                        .bind(ws)
                        .bind(&f.key)
                        .bind(&label)
                        .execute(&mut *c)
                        .await?
                        .rows_affected();
                    }
                    Ok(made)
                })
            })
            .await?;
        self.report.fields_created += made;
        Ok(())
    }

    /// Folds the source's rows into one per address, drops the ones that cannot be written, and
    /// writes the rest in batches of [`BATCH`].
    pub async fn contacts(&mut self, src: Vec<SrcContact>) -> anyhow::Result<()> {
        let mut merged: HashMap<String, Merged> = HashMap::new();
        for c in src {
            let Ok(email) = normalize_email(&c.email) else {
                self.report.invalid_addresses += 1;
                self.report.note(
                    format!("address `{}`", c.email),
                    "not a valid email address",
                );
                continue;
            };
            let m = merged.entry(email).or_insert_with(|| Merged {
                first_name: String::new(),
                last_name: String::new(),
                attributes: Map::new(),
                members: vec![],
                hard_bounced_at: None,
                complained_at: None,
                created_at: None,
            });
            if m.first_name.is_empty() {
                m.first_name = c.first_name;
            }
            if m.last_name.is_empty() {
                m.last_name = c.last_name;
            }
            for (k, v) in c.attributes {
                let blank = v.as_str().is_some_and(|s| s.trim().is_empty());
                if !blank {
                    m.attributes.entry(k).or_insert(v);
                }
            }
            m.hard_bounced_at = m.hard_bounced_at.max(c.hard_bounced_at);
            m.complained_at = m.complained_at.max(c.complained_at);
            for member in c.members {
                m.created_at = match (m.created_at, member.subscribed_at.or(member.requested_at)) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                match m.members.iter_mut().find(|e| e.list_key == member.list_key) {
                    // The more final state wins, so an unsubscribe on a duplicate row is kept.
                    Some(e)
                        if e.status != Status::Unsubscribed
                            && member.status == Status::Unsubscribed =>
                    {
                        *e = member;
                    }
                    Some(_) => {}
                    None => m.members.push(member),
                }
            }
        }
        let mut rows: Vec<(String, Merged)> = merged.into_iter().collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        while !rows.is_empty() {
            let rest = rows.split_off(rows.len().min(BATCH));
            let batch = std::mem::replace(&mut rows, rest);
            self.contact_batch(batch).await?;
        }
        Ok(())
    }

    async fn contact_batch(&mut self, batch: Vec<(String, Merged)>) -> anyhow::Result<()> {
        let ws = self.workspace_id;
        let system = self.system;
        let mut unknown_lists = 0u64;
        let mut keyed: Vec<(String, Vec<u8>, Merged)> = Vec::with_capacity(batch.len());
        for (email, mut m) in batch {
            let before = m.members.len();
            m.members.retain(|x| self.lists.contains_key(&x.list_key));
            unknown_lists += (before - m.members.len()) as u64;
            let hmac = suppression_hmac(&self.secrets, &email).to_vec();
            keyed.push((email, hmac, m));
        }
        if unknown_lists > 0 {
            self.report.note(
                format!("{unknown_lists} memberships"),
                "on a list that was not imported",
            );
        }
        let lists = self.lists.clone();
        let (counts, erased) = self
            .in_tx(move |c| Box::pin(write_batch(c, ws, system, lists, keyed)))
            .await?;
        self.report.contacts_created += counts.contacts_created;
        self.report.contacts_found += counts.contacts_found;
        self.report.memberships_added += counts.memberships_added;
        self.report.unsubscribes_carried += counts.unsubscribes_carried;
        self.report.suppressions_added += counts.suppressions_added;
        self.report.erased_skipped += erased;
        if counts.truncated > 0 {
            self.report.note(
                format!("{} values", counts.truncated),
                "names over 200 characters or field values over 1000 were cut short",
            );
        }
        Ok(())
    }

    /// Bans and blocklists: each becomes a manual suppression, address or domain wide.
    pub async fn bans(&mut self, src: Vec<SrcBan>) -> anyhow::Result<()> {
        let ws = self.workspace_id;
        let system = self.system;
        let mut rows = vec![];
        for b in src {
            match b.kind {
                BanKind::Address => match normalize_email(&b.value) {
                    Ok(email) => {
                        let hmac = suppression_hmac(&self.secrets, &email).to_vec();
                        rows.push(Sup {
                            scope: "address",
                            email: Some(email),
                            domain: None,
                            hmac: Some(hmac),
                            reason: "manual",
                            note: b.note,
                            at: b.at,
                            list: None,
                        });
                    }
                    Err(_) => self
                        .report
                        .note(format!("ban `{}`", b.value), "not a valid email address"),
                },
                BanKind::Domain => rows.push(Sup {
                    scope: "domain",
                    email: None,
                    domain: Some(b.value.trim().to_lowercase()),
                    hmac: None,
                    reason: "manual",
                    note: b.note,
                    at: b.at,
                    list: None,
                }),
            }
        }
        let added = self
            .in_tx(move |c| Box::pin(async move { insert_suppressions(c, ws, system, rows).await }))
            .await?;
        self.report.suppressions_added += added;
        Ok(())
    }

    /// Saved HTML bodies, as raw-HTML templates. A body that does not compile is reported, with
    /// the reason, and the rest carry on; one that is already here by name is left alone.
    pub async fn templates(
        &mut self,
        src: Vec<SrcTemplate>,
        fields: Vec<(String, String)>,
    ) -> anyhow::Result<()> {
        let ws = self.workspace_id;
        let report = self
            .in_tx(move |c| {
                Box::pin(async move {
                    let mut out = Report::default();
                    let put = Put::load(c, ws, fields).await?;
                    for t in src {
                        put.one(c, &t.name, &t.html, &mut out).await?;
                    }
                    Ok(out)
                })
            })
            .await?;
        self.report.templates_created += report.templates_created;
        for n in report.unmapped {
            self.report.note(n.what, n.why);
        }
        Ok(())
    }

    /// Each autoresponder becomes a **draft** flow: the list as its trigger, a wait, one email.
    /// A draft sends nothing. It has no sending domain, because the old system's sender is not
    /// necessarily one that is set up here, so the operator picks it and publishes.
    pub async fn autoresponders(
        &mut self,
        src: Vec<SrcAutoresponder>,
        fields: Vec<(String, String)>,
    ) -> anyhow::Result<()> {
        let ws = self.workspace_id;
        let lists: HashMap<String, Uuid> =
            self.lists.iter().map(|(k, v)| (k.clone(), v.0)).collect();
        let report = self
            .in_tx(move |c| {
                Box::pin(async move {
                    let mut out = Report::default();
                    let put = Put::load(c, ws, fields).await?;
                    for a in src {
                        let name = format!("Autoresponder: {}", a.name);
                        let Some(list_id) = lists.get(&a.list_key).copied() else {
                            out.note(format!("autoresponder `{}`", a.name), "its list was not imported");
                            continue;
                        };
                        let exists: bool = sqlx::query_scalar(
                            "select exists (select 1 from flows where workspace_id = $1 and name = $2)",
                        )
                        .bind(ws)
                        .bind(&name)
                        .fetch_one(&mut *c)
                        .await?;
                        if exists {
                            continue;
                        }
                        let Some(template_id) = put.one(c, &name, &a.html, &mut out).await? else {
                            out.note(
                                format!("autoresponder `{}`", a.name),
                                "its body did not import, so no flow was made",
                            );
                            continue;
                        };
                        let (subject, warnings) = super::tags::translate(&a.subject, &put.fields);
                        for w in warnings {
                            out.note(format!("autoresponder `{}` subject", a.name), w);
                        }
                        let mut steps = vec![];
                        if a.hours_after > 0 {
                            let (amount, unit) = if a.hours_after % 24 == 0 {
                                (a.hours_after / 24, crate::flows::Unit::Days)
                            } else {
                                (a.hours_after, crate::flows::Unit::Hours)
                            };
                            steps.push(crate::flows::Step::Wait {
                                id: "wait".to_owned(),
                                wait: crate::flows::Wait::Duration {
                                    amount: u32::try_from(amount).unwrap_or(u32::MAX),
                                    unit,
                                },
                            });
                        }
                        steps.push(crate::flows::Step::SendEmail {
                            id: "email".to_owned(),
                            subject,
                            template_id,
                            from_name: (!a.from_name.trim().is_empty()).then(|| a.from_name.clone()),
                        });
                        let local = a.from_email.split('@').next().unwrap_or("").trim().to_owned();
                        sqlx::query(
                            "insert into flows (id, workspace_id, name, list_id, from_local_part, from_name, \
                                                reply_to, trigger, steps) \
                             values ($1, $2, $3, $4, nullif($5, ''), nullif($6, ''), nullif($7, ''), $8, $9)",
                        )
                        .bind(Uuid::now_v7())
                        .bind(ws)
                        .bind(&name)
                        .bind(list_id)
                        .bind(&local)
                        .bind(a.from_name.trim())
                        .bind(a.reply_to.trim())
                        .bind(serde_json::to_value(crate::flows::Trigger::ListJoined { list_id })?)
                        .bind(serde_json::to_value(&steps)?)
                        .execute(&mut *c)
                        .await?;
                        out.flows_created += 1;
                        if a.has_conditions {
                            out.note(
                                format!("flow `{name}`"),
                                "the autoresponder only sent to people matching a search or was paused: that condition was not carried over, add it before publishing",
                            );
                        }
                        out.note(
                            format!("flow `{name}`"),
                            format!(
                                "made as a draft{}: choose its sending domain and publish it",
                                if a.active { "" } else { " (the autoresponder was switched off)" }
                            ),
                        );
                    }
                    Ok(out)
                })
            })
            .await?;
        self.report.flows_created += report.flows_created;
        self.report.templates_created += report.templates_created;
        for n in report.unmapped {
            self.report.note(n.what, n.why);
        }
        Ok(())
    }
}

/// What it takes to compile and store one HTML body as a template.
struct Put {
    ws: Uuid,
    defs: Vec<crate::custom_fields::Definition>,
    kit: crate::brand::BrandKit,
    fields: Vec<(String, String)>,
}

impl Put {
    async fn load(
        c: &mut PgConnection,
        ws: Uuid,
        fields: Vec<(String, String)>,
    ) -> anyhow::Result<Put> {
        Ok(Put {
            ws,
            defs: crate::custom_fields::definitions_for(&mut *c, ws).await?,
            kit: crate::brand::load(&mut *c, ws).await?,
            fields,
        })
    }

    /// The id of the template called `name`: the one already there, or the one just made. `None`
    /// when the body did not compile, with the reason in `out`.
    async fn one(
        &self,
        c: &mut PgConnection,
        name: &str,
        html: &str,
        out: &mut Report,
    ) -> anyhow::Result<Option<Uuid>> {
        let name = match crate::lists::validate_name(name) {
            Ok(n) => n,
            Err(_) => {
                out.note(format!("template `{name}`"), "its name is not usable");
                return Ok(None);
            }
        };
        let existing: Option<Uuid> =
            sqlx::query_scalar("select id from templates where workspace_id = $1 and name = $2")
                .bind(self.ws)
                .bind(&name)
                .fetch_optional(&mut *c)
                .await?;
        if existing.is_some() {
            return Ok(existing);
        }
        let (html, warnings) = super::tags::translate(html, &self.fields);
        for w in warnings {
            out.note(format!("template `{name}`"), w);
        }
        let stored = match crate::template::compile(
            crate::template::Authored::Html(&html),
            &self.kit.render(),
            &self.defs,
            &BTreeSet::new(),
        ) {
            Ok(s) => s,
            Err(e) => {
                out.note(format!("template `{name}`"), format!("not imported: {e:?}"));
                return Ok(None);
            }
        };
        let id = Uuid::now_v7();
        sqlx::query(
            "insert into templates (id, workspace_id, name, kind, tree, source, compiled) \
             values ($1, $2, $3, 'html', null, $4, $5)",
        )
        .bind(id)
        .bind(self.ws)
        .bind(&name)
        .bind(&html)
        .bind(serde_json::to_value(&stored)?)
        .execute(&mut *c)
        .await?;
        out.templates_created += 1;
        Ok(Some(id))
    }
}

#[derive(Default)]
struct BatchCounts {
    contacts_created: u64,
    contacts_found: u64,
    memberships_added: u64,
    unsubscribes_carried: u64,
    suppressions_added: u64,
    truncated: u64,
}

struct Sup {
    scope: &'static str,
    email: Option<String>,
    domain: Option<String>,
    hmac: Option<Vec<u8>>,
    reason: &'static str,
    note: String,
    at: Option<DateTime<Utc>>,
    /// For a `list` scope suppression: the list's id and name.
    list: Option<(Uuid, String)>,
}

async fn insert_suppressions(
    c: &mut PgConnection,
    ws: Uuid,
    system: &str,
    rows: Vec<Sup>,
) -> anyhow::Result<u64> {
    if rows.is_empty() {
        return Ok(0);
    }
    let n = rows.len();
    let mut ids = Vec::with_capacity(n);
    let mut scope = Vec::with_capacity(n);
    let mut email = Vec::with_capacity(n);
    let mut domain = Vec::with_capacity(n);
    let mut hmac = Vec::with_capacity(n);
    let mut reason = Vec::with_capacity(n);
    let mut note = Vec::with_capacity(n);
    let mut at = Vec::with_capacity(n);
    let mut list_id = Vec::with_capacity(n);
    let mut list_name = Vec::with_capacity(n);
    for r in rows {
        ids.push(Uuid::now_v7());
        scope.push(r.scope.to_owned());
        email.push(r.email);
        domain.push(r.domain);
        hmac.push(r.hmac);
        reason.push(r.reason.to_owned());
        note.push(r.note);
        at.push(r.at);
        let (id, name) = r.list.unzip();
        list_id.push(id);
        list_name.push(name);
    }
    // `on conflict do nothing` with no target: the live-suppression indexes are partial, and any
    // clash means the address is already blocked, which is all a re-run needs to know.
    let done = sqlx::query(
        "insert into suppressions \
             (id, workspace_id, scope, email, domain, email_hmac, reason, source, note, created_at, \
              list_id, list_name) \
         select u.id, $1, u.scope, u.email, u.domain, u.hmac, u.reason, $2, nullif(u.note, ''), \
                coalesce(u.at, now()), u.list_id, u.list_name \
           from unnest($3::uuid[], $4::text[], $5::text[], $6::text[], $7::bytea[], $8::text[], \
                       $9::text[], $10::timestamptz[], $11::uuid[], $12::text[]) \
                as u(id, scope, email, domain, hmac, reason, note, at, list_id, list_name) \
          where u.hmac is null \
             or not exists (select 1 from suppressions t where t.reason = 'gdpr_erasure' \
                              and t.email_hmac = u.hmac \
                              and (t.workspace_id = $1 or t.workspace_id is null)) \
         on conflict do nothing",
    )
    .bind(ws)
    .bind(system)
    .bind(&ids)
    .bind(&scope)
    .bind(&email)
    .bind(&domain)
    .bind(&hmac)
    .bind(&reason)
    .bind(&note)
    .bind(&at)
    .bind(&list_id)
    .bind(&list_name)
    .execute(c)
    .await?;
    Ok(done.rows_affected())
}

fn ip(raw: &Option<String>) -> Option<String> {
    raw.as_deref()
        .and_then(|s| s.trim().parse::<IpAddr>().ok())
        .map(|a| a.to_string())
}

/// One batch, in lock order. Returns what it did and how many addresses were erased ones.
async fn write_batch(
    c: &mut PgConnection,
    ws: Uuid,
    system: &'static str,
    lists: HashMap<String, (Uuid, String)>,
    keyed: Vec<(String, Vec<u8>, Merged)>,
) -> anyhow::Result<(BatchCounts, u64)> {
    let mut counts = BatchCounts::default();

    // 2. lists, for key share, in id order.
    let mut list_ids: Vec<Uuid> = keyed
        .iter()
        .flat_map(|(_, _, m)| m.members.iter())
        .filter_map(|x| lists.get(&x.list_key).map(|l| l.0))
        .collect();
    list_ids.sort();
    list_ids.dedup();
    sqlx::query(
        "select 1 from lists where workspace_id = $1 and id = any($2) order by id for key share",
    )
    .bind(ws)
    .bind(&list_ids)
    .fetch_all(&mut *c)
    .await?;

    // 3. suppressions: a hard bounce, and each unsubscribe, which is per list.
    let mut sups = vec![];
    for (email, hmac, m) in &keyed {
        if m.hard_bounced_at.is_some() {
            sups.push(Sup {
                scope: "address",
                email: Some(email.clone()),
                domain: None,
                hmac: Some(hmac.clone()),
                reason: "bounced",
                note: "hard bounce recorded by the old system".to_owned(),
                at: m.hard_bounced_at,
                list: None,
            });
        }
        if m.complained_at.is_some() {
            sups.push(Sup {
                scope: "address",
                email: Some(email.clone()),
                domain: None,
                hmac: Some(hmac.clone()),
                reason: "complained",
                note: "spam complaint recorded by the old system".to_owned(),
                at: m.complained_at,
                list: None,
            });
        }
        for x in m
            .members
            .iter()
            .filter(|x| x.status == Status::Unsubscribed)
        {
            if let Some((id, name)) = lists.get(&x.list_key) {
                sups.push(Sup {
                    scope: "list",
                    email: Some(email.clone()),
                    domain: None,
                    hmac: Some(hmac.clone()),
                    reason: "unsubscribed_list",
                    note: String::new(),
                    at: x.unsubscribed_at,
                    list: Some((*id, name.clone())),
                });
            }
        }
    }
    counts.suppressions_added = insert_suppressions(c, ws, system, sups).await?;

    // 4. contacts. Existing ones keep their own name and attributes.
    let n = keyed.len();
    let (mut ids, mut emails, mut firsts, mut lasts, mut attrs, mut created, mut hmacs) = (
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    );
    for (email, hmac, m) in &keyed {
        ids.push(Uuid::now_v7());
        emails.push(email.clone());
        counts.truncated += u64::from(m.first_name.chars().count() > 200)
            + u64::from(m.last_name.chars().count() > 200);
        firsts.push(m.first_name.chars().take(200).collect::<String>());
        lasts.push(m.last_name.chars().take(200).collect::<String>());
        let mut a = m.attributes.clone();
        for v in a.values_mut() {
            if let Value::String(s) = v
                && s.chars().count() > MAX_VALUE_CHARS
            {
                counts.truncated += 1;
                *s = s.chars().take(MAX_VALUE_CHARS).collect();
            }
        }
        attrs.push(Value::Object(a));
        created.push(m.created_at);
        hmacs.push(hmac.clone());
    }
    let rows: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "insert into contacts (id, workspace_id, email, first_name, last_name, attributes, created_at) \
         select u.id, $1, u.email, u.first_name, u.last_name, u.attrs, coalesce(u.created, now()) \
           from unnest($2::uuid[], $3::text[], $4::text[], $5::text[], $6::jsonb[], \
                       $7::timestamptz[], $8::bytea[]) \
                as u(id, email, first_name, last_name, attrs, created, hmac) \
          where not exists (select 1 from suppressions t where t.reason = 'gdpr_erasure' \
                              and t.email_hmac = u.hmac \
                              and (t.workspace_id = $1 or t.workspace_id is null)) \
         on conflict (workspace_id, email) do update set \
             first_name = case when contacts.first_name = '' then excluded.first_name \
                               else contacts.first_name end, \
             last_name = case when contacts.last_name = '' then excluded.last_name \
                              else contacts.last_name end, \
             attributes = excluded.attributes || contacts.attributes \
         returning id, email, (xmax = 0) as inserted",
    )
    .bind(ws)
    .bind(&ids)
    .bind(&emails)
    .bind(&firsts)
    .bind(&lasts)
    .bind(&attrs)
    .bind(&created)
    .bind(&hmacs)
    .fetch_all(&mut *c)
    .await?;
    let by_email: HashMap<&str, Uuid> = rows.iter().map(|(id, e, _)| (e.as_str(), *id)).collect();
    counts.contacts_created = rows.iter().filter(|r| r.2).count() as u64;
    counts.contacts_found = rows.len() as u64 - counts.contacts_created;
    let erased = (n - rows.len()) as u64;

    // 5. memberships. An existing one moves only towards `unsubscribed`.
    struct Wanted<'a> {
        contact: Uuid,
        list: Uuid,
        member: &'a SrcMember,
    }
    let mut wanted: Vec<Wanted> = vec![];
    for (email, _, m) in &keyed {
        let Some(&contact) = by_email.get(email.as_str()) else {
            continue;
        };
        for x in &m.members {
            if let Some((list, _)) = lists.get(&x.list_key) {
                wanted.push(Wanted {
                    contact,
                    list: *list,
                    member: x,
                });
            }
        }
    }
    if wanted.is_empty() {
        return Ok((counts, erased));
    }
    let now = Utc::now();
    let ms: Vec<&SrcMember> = wanted.iter().map(|w| w.member).collect();
    let up: Vec<(Uuid, Uuid, String, bool)> = sqlx::query_as(
        "insert into list_memberships \
             (workspace_id, contact_id, list_id, status, subscribed_at, unsubscribed_at, created_at, source) \
         select $1, u.contact_id, u.list_id, u.status, u.subscribed_at, u.unsubscribed_at, \
                coalesce(u.created_at, now()), 'import' \
           from unnest($2::uuid[], $3::uuid[], $4::text[], $5::timestamptz[], $6::timestamptz[], \
                       $7::timestamptz[]) \
                as u(contact_id, list_id, status, subscribed_at, unsubscribed_at, created_at) \
           join contacts c on c.workspace_id = $1 and c.id = u.contact_id \
          where u.status = 'unsubscribed' \
             or not exists (select 1 from suppressions s where s.lifted_at is null \
                              and s.workspace_id = $1 and s.scope = 'list' \
                              and s.list_id = u.list_id and s.email = c.email) \
         on conflict (contact_id, list_id) do update set \
             status = 'unsubscribed', unsubscribed_at = excluded.unsubscribed_at \
             where excluded.status = 'unsubscribed' and list_memberships.status <> 'unsubscribed' \
         returning contact_id, list_id, status, (xmax = 0) as inserted",
    )
    .bind(ws)
    .bind(wanted.iter().map(|w| w.contact).collect::<Vec<_>>())
    .bind(wanted.iter().map(|w| w.list).collect::<Vec<_>>())
    .bind(ms.iter().map(|m| m.status.as_str().to_owned()).collect::<Vec<_>>())
    .bind(
        ms.iter()
            .map(|m| match m.status {
                Status::Pending => None,
                // Never confirmed, then left: there was no subscription to date.
                Status::Unsubscribed if !m.ever_confirmed => None,
                _ => m.subscribed_at.or(m.confirmed_at).or(m.requested_at).or(Some(now)),
            })
            .collect::<Vec<_>>(),
    )
    .bind(
        ms.iter()
            .map(|m| (m.status == Status::Unsubscribed).then(|| m.unsubscribed_at.unwrap_or(now)))
            .collect::<Vec<_>>(),
    )
    .bind(
        ms.iter()
            .map(|m| m.requested_at.or(m.subscribed_at))
            .collect::<Vec<_>>(),
    )
    .fetch_all(&mut *c)
    .await?;

    // 6. consent rows for every membership this batch added or turned to unsubscribed.
    let evidence: HashMap<(Uuid, Uuid), &SrcMember> = wanted
        .iter()
        .map(|w| ((w.contact, w.list), w.member))
        .collect();
    struct Event {
        contact: Uuid,
        list: Uuid,
        action: Action,
        at: Option<DateTime<Utc>>,
        ip: Option<String>,
    }
    let mut events: Vec<Event> = vec![];
    for (contact, list, status, inserted) in up {
        let Some(m) = evidence.get(&(contact, list)) else {
            continue;
        };
        let mk = |action, at, ip: &Option<String>| Event {
            contact,
            list,
            action,
            at,
            ip: self::ip(ip),
        };
        if inserted {
            counts.memberships_added += 1;
            let asked = m.requested_at.or(m.subscribed_at);
            // `requested` unless the person was subscribed outright: someone who only asked is
            // never logged as subscribed, whatever became of them since (migration 0021).
            if let Some(at) = m.confirmed_at {
                events.push(mk(Action::Requested, asked, &m.requested_ip));
                events.push(mk(Action::Confirmed, Some(at), &m.confirmed_ip));
            } else if m.ever_confirmed {
                events.push(mk(Action::Subscribed, asked, &m.requested_ip));
            } else {
                events.push(mk(Action::Requested, asked, &m.requested_ip));
            }
        } else {
            counts.unsubscribes_carried += 1;
        }
        if status == "unsubscribed" {
            events.push(mk(
                Action::Unsubscribed,
                m.unsubscribed_at,
                &m.unsubscribed_ip,
            ));
        }
    }
    if !events.is_empty() {
        let action_text = |a: Action| match a {
            Action::Requested => "requested",
            Action::Subscribed => "subscribed",
            Action::Confirmed => "confirmed",
            Action::Unsubscribed => "unsubscribed",
            Action::Resubscribed => "resubscribed",
            Action::Suppressed => "suppressed",
        };
        sqlx::query(
            "insert into consent_log \
                 (id, workspace_id, contact_id, list_id, action, source, source_ref, ip, created_at) \
             select u.id, $1, u.contact_id, u.list_id, u.action, $2, $3, u.ip::inet, coalesce(u.at, now()) \
               from unnest($4::uuid[], $5::uuid[], $6::uuid[], $7::text[], $8::text[], $9::timestamptz[]) \
                    as u(id, contact_id, list_id, action, ip, at)",
        )
        .bind(ws)
        .bind("import")
        .bind(system)
        .bind(events.iter().map(|_| Uuid::now_v7()).collect::<Vec<_>>())
        .bind(events.iter().map(|e| e.contact).collect::<Vec<_>>())
        .bind(events.iter().map(|e| e.list).collect::<Vec<_>>())
        .bind(events.iter().map(|e| action_text(e.action).to_owned()).collect::<Vec<_>>())
        .bind(events.iter().map(|e| e.ip.clone()).collect::<Vec<_>>())
        .bind(events.iter().map(|e| e.at).collect::<Vec<_>>())
        .execute(&mut *c)
        .await?;
    }
    Ok((counts, erased))
}
