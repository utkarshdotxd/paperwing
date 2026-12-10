// SPDX-License-Identifier: AGPL-3.0-only

//! M3d: who read the email on what, and the A/B winner chosen by the numbers.

mod common;

use axum::http::StatusCode;
use common::{PW, TestApp, add_member, create_user, create_workspace};
use paperwing::{campaign::auto_winner, public::track, workspaces::roles::Role};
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

/// A sending two-variant test at 50%, its cohort fully sent. `rows` are `(variant, sent, opened,
/// clicked)`, all sent `hours` hours ago.
async fn test_campaign(pool: &PgPool, ws: Uuid, rows: &[(i16, i64, i64, i64)], hours: i64) -> Uuid {
    let id = Uuid::now_v7();
    let total: i64 = rows.iter().map(|r| r.1).sum();
    let variants = json!([
        {"subject": "A", "template_id": Uuid::now_v7(), "from_name": null},
        {"subject": "B", "template_id": Uuid::now_v7(), "from_name": null}
    ]);
    sqlx::query(
        "insert into campaigns (id, workspace_id, name, state, phase, resolved, ab_test_percent,
                                variants, total, sent, launched_at)
         values ($1, $2, 'Spring', 'sending', 1, true, 50, $3, $4, $4, now())",
    )
    .bind(id)
    .bind(ws)
    .bind(variants)
    .bind(total)
    .execute(pool)
    .await
    .unwrap();
    for &(variant, sent, opened, clicked) in rows {
        for i in 0..sent {
            let contact = Uuid::now_v7();
            sqlx::query("insert into contacts (id, workspace_id, email) values ($1, $2, $3)")
                .bind(contact)
                .bind(ws)
                .bind(format!("v{variant}-{i}-{id}@x.test"))
                .execute(pool)
                .await
                .unwrap();
            sqlx::query(
                "insert into messages (id, workspace_id, campaign_id, contact_id, variant, status, sent_at,
                                       opened_at, clicked_at)
                 values ($1, $2, $3, $4, $5, 'sent', now() - make_interval(hours => $6::int),
                         case when $7 then now() end, case when $8 then now() end)",
            )
            .bind(Uuid::now_v7())
            .bind(ws)
            .bind(id)
            .bind(contact)
            .bind(variant)
            .bind(hours as i32)
            .bind(i < opened)
            .bind(i < clicked)
            .execute(pool)
            .await
            .unwrap();
        }
    }
    id
}

#[sqlx::test]
async fn a_test_waits_its_hours_then_the_better_rate_takes_the_rest_once(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    // Variant 1 opens better (30% against 20%), variant 0 clicks better.
    let c = test_campaign(&pool, t.ws, &[(0, 10, 2, 2), (1, 10, 3, 0)], 2).await;
    let url = format!("/api/v1/workspaces/{}/campaigns/{c}/auto-winner", t.ws);
    assert!(t.viewer.get(&url).await.json::<Value>().is_null());
    t.viewer
        .put(&url)
        .json(&json!({"metric": "opens", "wait_hours": 1}))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    t.admin
        .put(&url)
        .json(&json!({"metric": "likes", "wait_hours": 0}))
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    t.admin
        .put(&url)
        .json(&json!({"metric": "opens", "wait_hours": 3}))
        .await
        .assert_status_ok();
    assert_eq!(
        auto_winner::evaluate(&pool).await.unwrap(),
        0,
        "only two of the three hours have passed"
    );

    t.admin
        .put(&url)
        .json(&json!({"metric": "opens", "wait_hours": 1}))
        .await
        .assert_status_ok();
    assert_eq!(auto_winner::evaluate(&pool).await.unwrap(), 1);
    let (winner, phase): (Option<i16>, i16) =
        sqlx::query_as("select winner, phase from campaigns where id = $1")
            .bind(c)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((winner, phase), (Some(1), 2));
    let jobs: i64 = sqlx::query_scalar(
        "select count(*) from jobs where campaign_id = $1 and kind = 'campaign_launch'",
    )
    .bind(c)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        jobs, 1,
        "the remainder is queued, as the manual route queues it"
    );
    let n: Value = t
        .viewer
        .get(&format!("/api/v1/workspaces/{}/notices", t.ws))
        .await
        .json();
    assert!(
        n["data"][0]["body"]
            .as_str()
            .unwrap()
            .starts_with("Variant 2 won on opens (30.0%")
    );
    let audited: i64 = sqlx::query_scalar(
        "select count(*) from audit_log where action = 'campaign.winner_chosen' and metadata->>'automatic' = 'true'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audited, 1);
    assert_eq!(
        auto_winner::evaluate(&pool).await.unwrap(),
        0,
        "decided once"
    );
    // Over: there is nothing left to pick.
    t.admin
        .put(&url)
        .json(&json!({"metric": "opens", "wait_hours": 1}))
        .await
        .assert_status(StatusCode::CONFLICT);
}

#[sqlx::test]
async fn clicks_can_be_the_metric_and_an_admin_can_go_back_to_picking_by_hand(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = test_campaign(&pool, t.ws, &[(0, 10, 2, 2), (1, 10, 3, 0)], 2).await;
    let url = format!("/api/v1/workspaces/{}/campaigns/{c}/auto-winner", t.ws);
    t.admin
        .put(&url)
        .json(&json!({"metric": "clicks", "wait_hours": 1}))
        .await
        .assert_status_ok();
    t.admin
        .delete(&url)
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert_eq!(auto_winner::evaluate(&pool).await.unwrap(), 0, "turned off");
    t.admin
        .put(&url)
        .json(&json!({"metric": "clicks", "wait_hours": 1}))
        .await
        .assert_status_ok();
    assert_eq!(auto_winner::evaluate(&pool).await.unwrap(), 1);
    let winner: Option<i16> = sqlx::query_scalar("select winner from campaigns where id = $1")
        .bind(c)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(winner, Some(0));
}

#[sqlx::test]
async fn the_devices_report_counts_readers_and_owns_up_to_the_ones_it_does_not_know(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = test_campaign(&pool, t.ws, &[(0, 4, 4, 0)], 2).await;
    for (i, (d, cl)) in [
        ("mobile", "Apple Mail"),
        ("mobile", "Gmail"),
        ("desktop", "Gmail"),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "update messages set open_device = $2, open_client = $3 where id =
               (select id from messages where campaign_id = $1 and open_device is null and opened_at is not null
                order by id limit 1)",
        )
        .bind(c)
        .bind(d)
        .bind(cl)
        .execute(&pool)
        .await
        .unwrap();
        let _ = i;
    }
    let r: Value = t
        .viewer
        .get(&format!(
            "/api/v1/workspaces/{}/campaigns/{c}/report/devices",
            t.ws
        ))
        .await
        .json();
    assert_eq!((&r["opened"], &r["unrecorded"]), (&json!(4), &json!(1)));
    assert_eq!(
        r["devices"],
        json!([{"name": "mobile", "unique_opens": 2}, {"name": "desktop", "unique_opens": 1}])
    );
    assert_eq!(
        r["clients"],
        json!([{"name": "Gmail", "unique_opens": 2}, {"name": "Apple Mail", "unique_opens": 1}])
    );
}

#[sqlx::test]
async fn the_first_real_open_records_the_reader_and_a_scanner_never_does(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = test_campaign(&pool, t.ws, &[(0, 1, 0, 0)], 2).await;
    let m: Uuid = sqlx::query_scalar("select id from messages where campaign_id = $1")
        .bind(c)
        .fetch_one(&pool)
        .await
        .unwrap();
    let tok = track::issue(&t.viewer.state.secrets, m);
    let reader = || async {
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "select open_device, open_client from messages where id = $1",
        )
        .bind(m)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    t.viewer
        .server
        .get(&format!("/o/{tok}"))
        .add_header("user-agent", "BarracudaCentral/1.0")
        .await
        .assert_status_ok();
    assert_eq!(reader().await, (None, None));
    t.viewer
        .server
        .get(&format!("/o/{tok}"))
        .add_header("user-agent", "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148")
        .await
        .assert_status_ok();
    assert_eq!(
        reader().await,
        (Some("mobile".into()), Some("Apple Mail".into()))
    );
    // The first one stays.
    t.viewer
        .server
        .get(&format!("/o/{tok}"))
        .add_header(
            "user-agent",
            "Mozilla/5.0 (Windows NT 10.0) Chrome/120.0 Safari/537.36",
        )
        .await
        .assert_status_ok();
    assert_eq!(
        reader().await,
        (Some("mobile".into()), Some("Apple Mail".into()))
    );
}
