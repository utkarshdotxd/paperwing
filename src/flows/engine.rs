// SPDX-License-Identifier: AGPL-3.0-only

//! The engine (spec M4 §3): it looks for contacts a live flow's trigger lets in, and moves every
//! run whose time has come. One pass does both, and either may be repeated at will: a trigger's
//! entry is keyed by what caused it, and a run's step and its effect are written in one
//! transaction under the run's row lock.

use std::{collections::HashMap, sync::Arc, time::Duration};

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, PgExecutor, PgPool};
use uuid::Uuid;

use super::{Condition, Graph, Reentry, Snapshot, Step, Trigger, Wait, compile, wait};
use crate::custom_fields::{Definition, FieldKind, definitions_for};

const EVERY: Duration = Duration::from_secs(15);
/// A scan looks this far back before its cursor, so an event committed late is not missed. Entry is
/// idempotent, so seeing it twice costs nothing. A flow starts its watch this far in the future (the
/// cursor is only ever moved forward), so that looking back does not reach before the publish.
const OVERLAP: chrono::Duration = chrono::Duration::seconds(60);
/// A date trigger reads every contact's field, so it is looked at hourly, not every pass.
const DATE_EVERY: chrono::Duration = chrono::Duration::hours(1);
const BATCH: i64 = 200;
const MAX_HOPS: usize = 200;
/// How long a run that hit a database error waits before it is tried again.
const RETRY_AFTER_SECS: i64 = 300;

/// A published version, read.
pub struct Loaded {
    pub snapshot: Snapshot,
    pub graph: Graph,
}

/// The version, or `None` when it is gone or its snapshot is not one this build reads.
pub async fn load_version(db: impl PgExecutor<'_>, id: Uuid) -> sqlx::Result<Option<Loaded>> {
    let v: Option<Value> = sqlx::query_scalar("select snapshot from flow_versions where id = $1")
        .bind(id)
        .fetch_optional(db)
        .await?;
    Ok(v.and_then(|v| serde_json::from_value::<Snapshot>(v).ok())
        .map(|snapshot| Loaded {
            graph: compile(&snapshot.steps),
            snapshot,
        }))
}

// ---------------------------------------------------------------------------------------------
// Entry

enum Arg {
    Uuid(Uuid),
    Text(String),
    Int(Option<i32>),
}

/// The trigger as a query over `$1` (workspace), `$5` and `$6` (the window, exclusive then
/// inclusive) and its own arguments from `$10`: rows of `contact_id` and `entry_key`.
fn candidates(t: &Trigger) -> (&'static str, Vec<Arg>) {
    match t {
        Trigger::ListJoined { list_id } => (
            "select contact_id, 'joined:' || subscribed_at::text as entry_key
               from list_memberships
              where workspace_id = $1 and list_id = $10 and status = 'subscribed'
                and subscribed_at > $5 and subscribed_at <= $6",
            vec![Arg::Uuid(*list_id)],
        ),
        Trigger::TagAdded { tag_id } => (
            "select contact_id, 'tag:' || created_at::text as entry_key
               from contact_tags
              where workspace_id = $1 and tag_id = $10 and created_at > $5 and created_at <= $6",
            vec![Arg::Uuid(*tag_id)],
        ),
        Trigger::FormSubmitted { form_id } => (
            "select contact_id, 'form:' || id::text as entry_key
               from consent_log
              where workspace_id = $1 and source = 'form' and source_ref = $10
                and action in ('subscribed', 'confirmed')
                and created_at > $5 and created_at <= $6",
            vec![Arg::Text(form_id.to_string())],
        ),
        Trigger::LinkClicked { campaign_id, link } => (
            "select m.contact_id, 'click:' || c.message_id::text || ':' || c.link::text as entry_key
               from message_clicks c
               join messages m on m.id = c.message_id
              where c.workspace_id = $1 and c.campaign_id = $10
                and ($11::int is null or c.link = $11)
                and c.first_at > $5 and c.first_at <= $6",
            vec![Arg::Uuid(*campaign_id), Arg::Int(*link)],
        ),
        Trigger::ApiEvent { name } => (
            "select contact_id, 'event:' || seq::text as entry_key
               from flow_events
              where workspace_id = $1 and name = $10 and created_at > $5 and created_at <= $6",
            vec![Arg::Text(name.clone())],
        ),
        Trigger::Date {
            field_key,
            offset_days,
        } => (
            // The start of the day, in the contact's zone, else the workspace's. A value that is
            // not a date (the case guards the cast) or a zone Postgres does not know is passed over.
            "select x.id as contact_id, 'date:' || x.d::text as entry_key
               from (select k.id,
                            case when pg_input_is_valid(left(k.attributes ->> $10, 10), 'date')
                                 then left(k.attributes ->> $10, 10)::date + $11::int end as d,
                            coalesce(kz.name, wz.name, 'UTC')::text as tz
                       from contacts k
                       join workspaces w on w.id = k.workspace_id
                       left join pg_timezone_names kz on kz.name = k.timezone
                       left join pg_timezone_names wz on wz.name = w.timezone
                      where k.workspace_id = $1 and jsonb_exists(k.attributes, $10)) x
              where x.d is not null
                and (x.d::timestamp at time zone x.tz) > $5
                and (x.d::timestamp at time zone x.tz) <= $6",
            vec![Arg::Text(field_key.clone()), Arg::Int(Some(*offset_days))],
        ),
    }
}

/// `$1` workspace, `$2` flow, `$3` version, `$4` the flow's list, `$5`..`$6` the window, `$7` the
/// first step, `$8` and `$9` the re-entry policy.
const ENTER: &str = "
with cand as ({cand})
insert into flow_runs (id, workspace_id, flow_id, version_id, contact_id, entry_key, entry_no,
                       step_id, next_run_at)
select gen_random_uuid(), $1, $2, $3, c.contact_id, c.entry_key,
       (select count(*) from flow_runs r where r.flow_id = $2 and r.contact_id = c.contact_id)::int + 1,
       $7, now()
  from (select distinct on (c.contact_id) c.contact_id, c.entry_key
          from cand c
         where exists (select 1 from mailable_list_members l
                        where l.workspace_id = $1 and l.list_id = $4
                          and l.contact_id = c.contact_id)
           and not exists (select 1 from flow_runs r
                            where r.flow_id = $2 and r.contact_id = c.contact_id
                              and (r.state = 'active'
                                   or r.entry_key = c.entry_key
                                   or $8 = 'once'
                                   or ($8 = 'after_days'
                                       and r.started_at > now() - make_interval(days => $9))))
         order by c.contact_id, c.entry_key) c
on conflict do nothing";

/// One contact enters at most once per pass: they are one run, and the next pass sees the rest.
async fn enter(
    conn: &mut PgConnection,
    flow: Uuid,
    workspace: Uuid,
    version: Uuid,
    loaded: &Loaded,
    window: (DateTime<Utc>, DateTime<Utc>),
) -> sqlx::Result<u64> {
    let Some(start) = loaded.graph.start.as_deref() else {
        return Ok(0);
    };
    let snap = &loaded.snapshot;
    let (policy, days) = match snap.reentry {
        Reentry::Once => ("once", 0),
        Reentry::AfterDays { days } => ("after_days", i32::try_from(days).unwrap_or(i32::MAX)),
        Reentry::Always => ("always", 0),
    };
    let (cand, args) = candidates(&snap.trigger);
    // `AssertSqlSafe`: both halves are string literals of this file, joined here.
    let sql = ENTER.replace("{cand}", cand);
    let mut q = sqlx::query(AssertSqlSafe(sql))
        .bind(workspace)
        .bind(flow)
        .bind(version)
        .bind(snap.list_id)
        .bind(window.0)
        .bind(window.1)
        .bind(start)
        .bind(policy)
        .bind(days);
    for a in args {
        q = match a {
            Arg::Uuid(u) => q.bind(u),
            Arg::Text(t) => q.bind(t),
            Arg::Int(i) => q.bind(i),
        };
    }
    Ok(q.execute(conn).await?.rows_affected())
}

/// Looks for new entrants of every live flow. Returns how many runs began.
pub async fn scan(db: &PgPool) -> sqlx::Result<u64> {
    let flows: Vec<Uuid> = sqlx::query_scalar(
        "select id from flows
          where status = 'live' and published_version_id is not null and scan_cursor is not null",
    )
    .fetch_all(db)
    .await?;
    let mut began = 0;
    for id in flows {
        // One flow that cannot be read must not hold up the others.
        match scan_one(db, id).await {
            Ok(n) => began += n,
            Err(e) => tracing::error!(flow = %id, error = %e, "a flow could not be scanned"),
        }
    }
    Ok(began)
}

async fn scan_one(db: &PgPool, id: Uuid) -> sqlx::Result<u64> {
    let mut tx = db.begin().await?;
    // The flow's row is the scan's lock: a second scanner, a publish and a pause all wait or skip.
    let row: Option<(Uuid, Uuid, DateTime<Utc>)> = sqlx::query_as(
        "select workspace_id, published_version_id, scan_cursor from flows
          where id = $1 and status = 'live' and published_version_id is not null
            and scan_cursor is not null
          for update skip locked",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((workspace, version, cursor)) = row else {
        return Ok(0);
    };
    let Some(loaded) = load_version(&mut *tx, version).await? else {
        return Ok(0);
    };
    let upper: DateTime<Utc> = sqlx::query_scalar("select now()")
        .fetch_one(&mut *tx)
        .await?;
    if matches!(loaded.snapshot.trigger, Trigger::Date { .. }) && upper - cursor < DATE_EVERY {
        return Ok(0);
    }
    let n = enter(
        &mut tx,
        id,
        workspace,
        version,
        &loaded,
        (cursor - OVERLAP, upper),
    )
    .await?;
    sqlx::query("update flows set scan_cursor = greatest(scan_cursor, $2) where id = $1")
        .bind(id)
        .bind(upper)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(n)
}

// ---------------------------------------------------------------------------------------------
// Runs

#[derive(sqlx::FromRow)]
struct Run {
    id: Uuid,
    workspace_id: Uuid,
    version_id: Uuid,
    contact_id: Uuid,
    entry_no: i32,
    step_id: Option<String>,
}

enum End {
    Complete,
    Exit(String),
    Fail(String),
    Wait {
        step: Option<String>,
        at: DateTime<Utc>,
    },
}

type Cache = HashMap<Uuid, Option<Arc<Loaded>>>;

/// Moves every run that is due. Returns how many it moved.
pub async fn run_due(db: &PgPool) -> sqlx::Result<usize> {
    let due: Vec<Uuid> = sqlx::query_scalar(
        "select r.id from flow_runs r join flows f on f.id = r.flow_id
          where f.status = 'live' and r.state = 'active' and r.next_run_at <= now()
          order by r.next_run_at limit $1",
    )
    .bind(BATCH)
    .fetch_all(db)
    .await?;
    let mut cache = Cache::new();
    let mut moved = 0;
    for id in due {
        match step_run(db, id, &mut cache).await {
            Ok(true) => moved += 1,
            Ok(false) => {}
            Err(e) => {
                // A database error rolled the step back whole. Try again later, not next pass.
                tracing::error!(run = %id, error = %e, "a flow run could not be moved");
                let _ = sqlx::query(
                    "update flow_runs set last_error = $2,
                            next_run_at = now() + make_interval(secs => $3)
                      where id = $1 and state = 'active' and next_run_at <= now()",
                )
                .bind(id)
                .bind(e.to_string())
                .bind(RETRY_AFTER_SECS as f64)
                .execute(db)
                .await;
            }
        }
    }
    Ok(moved)
}

async fn step_run(db: &PgPool, id: Uuid, cache: &mut Cache) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let run: Option<Run> = sqlx::query_as(
        "select id, workspace_id, version_id, contact_id, entry_no, step_id from flow_runs
          where id = $1 and state = 'active' and next_run_at <= now()
            and exists (select 1 from flows f where f.id = flow_runs.flow_id and f.status = 'live')
          for update skip locked",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(run) = run else {
        return Ok(false);
    };
    let loaded = match cache.get(&run.version_id) {
        Some(l) => l.clone(),
        None => {
            let l = load_version(&mut *tx, run.version_id).await?.map(Arc::new);
            cache.insert(run.version_id, l.clone());
            l
        }
    };
    let end = match &loaded {
        Some(loaded) => drive(&mut tx, &run, loaded).await?,
        None => End::Fail("its version could not be read".to_owned()),
    };
    match end {
        End::Complete => finish(&mut tx, run.id, "completed", None).await?,
        End::Exit(why) => finish(&mut tx, run.id, "exited", Some(&why)).await?,
        End::Fail(why) => finish(&mut tx, run.id, "failed", Some(&why)).await?,
        End::Wait { step, at } => {
            sqlx::query(
                "update flow_runs set step_id = $2, next_run_at = $3, last_error = null where id = $1",
            )
            .bind(run.id)
            .bind(step)
            .bind(at)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(true)
}

async fn finish(
    tx: &mut PgConnection,
    id: Uuid,
    state: &str,
    why: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "update flow_runs set state = $2, step_id = null, finished_at = now(),
                exit_reason = case when $2 = 'exited' then $3 end,
                last_error = case when $2 = 'failed' then $3 end
          where id = $1",
    )
    .bind(id)
    .bind(state)
    .bind(why)
    .execute(tx)
    .await?;
    Ok(())
}

/// Runs the steps that take no time, in order, until one that waits, or the end.
async fn drive(tx: &mut PgConnection, run: &Run, loaded: &Loaded) -> sqlx::Result<End> {
    let ws = run.workspace_id;
    let flow_list = loaded.snapshot.list_id;
    let contact_tz: Option<Option<String>> =
        sqlx::query_scalar("select timezone from contacts where workspace_id = $1 and id = $2")
            .bind(ws)
            .bind(run.contact_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(contact_tz) = contact_tz else {
        return Ok(End::Exit("the contact was deleted".to_owned()));
    };
    let mailable: bool = sqlx::query_scalar(
        "select exists (select 1 from mailable_list_members
                         where workspace_id = $1 and list_id = $2 and contact_id = $3)",
    )
    .bind(ws)
    .bind(flow_list)
    .bind(run.contact_id)
    .fetch_one(&mut *tx)
    .await?;
    if !mailable {
        return Ok(End::Exit(
            "no longer subscribed to the flow's list, or suppressed".to_owned(),
        ));
    }
    let ws_tz: Option<String> = sqlx::query_scalar("select timezone from workspaces where id = $1")
        .bind(ws)
        .fetch_optional(&mut *tx)
        .await?;
    let tz: Tz = contact_tz
        .and_then(|s| s.parse().ok())
        .or_else(|| ws_tz.and_then(|s| s.parse().ok()))
        .unwrap_or(Tz::UTC);

    let mut step = run.step_id.clone();
    for _ in 0..MAX_HOPS {
        let Some(id) = step.clone() else {
            return Ok(End::Complete);
        };
        let Some(node) = loaded.graph.nodes.get(&id) else {
            return Ok(End::Fail(format!("step {id} is not in this version")));
        };
        match &node.step {
            Step::Wait { wait: w, .. } => {
                let date = match w {
                    Wait::UntilDate { field_key } => {
                        field_date(tx, ws, run.contact_id, field_key).await?
                    }
                    _ => None,
                };
                let now = Utc::now();
                let at = wait::ends_at(w, now, tz, date);
                if node.next.is_none() {
                    return Ok(End::Complete);
                }
                if at > now {
                    return Ok(End::Wait {
                        step: node.next.clone(),
                        at,
                    });
                }
                step = node.next.clone();
            }
            Step::SendEmail { .. } => {
                let Some(campaign) = campaign_for(tx, run, &id).await? else {
                    return Ok(End::Fail(format!(
                        "the email at step {id} was never prepared"
                    )));
                };
                // `do nothing`: the pair is unique, so a step run twice sends once. The campaign
                // row is not touched after this (ADR 0005, and the messages foreign key).
                sqlx::query(
                    "insert into messages (id, workspace_id, campaign_id, contact_id, variant, run_after)
                     values ($1, $2, $3, $4, 0, now())
                     on conflict (campaign_id, contact_id) do nothing",
                )
                .bind(Uuid::now_v7())
                .bind(ws)
                .bind(campaign)
                .bind(run.contact_id)
                .execute(&mut *tx)
                .await?;
                step = node.next.clone();
            }
            Step::Branch { condition, .. } => {
                let yes = holds(tx, run, condition).await?;
                step = if yes {
                    node.yes.clone()
                } else {
                    node.no.clone()
                };
            }
            Step::AddTag { tag_id, .. } => {
                sqlx::query(
                    "insert into contact_tags (workspace_id, contact_id, tag_id)
                     select $1, $2, t.id from tags t
                      where t.workspace_id = $1 and t.id = $3
                        and exists (select 1 from contacts k where k.workspace_id = $1 and k.id = $2)
                     on conflict do nothing",
                )
                .bind(ws)
                .bind(run.contact_id)
                .bind(tag_id)
                .execute(&mut *tx)
                .await?;
                step = node.next.clone();
            }
            Step::RemoveTag { tag_id, .. } => {
                sqlx::query(
                    "delete from contact_tags where workspace_id = $1 and contact_id = $2 and tag_id = $3",
                )
                .bind(ws)
                .bind(run.contact_id)
                .bind(tag_id)
                .execute(&mut *tx)
                .await?;
                step = node.next.clone();
            }
            Step::UpdateField {
                field_key, value, ..
            } => {
                if let Err(why) = set_field(tx, ws, run.contact_id, field_key, value).await? {
                    return Ok(End::Fail(format!("step {id}: {why}")));
                }
                step = node.next.clone();
            }
            Step::Exit { .. } => return Ok(End::Exit("reached an exit step".to_owned())),
        }
    }
    Ok(End::Fail("the flow took too many steps at once".to_owned()))
}

/// The date a field holds: its first ten characters, `YYYY-MM-DD`.
async fn field_date(
    tx: &mut PgConnection,
    ws: Uuid,
    contact: Uuid,
    key: &str,
) -> sqlx::Result<Option<NaiveDate>> {
    let v: Option<Option<String>> = sqlx::query_scalar(
        "select attributes ->> $3 from contacts where workspace_id = $1 and id = $2",
    )
    .bind(ws)
    .bind(contact)
    .bind(key)
    .fetch_optional(tx)
    .await?;
    Ok(v.flatten().and_then(|s| {
        s.get(..10)
            .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
    }))
}

/// Whether this run's contact has `$col` set on the message of the earlier email step.
macro_rules! reached {
    ($col:literal) => {
        concat!(
            "select exists (select 1 from flow_email_campaigns e
                              join messages m on m.campaign_id = e.campaign_id
                             where e.version_id = $1 and e.step_id = $2 and e.entry_no = $3
                               and m.workspace_id = $4 and m.contact_id = $5
                               and m.",
            $col,
            " is not null)"
        )
    };
}

async fn holds(tx: &mut PgConnection, run: &Run, c: &Condition) -> sqlx::Result<bool> {
    let ws = run.workspace_id;
    match c {
        Condition::HasTag { tag_id } => {
            sqlx::query_scalar(
                "select exists (select 1 from contact_tags
                                 where workspace_id = $1 and contact_id = $2 and tag_id = $3)",
            )
            .bind(ws)
            .bind(run.contact_id)
            .bind(tag_id)
            .fetch_one(tx)
            .await
        }
        Condition::FieldEquals { field_key, value } => {
            sqlx::query_scalar(
                "select coalesce((select attributes ->> $3 = $4 from contacts
                                   where workspace_id = $1 and id = $2), false)",
            )
            .bind(ws)
            .bind(run.contact_id)
            .bind(field_key)
            .bind(value)
            .fetch_one(tx)
            .await
        }
        Condition::OpenedEmail { step_id } | Condition::ClickedEmail { step_id } => {
            let sql = if matches!(c, Condition::OpenedEmail { .. }) {
                reached!("opened_at")
            } else {
                reached!("clicked_at")
            };
            sqlx::query_scalar(sql)
                .bind(run.version_id)
                .bind(step_id)
                .bind(run.entry_no)
                .bind(ws)
                .bind(run.contact_id)
                .fetch_one(tx)
                .await
        }
    }
}

/// The hidden campaign that sends `step` to contacts on their `entry_no`th entry. The first
/// entry's exist from publishing; a later one is a copy of it (same frozen email), made once under
/// a lock. `None` when not even the first exists.
async fn campaign_for(tx: &mut PgConnection, run: &Run, step: &str) -> sqlx::Result<Option<Uuid>> {
    const FIND: &str = "select campaign_id from flow_email_campaigns
                         where version_id = $1 and step_id = $2 and entry_no = $3";
    let find = |entry: i32| {
        sqlx::query_scalar::<_, Uuid>(FIND)
            .bind(run.version_id)
            .bind(step.to_owned())
            .bind(entry)
    };
    if let Some(id) = find(run.entry_no).fetch_optional(&mut *tx).await? {
        return Ok(Some(id));
    }
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "flow-email:{}:{step}:{}",
            run.version_id, run.entry_no
        ))
        .execute(&mut *tx)
        .await?;
    if let Some(id) = find(run.entry_no).fetch_optional(&mut *tx).await? {
        return Ok(Some(id));
    }
    let Some(base) = find(1).fetch_optional(&mut *tx).await? else {
        return Ok(None);
    };
    let id = Uuid::now_v7();
    // The copy takes the original's state, so a paused flow's copy is born paused.
    sqlx::query(
        "insert into campaigns (id, workspace_id, name, state, list_ids, sending_domain_id,
                                from_local_part, from_name, reply_to, variants, schedule_mode,
                                phase, resolved, frozen, frozen_at, launched_at, pause_reason,
                                flow_id)
         select $2, workspace_id, name, state, list_ids, sending_domain_id, from_local_part,
                from_name, reply_to, variants, schedule_mode, phase, resolved, frozen, frozen_at,
                launched_at, pause_reason, flow_id
           from campaigns where id = $1",
    )
    .bind(base)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "insert into flow_email_campaigns (version_id, step_id, entry_no, campaign_id)
         values ($1, $2, $3, $4)",
    )
    .bind(run.version_id)
    .bind(step)
    .bind(run.entry_no)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    Ok(Some(id))
}

/// The value `raw` stands for in a field of this kind, as the contact API would take it.
pub fn field_value(def: &Definition, raw: &str) -> Result<Value, String> {
    match def.kind {
        FieldKind::Number => raw
            .trim()
            .parse::<i64>()
            .map(Value::from)
            .or_else(|_| {
                raw.trim()
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(Value::Number)
                    .ok_or(())
            })
            .map_err(|()| "the value must be a number".to_owned()),
        FieldKind::Boolean => match raw.trim() {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err("the value must be true or false".to_owned()),
        },
        FieldKind::MultiSelect => Err("a flow cannot set a multi-select field".to_owned()),
        FieldKind::Text | FieldKind::Date | FieldKind::DateTime | FieldKind::Select => {
            Ok(Value::String(raw.to_owned()))
        }
    }
}

/// What setting `key` to `raw` would write, or why it cannot be set: the same checks the contact
/// API makes (an archived field takes no new values).
pub fn checked_field(defs: &[Definition], key: &str, raw: &str) -> Result<Value, String> {
    let def = defs
        .iter()
        .find(|d| d.key == key)
        .ok_or_else(|| format!("there is no custom field {key}"))?;
    let value = field_value(def, raw)?;
    crate::contacts::validate_attributes(defs, &json!({ key: value }))
        .map(|v| v[key].clone())
        .map_err(|e| {
            e.into_iter()
                .next()
                .map_or_else(|| "the value is not valid".to_owned(), |e| e.message)
        })
}

/// `Err(Err(why))` is a run's own failure (the field changed under the flow); `Err` outside is the
/// database's.
async fn set_field(
    tx: &mut PgConnection,
    ws: Uuid,
    contact: Uuid,
    key: &str,
    raw: &str,
) -> sqlx::Result<Result<(), String>> {
    let defs = definitions_for(&mut *tx, ws).await?;
    let value = match checked_field(&defs, key, raw) {
        Ok(v) => v,
        Err(why) => return Ok(Err(why)),
    };
    sqlx::query(
        "update contacts set attributes = attributes || $3, updated_at = now()
          where workspace_id = $1 and id = $2",
    )
    .bind(ws)
    .bind(contact)
    .bind(json!({ key: value }))
    .execute(tx)
    .await?;
    Ok(Ok(()))
}

// ---------------------------------------------------------------------------------------------

/// One pass: entries, then moves. Returns `(began, moved)`.
pub async fn pass(db: &PgPool) -> sqlx::Result<(u64, usize)> {
    let began = scan(db).await?;
    Ok((began, run_due(db).await?))
}

/// Runs [`pass`] until `shutdown` resolves. A failed pass is logged and tried again.
pub async fn run_until(db: &PgPool, shutdown: impl Future<Output = ()>) {
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        match pass(db).await {
            Ok((0, 0)) => {}
            Ok((began, moved)) => tracing::debug!(began, moved, "flows moved"),
            Err(e) => tracing::error!(error = %e, "the flow pass failed"),
        }
        let wait = EVERY + Duration::from_millis(crate::worker::jitter(3_000) as u64);
        tokio::select! {
            biased;
            () = &mut shutdown => return,
            () = tokio::time::sleep(wait) => {}
        }
    }
}
