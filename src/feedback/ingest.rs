// SPDX-License-Identifier: AGPL-3.0-only

//! Applies [`FeedbackEvent`]s (spec M3a §4.5, §4.6, §4.7).
//!
//! **Idempotent.** Each event first claims its row in `feedback_events` (`on conflict do nothing`);
//! one that is already there is skipped whole, so a replayed or overlapping window, a crashed
//! poll and two workers all end where one clean read would.
//!
//! **Lock order (ADR 0005).** A chunk takes the address lock of every address in it first, in
//! ascending key order, and only then writes. Each event's suppression goes before its message
//! update, and `messages` is never locked before an address lock the chunk needs. A chunk is
//! [`CHUNK`] events, so the locks one transaction holds stay bounded.
//!
//! Intake never changes `messages.status` or a campaign counter (spec §4.7).

use chrono::{DateTime, Duration, Utc};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::{Class, EventKind, FeedbackEvent, ListReason, Source};
use crate::{
    crypto::{secrets::Secrets, suppression_hmac},
    suppressions::{self, Reason},
    users::normalize_email,
};

/// Events per transaction: it bounds the advisory locks one holds.
pub const CHUNK: usize = 50;

/// How far before the relay's accept time a message may have been sent and still be the one a
/// record without a `Message-ID` is about.
const MATCH_WINDOW_HOURS: i64 = 36;

/// Clock skew allowed between our `sent_at` and the relay's accept time.
const SKEW_MINUTES: i64 = 5;

/// Soft bounces in a row that suppress an address.
const SOFT_RUN: i64 = 3;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IngestStats {
    pub read: usize,
    pub duplicates: usize,
    pub matched: usize,
    pub suppressed: usize,
    /// The recipient would not normalise; the event is dropped and its address never logged.
    pub skipped: usize,
}

impl IngestStats {
    pub fn add(&mut self, o: &IngestStats) {
        self.read += o.read;
        self.duplicates += o.duplicates;
        self.matched += o.matched;
        self.suppressed += o.suppressed;
        self.skipped += o.skipped;
    }
}

struct Keyed<'a> {
    key: i64,
    hmac: [u8; 32],
    email: String,
    event: &'a FeedbackEvent,
}

pub async fn ingest(
    pool: &PgPool,
    secrets: &Secrets,
    source: &Source,
    events: &[FeedbackEvent],
) -> sqlx::Result<IngestStats> {
    let mut total = IngestStats::default();
    for chunk in events.chunks(CHUNK) {
        let mut tx = pool.begin().await?;
        let stats = ingest_chunk(&mut tx, secrets, source, chunk).await?;
        tx.commit().await?;
        total.add(&stats);
    }
    Ok(total)
}

async fn ingest_chunk(
    db: &mut PgConnection,
    secrets: &Secrets,
    source: &Source,
    chunk: &[FeedbackEvent],
) -> sqlx::Result<IngestStats> {
    let mut stats = IngestStats {
        read: chunk.len(),
        ..IngestStats::default()
    };
    let mut keyed = Vec::with_capacity(chunk.len());
    for event in chunk {
        let Ok(email) = normalize_email(&event.recipient) else {
            tracing::error!(
                workspace = %source.workspace_id,
                "a feedback record's recipient does not normalise, so it was not applied"
            );
            stats.skipped += 1;
            continue;
        };
        let hmac = suppression_hmac(secrets, &email);
        keyed.push(Keyed {
            key: suppressions::lock_key(&hmac),
            hmac,
            email,
            event,
        });
    }
    // Every address lock, ascending, before anything is written.
    keyed.sort_by(|a, b| {
        (a.key, a.hmac, &a.event.external_id).cmp(&(b.key, b.hmac, &b.event.external_id))
    });
    let mut locked: Option<[u8; 32]> = None;
    for k in &keyed {
        if locked != Some(k.hmac) {
            suppressions::lock_address(db, &k.hmac).await?;
            locked = Some(k.hmac);
        }
    }
    for k in &keyed {
        apply(db, source, k, &mut stats).await?;
    }
    Ok(stats)
}

/// A message an event was matched to.
struct Hit {
    message_id: Uuid,
    campaign_id: Uuid,
    contact_id: Uuid,
}

async fn apply(
    db: &mut PgConnection,
    source: &Source,
    k: &Keyed<'_>,
    stats: &mut IngestStats,
) -> sqlx::Result<()> {
    let e = k.event;
    let event_id = Uuid::now_v7();
    let claimed = sqlx::query(
        "insert into feedback_events (id, workspace_id, source_id, external_id, kind, class, \
         recipient_hmac, occurred_at, category, code, detail) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         on conflict (source_id, external_id) do nothing",
    )
    .bind(event_id)
    .bind(source.workspace_id)
    .bind(source.id)
    .bind(&e.external_id)
    .bind(e.kind.as_str())
    .bind(e.class.map(Class::as_str))
    .bind(k.hmac.as_slice())
    .bind(e.occurred_at)
    .bind(&e.category)
    .bind(&e.code)
    .bind(&e.detail)
    .execute(&mut *db)
    .await?
    .rows_affected();
    if claimed == 0 {
        stats.duplicates += 1;
        return Ok(());
    }

    let anchor = e.accepted_at.unwrap_or(e.occurred_at);
    let hit = match e.kind {
        EventKind::Bounce | EventKind::Complaint | EventKind::SuppressedSend => {
            find_message(db, source, &k.email, e.message_ref.as_deref(), anchor).await?
        }
        _ => None,
    };
    if hit.is_some() {
        stats.matched += 1;
    }

    // The decision, made before the message is written so the suppression comes first.
    let decision: Option<(Reason, String)> = match e.kind {
        EventKind::Bounce if e.class == Some(Class::Hard) => Some((
            Reason::Bounced,
            note(
                "async hard bounce",
                &[e.code.as_deref(), e.category.as_deref()],
                hit.as_ref(),
            ),
        )),
        EventKind::Bounce => match &hit {
            Some(h) if soft_run_complete(db, source.workspace_id, h).await? => Some((
                Reason::Bounced,
                format!(
                    "{SOFT_RUN} soft bounces in a row, campaign {}",
                    h.campaign_id
                ),
            )),
            _ => None,
        },
        EventKind::Complaint => Some((Reason::Complained, note("complaint", &[], hit.as_ref()))),
        EventKind::SuppressedSend => Some((
            Reason::Bounced,
            "the relay had already suppressed this address".to_owned(),
        )),
        EventKind::Unsubscribe => Some((
            Reason::UnsubscribedAll,
            "unsubscribed through the relay's link".to_owned(),
        )),
        EventKind::ListEntry(ListReason::HardBounce) => Some((
            Reason::Bounced,
            "from the relay's suppression list".to_owned(),
        )),
        EventKind::ListEntry(ListReason::Complaint) => Some((
            Reason::Complained,
            "from the relay's suppression list".to_owned(),
        )),
        EventKind::ListEntry(ListReason::Unsubscribe) => Some((
            Reason::UnsubscribedAll,
            "from the relay's suppression list".to_owned(),
        )),
        EventKind::ListEntry(ListReason::Other) => Some((
            Reason::Manual,
            "from the relay's suppression list".to_owned(),
        )),
        // A soft bounce on the relay's list is not a permanent block; the log events drive it.
        EventKind::ListEntry(ListReason::SoftBounce) => None,
    };
    let mut applied = "recorded";
    if let Some((reason, note)) = decision {
        applied = if suppressions::record_feedback(
            db,
            source.workspace_id,
            &k.email,
            &k.hmac,
            reason,
            &note,
            e.occurred_at,
        )
        .await?
        {
            stats.suppressed += 1;
            "suppressed"
        } else {
            "already_suppressed"
        };
    } else if hit.is_none() && matches!(e.kind, EventKind::Bounce | EventKind::Complaint) {
        applied = "unmatched";
    }

    if let Some(h) = &hit {
        write_message(db, source.workspace_id, h, e).await?;
    }
    if matches!(e.kind, EventKind::Bounce | EventKind::Complaint) {
        let kind = if e.kind == EventKind::Bounce {
            "message.bounced"
        } else {
            "message.complained"
        };
        crate::webhooks::emit(
            &mut *db,
            source.workspace_id,
            kind,
            serde_json::json!({
                "class": e.class.map(Class::as_str),
                "contact_id": hit.as_ref().map(|h| h.contact_id),
                "campaign_id": hit.as_ref().map(|h| h.campaign_id),
                "message_id": hit.as_ref().map(|h| h.message_id),
                "occurred_at": e.occurred_at,
            }),
        )
        .await?;
    }
    sqlx::query(
        "update feedback_events set applied = $2, message_id = $3, campaign_id = $4 where id = $1",
    )
    .bind(event_id)
    .bind(applied)
    .bind(hit.as_ref().map(|h| h.message_id))
    .bind(hit.as_ref().map(|h| h.campaign_id))
    .execute(&mut *db)
    .await?;
    Ok(())
}

fn note(what: &str, parts: &[Option<&str>], hit: Option<&Hit>) -> String {
    let mut s = what.to_owned();
    let extra: Vec<&str> = parts.iter().flatten().copied().collect();
    if !extra.is_empty() {
        s.push(' ');
        s.push_str(&extra.join(" "));
    }
    if let Some(h) = hit {
        s.push_str(&format!(", campaign {}", h.campaign_id));
    }
    s
}

/// The message a record is about, in the workspace of the source only: by the `Message-ID` we
/// generated (`<{uuid.simple()}@domain>`), provided it was sent to this recipient; else the latest
/// message sent to this address through this source's relay in the 36 hours before the relay
/// accepted it.
async fn find_message(
    db: &mut PgConnection,
    source: &Source,
    email: &str,
    message_ref: Option<&str>,
    anchor: DateTime<Utc>,
) -> sqlx::Result<Option<Hit>> {
    if let Some(id) = message_ref.and_then(parse_message_id) {
        let row = sqlx::query(
            "select m.id, m.campaign_id, m.contact_id from messages m \
             join contacts c on c.workspace_id = m.workspace_id and c.id = m.contact_id \
             where m.workspace_id = $1 and m.id = $2 and m.status = 'sent' and c.email = $3",
        )
        .bind(source.workspace_id)
        .bind(id)
        .bind(email)
        .fetch_optional(&mut *db)
        .await?;
        if let Some(r) = row {
            return Ok(Some(hit(&r)));
        }
    }
    let row = sqlx::query(
        "select m.id, m.campaign_id, m.contact_id from messages m \
         join contacts c on c.workspace_id = m.workspace_id and c.id = m.contact_id \
         where m.workspace_id = $1 and c.email = $2 and m.status = 'sent' \
           and m.sent_at between $3 and $4 \
           and ($5::uuid is null or m.relay_id = $5) \
         order by m.sent_at desc, m.id desc limit 1",
    )
    .bind(source.workspace_id)
    .bind(email)
    .bind(anchor - Duration::hours(MATCH_WINDOW_HOURS))
    .bind(anchor + Duration::minutes(SKEW_MINUTES))
    .bind(source.relay_id)
    .fetch_optional(&mut *db)
    .await?;
    Ok(row.map(|r| hit(&r)))
}

fn hit(r: &sqlx::postgres::PgRow) -> Hit {
    Hit {
        message_id: r.get("id"),
        campaign_id: r.get("campaign_id"),
        contact_id: r.get("contact_id"),
    }
}

/// The message id inside `<{uuid}@domain>`, with or without the angle brackets.
pub fn parse_message_id(reference: &str) -> Option<Uuid> {
    let r = reference
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>');
    Uuid::parse_str(r.split_once('@')?.0).ok()
}

/// Whether this soft bounce makes the contact's last three sent messages in the workspace all soft:
/// the message in hand counts as soft, since it is written after this check.
async fn soft_run_complete(
    db: &mut PgConnection,
    workspace_id: Uuid,
    h: &Hit,
) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "select (m.id = $3 or coalesce(m.bounce_class = 'soft', false)) as soft from messages m \
         where m.workspace_id = $1 and m.contact_id = $2 and m.status = 'sent' \
         order by m.sent_at desc, m.id desc limit $4",
    )
    .bind(workspace_id)
    .bind(h.contact_id)
    .bind(h.message_id)
    .bind(SOFT_RUN)
    .fetch_all(&mut *db)
    .await?;
    Ok(rows.len() as i64 == SOFT_RUN && rows.iter().all(|r| r.get::<bool, _>("soft")))
}

/// The record on the message. The first report keeps the timestamp; a hard bounce upgrades a soft
/// one and a soft one never downgrades a hard.
async fn write_message(
    db: &mut PgConnection,
    workspace_id: Uuid,
    h: &Hit,
    e: &FeedbackEvent,
) -> sqlx::Result<()> {
    let q = match (e.kind, e.class) {
        (EventKind::Complaint, _) => sqlx::query(
            "update messages set complained_at = coalesce(complained_at, $3)              where workspace_id = $1 and id = $2",
        ),
        (EventKind::Bounce, Some(Class::Soft)) => sqlx::query(
            "update messages set bounced_at = coalesce(bounced_at, $3),              bounce_class = coalesce(bounce_class, 'soft'),              bounce_category = coalesce(bounce_category, $4)              where workspace_id = $1 and id = $2",
        ),
        (EventKind::Bounce | EventKind::SuppressedSend, _) => sqlx::query(
            "update messages set bounced_at = coalesce(bounced_at, $3), bounce_class = 'hard',              bounce_category = coalesce($4, bounce_category)              where workspace_id = $1 and id = $2",
        ),
        _ => return Ok(()),
    };
    let q = q.bind(workspace_id).bind(h.message_id).bind(e.occurred_at);
    if e.kind == EventKind::Complaint {
        q.execute(&mut *db).await?;
    } else {
        let category = if e.kind == EventKind::SuppressedSend {
            Some("suppressed".to_owned())
        } else {
            e.category.clone()
        };
        q.bind(category).execute(&mut *db).await?;
    }
    Ok(())
}
