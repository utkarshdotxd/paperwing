// SPDX-License-Identifier: AGPL-3.0-only

//! What the relay reported after acceptance (spec M3a §4.7), as the report shows it: Bounced is
//! send-time plus late hard, soft bounces and complaints stand apart, and a workspace with no
//! feedback source says "not collected" rather than 0.

mod common;

use chrono::{DateTime, Duration, Utc};
use common::{PW, TestApp, add_member, create_user, create_workspace};
use paperwing::workspaces::roles::Role;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

struct Tenant {
    ws: Uuid,
    viewer: TestApp,
    admin: TestApp,
}

async fn tenant(pool: &PgPool, slug: &str) -> Tenant {
    let owner = create_user(pool, &format!("owner-{slug}@example.com"), PW, false).await;
    let ws = create_workspace(pool, owner, slug).await;
    let email = format!("viewer-{slug}@example.com");
    let user = create_user(pool, &email, PW, false).await;
    add_member(pool, ws, user, Role::Viewer).await;
    let mut viewer = TestApp::new(pool.clone()).await;
    viewer.login(&email, PW).await;
    let admin_email = format!("admin-{slug}@example.com");
    let admin_user = create_user(pool, &admin_email, PW, false).await;
    add_member(pool, ws, admin_user, Role::Admin).await;
    let mut admin = TestApp::new(pool.clone()).await;
    admin.login(&admin_email, PW).await;
    Tenant { ws, viewer, admin }
}

async fn campaign(pool: &PgPool, ws: Uuid, sent: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("insert into campaigns (id, workspace_id, name, sent) values ($1, $2, 'c', $3)")
        .bind(id)
        .bind(ws)
        .bind(sent)
        .execute(pool)
        .await
        .unwrap();
    id
}

#[derive(Default)]
struct Msg {
    status: Option<&'static str>,
    email: &'static str,
    class: Option<&'static str>,
    category: Option<&'static str>,
    bounced_at: Option<DateTime<Utc>>,
    complained_at: Option<DateTime<Utc>>,
    error: Option<&'static str>,
}

async fn message(pool: &PgPool, ws: Uuid, c: Uuid, m: Msg) -> Uuid {
    let contact = Uuid::now_v7();
    sqlx::query("insert into contacts (id, workspace_id, email) values ($1, $2, $3)")
        .bind(contact)
        .bind(ws)
        .bind(m.email)
        .execute(pool)
        .await
        .unwrap();
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into messages (id, workspace_id, campaign_id, contact_id, status, bounce_class, \
                               bounce_category, bounced_at, complained_at, error) \
         values ($1, $2, $3, $4, coalesce($5, 'sent'), $6, $7, $8, $9, $10)",
    )
    .bind(id)
    .bind(ws)
    .bind(c)
    .bind(contact)
    .bind(m.status)
    .bind(m.class)
    .bind(m.category)
    .bind(m.bounced_at)
    .bind(m.complained_at)
    .bind(m.error)
    .execute(pool)
    .await
    .unwrap();
    id
}

fn ago(minutes: i64) -> DateTime<Utc> {
    Utc::now() - Duration::minutes(minutes)
}

async fn source(pool: &PgPool, ws: Uuid, enabled: bool, read: bool) {
    sqlx::query(
        "insert into feedback_sources (id, workspace_id, name, kind, config, enabled, last_ok_at) \
         values ($1, $2, $1::text, 'oci', '{}', $3, case when $4 then now() end)",
    )
    .bind(Uuid::now_v7())
    .bind(ws)
    .bind(enabled)
    .bind(read)
    .execute(pool)
    .await
    .unwrap();
}

async fn report(t: &Tenant, c: Uuid) -> Value {
    t.viewer
        .get(&format!("/api/v1/workspaces/{}/campaigns/{c}/report", t.ws))
        .await
        .json()
}

async fn recipients(t: &Tenant, c: Uuid, kind: &str) -> Vec<Value> {
    let r = t
        .viewer
        .get(&format!(
            "/api/v1/workspaces/{}/campaigns/{c}/report/recipients?kind={kind}",
            t.ws
        ))
        .await;
    r.assert_status_ok();
    r.json::<Value>()["data"].as_array().unwrap().clone()
}

/// Ten sent: one dead at send time (counted by the send, status `bounced`), one hard late, one
/// soft late, one complaint, six clean.
async fn mixed(pool: &PgPool, t: &Tenant) -> Uuid {
    let c = campaign(pool, t.ws, 10).await;
    sqlx::query("update campaigns set bounced = 1 where id = $1")
        .bind(c)
        .execute(pool)
        .await
        .unwrap();
    message(
        pool,
        t.ws,
        c,
        Msg {
            status: Some("bounced"),
            email: "send@x.test",
            error: Some("550 at send"),
            ..Msg::default()
        },
    )
    .await;
    message(
        pool,
        t.ws,
        c,
        Msg {
            email: "hard@x.test",
            class: Some("hard"),
            category: Some("bad-mailbox"),
            bounced_at: Some(ago(30)),
            ..Msg::default()
        },
    )
    .await;
    message(
        pool,
        t.ws,
        c,
        Msg {
            email: "soft@x.test",
            class: Some("soft"),
            category: Some("quota-issues"),
            bounced_at: Some(ago(20)),
            ..Msg::default()
        },
    )
    .await;
    message(
        pool,
        t.ws,
        c,
        Msg {
            email: "mad@x.test",
            complained_at: Some(ago(10)),
            ..Msg::default()
        },
    )
    .await;
    for i in 0..6 {
        message(
            pool,
            t.ws,
            c,
            Msg {
                email: Box::leak(format!("ok{i}@x.test").into_boxed_str()),
                ..Msg::default()
            },
        )
        .await;
    }
    c
}

#[sqlx::test]
async fn bounced_is_send_time_plus_late_hard_and_soft_and_complaints_stand_apart(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = mixed(&pool, &t).await;
    source(&pool, t.ws, true, true).await;
    let r = report(&t, c).await;
    assert_eq!(r["bounced"], 2, "one at send time and one hard, later");
    assert_eq!(r["late_hard_bounces"], 1);
    assert_eq!(r["soft_bounces"], 1);
    assert_eq!(r["complaints"], 1);
    // Over the ten sent and the one that bounced at send time, which is not among them.
    assert!((r["bounce_rate"].as_f64().unwrap() - 2.0 / 11.0).abs() < 1e-9);
    assert_eq!(r["complaint_rate"], 0.1);
    assert_eq!(r["feedback_collected"], true);
    // The send-time facts are untouched.
    assert_eq!(
        (&r["sent"], &r["failed"]),
        (&Value::from(10), &Value::from(0))
    );
}

#[sqlx::test]
async fn without_a_source_that_has_read_the_report_says_not_collected(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let other = tenant(&pool, "b").await;
    let c = mixed(&pool, &t).await;
    // No source at all.
    let r = report(&t, c).await;
    assert_eq!(r["feedback_collected"], false);
    assert!(
        r["complaint_rate"].is_null(),
        "no data is not a clean record"
    );
    // A source that has never read, one that is paused, and another workspace's reading one.
    source(&pool, t.ws, true, false).await;
    assert_eq!(report(&t, c).await["feedback_collected"], false);
    source(&pool, other.ws, true, true).await;
    assert_eq!(report(&t, c).await["feedback_collected"], false);
    sqlx::query("insert into feedback_sources (id, workspace_id, name, kind, config, enabled, last_ok_at) values ($1, $2, 'p', 'oci', '{}', false, now())")
        .bind(Uuid::now_v7()).bind(t.ws).execute(&pool).await.unwrap();
    assert_eq!(report(&t, c).await["feedback_collected"], false);
    // Reading and enabled: collected.
    source(&pool, t.ws, true, true).await;
    let r = report(&t, c).await;
    assert_eq!(r["feedback_collected"], true);
    assert_eq!(r["complaint_rate"], 0.1);
}

#[sqlx::test]
async fn a_campaign_nobody_was_mailed_has_no_rates_and_a_message_that_is_both_counts_once(
    pool: PgPool,
) {
    let t = tenant(&pool, "a").await;
    let empty = campaign(&pool, t.ws, 0).await;
    let r = report(&t, empty).await;
    assert!(r["bounce_rate"].is_null() && r["complaint_rate"].is_null());
    assert_eq!(
        (&r["bounced"], &r["late_hard_bounces"], &r["complaints"]),
        (&Value::from(0), &Value::from(0), &Value::from(0))
    );

    // A message that bounced at send time and has feedback on it too: one bounce, not two.
    let c = campaign(&pool, t.ws, 3).await;
    sqlx::query("update campaigns set bounced = 1 where id = $1")
        .bind(c)
        .execute(&pool)
        .await
        .unwrap();
    message(
        &pool,
        t.ws,
        c,
        Msg {
            status: Some("bounced"),
            email: "both@x.test",
            class: Some("hard"),
            bounced_at: Some(ago(5)),
            error: Some("550 at send"),
            ..Msg::default()
        },
    )
    .await;
    let r = report(&t, c).await;
    assert_eq!(
        (&r["bounced"], &r["late_hard_bounces"]),
        (&Value::from(1), &Value::from(0))
    );
    let rows = recipients(&t, c, "bounced").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["detail"], "550 at send", "the send-time text wins");
}

#[sqlx::test]
async fn the_bounces_list_includes_late_hard_and_soft_with_class_and_category(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = mixed(&pool, &t).await;
    let rows = recipients(&t, c, "bounced").await;
    let by = |email: &str| rows.iter().find(|r| r["email"] == email).unwrap().clone();
    assert_eq!(rows.len(), 3);
    assert_eq!(by("send@x.test")["detail"], "550 at send");
    assert_eq!(by("hard@x.test")["detail"], "hard: bad-mailbox");
    assert_eq!(by("soft@x.test")["detail"], "soft: quota-issues");
    // Newest first by when it happened.
    let order: Vec<&str> = rows.iter().map(|r| r["email"].as_str().unwrap()).collect();
    assert_eq!(order.last(), Some(&"hard@x.test"));
}

#[sqlx::test]
async fn the_complaints_list_and_the_csv_follow_the_same_rows(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = mixed(&pool, &t).await;
    let rows = recipients(&t, c, "complained").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["email"], "mad@x.test");
    assert!(rows[0]["count"].is_null());
    let csv = t
        .admin
        .get(&format!(
            "/api/v1/workspaces/{}/campaigns/{c}/report/recipients.csv?kind=complained",
            t.ws
        ))
        .await;
    csv.assert_status_ok();
    let text = csv.text();
    assert!(
        text.lines()
            .nth(1)
            .unwrap()
            .starts_with("mad@x.test,complained,"),
        "{text}"
    );
    assert_eq!(text.lines().count(), 2);
    let bounces = t
        .admin
        .get(&format!(
            "/api/v1/workspaces/{}/campaigns/{c}/report/recipients.csv?kind=bounced",
            t.ws
        ))
        .await
        .text();
    assert_eq!(bounces.lines().count(), 4);
    assert!(bounces.contains("hard: bad-mailbox") && bounces.contains("soft: quota-issues"));
}

#[sqlx::test]
async fn the_domains_table_counts_a_late_hard_bounce_as_bounced(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = mixed(&pool, &t).await;
    let r = t
        .viewer
        .get(&format!(
            "/api/v1/workspaces/{}/campaigns/{c}/report/domains",
            t.ws
        ))
        .await;
    r.assert_status_ok();
    let row = r.json::<Value>()["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["domain"] == "x.test")
        .unwrap()
        .clone();
    assert_eq!(row["bounced"], 2, "send-time and late hard, not soft");
}

async fn relay(pool: &PgPool, ws: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into relays (id, workspace_id, name, host, port, security, rate_limit_per_minute) \
         values ($1, $2, $1::text, 'h', 587, 'starttls', 60)",
    )
    .bind(id)
    .bind(ws)
    .execute(pool)
    .await
    .unwrap();
    id
}

#[sqlx::test]
async fn a_source_speaks_only_for_the_relays_and_the_time_it_covers(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let (r1, r2) = (relay(&pool, t.ws).await, relay(&pool, t.ws).await);
    let c = mixed(&pool, &t).await;
    sqlx::query("update messages set relay_id = $2 where campaign_id = $1")
        .bind(c)
        .bind(r2)
        .execute(&pool)
        .await
        .unwrap();
    // A source reading relay 1 says nothing about a campaign sent through relay 2.
    sqlx::query(
        "insert into feedback_sources (id, workspace_id, name, kind, config, relay_id, last_ok_at) \
         values ($1, $2, 'one', 'oci', '{}', $3, now())",
    )
    .bind(Uuid::now_v7())
    .bind(t.ws)
    .bind(r1)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(report(&t, c).await["feedback_collected"], false);
    sqlx::query("update feedback_sources set relay_id = $1 where workspace_id = $2")
        .bind(r2)
        .bind(t.ws)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(report(&t, c).await["feedback_collected"], true);

    // Nor does a source that began after the campaign, past the fortnight it can reach back.
    sqlx::query("update campaigns set launched_at = now() - interval '60 days' where id = $1")
        .bind(c)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(report(&t, c).await["feedback_collected"], false);
    // Unless it has already reported on that campaign, even if it is paused now.
    sqlx::query(
        "insert into feedback_events (id, workspace_id, source_id, external_id, kind, \
                                      recipient_hmac, occurred_at, campaign_id) \
         select $1, workspace_id, id, 'x', 'complaint', decode('00', 'hex'), now(), $2 from feedback_sources where workspace_id = $3",
    )
    .bind(Uuid::now_v7())
    .bind(c)
    .bind(t.ws)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("update feedback_sources set enabled = false where workspace_id = $1")
        .bind(t.ws)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(report(&t, c).await["feedback_collected"], true);
}
