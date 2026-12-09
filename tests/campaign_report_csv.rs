// SPDX-License-Identifier: AGPL-3.0-only

//! `GET …/campaigns/{id}/report/recipients.csv` (spec Report v2 §4.6).

mod common;

use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use common::{PW, TestApp, add_member, create_user, create_workspace};
use paperwing::workspaces::roles::Role;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

struct Tenant {
    ws: Uuid,
    admin: TestApp,
    editor: TestApp,
    viewer: TestApp,
}

async fn login(pool: &PgPool, ws: Uuid, slug: &str, role: Role, name: &str) -> TestApp {
    let email = format!("{name}-{slug}@example.com");
    let user = create_user(pool, &email, PW, false).await;
    add_member(pool, ws, user, role).await;
    let mut app = TestApp::new(pool.clone()).await;
    app.login(&email, PW).await;
    app
}

async fn tenant(pool: &PgPool, slug: &str) -> Tenant {
    let owner = create_user(pool, &format!("owner-{slug}@example.com"), PW, false).await;
    let ws = create_workspace(pool, owner, slug).await;
    Tenant {
        ws,
        admin: login(pool, ws, slug, Role::Admin, "admin").await,
        editor: login(pool, ws, slug, Role::Editor, "editor").await,
        viewer: login(pool, ws, slug, Role::Viewer, "viewer").await,
    }
}

async fn campaign(pool: &PgPool, ws: Uuid, links: &[&str]) -> Uuid {
    let id = Uuid::now_v7();
    let frozen = json!({"from": "a@mail.example.com", "reply_to": null,
        "sending_domain_id": Uuid::now_v7(), "variants": [{"subject": [], "from_name": null,
        "rendition": {"marker_format_version": 3, "fingerprint": "x", "nodes": [], "html": "",
                      "text": null, "fields": {}, "unsubscribe": null, "links": links}}]});
    sqlx::query("insert into campaigns (id, workspace_id, name, frozen) values ($1, $2, 'c', $3)")
        .bind(id)
        .bind(ws)
        .bind(frozen)
        .execute(pool)
        .await
        .expect("campaign");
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
        .expect("contact");
    id
}

async fn opened(pool: &PgPool, ws: Uuid, c: Uuid, who: Uuid, minutes_ago: i64) {
    let at: DateTime<Utc> = Utc::now() - Duration::minutes(minutes_ago);
    sqlx::query(
        "insert into messages (id, workspace_id, campaign_id, contact_id, status, opens, opened_at)
         values ($1, $2, $3, $4, 'sent', 1, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(ws)
    .bind(c)
    .bind(who)
    .bind(at)
    .execute(pool)
    .await
    .expect("message");
}

fn url(t: &Tenant, c: Uuid, query: &str) -> String {
    format!(
        "/api/v1/workspaces/{}/campaigns/{c}/report/recipients.csv?{query}",
        t.ws
    )
}

fn parse(body: &str) -> Vec<Vec<String>> {
    csv::ReaderBuilder::new()
        .has_headers(false)
        .from_reader(body.as_bytes())
        .records()
        .map(|r| r.unwrap().iter().map(str::to_owned).collect())
        .collect()
}

#[sqlx::test]
async fn only_an_admin_can_export(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[]).await;
    t.viewer
        .get(&url(&t, c, "kind=opened"))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    t.editor
        .get(&url(&t, c, "kind=opened"))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    let r = t.admin.get(&url(&t, c, "kind=opened")).await;
    r.assert_status_ok();
    assert!(
        r.header("content-type")
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    assert!(
        r.header("content-disposition")
            .to_str()
            .unwrap()
            .contains(&format!("campaign-{c}-opened.csv"))
    );
}

#[sqlx::test]
async fn another_workspaces_campaign_export_is_404(pool: PgPool) {
    let a = tenant(&pool, "a").await;
    let b = tenant(&pool, "b").await;
    let theirs = campaign(&pool, b.ws, &[]).await;
    let who = contact(&pool, b.ws, "x@b.test").await;
    opened(&pool, b.ws, theirs, who, 5).await;
    for ws in [a.ws, b.ws] {
        let r = a
            .admin
            .get(&format!(
                "/api/v1/workspaces/{ws}/campaigns/{theirs}/report/recipients.csv?kind=opened"
            ))
            .await;
        r.assert_status(StatusCode::NOT_FOUND);
        assert!(!r.text().contains("x@b.test"));
    }
}

#[sqlx::test]
async fn the_file_has_the_same_rows_as_the_list(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[]).await;
    for i in 0..5 {
        let who = contact(&pool, t.ws, &format!("c{i}@x.test")).await;
        opened(&pool, t.ws, c, who, 10 + i).await;
    }
    let file = parse(&t.admin.get(&url(&t, c, "kind=opened")).await.text());
    assert_eq!(
        file[0],
        ["email", "kind", "at", "count", "variant", "detail"]
    );
    let list: Value = t
        .admin
        .get(&format!(
            "/api/v1/workspaces/{}/campaigns/{c}/report/recipients?kind=opened&limit=200",
            t.ws
        ))
        .await
        .json();
    let emails: Vec<&str> = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["email"].as_str().unwrap())
        .collect();
    assert_eq!(file.len() - 1, emails.len());
    assert_eq!(
        file[1..].iter().map(|r| r[0].as_str()).collect::<Vec<_>>(),
        emails
    );
    assert!(
        file[1..]
            .iter()
            .all(|r| r[1] == "opened" && r[3] == "1" && r[4] == "1")
    );
}

#[sqlx::test]
async fn no_cell_in_the_file_runs_as_a_formula(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &["=HYPERLINK(\"http://x\",\"y\")"]).await;
    for (i, email) in [
        "+tag@example.com",
        "=cmd@example.com",
        "-dash@example.com",
        "@at@example.com",
    ]
    .into_iter()
    .enumerate()
    {
        let who = contact(&pool, t.ws, email).await;
        opened(&pool, t.ws, c, who, 10 + i as i64).await;
    }
    let bounced = contact(&pool, t.ws, "b@example.com").await;
    sqlx::query(
        "insert into messages (id, workspace_id, campaign_id, contact_id, status, error)
         values ($1, $2, $3, $4, 'bounced', '-5 mailbox full')",
    )
    .bind(Uuid::now_v7())
    .bind(t.ws)
    .bind(c)
    .bind(bounced)
    .execute(&pool)
    .await
    .unwrap();
    let opened = parse(&t.admin.get(&url(&t, c, "kind=opened")).await.text());
    for row in &opened[1..] {
        assert!(row[0].starts_with('\''), "{row:?}");
    }
    let bounced = parse(&t.admin.get(&url(&t, c, "kind=bounced")).await.text());
    assert!(bounced[1][5].starts_with('\''), "{:?}", bounced[1]);
}

#[sqlx::test]
async fn an_erased_contact_is_an_empty_email_cell(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[]).await;
    let who = contact(&pool, t.ws, "gone@x.test").await;
    opened(&pool, t.ws, c, who, 5).await;
    sqlx::query("delete from contacts where id = $1")
        .bind(who)
        .execute(&pool)
        .await
        .unwrap();
    let file = parse(&t.admin.get(&url(&t, c, "kind=opened")).await.text());
    assert_eq!(file.len(), 2);
    assert_eq!(file[1][0], "");
    assert_eq!(file[1][1], "opened");
}

#[sqlx::test]
async fn an_export_writes_an_audit_row_without_an_address(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[]).await;
    let who = contact(&pool, t.ws, "someone@x.test").await;
    opened(&pool, t.ws, c, who, 5).await;
    t.admin
        .get(&url(&t, c, "kind=opened"))
        .await
        .assert_status_ok();
    let rows: Vec<Value> = sqlx::query_scalar(
        "select metadata from audit_log where action = 'campaign.report_exported'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["campaign_id"], c.to_string());
    assert_eq!(rows[0]["kind"], "opened");
    assert_eq!(rows[0]["rows"], 1);
    assert!(!rows[0].to_string().contains('@'), "{}", rows[0]);
}

#[sqlx::test]
async fn the_sixth_export_in_a_minute_is_429(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[]).await;
    for _ in 0..5 {
        t.admin
            .get(&url(&t, c, "kind=opened"))
            .await
            .assert_status_ok();
    }
    t.admin
        .get(&url(&t, c, "kind=opened"))
        .await
        .assert_status(StatusCode::TOO_MANY_REQUESTS);
}
