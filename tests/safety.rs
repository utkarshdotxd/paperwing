// SPDX-License-Identifier: AGPL-3.0-only

//! The safety net (spec M3b): a campaign over a limit is paused once with its reason and a notice,
//! a small sample never trips it, an operator's resume is not overruled, and the limits and the
//! notices are the workspace's own.

mod common;

use common::{PW, TestApp, add_member, create_user, create_workspace};
use paperwing::{safety, workspaces::roles::Role};
use serde_json::{Value, json};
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
    let login = async |email: String, role: Role| {
        let user = create_user(pool, &email, PW, false).await;
        add_member(pool, ws, user, role).await;
        let mut app = TestApp::new(pool.clone()).await;
        app.login(&email, PW).await;
        app
    };
    let viewer = login(format!("viewer-{slug}@example.com"), Role::Viewer).await;
    let admin = login(format!("admin-{slug}@example.com"), Role::Admin).await;
    Tenant { ws, viewer, admin }
}

/// A sending campaign with `sent` sent, `complaints` of them complained, `late_hard` hard-bounced late.
async fn sending(pool: &PgPool, ws: Uuid, sent: i64, complaints: i64, late_hard: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into campaigns (id, workspace_id, name, state, sent) values ($1, $2, 'Spring', 'sending', $3)",
    )
    .bind(id)
    .bind(ws)
    .bind(sent)
    .execute(pool)
    .await
    .unwrap();
    for i in 0..sent {
        let contact = Uuid::now_v7();
        sqlx::query("insert into contacts (id, workspace_id, email) values ($1, $2, $3)")
            .bind(contact)
            .bind(ws)
            .bind(format!("p{i}-{id}@x.test"))
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into messages (id, workspace_id, campaign_id, contact_id, status, bounce_class, complained_at)
             values ($1, $2, $3, $4, 'sent', case when $5 then 'hard' end, case when $6 then now() end)",
        )
        .bind(Uuid::now_v7())
        .bind(ws)
        .bind(id)
        .bind(contact)
        .bind(i < late_hard)
        .bind(i >= sent - complaints)
        .execute(pool)
        .await
        .unwrap();
    }
    id
}

async fn state(pool: &PgPool, c: Uuid) -> (String, Option<String>, bool) {
    sqlx::query_as(
        "select state, pause_reason, auto_paused_at is not null from campaigns where id = $1",
    )
    .bind(c)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test]
async fn a_campaign_over_the_complaint_limit_is_paused_once_with_a_reason_and_a_notice(
    pool: PgPool,
) {
    let t = tenant(&pool, "a").await;
    let c = sending(&pool, t.ws, 1000, 4, 0).await;
    assert_eq!(safety::evaluate(&pool).await.unwrap(), 1);
    let (s, reason, auto) = state(&pool, c).await;
    assert_eq!(s, "paused");
    assert!(reason.unwrap().starts_with("Paused automatically: 0.40%"));
    assert!(auto);

    let n: Value = t
        .viewer
        .get(&format!("/api/v1/workspaces/{}/notices", t.ws))
        .await
        .json();
    assert_eq!(n["unread"], 1);
    assert_eq!(n["data"][0]["kind"], "campaign_auto_paused");
    assert_eq!(n["data"][0]["campaign_id"], c.to_string());

    // The operator resumes it: the net does not stop it again, and does not write a second notice.
    sqlx::query("update campaigns set state = 'sending', pause_reason = null where id = $1")
        .bind(c)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(safety::evaluate(&pool).await.unwrap(), 0);
    assert_eq!(state(&pool, c).await.0, "sending");

    t.viewer
        .post(&format!("/api/v1/workspaces/{}/notices/read", t.ws))
        .await
        .assert_status(axum::http::StatusCode::NO_CONTENT);
    let n: Value = t
        .viewer
        .get(&format!("/api/v1/workspaces/{}/notices", t.ws))
        .await
        .json();
    assert_eq!(
        (n["unread"].clone(), n["data"].as_array().unwrap().len()),
        (json!(0), 1)
    );
}

#[sqlx::test]
async fn hard_bounces_pause_and_a_small_or_clean_campaign_does_not(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let bad = sending(&pool, t.ws, 1000, 0, 60).await;
    let small = sending(&pool, t.ws, 300, 300, 0).await;
    let clean = sending(&pool, t.ws, 1000, 3, 40).await;
    assert_eq!(safety::evaluate(&pool).await.unwrap(), 1);
    assert_eq!(state(&pool, bad).await.0, "paused");
    assert!(
        state(&pool, bad)
            .await
            .1
            .unwrap()
            .contains("bounced for good")
    );
    assert_eq!(
        state(&pool, small).await.0,
        "sending",
        "300 is under the sample"
    );
    assert_eq!(
        state(&pool, clean).await.0,
        "sending",
        "0.3% and 4% are within the limits"
    );
}

#[sqlx::test]
async fn the_limits_are_the_workspaces_own_and_can_switch_the_net_off(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let other = tenant(&pool, "b").await;
    let url = format!("/api/v1/workspaces/{}/safety", t.ws);
    let d: Value = t.viewer.get(&url).await.json();
    assert_eq!(
        d,
        json!({"auto_pause": true, "min_sample": 1000, "max_complaint_rate": 0.3, "max_hard_bounce_rate": 5.0})
    );
    // A viewer reads; only an admin writes; nonsense is a field error.
    t.viewer
        .put(&url)
        .json(&d)
        .await
        .assert_status(axum::http::StatusCode::FORBIDDEN);
    t.admin
        .put(&url)
        .json(&json!({"auto_pause": true, "min_sample": 5, "max_complaint_rate": 0.0, "max_hard_bounce_rate": 101.0}))
        .await
        .assert_status(axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let off = json!({"auto_pause": false, "min_sample": 100, "max_complaint_rate": 0.1, "max_hard_bounce_rate": 2.5});
    t.admin.put(&url).json(&off).await.assert_status_ok();
    assert_eq!(t.viewer.get(&url).await.json::<Value>(), off);
    // Another workspace is untouched, and cannot be read from here.
    assert_eq!(
        other
            .viewer
            .get(&format!("/api/v1/workspaces/{}/safety", other.ws))
            .await
            .json::<Value>()["auto_pause"],
        true
    );
    other
        .viewer
        .get(&url)
        .await
        .assert_status(axum::http::StatusCode::NOT_FOUND);

    let c = sending(&pool, t.ws, 1000, 50, 0).await;
    assert_eq!(safety::evaluate(&pool).await.unwrap(), 0, "switched off");
    assert_eq!(state(&pool, c).await.0, "sending");
    t.admin
        .put(&url)
        .json(&json!({"auto_pause": true, "min_sample": 100, "max_complaint_rate": 0.1, "max_hard_bounce_rate": 2.5}))
        .await
        .assert_status_ok();
    assert_eq!(safety::evaluate(&pool).await.unwrap(), 1);
}
