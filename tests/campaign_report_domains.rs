// SPDX-License-Identifier: AGPL-3.0-only

//! `GET …/campaigns/{id}/report/domains` (spec Report v2 §4.8).

mod common;

use axum::http::StatusCode;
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

/// A contact at `domain` and a message to it: sent, `opened`, `clicked`, or bounced.
#[allow(clippy::too_many_arguments)]
async fn send(
    pool: &PgPool,
    ws: Uuid,
    c: Uuid,
    n: usize,
    domain: &str,
    opened: bool,
    clicked: bool,
    bounced: bool,
) -> Uuid {
    let who = Uuid::now_v7();
    sqlx::query("insert into contacts (id, workspace_id, email) values ($1, $2, $3)")
        .bind(who)
        .bind(ws)
        .bind(format!("u{n}@{domain}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into messages (id, workspace_id, campaign_id, contact_id, status, opens, clicks, opened_at, clicked_at)
         values ($1, $2, $3, $4, $5, $6, $7, case when $6 > 0 then now() end, case when $7 > 0 then now() end)",
    )
    .bind(Uuid::now_v7())
    .bind(ws)
    .bind(c)
    .bind(who)
    .bind(if bounced { "bounced" } else { "sent" })
    .bind(i32::from(opened))
    .bind(i32::from(clicked))
    .execute(pool)
    .await
    .unwrap();
    who
}

async fn domains(t: &Tenant, c: Uuid) -> Value {
    let r = t
        .viewer
        .get(&format!(
            "/api/v1/workspaces/{}/campaigns/{c}/report/domains",
            t.ws
        ))
        .await;
    r.assert_status_ok();
    r.json()
}

#[sqlx::test]
async fn the_ten_busiest_domains_then_other(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws).await;
    let mut n = 0;
    // d01.test gets 12 sends, d02.test 11, ... d12.test gets 1.
    for d in 1..=12usize {
        for i in 0..(13 - d) {
            n += 1;
            send(
                &pool,
                t.ws,
                c,
                n,
                &format!("d{d:02}.test"),
                i == 0,
                i == 0 && d % 2 == 0,
                false,
            )
            .await;
        }
    }
    n += 1;
    send(&pool, t.ws, c, n, "d01.test", false, false, true).await;
    let r = domains(&t, c).await;
    let rows = r["domains"].as_array().unwrap();
    assert_eq!(rows.len(), 11);
    assert_eq!(rows[0]["domain"], "d01.test");
    assert_eq!(rows[0]["sent"], 12);
    assert_eq!(rows[0]["bounced"], 1);
    assert_eq!(rows[10]["domain"], "other");
    assert_eq!(rows[10]["sent"], 2 + 1); // d11 (2) and d12 (1)
    let overview: Value = t
        .viewer
        .get(&format!("/api/v1/workspaces/{}/campaigns/{c}/report", t.ws))
        .await
        .json();
    for (key, figure) in [
        ("unique_opens", "unique_opens"),
        ("unique_clicks", "unique_clicks"),
    ] {
        let sum: i64 = rows.iter().map(|x| x[key].as_i64().unwrap()).sum();
        assert_eq!(sum, overview[figure].as_i64().unwrap(), "{key}");
    }
    let sent: i64 = rows.iter().map(|x| x["sent"].as_i64().unwrap()).sum();
    let bounced: i64 = rows.iter().map(|x| x["bounced"].as_i64().unwrap()).sum();
    assert_eq!(sent, (1..=12).sum::<i64>());
    assert_eq!(bounced, 1);
}

#[sqlx::test]
async fn ties_break_by_domain_name(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws).await;
    for (n, d) in ["zz.test", "aa.test", "mm.test"].into_iter().enumerate() {
        send(&pool, t.ws, c, n, d, false, false, false).await;
    }
    let r = domains(&t, c).await;
    let names: Vec<&str> = r["domains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["domain"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["aa.test", "mm.test", "zz.test"]);
}

#[sqlx::test]
async fn an_erased_contact_is_counted_under_null(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws).await;
    let who = send(&pool, t.ws, c, 1, "x.test", true, false, false).await;
    send(&pool, t.ws, c, 2, "x.test", false, false, false).await;
    sqlx::query("delete from contacts where id = $1")
        .bind(who)
        .execute(&pool)
        .await
        .unwrap();
    let r = domains(&t, c).await;
    let rows = r["domains"].as_array().unwrap();
    let erased = rows
        .iter()
        .find(|x| x["domain"].is_null())
        .expect("a null row");
    assert_eq!(
        (erased["sent"].as_i64(), erased["unique_opens"].as_i64()),
        (Some(1), Some(1))
    );
}

#[sqlx::test]
async fn an_erased_contact_stays_its_own_row_past_ten_domains(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws).await;
    // Twelve domains with two sends each, so the erased contact's single send ranks last.
    for d in 0..12 {
        for n in 0..2 {
            send(
                &pool,
                t.ws,
                c,
                d * 10 + n,
                &format!("d{d:02}.test"),
                false,
                false,
                false,
            )
            .await;
        }
    }
    let who = send(&pool, t.ws, c, 500, "gone.test", false, false, false).await;
    sqlx::query("delete from contacts where id = $1")
        .bind(who)
        .execute(&pool)
        .await
        .unwrap();
    let r = domains(&t, c).await;
    let rows = r["domains"].as_array().unwrap();
    // Ten named, "other" (two domains, four sends), then the erased row, kept apart.
    assert_eq!(rows.len(), 12);
    assert_eq!(rows[10]["domain"], "other");
    assert_eq!(rows[10]["sent"], 4);
    assert!(rows[11]["domain"].is_null());
    assert_eq!(rows[11]["sent"], 1);
}

#[sqlx::test]
async fn an_unsent_campaign_has_no_domains_and_another_workspaces_is_404(pool: PgPool) {
    let a = tenant(&pool, "a").await;
    let b = tenant(&pool, "b").await;
    let mine = campaign(&pool, a.ws).await;
    assert_eq!(
        domains(&a, mine).await["domains"].as_array().unwrap().len(),
        0
    );
    let theirs = campaign(&pool, b.ws).await;
    send(&pool, b.ws, theirs, 1, "secret.test", true, false, false).await;
    for ws in [a.ws, b.ws] {
        let r = a
            .viewer
            .get(&format!(
                "/api/v1/workspaces/{ws}/campaigns/{theirs}/report/domains"
            ))
            .await;
        r.assert_status(StatusCode::NOT_FOUND);
        assert!(!r.text().contains("secret.test"));
    }
}
