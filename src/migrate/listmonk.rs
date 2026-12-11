// SPDX-License-Identifier: AGPL-3.0-only

//! Reads a listmonk (v2+) Postgres database, read-only, and hands it to the applier.
//!
//! - A subscription `unsubscribed` becomes an unsubscribed membership and a per-list suppression.
//! - `unconfirmed` is a pending membership on a double opt-in list and a subscribed one on a
//!   single opt-in list, because that is how listmonk itself mails them.
//! - A `blocklisted` subscriber becomes a manual suppression: listmonk blocklists on a bounce
//!   action or by hand, and either way the address must not be mailed.
//! - A `hard` bounce is an address-wide bounce suppression; a `complaint` a complaint one.
//! - Attributes (`attribs`) become text custom fields, one per top-level scalar key.

use std::collections::{HashMap, HashSet};

use anyhow::Context;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::{Row, postgres::PgPoolOptions};

use super::{
    BanKind, SrcBan, SrcContact, SrcField, SrcList, SrcMember, SrcTemplate, Status, apply::Applier,
    field_key,
};

const PAGE: i64 = 5000;

pub async fn run(url: &str, a: &mut Applier) -> anyhow::Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(url)
        .await
        .context("could not connect to the listmonk database")?;

    // Lists, remembering which are double opt-in.
    let mut double: HashMap<i64, bool> = HashMap::new();
    let mut lists = vec![];
    for r in sqlx::query(
        "select id::bigint as id, name, optin::text as optin, created_at from lists order by id",
    )
    .fetch_all(&pool)
    .await?
    {
        let id: i64 = r.try_get("id")?;
        double.insert(id, r.try_get::<String, _>("optin")? == "double");
        lists.push(SrcList {
            key: format!("listmonk:{id}"),
            name: r.try_get("name")?,
            created_at: r.try_get::<Option<DateTime<Utc>>, _>("created_at")?,
        });
    }
    a.lists(lists).await?;

    // Attributes: one text field per distinct top-level key.
    let mut taken = HashSet::new();
    let mut fields = vec![];
    let mut labels: Vec<(String, String)> = vec![];
    let mut keys: HashMap<String, String> = HashMap::new();
    for r in sqlx::query(
        "select distinct jsonb_object_keys(attribs) as k from subscribers \
          where jsonb_typeof(attribs) = 'object' order by k",
    )
    .fetch_all(&pool)
    .await?
    {
        let name: String = r.try_get("k")?;
        let key = field_key(&name, &taken);
        taken.insert(key.clone());
        keys.insert(name.clone(), key.clone());
        labels.push((name.clone(), key.clone()));
        fields.push(SrcField { key, label: name });
    }
    a.fields(fields).await?;

    let mut after = 0i64;
    loop {
        let rows = sqlx::query(
            "select id::bigint as id, email, name, attribs::text as attribs, status::text as status \
               from subscribers where id > $1 order by id limit $2",
        )
        .bind(after)
        .bind(PAGE)
        .fetch_all(&pool)
        .await?;
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            break;
        };
        let lo: i64 = first.try_get("id")?;
        let hi: i64 = last.try_get("id")?;
        after = hi;

        let mut subs: HashMap<i64, Vec<SrcMember>> = HashMap::new();
        for r in sqlx::query(
            "select subscriber_id::bigint as sid, list_id::bigint as lid, status::text as status, \
                    created_at, updated_at \
               from subscriber_lists where subscriber_id between $1 and $2",
        )
        .bind(lo)
        .bind(hi)
        .fetch_all(&pool)
        .await?
        {
            let lid: i64 = r.try_get("lid")?;
            let status: String = r.try_get("status")?;
            let created: Option<DateTime<Utc>> = r.try_get("created_at")?;
            let updated: Option<DateTime<Utc>> = r.try_get("updated_at")?;
            let status = match status.as_str() {
                "unsubscribed" => Status::Unsubscribed,
                "confirmed" => Status::Subscribed,
                _ if double.get(&lid).copied().unwrap_or(true) => Status::Pending,
                _ => Status::Subscribed,
            };
            subs.entry(r.try_get("sid")?).or_default().push(SrcMember {
                list_key: format!("listmonk:{lid}"),
                status,
                requested_at: created,
                requested_ip: None,
                confirmed_at: (status == Status::Subscribed && double.get(&lid) == Some(&true))
                    .then_some(updated)
                    .flatten(),
                confirmed_ip: None,
                subscribed_at: created,
                unsubscribed_at: (status == Status::Unsubscribed)
                    .then_some(updated)
                    .flatten(),
                unsubscribed_ip: None,
                ever_confirmed: status != Status::Pending,
            });
        }
        let mut hard: HashMap<i64, DateTime<Utc>> = HashMap::new();
        let mut complained: HashMap<i64, DateTime<Utc>> = HashMap::new();
        for r in sqlx::query(
            "select subscriber_id::bigint as sid, type::text as kind, max(created_at) as at \
               from bounces where subscriber_id between $1 and $2 \
                and type::text in ('hard', 'complaint') group by 1, 2",
        )
        .bind(lo)
        .bind(hi)
        .fetch_all(&pool)
        .await?
        {
            let at: Option<DateTime<Utc>> = r.try_get("at")?;
            let at = at.unwrap_or_else(Utc::now);
            let kind: String = r.try_get("kind")?;
            let sid: i64 = r.try_get("sid")?;
            if kind == "hard" {
                hard.insert(sid, at);
            } else {
                complained.insert(sid, at);
            }
        }

        let mut batch = Vec::with_capacity(rows.len());
        let mut bans = vec![];
        for r in &rows {
            let id: i64 = r.try_get("id")?;
            let email: String = r.try_get("email")?;
            let name: String = r.try_get("name")?;
            let status: String = r.try_get("status")?;
            let (first_name, last_name) = match name.trim().split_once(char::is_whitespace) {
                Some((f, l)) => (f.to_owned(), l.trim().to_owned()),
                None => (name.trim().to_owned(), String::new()),
            };
            let mut attributes = Map::new();
            let raw: Option<String> = r.try_get("attribs")?;
            if let Some(Value::Object(obj)) = raw.and_then(|t| serde_json::from_str(&t).ok()) {
                for (k, v) in obj {
                    let text = match v {
                        Value::String(s) => s,
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        Value::Null => continue,
                        other => {
                            a.report.note(
                                format!("attribute `{k}` of {email}"),
                                "a nested value; not carried over",
                            );
                            let _ = other;
                            continue;
                        }
                    };
                    if let Some(key) = keys.get(&k) {
                        attributes.insert(key.clone(), Value::String(text));
                    }
                }
            }
            let mut members = subs.remove(&id).unwrap_or_default();
            match status.as_str() {
                "blocklisted" => {
                    bans.push(SrcBan {
                        kind: BanKind::Address,
                        value: email.clone(),
                        at: None,
                        note: "blocklisted in listmonk".to_owned(),
                    });
                    for m in &mut members {
                        m.status = Status::Unsubscribed;
                    }
                }
                "enabled" => {}
                other => {
                    a.report.note(
                        format!("subscriber {email}"),
                        format!("status `{other}`: imported as not mailable"),
                    );
                    for m in members
                        .iter_mut()
                        .filter(|m| m.status == Status::Subscribed)
                    {
                        m.status = Status::Pending;
                    }
                }
            }
            batch.push(SrcContact {
                email,
                first_name,
                last_name,
                attributes,
                members,
                hard_bounced_at: hard.get(&id).copied(),
                complained_at: complained.get(&id).copied(),
            });
        }
        a.bans(bans).await?;
        a.contacts(batch).await?;
    }

    let mut bodies = vec![];
    for r in sqlx::query("select name, body from templates where body <> ''")
        .fetch_all(&pool)
        .await?
    {
        let (html, warnings) =
            super::tags::translate_listmonk(&r.try_get::<String, _>("body")?, &labels);
        let name: String = r.try_get("name")?;
        for w in warnings {
            a.report.note(format!("template `{name}`"), w);
        }
        bodies.push(SrcTemplate { name, html });
    }
    for r in sqlx::query("select name, body from campaigns where body <> ''")
        .fetch_all(&pool)
        .await?
    {
        let name: String = r.try_get("name")?;
        let (html, warnings) =
            super::tags::translate_listmonk(&r.try_get::<String, _>("body")?, &labels);
        for w in warnings {
            a.report.note(format!("campaign `{name}`"), w);
        }
        bodies.push(SrcTemplate {
            name: format!("Campaign: {name}"),
            html,
        });
    }
    a.templates(bodies, labels).await?;
    pool.close().await;
    Ok(())
}
