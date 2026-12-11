// SPDX-License-Identifier: AGPL-3.0-only

//! The poller (spec M3a §4.4): the worker reads each due source's logs every minute and its
//! suppression list every fifteen, hands what it read to [`ingest`](super::ingest), and moves the
//! source's cursors forward only past what was committed.
//!
//! - **Lease.** A source is claimed with `lease_until`, like a job, so two workers never poll one
//!   at once. The lease is renewed on every page; a worker that stalls past it loses the source,
//!   and nothing is harmed, because intake is idempotent.
//! - **Cursor.** Written after a page's events are committed, never before, so it can never be
//!   ahead of the ledger. (The spec puts both in one transaction; ingest commits in chunks of its
//!   own, and the order gives the same guarantee: a crash re-reads, and a re-read is free.) A page
//!   that failed to fetch or to parse moves nothing. A poll that stops at its page cap moves the
//!   cursor to the last record it committed. A poll that **reaches the end of the results** has
//!   read everything up to the moment it started, so the cursor is that moment: that is the one
//!   case a cursor is "now", and the 10-minute overlap on the next read is what covers OCI
//!   indexing late. Without it a quiet account would re-read 14 days every minute.
//! - **Failure.** The error is stored (it is shown on the screen), the failure count rises, and
//!   the source backs off 1 minute, 2, 4 … up to 15; an OCI `Retry-After` longer than that wins.
//!   Success resets all of it.

use std::{sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use tokio::task::JoinSet;
use uuid::Uuid;

use super::{
    Source,
    ingest::{IngestStats, ingest},
    oci::{FeedbackSource, FetchError, OciConfig, OciSource, Page},
};
use crate::{crypto::secrets::Secrets, worker};

/// Logs are read this often, give or take [`JITTER`].
pub const LOGS_EVERY: Duration = Duration::from_secs(60);
pub const JITTER: Duration = Duration::from_secs(10);
/// The relay's own list is read this often.
pub const LIST_EVERY: Duration = Duration::from_secs(15 * 60);
/// A window starts this long before the cursor, because OCI can index a record late.
pub const OVERLAP: Duration = Duration::from_secs(10 * 60);
/// OCI will not search a wider window than this, and the first poll asks for all of it.
pub const MAX_WINDOW: Duration = Duration::from_secs(14 * 24 * 3600);
pub const PAGE_SIZE: u32 = 1000;
/// Pages one source may read in one tick; the rest waits for the next.
pub const PAGES_PER_TICK: usize = 20;
pub const BACKOFF_MAX: Duration = Duration::from_secs(15 * 60);
/// Held while a source is being polled; renewed per page. Longer than one request's timeout.
pub const LEASE: Duration = Duration::from_secs(90);
/// Sources one worker polls at once.
const CONCURRENCY: usize = 2;
/// How often the worker looks for due sources. The due times are in the table; this is only the
/// granularity.
const TICK: Duration = Duration::from_secs(5);

/// A source claimed for polling.
#[derive(Debug, Clone)]
pub struct Due {
    pub source: Source,
    pub config: Value,
    pub key: Option<Vec<u8>>,
    pub logs_cursor: Option<DateTime<Utc>>,
    pub list_cursor: Option<DateTime<Utc>>,
    pub logs_due: bool,
    pub list_due: bool,
    pub consecutive_failures: i32,
}

#[derive(Debug, Default)]
pub struct PollOutcome {
    pub stats: IngestStats,
    pub pages: usize,
    /// What was last wrong, if anything; also stored on the source.
    pub error: Option<String>,
}

/// Backoff after `failures` consecutive failures: 1, 2, 4, 8 minutes, then 15.
pub fn backoff(failures: i32) -> Duration {
    let exp = u32::try_from(failures.saturating_sub(1))
        .unwrap_or(0)
        .min(10);
    (LOGS_EVERY * 2u32.saturating_pow(exp)).min(BACKOFF_MAX)
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

fn logs_interval() -> Duration {
    let span = i64::try_from(JITTER.as_millis() * 2).unwrap_or(0);
    let ms = LOGS_EVERY.as_millis() as i64 - JITTER.as_millis() as i64 + worker::jitter(span);
    Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

/// Claims up to `limit` sources that are due and not already held.
pub async fn claim(pool: &PgPool, limit: i64) -> sqlx::Result<Vec<Due>> {
    let rows = sqlx::query(
        "update feedback_sources s set lease_until = now() + make_interval(secs => $1) \
         where s.id in ( \
           select id from feedback_sources \
           where enabled and (logs_due_at <= now() or list_due_at <= now()) \
             and (lease_until is null or lease_until <= now()) \
           order by least(logs_due_at, list_due_at) limit $2 for update skip locked) \
         returning s.id, s.workspace_id, s.relay_id, s.config, s.private_key_encrypted, \
                   s.logs_cursor, s.list_cursor, s.consecutive_failures, \
                   (s.logs_due_at <= now()) as logs_due, (s.list_due_at <= now()) as list_due",
    )
    .bind(secs(LEASE))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(due_from_row).collect())
}

fn due_from_row(r: &sqlx::postgres::PgRow) -> Due {
    Due {
        source: Source {
            id: r.get("id"),
            workspace_id: r.get("workspace_id"),
            relay_id: r.get("relay_id"),
        },
        config: r.get("config"),
        key: r.get("private_key_encrypted"),
        logs_cursor: r.get("logs_cursor"),
        list_cursor: r.get("list_cursor"),
        logs_due: r.get("logs_due"),
        list_due: r.get("list_due"),
        consecutive_failures: r.get("consecutive_failures"),
    }
}

/// One source, both sides, now, whether or not it is due and whether or not it is leased. For
/// tests and for "poll now".
pub async fn poll_once(
    pool: &PgPool,
    secrets: &Secrets,
    source_id: Uuid,
) -> sqlx::Result<Option<PollOutcome>> {
    let row = sqlx::query(
        "select id, workspace_id, relay_id, config, private_key_encrypted, logs_cursor, \
                list_cursor, consecutive_failures, true as logs_due, true as list_due \
         from feedback_sources where id = $1",
    )
    .bind(source_id)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(r) => run(pool, secrets, &due_from_row(&r)).await.map(Some),
        None => Ok(None),
    }
}

/// One tick: claim what is due and poll it. Returns how many sources were polled.
pub async fn tick(pool: &PgPool, secrets: &Arc<Secrets>) -> sqlx::Result<usize> {
    // Claim only what runs now: a lease taken for a source that waits behind others can lapse, and
    // a second worker would then poll it too.
    let mut n = 0;
    for _ in 0..8 {
        let due = claim(pool, CONCURRENCY as i64).await?;
        let got = due.len();
        n += got;
        let mut set = JoinSet::new();
        for d in due {
            let (pool, secrets) = (pool.clone(), Arc::clone(secrets));
            set.spawn(async move {
                if let Err(e) = run(&pool, &secrets, &d).await {
                    tracing::error!(source = %d.source.id, error = %e, "a feedback poll failed");
                }
            });
        }
        while set.join_next().await.is_some() {}
        if got < CONCURRENCY {
            break;
        }
    }
    Ok(n)
}

/// Ticks until `shutdown` resolves. Between ticks only: a poll in flight finishes.
pub async fn run_until(pool: &PgPool, secrets: &Arc<Secrets>, shutdown: impl Future<Output = ()>) {
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        if let Err(e) = tick(pool, secrets).await {
            tracing::error!(error = %e, "a feedback tick could not claim");
        }
        tokio::select! {
            biased;
            () = &mut shutdown => return,
            () = tokio::time::sleep(TICK) => {}
        }
    }
}

/// The OCI reader for a claimed source, or why there is not one.
fn open(secrets: &Secrets, due: &Due) -> Result<OciSource, FetchError> {
    let cfg: OciConfig = serde_json::from_value(due.config.clone())
        .map_err(|_| FetchError::Config("the stored settings are not readable".to_owned()))?;
    let blob = due
        .key
        .as_deref()
        .ok_or_else(|| FetchError::Config("no private key is stored".to_owned()))?;
    let pem = secrets
        .decrypt(blob)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(|| FetchError::Config("the stored private key cannot be read".to_owned()))?;
    OciSource::new(cfg, &pem)
}

async fn run(pool: &PgPool, secrets: &Secrets, due: &Due) -> sqlx::Result<PollOutcome> {
    match open(secrets, due) {
        Ok(src) => poll_source(pool, secrets, due, &src, Utc::now()).await,
        Err(e) => {
            let mut out = PollOutcome::default();
            let wait = backoff(due.consecutive_failures + 1);
            back_off(pool, due, Side::Both, wait).await?;
            record_status(pool, due, Some(&e.to_string())).await?;
            out.error = Some(e.to_string());
            Ok(out)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Logs,
    List,
    Both,
}

/// What one side of a poll did.
struct Read {
    cursor: Option<DateTime<Utc>>,
}

/// Polls whichever sides of `due` are due, against any reader. `started` is the moment the poll
/// began: the window's end, and the cursor if it reads to the end.
pub async fn poll_source<S: FeedbackSource>(
    pool: &PgPool,
    secrets: &Secrets,
    due: &Due,
    src: &S,
    started: DateTime<Utc>,
) -> sqlx::Result<PollOutcome> {
    let mut out = PollOutcome::default();
    let mut first_error: Option<FetchError> = None;
    let mut wait = Duration::ZERO;
    for side in [Side::Logs, Side::List] {
        let wanted = match side {
            Side::Logs => due.logs_due,
            _ => due.list_due,
        };
        if !wanted {
            continue;
        }
        let result = match read_side(pool, secrets, due, src, side, started, &mut out).await {
            Ok(r) => r,
            Err(db) => {
                // Our own database failed mid-read. Say so on the screen and back off, or the source
                // would read "normally" and be retried the moment its lease ran out.
                let msg = format!("The database failed while reading: {db}");
                let _ = back_off(pool, due, side, backoff(due.consecutive_failures + 1)).await;
                let _ = record_status(pool, due, Some(&msg)).await;
                return Err(db);
            }
        };
        let cursor = match result {
            Ok(Read { cursor }) => cursor,
            Err(e) => {
                wait = wait.max(match &e {
                    FetchError::RateLimited {
                        retry_after: Some(a),
                    } => (*a)
                        .min(Duration::from_secs(3600))
                        .max(backoff(due.consecutive_failures + 1)),
                    _ => backoff(due.consecutive_failures + 1),
                });
                back_off(pool, due, side, wait).await?;
                first_error.get_or_insert(e);
                continue;
            }
        };
        finish_ok(pool, due, side, cursor, started).await?;
    }
    if let Some(e) = &first_error {
        out.error = Some(e.to_string());
        record_status(pool, due, Some(&e.to_string())).await?;
    } else {
        record_status(pool, due, None).await?;
    }
    Ok(out)
}

/// Reads one side up to the page cap, committing each page and moving the cursor past it.
async fn read_side<S: FeedbackSource>(
    pool: &PgPool,
    secrets: &Secrets,
    due: &Due,
    src: &S,
    side: Side,
    started: DateTime<Utc>,
    out: &mut PollOutcome,
) -> sqlx::Result<Result<Read, FetchError>> {
    let cursor = match side {
        Side::Logs => due.logs_cursor,
        _ => due.list_cursor,
    };
    let overlap = chrono::Duration::from_std(OVERLAP).expect("ten minutes fit");
    let floor = started - chrono::Duration::from_std(MAX_WINDOW).expect("a fortnight fits");
    // The 14-day floor is the logs' limit. The list has none: its entries are read oldest first, so a
    // first read stopped at the cap must resume where it stopped, however old that is.
    let resume = cursor.map(|c| c - overlap);
    let since = resume.map_or(floor, |s| s.max(floor));
    let mut token: Option<String> = None;
    let mut reached = cursor;
    for page_no in 0..PAGES_PER_TICK {
        let page: Result<Page, FetchError> = match side {
            Side::Logs => {
                src.poll_logs(since, started, token.as_deref(), PAGE_SIZE)
                    .await
            }
            _ => {
                // The list has no 14-day limit; its first read is everything.
                let from = resume;
                src.list_suppressions(from, token.as_deref(), PAGE_SIZE)
                    .await
            }
        };
        let page = match page {
            Ok(p) => p,
            Err(e) => return Ok(Err(e)),
        };
        out.pages += 1;
        if !page.events.is_empty() {
            let stats = ingest(pool, secrets, &due.source, &page.events).await?;
            out.stats.add(&stats);
        }
        reached = reached.max(page.cursor);
        match page.next {
            Some(next) if page_no + 1 < PAGES_PER_TICK => {
                // Committed, so the cursor may follow it. The lease is renewed in the same
                // statement.
                save_progress(pool, due, side, reached).await?;
                token = Some(next);
            }
            Some(_) => {
                // The cap. Resume next tick from what was committed. The next read starts
                // `OVERLAP` before the cursor, so the cursor is put that far on: otherwise a burst of
                // more than a read's worth inside one overlap would be read again for ever. Still
                // short of `started`, so the side is known to be unfinished.
                let past =
                    reached.map(|r| (r + overlap).min(started - chrono::Duration::milliseconds(1)));
                return Ok(Ok(Read { cursor: past }));
            }
            None => {
                // The end of the results: everything up to `started` was read.
                return Ok(Ok(Read {
                    cursor: Some(started),
                }));
            }
        }
    }
    Ok(Ok(Read { cursor: reached }))
}

async fn save_progress(
    pool: &PgPool,
    due: &Due,
    side: Side,
    cursor: Option<DateTime<Utc>>,
) -> sqlx::Result<()> {
    let sql = match side {
        Side::Logs => {
            "update feedback_sources set logs_cursor = greatest(logs_cursor, $2), \
             lease_until = now() + make_interval(secs => $3) where id = $1"
        }
        _ => {
            "update feedback_sources set list_cursor = greatest(list_cursor, $2), \
             lease_until = now() + make_interval(secs => $3) where id = $1"
        }
    };
    sqlx::query(sql)
        .bind(due.source.id)
        .bind(cursor)
        .bind(secs(LEASE))
        .execute(pool)
        .await?;
    Ok(())
}

/// A side that read fine: its cursor, and when it is next due. A side stopped at the cap is due
/// again at once.
async fn finish_ok(
    pool: &PgPool,
    due: &Due,
    side: Side,
    cursor: Option<DateTime<Utc>>,
    started: DateTime<Utc>,
) -> sqlx::Result<()> {
    let capped = cursor != Some(started);
    let (every, sql) = match side {
        Side::Logs => (
            logs_interval(),
            "update feedback_sources set logs_cursor = greatest(logs_cursor, $2), \
             logs_due_at = now() + make_interval(secs => $3) where id = $1",
        ),
        _ => (
            LIST_EVERY,
            "update feedback_sources set list_cursor = greatest(list_cursor, $2), \
             list_due_at = now() + make_interval(secs => $3) where id = $1",
        ),
    };
    sqlx::query(sql)
        .bind(due.source.id)
        .bind(cursor)
        .bind(if capped { 0.0 } else { secs(every) })
        .execute(pool)
        .await?;
    Ok(())
}

/// A side that failed: nothing moves but when it is next due.
async fn back_off(pool: &PgPool, due: &Due, side: Side, wait: Duration) -> sqlx::Result<()> {
    let sql = match side {
        Side::Logs => {
            "update feedback_sources set logs_due_at = now() + make_interval(secs => $2) where id = $1"
        }
        Side::List => {
            "update feedback_sources set list_due_at = now() + make_interval(secs => $2) where id = $1"
        }
        Side::Both => {
            "update feedback_sources set logs_due_at = now() + make_interval(secs => $2), \
             list_due_at = now() + make_interval(secs => $2) where id = $1"
        }
    };
    sqlx::query(sql)
        .bind(due.source.id)
        .bind(secs(wait))
        .execute(pool)
        .await?;
    Ok(())
}

/// The status the screen shows, and the lease released.
async fn record_status(pool: &PgPool, due: &Due, error: Option<&str>) -> sqlx::Result<()> {
    sqlx::query(
        "update feedback_sources set lease_until = null, last_polled_at = now(), \
           last_ok_at = case when $2::text is null then now() else last_ok_at end, \
           last_error = $2, \
           last_error_at = case when $2::text is null then last_error_at else now() end, \
           consecutive_failures = case when $2::text is null then 0 else consecutive_failures + 1 end \
         where id = $1",
    )
    .bind(due.source.id)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(())
}
