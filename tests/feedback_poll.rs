// SPDX-License-Identifier: AGPL-3.0-only

//! The poller: what it reads, what it commits, and where its cursors stand after a good poll, a
//! failed one and a partial one.

mod common;
#[path = "support/fake_oci.rs"]
mod fake_oci;

use std::{collections::VecDeque, sync::Mutex, time::Duration};

use chrono::{DateTime, Duration as Dur, Utc};
use common::{PW, create_user, create_workspace};
use fake_oci::*;
use paperwing::{
    config::SecretKey,
    crypto::{secrets::Secrets, suppression_hmac},
    feedback::{
        Source,
        oci::{FeedbackSource, FetchError, Page},
        poll::{self, Due},
    },
};
use sqlx::PgPool;
use uuid::Uuid;

fn secrets() -> Secrets {
    Secrets::new(&SecretKey([7u8; 32]))
}

struct Fixture {
    ws: Uuid,
    id: Uuid,
}

async fn fixture(pool: &PgPool, fake: &FakeOci, key_pem: &str) -> Fixture {
    let owner = create_user(pool, "o@example.com", PW, false).await;
    let ws = create_workspace(pool, owner, "w").await;
    let id = Uuid::now_v7();
    let config = serde_json::json!({
        "region": "us-ashburn-1", "tenancy_ocid": TENANCY, "user_ocid": USER,
        "compartment_ocid": COMPARTMENT, "fingerprint": FINGERPRINT, "endpoint": fake.url(),
    });
    sqlx::query(
        "insert into feedback_sources (id, workspace_id, name, kind, config, private_key_encrypted) \
         values ($1, $2, 's', 'oci', $3, $4)",
    )
    .bind(id)
    .bind(ws)
    .bind(config)
    .bind(secrets().encrypt(key_pem.as_bytes()))
    .execute(pool)
    .await
    .unwrap();
    Fixture { ws, id }
}

#[derive(sqlx::FromRow)]
struct State {
    logs_cursor: Option<DateTime<Utc>>,
    list_cursor: Option<DateTime<Utc>>,
    logs_due_in: f64,
    list_due_in: f64,
    last_error: Option<String>,
    consecutive_failures: i32,
    last_ok_at: Option<DateTime<Utc>>,
    leased: bool,
}

async fn state(pool: &PgPool, id: Uuid) -> State {
    sqlx::query_as(
        "select logs_cursor, list_cursor, \
                extract(epoch from logs_due_at - now())::float8 as logs_due_in, \
                extract(epoch from list_due_at - now())::float8 as list_due_in, \
                last_error, consecutive_failures, last_ok_at, lease_until is not null as leased \
         from feedback_sources where id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn blocked(pool: &PgPool, ws: Uuid, email: &str) -> bool {
    let h = suppression_hmac(&secrets(), email);
    sqlx::query_scalar(
        "select exists (select 1 from suppressions where workspace_id = $1 and email_hmac = $2 \
         and lifted_at is null)",
    )
    .bind(ws)
    .bind(h.as_slice())
    .fetch_one(pool)
    .await
    .unwrap()
}

fn near(a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
    (a - b).num_seconds().abs() < 30
}

#[sqlx::test]
async fn the_first_poll_reads_fourteen_days_commits_and_moves_the_cursor_to_the_end(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    let t = Utc::now() - Dur::days(3);
    fake.set_logs(vec![bounce("b1", t, "dead@x.test", "hard", "<m@d.test>")]);
    let out = poll::poll_once(&pool, &secrets(), f.id)
        .await
        .unwrap()
        .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.stats.suppressed, 1);
    assert!(blocked(&pool, f.ws, "dead@x.test").await);

    let body = fake.seen()[0].body.clone().unwrap();
    let start: DateTime<Utc> = body["timeStart"].as_str().unwrap().parse().unwrap();
    assert!(near(start, Utc::now() - Dur::days(14)), "{start}");

    let s = state(&pool, f.id).await;
    assert!(
        near(s.logs_cursor.unwrap(), Utc::now()),
        "a window read to its end is read to now"
    );
    assert!(s.list_cursor.is_some());
    assert!(s.last_error.is_none() && s.consecutive_failures == 0 && s.last_ok_at.is_some());
    assert!(!s.leased, "the lease is given back");
    assert!((50.0..=70.0).contains(&s.logs_due_in), "{}", s.logs_due_in);
    assert!(s.list_due_in > 800.0, "{}", s.list_due_in);
}

#[sqlx::test]
async fn the_next_window_starts_ten_minutes_before_the_cursor_and_a_re_read_is_free(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    fake.set_logs(vec![complaint(
        "c1",
        Utc::now() - Dur::minutes(2),
        "mad@x.test",
        "<m@d.test>",
    )]);
    poll::poll_once(&pool, &secrets(), f.id).await.unwrap();
    let cursor = state(&pool, f.id).await.logs_cursor.unwrap();
    let out = poll::poll_once(&pool, &secrets(), f.id)
        .await
        .unwrap()
        .unwrap();
    let logs: Vec<_> = fake
        .seen()
        .into_iter()
        .filter(|s| s.method == "POST")
        .collect();
    let start: DateTime<Utc> = logs[1].body.clone().unwrap()["timeStart"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        near(start, cursor - Dur::minutes(10)),
        "{start} vs {cursor}"
    );
    // The overlap re-read the same record: counted, applied once.
    assert_eq!(
        (out.stats.read, out.stats.duplicates, out.stats.suppressed),
        (1, 1, 0)
    );
}

#[sqlx::test]
async fn a_failed_poll_records_why_backs_off_and_moves_no_cursor(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    fake.fail_next(Fail::Status(500));
    let out = poll::poll_once(&pool, &secrets(), f.id)
        .await
        .unwrap()
        .unwrap();
    assert!(out.error.is_some());
    let s = state(&pool, f.id).await;
    assert!(s.logs_cursor.is_none());
    assert_eq!(s.consecutive_failures, 1);
    assert!(s.last_error.as_deref().unwrap().contains("500"));
    assert!((50.0..=70.0).contains(&s.logs_due_in), "{}", s.logs_due_in);

    fake.fail_next(Fail::Status(500));
    poll::poll_once(&pool, &secrets(), f.id).await.unwrap();
    let s = state(&pool, f.id).await;
    assert_eq!(s.consecutive_failures, 2);
    assert!(
        (110.0..=130.0).contains(&s.logs_due_in),
        "two minutes: {}",
        s.logs_due_in
    );

    // A good poll forgets it all.
    poll::poll_once(&pool, &secrets(), f.id).await.unwrap();
    let s = state(&pool, f.id).await;
    assert_eq!(s.consecutive_failures, 0);
    assert!(s.last_error.is_none());
}

#[sqlx::test]
async fn a_malformed_body_is_an_error_and_never_an_empty_window(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    fake.fail_next(Fail::WrongShape);
    let out = poll::poll_once(&pool, &secrets(), f.id)
        .await
        .unwrap()
        .unwrap();
    assert!(out.error.unwrap().contains("could not be read"));
    assert!(state(&pool, f.id).await.logs_cursor.is_none());
}

#[sqlx::test]
async fn a_rate_limit_with_retry_after_longer_than_the_backoff_wins(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    fake.fail_next(Fail::RateLimited(Some(600)));
    poll::poll_once(&pool, &secrets(), f.id).await.unwrap();
    let s = state(&pool, f.id).await;
    assert!(
        (590.0..=610.0).contains(&s.logs_due_in),
        "{}",
        s.logs_due_in
    );
}

#[sqlx::test]
async fn refused_credentials_are_shown_without_the_key(pool: PgPool) {
    let fake = FakeOci::start().await;
    let other = include_str!("fixtures/dkim/other-2048-pkcs8.pem");
    let f = fixture(&pool, &fake, other).await;
    poll::poll_once(&pool, &secrets(), f.id).await.unwrap();
    let e = state(&pool, f.id).await.last_error.unwrap();
    assert!(e.contains("refused the credentials"), "{e}");
    assert!(!e.contains("PRIVATE") && !e.contains("MIIE"));
}

#[sqlx::test]
async fn a_source_with_no_key_fails_visibly(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    sqlx::query("update feedback_sources set private_key_encrypted = null where id = $1")
        .bind(f.id)
        .execute(&pool)
        .await
        .unwrap();
    poll::poll_once(&pool, &secrets(), f.id).await.unwrap();
    let s = state(&pool, f.id).await;
    assert!(s.last_error.unwrap().contains("no private key"));
    assert_eq!(s.consecutive_failures, 1);
}

#[sqlx::test]
async fn the_list_is_read_too_and_a_soft_entry_blocks_nothing(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    let t = Utc::now() - Dur::days(30);
    fake.set_list(vec![
        list_entry("hard@x.test", "HARDBOUNCE", t),
        list_entry("soft@x.test", "SOFTBOUNCE", t),
    ]);
    poll::poll_once(&pool, &secrets(), f.id).await.unwrap();
    assert!(blocked(&pool, f.ws, "hard@x.test").await);
    assert!(!blocked(&pool, f.ws, "soft@x.test").await);
    // The first read of the list asks for everything: no lower bound.
    let get = fake.seen().into_iter().find(|s| s.method == "GET").unwrap();
    assert!(
        !get.path_and_query
            .contains("timeCreatedGreaterThanOrEqualTo")
    );
}

/// A reader that answers from a script, for the cases a fake OCI with a 1,000-record page cannot
/// set up cheaply.
struct Script(Mutex<VecDeque<Result<Page, FetchError>>>);

impl Script {
    fn new(pages: Vec<Result<Page, FetchError>>) -> Script {
        Script(Mutex::new(pages.into()))
    }
    fn next(&self) -> Result<Page, FetchError> {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .expect("the poller asked for more pages than scripted")
    }
}

impl FeedbackSource for Script {
    async fn poll_logs(
        &self,
        _: DateTime<Utc>,
        _: DateTime<Utc>,
        _: Option<&str>,
        _: u32,
    ) -> Result<Page, FetchError> {
        self.next()
    }
    async fn list_suppressions(
        &self,
        _: Option<DateTime<Utc>>,
        _: Option<&str>,
        _: u32,
    ) -> Result<Page, FetchError> {
        self.next()
    }
    async fn check(&self) -> Result<paperwing::feedback::oci::Check, FetchError> {
        unreachable!()
    }
}

fn page(at: DateTime<Utc>, to: &str, next: bool) -> Page {
    let e = paperwing::feedback::FeedbackEvent {
        external_id: format!("e-{to}"),
        kind: paperwing::feedback::EventKind::Complaint,
        class: None,
        recipient: to.to_owned(),
        message_ref: None,
        accepted_at: None,
        occurred_at: at,
        category: None,
        code: None,
        detail: None,
    };
    Page {
        events: vec![e],
        next: next.then(|| "n".to_owned()),
        unusable: 0,
        cursor: Some(at),
    }
}

#[sqlx::test]
async fn a_poll_that_fails_on_its_second_page_keeps_the_first_and_moves_the_cursor_only_that_far(
    pool: PgPool,
) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    let t1 = Utc::now() - Dur::hours(5);
    let src = Script::new(vec![
        Ok(page(t1, "one@x.test", true)),
        Err(FetchError::Server { status: 503 }),
    ]);
    let d = due(&f, true);
    let out = poll::poll_source(&pool, &secrets(), &d, &src, Utc::now())
        .await
        .unwrap();
    assert!(out.error.is_some());
    assert!(
        blocked(&pool, f.ws, "one@x.test").await,
        "the first page was committed"
    );
    let s = state(&pool, f.id).await;
    assert!(
        near(s.logs_cursor.unwrap(), t1),
        "the cursor stops at the last committed record"
    );
    assert_eq!(s.consecutive_failures, 1);
}

#[sqlx::test]
async fn a_poll_stops_at_twenty_pages_and_resumes_from_what_it_committed(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    let base = Utc::now() - Dur::hours(10);
    let pages: Vec<_> = (0..poll::PAGES_PER_TICK)
        .map(|i| {
            Ok(page(
                base + Dur::minutes(i as i64),
                &format!("u{i}@x.test"),
                true,
            ))
        })
        .collect();
    let src = Script::new(pages);
    let d = due(&f, true);
    let out = poll::poll_source(&pool, &secrets(), &d, &src, Utc::now())
        .await
        .unwrap();
    assert_eq!(out.pages, poll::PAGES_PER_TICK);
    assert!(out.error.is_none());
    let s = state(&pool, f.id).await;
    // Past what was committed by the overlap, so the next read starts exactly there.
    let last = base + Dur::minutes(poll::PAGES_PER_TICK as i64 - 1) + Dur::minutes(10);
    assert!(
        near(s.logs_cursor.unwrap(), last),
        "{:?} vs {last}",
        s.logs_cursor
    );
    assert!(
        s.logs_due_in <= 1.0,
        "more is waiting, so it is due again at once"
    );
}

#[sqlx::test]
async fn two_claims_poll_a_source_once_and_a_disabled_or_not_yet_due_one_not_at_all(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    let a = poll::claim(&pool, 16).await.unwrap();
    let b = poll::claim(&pool, 16).await.unwrap();
    assert_eq!((a.len(), b.len()), (1, 0));
    assert!(a[0].logs_due && a[0].list_due);

    sqlx::query("update feedback_sources set lease_until = null, logs_due_at = now() + interval '1 hour', list_due_at = now() + interval '1 hour' where id = $1")
        .bind(f.id).execute(&pool).await.unwrap();
    assert!(poll::claim(&pool, 16).await.unwrap().is_empty());
    sqlx::query("update feedback_sources set logs_due_at = now(), enabled = false where id = $1")
        .bind(f.id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(poll::claim(&pool, 16).await.unwrap().is_empty());
}

#[sqlx::test]
async fn a_lease_that_has_run_out_is_claimed_again(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    assert_eq!(poll::claim(&pool, 16).await.unwrap().len(), 1);
    sqlx::query(
        "update feedback_sources set lease_until = now() - interval '1 second' where id = $1",
    )
    .bind(f.id)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(poll::claim(&pool, 16).await.unwrap().len(), 1);
}

#[test]
fn backoff_doubles_to_fifteen_minutes() {
    let m = |n| poll::backoff(n).as_secs() / 60;
    assert_eq!(
        [m(1), m(2), m(3), m(4), m(5), m(6), m(50)],
        [1, 2, 4, 8, 15, 15, 15]
    );
    assert_eq!(poll::backoff(0), Duration::from_secs(60));
}

#[sqlx::test]
async fn a_tick_polls_what_is_due(pool: PgPool) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    fake.set_logs(vec![complaint(
        "c1",
        Utc::now() - Dur::hours(1),
        "mad@x.test",
        "<m@d.test>",
    )]);
    let n = poll::tick(&pool, &std::sync::Arc::new(secrets()))
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert!(blocked(&pool, f.ws, "mad@x.test").await);
    assert_eq!(
        poll::tick(&pool, &std::sync::Arc::new(secrets()))
            .await
            .unwrap(),
        0
    );
}

fn due(f: &Fixture, logs_only: bool) -> Due {
    Due {
        source: Source {
            id: f.id,
            workspace_id: f.ws,
            relay_id: None,
        },
        config: serde_json::json!({}),
        key: None,
        logs_cursor: None,
        list_cursor: None,
        logs_due: true,
        list_due: !logs_only,
        consecutive_failures: 0,
    }
}

#[sqlx::test]
async fn the_list_resumes_from_its_cursor_however_old_and_only_the_logs_have_a_fortnight_floor(
    pool: PgPool,
) {
    let fake = FakeOci::start().await;
    let f = fixture(&pool, &fake, KEY_PEM).await;
    let old = Utc::now() - Dur::days(30);
    sqlx::query("update feedback_sources set list_cursor = $2, logs_cursor = $2 where id = $1")
        .bind(f.id)
        .bind(old)
        .execute(&pool)
        .await
        .unwrap();
    poll::poll_once(&pool, &secrets(), f.id).await.unwrap();
    let seen = fake.seen();
    let list = seen
        .iter()
        .find(|s| s.method == "GET")
        .expect("the list was read");
    let from = list
        .path_and_query
        .split('&')
        .find_map(|p| p.strip_prefix("timeCreatedGreaterThanOrEqualTo="))
        .expect("a lower bound");
    let from = from.replace("%3A", ":").parse::<DateTime<Utc>>().unwrap();
    assert!(near(from, old - Dur::minutes(10)), "{from}");
    let logs = seen.iter().find(|s| s.method == "POST").unwrap();
    let start: DateTime<Utc> = logs.body.clone().unwrap()["timeStart"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(near(start, Utc::now() - Dur::days(14)), "{start}");
}
