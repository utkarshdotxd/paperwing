// SPDX-License-Identifier: AGPL-3.0-only

//! `GET …/campaigns/{id}/report/timeline` (spec Report v2 §4.4, §4.8.1).

mod common;

use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use common::{PW, TestApp, add_member, create_user, create_workspace};
use paperwing::workspaces::roles::Role;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

struct Tenant {
    ws: Uuid,
    viewer: TestApp,
}

async fn tenant(pool: &PgPool, slug: &str) -> Tenant {
    let owner = create_user(pool, &format!("owner-{slug}@example.com"), PW, false).await;
    let ws = create_workspace(pool, owner, slug).await;
    let email = format!("viewer-{slug}@example.com");
    let user = create_user(pool, &email, PW, false).await;
    add_member(pool, ws, user, Role::Viewer).await;
    let mut viewer = TestApp::new(pool.clone()).await;
    viewer.login(&email, PW).await;
    Tenant { ws, viewer }
}

/// A campaign launched `hours_ago` hours ago (or never).
async fn campaign(pool: &PgPool, ws: Uuid, launched_hours_ago: Option<i64>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into campaigns (id, workspace_id, name, launched_at)
         values ($1, $2, 'c', now() - make_interval(hours => $3::int))",
    )
    .bind(id)
    .bind(ws)
    .bind(launched_hours_ago.map(|h| h as i32))
    .execute(pool)
    .await
    .expect("campaign");
    if launched_hours_ago.is_none() {
        sqlx::query("update campaigns set launched_at = null where id = $1")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }
    id
}

/// A message first opened at `opened` and first clicked at `clicked`.
async fn message(
    pool: &PgPool,
    ws: Uuid,
    c: Uuid,
    opened: Option<DateTime<Utc>>,
    clicked: Option<DateTime<Utc>>,
) {
    sqlx::query(
        "insert into messages (id, workspace_id, campaign_id, contact_id, opens, clicks, opened_at, clicked_at)
         values ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(Uuid::now_v7())
    .bind(ws)
    .bind(c)
    .bind(Uuid::now_v7())
    .bind(i32::from(opened.is_some()))
    .bind(i32::from(clicked.is_some()))
    .bind(opened)
    .bind(clicked)
    .execute(pool)
    .await
    .expect("message");
}

async fn get(t: &Tenant, c: Uuid, query: &str) -> axum_test::TestResponse {
    t.viewer
        .get(&format!(
            "/api/v1/workspaces/{}/campaigns/{c}/report/timeline{query}",
            t.ws
        ))
        .await
}

async fn ok(t: &Tenant, c: Uuid, query: &str) -> Value {
    let r = get(t, c, query).await;
    r.assert_status_ok();
    r.json()
}

fn hours_ago(h: i64) -> DateTime<Utc> {
    Utc::now() - Duration::hours(h) - Duration::minutes(5)
}

#[sqlx::test]
async fn a_timeline_zero_fills_every_hour_from_launch_to_now(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, Some(3)).await;
    message(&pool, t.ws, c, Some(hours_ago(2)), None).await;
    let r = ok(&t, c, "").await;
    assert_eq!(r["bucket"], "hour");
    let b = r["buckets"].as_array().unwrap();
    assert!(b.len() >= 4, "{b:?}");
    let ats: Vec<DateTime<Utc>> = b
        .iter()
        .map(|x| x["at"].as_str().unwrap().parse().unwrap())
        .collect();
    for w in ats.windows(2) {
        assert_eq!(w[1] - w[0], Duration::hours(1));
    }
    assert_eq!(b.iter().filter(|x| x["opens"] == 1).count(), 1);
    assert_eq!(
        b.iter().map(|x| x["opens"].as_i64().unwrap()).sum::<i64>(),
        1
    );
}

#[sqlx::test]
async fn first_opens_and_first_clicks_land_in_their_own_buckets(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, Some(5)).await;
    message(&pool, t.ws, c, Some(hours_ago(4)), Some(hours_ago(2))).await;
    let r = ok(&t, c, "").await;
    let b = r["buckets"].as_array().unwrap();
    let open_at = b.iter().position(|x| x["opens"] == 1).unwrap();
    let click_at = b.iter().position(|x| x["clicks"] == 1).unwrap();
    assert_eq!(click_at - open_at, 2);
}

#[sqlx::test]
async fn a_click_only_message_is_also_a_first_open(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, Some(3)).await;
    // `track.rs` sets opened_at with the click.
    message(&pool, t.ws, c, Some(hours_ago(1)), Some(hours_ago(1))).await;
    let r = ok(&t, c, "").await;
    let sum = |k: &str| -> i64 {
        r["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x[k].as_i64().unwrap())
            .sum()
    };
    assert_eq!((sum("opens"), sum("clicks")), (1, 1));
}

#[sqlx::test]
async fn the_buckets_sum_to_the_unique_figures(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, Some(6)).await;
    for h in [5, 4, 4, 2] {
        message(
            &pool,
            t.ws,
            c,
            Some(hours_ago(h)),
            (h == 4).then(|| hours_ago(3)),
        )
        .await;
    }
    message(&pool, t.ws, c, None, None).await;
    let rep: Value = {
        let r = t
            .viewer
            .get(&format!("/api/v1/workspaces/{}/campaigns/{c}/report", t.ws))
            .await;
        r.assert_status_ok();
        r.json()
    };
    let tl = ok(&t, c, "").await;
    let sum = |k: &str| -> i64 {
        tl["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x[k].as_i64().unwrap())
            .sum()
    };
    assert_eq!(sum("opens"), rep["unique_opens"].as_i64().unwrap());
    assert_eq!(sum("clicks"), rep["unique_clicks"].as_i64().unwrap());
}

#[sqlx::test]
async fn the_default_bucket_is_a_day_after_a_week(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, Some(10 * 24)).await;
    let r = ok(&t, c, "").await;
    assert_eq!(r["bucket"], "day");
    assert!(r["buckets"].as_array().unwrap().len() >= 10);
}

#[sqlx::test]
async fn a_range_past_a_thousand_buckets_is_422_range_too_wide(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, Some(24 * 60)).await;
    let r = get(&t, c, "?bucket=hour").await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.text().contains("range-too-wide"), "{}", r.text());
}

#[sqlx::test]
async fn to_before_from_is_422(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, Some(3)).await;
    let r = get(&t, c, "?from=2026-12-02T00:00:00Z&to=2026-12-01T00:00:00Z").await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.text().contains("to-before-from"), "{}", r.text());
}

#[sqlx::test]
async fn an_unlaunched_campaign_has_no_buckets(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, None).await;
    assert_eq!(ok(&t, c, "").await["buckets"].as_array().unwrap().len(), 0);
    // A request that contradicts itself is still refused.
    let r = get(&t, c, "?from=2026-12-02T00:00:00Z&to=2026-12-01T00:00:00Z").await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test]
async fn another_workspaces_campaign_timeline_is_404(pool: PgPool) {
    let a = tenant(&pool, "a").await;
    let b = tenant(&pool, "b").await;
    let theirs = campaign(&pool, b.ws, Some(3)).await;
    message(&pool, b.ws, theirs, Some(hours_ago(1)), None).await;
    for ws in [a.ws, b.ws] {
        let r = a
            .viewer
            .get(&format!(
                "/api/v1/workspaces/{ws}/campaigns/{theirs}/report/timeline"
            ))
            .await;
        r.assert_status(StatusCode::NOT_FOUND);
        assert!(!r.text().contains("buckets"), "{}", r.text());
    }
}

/// Waits the whole ten seconds: the only test here that does.
#[sqlx::test]
async fn a_read_past_the_timeout_is_503_report_too_slow_with_retry_after(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, Some(3)).await;
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("lock table messages in access exclusive mode")
        .execute(&mut *lock)
        .await
        .unwrap();
    let r = get(&t, c, "").await;
    r.assert_status(StatusCode::SERVICE_UNAVAILABLE);
    assert!(r.text().contains("report-too-slow"), "{}", r.text());
    assert!(r.headers().get("retry-after").is_some());
    lock.rollback().await.unwrap();
}
