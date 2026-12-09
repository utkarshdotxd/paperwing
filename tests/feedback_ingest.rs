// SPDX-License-Identifier: AGPL-3.0-only

//! Intake of the relay's feedback (spec M3a §4.5 to §4.7): what an event does to a message and to
//! the blocklist, and that reading it twice does nothing more.

mod common;

use chrono::{DateTime, Duration, Utc};
use common::{PW, create_user, create_workspace};
use paperwing::{
    config::SecretKey,
    crypto::{secrets::Secrets, suppression_hmac},
    feedback::{
        Class, EventKind, FeedbackEvent, ListReason, Source,
        ingest::{IngestStats, ingest},
    },
};
use sqlx::PgPool;
use uuid::Uuid;

fn secrets() -> Secrets {
    Secrets::new(&SecretKey([7u8; 32]))
}

struct Ws {
    ws: Uuid,
    source: Source,
}

async fn ws(pool: &PgPool, slug: &str) -> Ws {
    let owner = create_user(pool, &format!("o-{slug}@example.com"), PW, false).await;
    let ws = create_workspace(pool, owner, slug).await;
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into feedback_sources (id, workspace_id, name, kind, config) \
         values ($1, $2, 's', 'oci', '{}')",
    )
    .bind(id)
    .bind(ws)
    .execute(pool)
    .await
    .unwrap();
    Ws {
        ws,
        source: Source {
            id,
            workspace_id: ws,
            relay_id: None,
        },
    }
}

async fn campaign(pool: &PgPool, ws: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("insert into campaigns (id, workspace_id, name) values ($1, $2, 'c')")
        .bind(id)
        .bind(ws)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn contact(pool: &PgPool, ws: Uuid, email: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("insert into contacts (id, workspace_id, email) values ($1, $2, $3)")
        .bind(id)
        .bind(ws)
        .bind(email)
        .execute(pool)
        .await
        .unwrap();
    id
}

/// A sent message, `hours_ago` hours old.
async fn message(pool: &PgPool, ws: Uuid, c: Uuid, who: Uuid, hours_ago: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into messages (id, workspace_id, campaign_id, contact_id, status, sent_at) \
         values ($1, $2, $3, $4, 'sent', now() - make_interval(hours => $5::int))",
    )
    .bind(id)
    .bind(ws)
    .bind(c)
    .bind(who)
    .bind(hours_ago as i32)
    .execute(pool)
    .await
    .unwrap();
    id
}

fn event(id: &str, kind: EventKind, class: Option<Class>, to: &str) -> FeedbackEvent {
    FeedbackEvent {
        external_id: id.to_owned(),
        kind,
        class,
        recipient: to.to_owned(),
        message_ref: None,
        accepted_at: None,
        occurred_at: Utc::now(),
        category: Some("bad-mailbox".to_owned()),
        code: Some("5.1.1".to_owned()),
        detail: None,
    }
}

fn by_ref(mut e: FeedbackEvent, m: Uuid) -> FeedbackEvent {
    e.message_ref = Some(format!("<{}@mail.example.test>", m.simple()));
    e
}

async fn run(pool: &PgPool, w: &Ws, events: &[FeedbackEvent]) -> IngestStats {
    ingest(pool, &secrets(), &w.source, events).await.unwrap()
}

type Msg = (
    Option<DateTime<Utc>>,
    Option<String>,
    Option<String>,
    Option<DateTime<Utc>>,
    String,
);

async fn row(pool: &PgPool, m: Uuid) -> Msg {
    sqlx::query_as(
        "select bounced_at, bounce_class, bounce_category, complained_at, status from messages where id = $1",
    )
    .bind(m)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// `(reason, source, note)` of the live suppressions of an address in a workspace.
async fn blocks(pool: &PgPool, ws: Uuid, email: &str) -> Vec<(String, String, Option<String>)> {
    let hmac = suppression_hmac(&secrets(), email);
    sqlx::query_as(
        "select reason, source, note from suppressions \
         where workspace_id = $1 and email_hmac = $2 and lifted_at is null",
    )
    .bind(ws)
    .bind(hmac.as_slice())
    .fetch_all(pool)
    .await
    .unwrap()
}

#[sqlx::test]
async fn a_hard_bounce_marks_the_message_and_suppresses_the_address(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let c = campaign(&pool, w.ws).await;
    let who = contact(&pool, w.ws, "dead@x.test").await;
    let m = message(&pool, w.ws, c, who, 1).await;
    let stats = run(
        &pool,
        &w,
        &[by_ref(
            event("e1", EventKind::Bounce, Some(Class::Hard), "Dead@X.test"),
            m,
        )],
    )
    .await;
    assert_eq!((stats.matched, stats.suppressed), (1, 1));
    let r = row(&pool, m).await;
    assert!(r.0.is_some());
    assert_eq!(
        (r.1.as_deref(), r.2.as_deref(), r.4.as_str()),
        (Some("hard"), Some("bad-mailbox"), "sent")
    );
    let b = blocks(&pool, w.ws, "dead@x.test").await;
    assert_eq!(b.len(), 1);
    assert_eq!((b[0].0.as_str(), b[0].1.as_str()), ("bounced", "feedback"));
    assert!(b[0].2.as_deref().unwrap().contains(&c.to_string()));
}

#[sqlx::test]
async fn reading_the_same_records_again_changes_nothing(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let c = campaign(&pool, w.ws).await;
    let who = contact(&pool, w.ws, "dead@x.test").await;
    let m = message(&pool, w.ws, c, who, 1).await;
    let events = [by_ref(
        event("e1", EventKind::Bounce, Some(Class::Hard), "dead@x.test"),
        m,
    )];
    run(&pool, &w, &events).await;
    let first = row(&pool, m).await;
    let again = run(&pool, &w, &events).await;
    assert_eq!(
        (again.duplicates, again.suppressed, again.matched),
        (1, 0, 0)
    );
    assert_eq!(row(&pool, m).await, first);
    let n: i64 = sqlx::query_scalar("select count(*) from feedback_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[sqlx::test]
async fn a_complaint_is_marked_and_suppressed_as_complained(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let c = campaign(&pool, w.ws).await;
    let who = contact(&pool, w.ws, "mad@x.test").await;
    let m = message(&pool, w.ws, c, who, 1).await;
    run(
        &pool,
        &w,
        &[by_ref(
            event("e1", EventKind::Complaint, None, "mad@x.test"),
            m,
        )],
    )
    .await;
    assert!(row(&pool, m).await.3.is_some());
    assert_eq!(blocks(&pool, w.ws, "mad@x.test").await[0].0, "complained");
}

#[sqlx::test]
async fn a_send_the_relay_would_not_deliver_counts_as_a_hard_bounce(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let c = campaign(&pool, w.ws).await;
    let who = contact(&pool, w.ws, "held@x.test").await;
    let m = message(&pool, w.ws, c, who, 1).await;
    run(
        &pool,
        &w,
        &[by_ref(
            event("e1", EventKind::SuppressedSend, None, "held@x.test"),
            m,
        )],
    )
    .await;
    let r = row(&pool, m).await;
    assert_eq!(
        (r.1.as_deref(), r.2.as_deref()),
        (Some("hard"), Some("suppressed"))
    );
    assert_eq!(blocks(&pool, w.ws, "held@x.test").await[0].0, "bounced");
}

#[sqlx::test]
async fn three_soft_bounces_in_a_row_suppress_and_one_clean_message_breaks_the_run(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let who = contact(&pool, w.ws, "full@x.test").await;
    let c = campaign(&pool, w.ws).await;
    let ms = [
        message(&pool, w.ws, c, who, 30).await,
        message(&pool, w.ws, campaign(&pool, w.ws).await, who, 20).await,
        message(&pool, w.ws, campaign(&pool, w.ws).await, who, 10).await,
    ];
    for (i, m) in ms.iter().enumerate() {
        run(
            &pool,
            &w,
            &[by_ref(
                event(
                    &format!("s{i}"),
                    EventKind::Bounce,
                    Some(Class::Soft),
                    "full@x.test",
                ),
                *m,
            )],
        )
        .await;
        let suppressed = !blocks(&pool, w.ws, "full@x.test").await.is_empty();
        assert_eq!(suppressed, i == 2, "after soft bounce {}", i + 1);
    }
    assert_eq!(
        blocks(&pool, w.ws, "full@x.test").await[0]
            .2
            .as_deref()
            .map(|n| n.starts_with("3 soft bounces")),
        Some(true)
    );

    // A newest message that was fine breaks the run: three soft ones before it do not count.
    let who2 = contact(&pool, w.ws, "ok@x.test").await;
    let old: Vec<Uuid> = {
        let mut v = vec![];
        for h in [40, 30, 20] {
            v.push(message(&pool, w.ws, campaign(&pool, w.ws).await, who2, h).await);
        }
        v
    };
    message(&pool, w.ws, campaign(&pool, w.ws).await, who2, 1).await;
    for (i, m) in old.iter().enumerate() {
        run(
            &pool,
            &w,
            &[by_ref(
                event(
                    &format!("o{i}"),
                    EventKind::Bounce,
                    Some(Class::Soft),
                    "ok@x.test",
                ),
                *m,
            )],
        )
        .await;
    }
    assert!(blocks(&pool, w.ws, "ok@x.test").await.is_empty());
}

#[sqlx::test]
async fn a_hard_bounce_upgrades_a_soft_one_and_a_soft_never_downgrades_a_hard(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let c = campaign(&pool, w.ws).await;
    let who = contact(&pool, w.ws, "x@x.test").await;
    let m = message(&pool, w.ws, c, who, 1).await;
    run(
        &pool,
        &w,
        &[by_ref(
            event("e1", EventKind::Bounce, Some(Class::Soft), "x@x.test"),
            m,
        )],
    )
    .await;
    let soft_at = row(&pool, m).await.0;
    assert_eq!(row(&pool, m).await.1.as_deref(), Some("soft"));
    run(
        &pool,
        &w,
        &[by_ref(
            event("e2", EventKind::Bounce, Some(Class::Hard), "x@x.test"),
            m,
        )],
    )
    .await;
    let r = row(&pool, m).await;
    assert_eq!(r.1.as_deref(), Some("hard"));
    assert_eq!(r.0, soft_at, "the first report keeps the timestamp");
    run(
        &pool,
        &w,
        &[by_ref(
            event("e3", EventKind::Bounce, Some(Class::Soft), "x@x.test"),
            m,
        )],
    )
    .await;
    assert_eq!(row(&pool, m).await.1.as_deref(), Some("hard"));
}

#[sqlx::test]
async fn an_event_for_an_address_we_never_mailed_still_suppresses_it(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let stats = run(
        &pool,
        &w,
        &[event("e1", EventKind::Complaint, None, "stranger@x.test")],
    )
    .await;
    assert_eq!((stats.matched, stats.suppressed), (0, 1));
    assert_eq!(blocks(&pool, w.ws, "stranger@x.test").await.len(), 1);
    let applied: String = sqlx::query_scalar("select applied from feedback_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(applied, "suppressed");
}

#[sqlx::test]
async fn without_a_message_id_the_latest_message_to_that_address_in_36_hours_is_the_match(
    pool: PgPool,
) {
    let w = ws(&pool, "a").await;
    let who = contact(&pool, w.ws, "dead@x.test").await;
    let old = message(&pool, w.ws, campaign(&pool, w.ws).await, who, 30).await;
    let recent = message(&pool, w.ws, campaign(&pool, w.ws).await, who, 5).await;
    let ancient = message(&pool, w.ws, campaign(&pool, w.ws).await, who, 80).await;
    let mut e = event("e1", EventKind::Bounce, Some(Class::Hard), "dead@x.test");
    e.accepted_at = Some(Utc::now() - Duration::hours(4));
    run(&pool, &w, &[e]).await;
    assert!(row(&pool, recent).await.0.is_some());
    assert!(row(&pool, old).await.0.is_none());
    assert!(row(&pool, ancient).await.0.is_none());

    // Nothing in the window: not matched, but the address is still blocked.
    let lone = contact(&pool, w.ws, "lone@x.test").await;
    let far = message(&pool, w.ws, campaign(&pool, w.ws).await, lone, 100).await;
    let stats = run(
        &pool,
        &w,
        &[event(
            "e2",
            EventKind::Bounce,
            Some(Class::Hard),
            "lone@x.test",
        )],
    )
    .await;
    assert_eq!((stats.matched, stats.suppressed), (0, 1));
    assert!(row(&pool, far).await.0.is_none());
}

#[sqlx::test]
async fn a_message_id_naming_someone_elses_message_is_not_used(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let c = campaign(&pool, w.ws).await;
    let other = contact(&pool, w.ws, "other@x.test").await;
    let theirs = message(&pool, w.ws, c, other, 1).await;
    contact(&pool, w.ws, "dead@x.test").await;
    let stats = run(
        &pool,
        &w,
        &[by_ref(
            event("e1", EventKind::Bounce, Some(Class::Hard), "dead@x.test"),
            theirs,
        )],
    )
    .await;
    assert_eq!(stats.matched, 0);
    assert!(row(&pool, theirs).await.0.is_none());
}

#[sqlx::test]
async fn an_event_touches_only_its_own_workspace(pool: PgPool) {
    let a = ws(&pool, "a").await;
    let b = ws(&pool, "b").await;
    let cb = campaign(&pool, b.ws).await;
    let who_b = contact(&pool, b.ws, "same@x.test").await;
    let mb = message(&pool, b.ws, cb, who_b, 1).await;
    // Workspace A's source reports a bounce for the same address, naming B's message.
    run(
        &pool,
        &a,
        &[by_ref(
            event("e1", EventKind::Bounce, Some(Class::Hard), "same@x.test"),
            mb,
        )],
    )
    .await;
    assert!(row(&pool, mb).await.0.is_none());
    assert!(blocks(&pool, b.ws, "same@x.test").await.is_empty());
    assert_eq!(blocks(&pool, a.ws, "same@x.test").await.len(), 1);
}

#[sqlx::test]
async fn a_lifted_suppression_is_recreated_only_by_news_from_after_the_lift(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let events = [event("e1", EventKind::Complaint, None, "back@x.test")];
    run(&pool, &w, &events).await;
    sqlx::query("update suppressions set lifted_at = now() where workspace_id = $1")
        .bind(w.ws)
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &w, &events).await;
    assert!(blocks(&pool, w.ws, "back@x.test").await.is_empty());
    // Old news under a new id (the relay's list entry, or a source deleted and added again): the
    // operator's lift stands.
    let mut old = event("e-old", EventKind::Complaint, None, "back@x.test");
    old.occurred_at = Utc::now() - Duration::hours(1);
    run(&pool, &w, &[old]).await;
    assert!(blocks(&pool, w.ws, "back@x.test").await.is_empty());
    // A complaint from after the lift is a new fact.
    let mut fresh = event("e2", EventKind::Complaint, None, "back@x.test");
    fresh.occurred_at = Utc::now() + Duration::seconds(5);
    run(&pool, &w, &[fresh]).await;
    assert_eq!(blocks(&pool, w.ws, "back@x.test").await.len(), 1);
}

#[sqlx::test]
async fn status_and_the_campaign_counters_are_never_touched(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let c = campaign(&pool, w.ws).await;
    let who = contact(&pool, w.ws, "dead@x.test").await;
    let m = message(&pool, w.ws, c, who, 1).await;
    let before: (i64, i64, i64, i64, i64) =
        sqlx::query_as("select total, sent, failed, unknown, skipped from campaigns where id = $1")
            .bind(c)
            .fetch_one(&pool)
            .await
            .unwrap();
    run(
        &pool,
        &w,
        &[by_ref(
            event("e1", EventKind::Bounce, Some(Class::Hard), "dead@x.test"),
            m,
        )],
    )
    .await;
    let after: (i64, i64, i64, i64, i64) =
        sqlx::query_as("select total, sent, failed, unknown, skipped from campaigns where id = $1")
            .bind(c)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(before, after);
    assert_eq!(row(&pool, m).await.4, "sent");
}

#[sqlx::test]
async fn the_relays_own_list_maps_to_reasons_and_a_soft_entry_blocks_nothing(pool: PgPool) {
    let w = ws(&pool, "a").await;
    let l = |id: &str, r: ListReason, to: &str| event(id, EventKind::ListEntry(r), None, to);
    run(
        &pool,
        &w,
        &[
            l("l1", ListReason::HardBounce, "h@x.test"),
            l("l2", ListReason::Complaint, "c@x.test"),
            l("l3", ListReason::Unsubscribe, "u@x.test"),
            l("l4", ListReason::SoftBounce, "s@x.test"),
            l("l5", ListReason::Other, "m@x.test"),
        ],
    )
    .await;
    let reason = |e: &'static str| {
        let pool = pool.clone();
        let ws = w.ws;
        async move { blocks(&pool, ws, e).await.first().map(|b| b.0.clone()) }
    };
    assert_eq!(reason("h@x.test").await.as_deref(), Some("bounced"));
    assert_eq!(reason("c@x.test").await.as_deref(), Some("complained"));
    assert_eq!(
        reason("u@x.test").await.as_deref(),
        Some("unsubscribed_all")
    );
    assert_eq!(reason("s@x.test").await, None);
    assert_eq!(reason("m@x.test").await.as_deref(), Some("manual"));
}
