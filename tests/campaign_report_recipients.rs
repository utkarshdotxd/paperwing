// SPDX-License-Identifier: AGPL-3.0-only

//! `GET …/campaigns/{id}/report/recipients` (spec Report v2 §4.5).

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

/// A campaign frozen with one variant per entry of `variants`, each carrying that link table.
async fn campaign(pool: &PgPool, ws: Uuid, variants: &[&[&str]]) -> Uuid {
    let id = Uuid::now_v7();
    let vs: Vec<Value> = variants
        .iter()
        .map(|links| {
            json!({"subject": [], "from_name": null, "rendition": {
                "marker_format_version": 3, "fingerprint": "x", "nodes": [], "html": "",
                "text": null, "fields": {}, "unsubscribe": null, "links": links}})
        })
        .collect();
    let frozen = json!({"from": "a@mail.example.com", "reply_to": null,
                        "sending_domain_id": Uuid::now_v7(), "variants": vs});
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

#[derive(Default, Clone)]
struct Msg {
    variant: i16,
    status: Option<&'static str>,
    opens: i32,
    clicks: i32,
    opened_at: Option<DateTime<Utc>>,
    clicked_at: Option<DateTime<Utc>>,
    error: Option<&'static str>,
}

async fn message(pool: &PgPool, ws: Uuid, c: Uuid, contact: Uuid, m: Msg) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into messages (id, workspace_id, campaign_id, contact_id, variant, status, opens,
                               clicks, opened_at, clicked_at, error)
         values ($1, $2, $3, $4, $5, coalesce($6, 'sent'), $7, $8, $9, $10, $11)",
    )
    .bind(id)
    .bind(ws)
    .bind(c)
    .bind(contact)
    .bind(m.variant)
    .bind(m.status)
    .bind(m.opens)
    .bind(m.clicks)
    .bind(m.opened_at)
    .bind(m.clicked_at)
    .bind(m.error)
    .execute(pool)
    .await
    .expect("message");
    id
}

async fn click(pool: &PgPool, ws: Uuid, c: Uuid, m: Uuid, variant: i16, link: i32, clicks: i32) {
    sqlx::query(
        "insert into message_clicks (message_id, link, workspace_id, campaign_id, variant, clicks)
         values ($1, $2, $3, $4, $5, $6)",
    )
    .bind(m)
    .bind(link)
    .bind(ws)
    .bind(c)
    .bind(variant)
    .bind(clicks)
    .execute(pool)
    .await
    .expect("click");
}

async fn unsubscribe(pool: &PgPool, ws: Uuid, contact: Uuid, c: Uuid) {
    sqlx::query(
        "insert into consent_log (id, workspace_id, contact_id, action, source, source_ref)
         values ($1, $2, $3, 'unsubscribed', 'one_click', $4)",
    )
    .bind(Uuid::now_v7())
    .bind(ws)
    .bind(contact)
    .bind(c.to_string())
    .execute(pool)
    .await
    .expect("consent row");
}

fn ago(minutes: i64) -> DateTime<Utc> {
    Utc::now() - Duration::minutes(minutes)
}

async fn get(t: &Tenant, c: Uuid, query: &str) -> axum_test::TestResponse {
    t.viewer
        .get(&format!(
            "/api/v1/workspaces/{}/campaigns/{c}/report/recipients?{query}",
            t.ws
        ))
        .await
}

async fn list(t: &Tenant, c: Uuid, query: &str) -> Value {
    let r = get(t, c, query).await;
    r.assert_status_ok();
    r.json()
}

async fn overview(t: &Tenant, c: Uuid) -> Value {
    t.viewer
        .get(&format!("/api/v1/workspaces/{}/campaigns/{c}/report", t.ws))
        .await
        .json()
}

#[sqlx::test]
async fn each_kind_lists_its_rows_with_times_and_counts(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[&["https://a.test/"]]).await;
    let (a, b, d, e) = (
        contact(&pool, t.ws, "a@x.test").await,
        contact(&pool, t.ws, "b@x.test").await,
        contact(&pool, t.ws, "d@x.test").await,
        contact(&pool, t.ws, "e@x.test").await,
    );
    message(
        &pool,
        t.ws,
        c,
        a,
        Msg {
            opens: 3,
            opened_at: Some(ago(30)),
            ..Msg::default()
        },
    )
    .await;
    message(
        &pool,
        t.ws,
        c,
        b,
        Msg {
            clicks: 2,
            opened_at: Some(ago(20)),
            clicked_at: Some(ago(20)),
            ..Msg::default()
        },
    )
    .await;
    message(
        &pool,
        t.ws,
        c,
        d,
        Msg {
            status: Some("bounced"),
            error: Some("hard bounce 5.1.1 at send"),
            ..Msg::default()
        },
    )
    .await;
    message(&pool, t.ws, c, e, Msg::default()).await;
    unsubscribe(&pool, t.ws, e, c).await;
    unsubscribe(&pool, t.ws, e, c).await; // a second list: still one row

    let opened = list(&t, c, "kind=opened").await;
    let rows = opened["data"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["email"], "b@x.test"); // newest first
    assert_eq!(rows[0]["count"], 1); // opened only by clicking
    assert_eq!(rows[1]["count"], 3);

    let clicked = list(&t, c, "kind=clicked").await;
    assert_eq!(clicked["data"][0]["email"], "b@x.test");
    assert_eq!(clicked["data"][0]["count"], 2);

    let bounced = list(&t, c, "kind=bounced").await;
    assert_eq!(bounced["data"][0]["email"], "d@x.test");
    assert_eq!(bounced["data"][0]["detail"], "hard bounce 5.1.1 at send");

    let unsubscribed = list(&t, c, "kind=unsubscribed").await;
    assert_eq!(unsubscribed["data"].as_array().unwrap().len(), 1);
    assert_eq!(unsubscribed["data"][0]["email"], "e@x.test");
}

#[sqlx::test]
async fn a_link_filter_lists_only_that_links_clickers_with_the_links_clicks(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[&["https://a.test/", "https://b.test/"]]).await;
    let (a, b) = (
        contact(&pool, t.ws, "a@x.test").await,
        contact(&pool, t.ws, "b@x.test").await,
    );
    let ma = message(
        &pool,
        t.ws,
        c,
        a,
        Msg {
            clicks: 3,
            opened_at: Some(ago(9)),
            clicked_at: Some(ago(9)),
            ..Msg::default()
        },
    )
    .await;
    let mb = message(
        &pool,
        t.ws,
        c,
        b,
        Msg {
            clicks: 1,
            opened_at: Some(ago(8)),
            clicked_at: Some(ago(8)),
            ..Msg::default()
        },
    )
    .await;
    click(&pool, t.ws, c, ma, 0, 0, 2).await;
    click(&pool, t.ws, c, ma, 0, 1, 1).await;
    click(&pool, t.ws, c, mb, 0, 1, 1).await;
    let r = list(&t, c, "kind=clicked&variant=0&link=0").await;
    let rows = r["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["email"], "a@x.test");
    assert_eq!(rows[0]["count"], 2);
    assert_eq!(rows[0]["detail"], "https://a.test/");
    assert_eq!(
        list(&t, c, "kind=clicked&variant=0&link=1").await["data"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[sqlx::test]
async fn the_unfiltered_lists_are_as_long_as_the_overview_figures(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[&["https://a.test/"]]).await;
    for i in 0..5 {
        let who = contact(&pool, t.ws, &format!("c{i}@x.test")).await;
        let m = Msg {
            opens: i % 3,
            clicks: i32::from(i == 1),
            opened_at: (i % 3 > 0 || i == 1).then(|| ago(10 + i64::from(i))),
            clicked_at: (i == 1).then(|| ago(5)),
            ..Msg::default()
        };
        message(&pool, t.ws, c, who, m).await;
    }
    let bounced = contact(&pool, t.ws, "bounce@x.test").await;
    message(
        &pool,
        t.ws,
        c,
        bounced,
        Msg {
            status: Some("bounced"),
            ..Msg::default()
        },
    )
    .await;
    let gone = contact(&pool, t.ws, "gone@x.test").await;
    message(&pool, t.ws, c, gone, Msg::default()).await;
    unsubscribe(&pool, t.ws, gone, c).await;
    sqlx::query("update campaigns set bounced = 1 where id = $1")
        .bind(c)
        .execute(&pool)
        .await
        .unwrap();

    let o = overview(&t, c).await;
    for (kind, figure) in [
        ("opened", "unique_opens"),
        ("clicked", "unique_clicks"),
        ("bounced", "bounced"),
        ("unsubscribed", "unsubscribed"),
    ] {
        let n = list(&t, c, &format!("kind={kind}&limit=200")).await["data"]
            .as_array()
            .unwrap()
            .len() as i64;
        assert_eq!(n, o[figure].as_i64().unwrap(), "{kind}");
    }
}

#[sqlx::test]
async fn from_and_to_narrow_the_list_and_not_the_overview(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[&["https://a.test/"]]).await;
    for (i, mins) in [60, 30, 10].into_iter().enumerate() {
        let who = contact(&pool, t.ws, &format!("c{i}@x.test")).await;
        message(
            &pool,
            t.ws,
            c,
            who,
            Msg {
                opens: 1,
                opened_at: Some(ago(mins)),
                ..Msg::default()
            },
        )
        .await;
    }
    let from = (ago(45)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let to = (ago(20)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let r = list(&t, c, &format!("kind=opened&from={from}&to={to}")).await;
    assert_eq!(r["data"].as_array().unwrap().len(), 1);
    assert_eq!(overview(&t, c).await["unique_opens"], 3);
}

#[sqlx::test]
async fn equal_timestamps_neither_repeat_nor_skip_rows(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[&["https://a.test/"]]).await;
    let at = ago(5);
    let mut want = std::collections::BTreeSet::new();
    for i in 0..60 {
        let who = contact(&pool, t.ws, &format!("c{i}@x.test")).await;
        want.insert(
            message(
                &pool,
                t.ws,
                c,
                who,
                Msg {
                    opens: 1,
                    opened_at: Some(at),
                    ..Msg::default()
                },
            )
            .await
            .to_string(),
        );
    }
    let mut seen = Vec::new();
    let mut cursor = String::new();
    loop {
        let after = if cursor.is_empty() {
            String::new()
        } else {
            format!("&cursor={cursor}")
        };
        let r = list(&t, c, &format!("kind=opened&limit=7{after}")).await;
        seen.extend(
            r["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["message_id"].as_str().unwrap().to_owned()),
        );
        match r["next_cursor"].as_str() {
            Some(n) => cursor = n.to_owned(),
            None => break,
        }
    }
    assert_eq!(seen.len(), 60, "no row repeated or skipped");
    assert_eq!(
        seen.iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        want
    );
}

#[sqlx::test]
async fn a_cursor_from_another_campaign_returns_only_this_campaigns_rows(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let ca = campaign(&pool, t.ws, &[&["https://a.test/"]]).await;
    let cb = campaign(&pool, t.ws, &[&["https://a.test/"]]).await;
    let mut b_ids = std::collections::BTreeSet::new();
    for i in 0..6 {
        let who = contact(&pool, t.ws, &format!("a{i}@x.test")).await;
        message(
            &pool,
            t.ws,
            ca,
            who,
            Msg {
                opens: 1,
                opened_at: Some(ago(10 + i)),
                ..Msg::default()
            },
        )
        .await;
        let who = contact(&pool, t.ws, &format!("b{i}@x.test")).await;
        b_ids.insert(
            message(
                &pool,
                t.ws,
                cb,
                who,
                Msg {
                    opens: 1,
                    opened_at: Some(ago(10 + i)),
                    ..Msg::default()
                },
            )
            .await
            .to_string(),
        );
    }
    let first = list(&t, ca, "kind=opened&limit=2").await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let replay = list(&t, cb, &format!("kind=opened&cursor={cursor}")).await;
    for row in replay["data"].as_array().unwrap() {
        assert!(b_ids.contains(row["message_id"].as_str().unwrap()), "{row}");
    }
}

#[sqlx::test]
async fn bad_filters_are_422(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[&["https://a.test/"]]).await;
    for q in [
        "kind=clicked&variant=0&link=9",   // outside the table
        "kind=clicked&variant=3&link=0",   // no such variant
        "kind=clicked&link=0",             // link without a variant
        "kind=opened&variant=0&link=0",    // link with another kind
        "kind=nonsense",                   // unknown kind
        "kind=opened&cursor=not-a-cursor", // garbage cursor
        "kind=opened&from=2026-12-02T00:00:00Z&to=2026-12-01T00:00:00Z",
        "", // kind is required
    ] {
        get(&t, c, q)
            .await
            .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let r = get(&t, c, "kind=clicked&variant=0&link=9").await;
    assert!(r.text().contains("unknown-link"), "{}", r.text());
}

#[sqlx::test]
async fn an_erased_contact_keeps_its_row_without_an_email(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let c = campaign(&pool, t.ws, &[&["https://a.test/"]]).await;
    let who = contact(&pool, t.ws, "gone@x.test").await;
    let m = message(
        &pool,
        t.ws,
        c,
        who,
        Msg {
            opens: 2,
            opened_at: Some(ago(5)),
            ..Msg::default()
        },
    )
    .await;
    sqlx::query("delete from contacts where id = $1")
        .bind(who)
        .execute(&pool)
        .await
        .unwrap();
    let r = list(&t, c, "kind=opened").await;
    let row = &r["data"][0];
    assert_eq!(row["message_id"], m.to_string());
    assert!(row["email"].is_null());
    assert_eq!(row["count"], 2);
}

#[sqlx::test]
async fn a_viewer_reads_and_a_stranger_gets_404(pool: PgPool) {
    let a = tenant(&pool, "a").await;
    let b = tenant(&pool, "b").await;
    let theirs = campaign(&pool, b.ws, &[&["https://b.test/"]]).await;
    let who = contact(&pool, b.ws, "x@b.test").await;
    message(
        &pool,
        b.ws,
        theirs,
        who,
        Msg {
            opens: 1,
            opened_at: Some(ago(5)),
            ..Msg::default()
        },
    )
    .await;
    assert_eq!(
        list(&b, theirs, "kind=opened").await["data"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for kind in ["opened", "clicked", "bounced", "unsubscribed"] {
        for ws in [a.ws, b.ws] {
            let r = a
                .viewer
                .get(&format!(
                    "/api/v1/workspaces/{ws}/campaigns/{theirs}/report/recipients?kind={kind}"
                ))
                .await;
            r.assert_status(StatusCode::NOT_FOUND);
            assert!(!r.text().contains("x@b.test"), "{}", r.text());
        }
    }
}
