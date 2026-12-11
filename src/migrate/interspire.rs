// SPDX-License-Identifier: AGPL-3.0-only

//! Reads an Interspire Email Marketer 6.x database, read-only, and hands it to the applier.
//!
//! Interspire keeps one `list_subscribers` row per (address, list), so the same person on three
//! lists is three rows; the applier folds them into one contact. The old system's facts map as:
//!
//! - `unsubscribed` set: an unsubscribed membership **and** a per-list suppression, because
//!   Interspire's unsubscribe is per list and ours must not widen or narrow it.
//! - `bounced` set, or any `hard` row in `list_subscriber_bounces`: an address-wide `bounced`
//!   suppression. Soft bounces are not a reason to stop mailing and are not imported.
//! - `confirmed` not `1`: a `pending` membership. The person never agreed and is not mailed.
//! - `banned_emails`: a manual suppression, for an address or a whole domain.
//!
//! Every query is a plain `select`. The table prefix is checked to be letters, digits and
//! underscores before it is put into one.

use std::collections::{HashMap, HashSet};

use anyhow::Context;
use serde_json::{Map, Value};
use sqlx::{AssertSqlSafe, MySqlPool, Row, mysql::MySqlPoolOptions};

use super::{
    BanKind, SrcAutoresponder, SrcBan, SrcContact, SrcField, SrcList, SrcMember, SrcTemplate,
    Status, apply::Applier, field_key, ts,
};

const PAGE: i64 = 5000;

/// Where a custom field's value goes.
enum Target {
    First,
    Last,
    Attribute(String),
}

pub async fn run(url: &str, prefix: &str, a: &mut Applier) -> anyhow::Result<()> {
    anyhow::ensure!(
        prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "the table prefix may hold only letters, digits and underscores"
    );
    let pool = MySqlPoolOptions::new()
        .max_connections(2)
        .connect(url)
        .await
        .context("could not connect to the MySQL database")?;
    let p = prefix;

    let lists = read_lists(&pool, p).await?;
    a.lists(lists).await?;

    let (fields, targets, labels) = read_fields(&pool, p, a).await?;
    a.fields(fields).await?;

    let bans = read_bans(&pool, p, a).await?;
    a.bans(bans).await?;

    let mut after = 0i64;
    loop {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "select cast(subscriberid as signed) as id, cast(listid as signed) as listid, \
                    emailaddress, confirmed, \
                    cast(requestdate as signed) as requestdate, requestip, \
                    cast(confirmdate as signed) as confirmdate, confirmip, \
                    cast(subscribedate as signed) as subscribedate, \
                    cast(bounced as signed) as bounced, cast(unsubscribed as signed) as unsubscribed \
               from {p}list_subscribers where subscriberid > ? order by subscriberid limit ?"
        )))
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

        let unsubs = unsubscribes(&pool, p, lo, hi).await?;
        let hard = hard_bounces(&pool, p, lo, hi).await?;
        let data = subscriber_data(&pool, p, lo, hi).await?;

        let mut batch = Vec::with_capacity(rows.len());
        for r in &rows {
            let id: i64 = r.try_get("id")?;
            let list: i64 = r.try_get("listid")?;
            let email: Option<String> = r.try_get("emailaddress")?;
            let confirmed: Option<String> = r.try_get("confirmed")?;
            let bounced: i64 = r.try_get("bounced")?;
            let unsub_flag: i64 = r.try_get("unsubscribed")?;
            let (unsub_at, unsub_ip) = match unsubs.get(&(id, list)) {
                Some((at, ip)) => ((*at).or_else(|| ts(unsub_flag)), ip.clone()),
                None => (ts(unsub_flag), None),
            };
            // A row in the unsubscribe table with no time is a request nobody confirmed.
            let status = if unsub_flag > 0 || unsub_at.is_some() {
                Status::Unsubscribed
            } else if confirmed.as_deref() != Some("1") {
                Status::Pending
            } else {
                Status::Subscribed
            };
            let mut c = SrcContact {
                email: email.unwrap_or_default(),
                first_name: String::new(),
                last_name: String::new(),
                attributes: Map::new(),
                members: vec![SrcMember {
                    list_key: format!("interspire:{list}"),
                    status,
                    requested_at: ts(r.try_get("requestdate")?),
                    requested_ip: r.try_get("requestip")?,
                    confirmed_at: ts(r.try_get("confirmdate")?),
                    confirmed_ip: r.try_get("confirmip")?,
                    subscribed_at: ts(r.try_get("subscribedate")?),
                    unsubscribed_at: unsub_at,
                    unsubscribed_ip: unsub_ip,
                    ever_confirmed: confirmed.as_deref() == Some("1"),
                }],
                hard_bounced_at: hard.get(&id).copied().or_else(|| ts(bounced)),
                complained_at: None,
            };
            for (field, value) in data.get(&id).into_iter().flatten() {
                match targets.get(field) {
                    Some(Target::First) => c.first_name = value.clone(),
                    Some(Target::Last) => c.last_name = value.clone(),
                    Some(Target::Attribute(key)) => {
                        c.attributes
                            .insert(key.clone(), Value::String(value.clone()));
                    }
                    None => {}
                }
            }
            batch.push(c);
        }
        a.contacts(batch).await?;
    }

    let mut bodies = vec![];
    for r in sqlx::query(AssertSqlSafe(format!(
        "select name, htmlbody from {p}templates where htmlbody is not null and htmlbody <> ''"
    )))
    .fetch_all(&pool)
    .await?
    {
        bodies.push(SrcTemplate {
            name: r.try_get::<Option<String>, _>("name")?.unwrap_or_default(),
            html: r.try_get("htmlbody")?,
        });
    }
    for r in sqlx::query(AssertSqlSafe(format!(
        "select name, htmlbody from {p}newsletters where htmlbody is not null and htmlbody <> ''"
    )))
    .fetch_all(&pool)
    .await?
    {
        let name: Option<String> = r.try_get("name")?;
        bodies.push(SrcTemplate {
            name: format!("Newsletter: {}", name.unwrap_or_default()),
            html: r.try_get("htmlbody")?,
        });
    }
    a.templates(bodies, labels.clone()).await?;

    let mut autos = vec![];
    for r in sqlx::query(AssertSqlSafe(format!(
        "select name, subject, htmlbody, cast(hoursaftersubscription as signed) as hours, \
                cast(active as signed) as active, cast(listid as signed) as listid, \
                sendfromname, sendfromemail, replytoemail, searchcriteria, cast(pause as signed) as pause from {p}autoresponders"
    )))
    .fetch_all(&pool)
    .await?
    {
        let s = |col: &str| -> anyhow::Result<String> {
            Ok(r.try_get::<Option<String>, _>(col)?.unwrap_or_default())
        };
        let list: i64 = r.try_get("listid")?;
        autos.push(SrcAutoresponder {
            name: s("name")?,
            list_key: format!("interspire:{list}"),
            subject: s("subject")?,
            html: s("htmlbody")?,
            hours_after: r.try_get("hours")?,
            active: r.try_get::<i64, _>("active")? > 0,
            from_name: s("sendfromname")?,
            from_email: s("sendfromemail")?,
            reply_to: s("replytoemail")?,
            has_conditions: r.try_get::<i64, _>("pause")? > 0
                || !matches!(s("searchcriteria")?.trim(), "" | "a:0:{}"),
        });
    }
    a.autoresponders(autos, labels).await?;
    pool.close().await;
    Ok(())
}

async fn read_lists(pool: &MySqlPool, p: &str) -> anyhow::Result<Vec<SrcList>> {
    sqlx::query(AssertSqlSafe(format!(
        "select cast(listid as signed) as id, name, cast(createdate as signed) as created \
           from {p}lists order by listid"
    )))
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| {
        let id: i64 = r.try_get("id")?;
        Ok(SrcList {
            key: format!("interspire:{id}"),
            name: r.try_get::<Option<String>, _>("name")?.unwrap_or_default(),
            created_at: ts(r.try_get("created")?),
        })
    })
    .collect()
}

type Fields = (Vec<SrcField>, HashMap<i64, Target>, Vec<(String, String)>);

async fn read_fields(pool: &MySqlPool, p: &str, a: &mut Applier) -> anyhow::Result<Fields> {
    let mut taken: HashSet<String> = HashSet::new();
    let mut fields = vec![];
    let mut targets = HashMap::new();
    let mut labels = vec![];
    for r in sqlx::query(AssertSqlSafe(format!(
        "select cast(fieldid as signed) as id, name, fieldtype from {p}customfields order by fieldid"
    )))
    .fetch_all(pool)
    .await?
    {
        let id: i64 = r.try_get("id")?;
        let label: String = r.try_get::<Option<String>, _>("name")?.unwrap_or_default();
        let kind: String = r.try_get::<Option<String>, _>("fieldtype")?.unwrap_or_default();
        let squashed: String = label
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase();
        match squashed.as_str() {
            "firstname" => {
                targets.insert(id, Target::First);
                labels.push((label, "first_name".to_owned()));
                continue;
            }
            "lastname" | "surname" => {
                targets.insert(id, Target::Last);
                labels.push((label, "last_name".to_owned()));
                continue;
            }
            _ => {}
        }
        let key = field_key(&label, &taken);
        taken.insert(key.clone());
        // Interspire stores a dropdown's choices and a date's format as PHP-serialised settings.
        // Every kind comes over as text so no value is refused; the choices are not carried.
        if !matches!(kind.as_str(), "text" | "textarea" | "number") {
            a.report.note(
                format!("custom field `{label}` ({kind})"),
                "imported as a text field: its choices or date format are not carried over",
            );
        }
        targets.insert(id, Target::Attribute(key.clone()));
        labels.push((label.clone(), key.clone()));
        fields.push(SrcField { key, label });
    }
    Ok((fields, targets, labels))
}

async fn read_bans(pool: &MySqlPool, p: &str, a: &mut Applier) -> anyhow::Result<Vec<SrcBan>> {
    let mut out = vec![];
    for r in sqlx::query(AssertSqlSafe(format!(
        "select emailaddress, list, cast(bandate as signed) as at from {p}banned_emails"
    )))
    .fetch_all(pool)
    .await?
    {
        let raw: String = r
            .try_get::<Option<String>, _>("emailaddress")?
            .unwrap_or_default();
        let list: String = r.try_get::<Option<String>, _>("list")?.unwrap_or_default();
        let raw = raw.trim();
        let (kind, value) = match raw.rsplit_once('@') {
            Some((local, _)) if !local.is_empty() && local != "*" => {
                (BanKind::Address, raw.to_owned())
            }
            Some((_, domain)) => (BanKind::Domain, domain.to_owned()),
            None => (BanKind::Domain, raw.to_owned()),
        };
        if !list.is_empty() && list != "g" {
            a.report.note(
                format!("ban `{raw}`"),
                format!("it covered list {list} only; it now blocks every list"),
            );
        }
        out.push(SrcBan {
            kind,
            value,
            at: ts(r.try_get("at")?),
            note: "banned in the old system".to_owned(),
        });
    }
    Ok(out)
}

type Unsubs = HashMap<(i64, i64), (Option<chrono::DateTime<chrono::Utc>>, Option<String>)>;

async fn unsubscribes(pool: &MySqlPool, p: &str, lo: i64, hi: i64) -> anyhow::Result<Unsubs> {
    let mut out = HashMap::new();
    for r in sqlx::query(AssertSqlSafe(format!(
        "select cast(subscriberid as signed) as id, cast(listid as signed) as listid, \
                cast(max(unsubscribetime) as signed) as at, max(unsubscribeip) as ip \
           from {p}list_subscribers_unsubscribe where subscriberid between ? and ? \
          group by subscriberid, listid"
    )))
    .bind(lo)
    .bind(hi)
    .fetch_all(pool)
    .await?
    {
        out.insert(
            (r.try_get("id")?, r.try_get("listid")?),
            (ts(r.try_get("at")?), r.try_get("ip")?),
        );
    }
    Ok(out)
}

async fn hard_bounces(
    pool: &MySqlPool,
    p: &str,
    lo: i64,
    hi: i64,
) -> anyhow::Result<HashMap<i64, chrono::DateTime<chrono::Utc>>> {
    let mut out = HashMap::new();
    for r in sqlx::query(AssertSqlSafe(format!(
        "select cast(subscriberid as signed) as id, cast(max(bouncetime) as signed) as at \
           from {p}list_subscriber_bounces \
          where subscriberid between ? and ? and bouncetype = 'hard' group by subscriberid"
    )))
    .bind(lo)
    .bind(hi)
    .fetch_all(pool)
    .await?
    {
        // A hard bounce with no time still blocks the address; "now" is the honest stand-in.
        let at = ts(r.try_get("at")?).unwrap_or_else(chrono::Utc::now);
        out.insert(r.try_get("id")?, at);
    }
    Ok(out)
}

async fn subscriber_data(
    pool: &MySqlPool,
    p: &str,
    lo: i64,
    hi: i64,
) -> anyhow::Result<HashMap<i64, Vec<(i64, String)>>> {
    let mut out: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    for r in sqlx::query(AssertSqlSafe(format!(
        "select cast(subscriberid as signed) as id, cast(fieldid as signed) as field, data \
           from {p}subscribers_data where subscriberid between ? and ?"
    )))
    .bind(lo)
    .bind(hi)
    .fetch_all(pool)
    .await?
    {
        let value: Option<String> = r.try_get("data")?;
        if let Some(v) = value.filter(|v| !v.trim().is_empty()) {
            out.entry(r.try_get("id")?)
                .or_default()
                .push((r.try_get("field")?, v));
        }
    }
    Ok(out)
}
