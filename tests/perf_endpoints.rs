// SPDX-License-Identifier: AGPL-3.0-only

//! Latency of the endpoints spec section 9 sets a figure for: the click redirect, the one-click
//! unsubscribe, and a contacts list page.
//!
//! **`#[ignore]`**, like `campaign_bench` and `import_perf`: a latency assertion on a shared
//! runner is a flake generator. Run it deliberately, in release mode:
//!
//! ```text
//! bash scripts/dev.sh cargo test --release --test perf_endpoints -- --ignored --nocapture
//! ```
//!
//! The requests go through the whole router in-process (no TCP), so the figures are **server time**:
//! routing, token verification, the database round trips and the response. Network and TLS are
//! not in them, which is what spec section 9 means by "server time" for the API figures. The
//! database is the compose Postgres, on the same machine as the test.
//!
//! `NM_PERF_REFERENCE=1` asserts the section 9 figures; anywhere else they are printed.
//! `NM_PERF_REQUESTS` (default 20,000) sets how many clicks are fired, `NM_PERF_CONTACTS`
//! (default 100,000) how many contacts the list page is read over, `NM_PERF_CONCURRENCY`
//! (default 64) how many requests are in flight.

mod common;

use std::{sync::Arc, time::Instant};

use chrono::Utc;
use common::{PW, TestApp, create_user, create_workspace};
use paperwing::public::{
    token::{self, Purpose, Token},
    track,
};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::Semaphore;
use uuid::Uuid;

fn env_count(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn reference() -> bool {
    std::env::var("NM_PERF_REFERENCE").as_deref() == Ok("1")
}

/// The value at percentile `p` (0..=1) of an ascending list of milliseconds.
fn pct(sorted: &[f64], p: f64) -> f64 {
    let i = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1;
    sorted[i]
}

fn report(what: &str, mut ms: Vec<f64>, wall: f64) -> (f64, f64) {
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let (p50, p95, p99) = (pct(&ms, 0.50), pct(&ms, 0.95), pct(&ms, 0.99));
    println!(
        "{what}: {} requests in {wall:.2} s = {:.0}/s; p50 {p50:.1} ms, p95 {p95:.1} ms, p99 {p99:.1} ms",
        ms.len(),
        ms.len() as f64 / wall
    );
    (p95, p99)
}

async fn owner_app(pool: &PgPool) -> (TestApp, Uuid) {
    let owner = create_user(pool, "owner@example.com", PW, false).await;
    let ws = create_workspace(pool, owner, "acme").await;
    // Behind a proxy, as a real install is: each request names its own client address, so the
    // per-address rate limit that guards the public routes does not measure itself.
    let mut app = TestApp::with_config(pool.clone(), |c| c.trust_proxy_headers = true).await;
    app.login("owner@example.com", PW).await;
    (app, ws)
}

/// `GET /l/{token}/0` at `concurrency` in flight, p99 under 20 ms at 5,000 requests a second.
#[sqlx::test]
#[ignore = "a measurement, not a gate: see the module docs for the command"]
async fn the_click_redirect_latency(pool: PgPool) {
    let (app, ws) = owner_app(&pool).await;
    let requests = env_count("NM_PERF_REQUESTS", 20_000);
    let concurrency = env_count("NM_PERF_CONCURRENCY", 64);

    let campaign = Uuid::now_v7();
    let frozen = json!({"from": "a@mail.example.com", "reply_to": null,
        "sending_domain_id": Uuid::now_v7(), "variants": [{"subject": [], "from_name": null,
        "rendition": {"marker_format_version": 3, "fingerprint": "x", "nodes": [], "html": "",
        "text": null, "fields": {}, "unsubscribe": null, "links": ["https://example.org/offer"]}}]});
    sqlx::query("insert into campaigns (id, workspace_id, name, frozen) values ($1, $2, 'c', $3)")
        .bind(campaign)
        .bind(ws)
        .bind(frozen)
        .execute(&pool)
        .await
        .unwrap();
    // One message per request, so no two clicks contend on the same row.
    let ids: Vec<Uuid> = (0..requests).map(|_| Uuid::now_v7()).collect();
    sqlx::query(
        "insert into messages (id, workspace_id, campaign_id, contact_id, variant, status) \
         select u.id, $1, $2, gen_random_uuid(), 0, 'sent' from unnest($3::uuid[]) as u(id)",
    )
    .bind(ws)
    .bind(campaign)
    .bind(&ids)
    .execute(&pool)
    .await
    .unwrap();
    let tokens: Vec<String> = ids
        .iter()
        .map(|id| track::issue(&app.state.secrets, *id))
        .collect();

    let app = Arc::new(app);
    let gate = Arc::new(Semaphore::new(concurrency));
    let started = Instant::now();
    let mut tasks = Vec::with_capacity(requests);
    for (i, t) in tokens.into_iter().enumerate() {
        let (app, gate) = (Arc::clone(&app), Arc::clone(&gate));
        tasks.push(tokio::spawn(async move {
            let _slot = gate.acquire().await.unwrap();
            let ip = format!("10.{}.{}.{}", (i >> 16) & 255, (i >> 8) & 255, i & 255);
            let t0 = Instant::now();
            let r = app
                .server
                .get(&format!("/l/{t}/0"))
                .add_header("x-forwarded-for", ip)
                .await;
            assert_eq!(r.status_code().as_u16(), 302);
            t0.elapsed().as_secs_f64() * 1000.0
        }));
    }
    let mut ms = Vec::with_capacity(requests);
    for t in tasks {
        ms.push(t.await.unwrap());
    }
    let wall = started.elapsed().as_secs_f64();
    let (_, p99) = report("click redirect", ms, wall);
    if reference() {
        assert!(
            p99 < 20.0,
            "p99 {p99:.1} ms is over the 20 ms of spec section 9"
        );
    }
}

/// One-click unsubscribe applied, from the POST to the suppression being readable: under 5 s.
#[sqlx::test]
#[ignore = "a measurement, not a gate: see the module docs for the command"]
async fn the_one_click_unsubscribe_latency(pool: PgPool) {
    let (app, ws) = owner_app(&pool).await;
    let n = 200;
    let mut ms = vec![];
    let started = Instant::now();
    for i in 0..n {
        let contact = Uuid::now_v7();
        sqlx::query("insert into contacts (id, workspace_id, email) values ($1, $2, $3)")
            .bind(contact)
            .bind(ws)
            .bind(format!("p{i}@example.test"))
            .execute(&pool)
            .await
            .unwrap();
        let link = token::issue(
            &app.state.secrets,
            &Token {
                workspace_id: ws,
                contact_id: contact,
                purpose: Purpose::Unsubscribe,
                list_id: None,
                issued_at: Utc::now().timestamp(),
                nonce: format!("n{i}"),
                kid: None,
                ref_id: None,
            },
        );
        let t0 = Instant::now();
        let r = app
            .server
            .post(&format!("/u/{link}"))
            .text("List-Unsubscribe=One-Click")
            .add_header("x-forwarded-for", format!("10.9.{}.{}", i / 250, i % 250))
            .await;
        assert_eq!(r.status_code().as_u16(), 200);
        let blocked: bool = sqlx::query_scalar(
            "select exists (select 1 from suppressions where workspace_id = $1 \
               and email = $2 and reason = 'unsubscribed_all' and lifted_at is null)",
        )
        .bind(ws)
        .bind(format!("p{i}@example.test"))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(blocked);
        ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let (_, p99) = report("one-click unsubscribe", ms, started.elapsed().as_secs_f64());
    if reference() {
        assert!(
            p99 < 5000.0,
            "p99 {p99:.0} ms is over the 5 s of spec section 9"
        );
    }
}

/// `GET /contacts` first page and a deep page by cursor, over `NM_PERF_CONTACTS` contacts: p95
/// under 150 ms server time.
#[sqlx::test]
#[ignore = "a measurement, not a gate: see the module docs for the command"]
async fn the_contacts_list_page_latency(pool: PgPool) {
    let (app, ws) = owner_app(&pool).await;
    let contacts = env_count("NM_PERF_CONTACTS", 100_000);
    sqlx::query(
        "insert into contacts (id, workspace_id, email, first_name) \
         select gen_random_uuid(), $1, 'c' || g || '@example.test', 'Name' || g \
           from generate_series(1, $2::int) g",
    )
    .bind(ws)
    .bind(i32::try_from(contacts).unwrap())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("analyze contacts")
        .execute(&pool)
        .await
        .unwrap();

    let path = format!("/api/v1/workspaces/{ws}/contacts?limit=50");
    let first = app.server.get(&path).await;
    first.assert_status_ok();
    let mut cursor = first.json::<serde_json::Value>()["next_cursor"]
        .as_str()
        .map(str::to_owned);
    let mut ms = vec![];
    let started = Instant::now();
    for _ in 0..200 {
        let t0 = Instant::now();
        let url = match &cursor {
            Some(c) => format!("{path}&cursor={c}"),
            None => path.clone(),
        };
        let r = app.server.get(&url).await;
        r.assert_status_ok();
        cursor = r.json::<serde_json::Value>()["next_cursor"]
            .as_str()
            .map(str::to_owned);
        ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let (p95, _) = report("contacts list page", ms, started.elapsed().as_secs_f64());
    if reference() {
        assert!(
            p95 < 150.0,
            "p95 {p95:.1} ms is over the 150 ms of spec section 9"
        );
    }
}
