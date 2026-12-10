// SPDX-License-Identifier: AGPL-3.0-only

//! Transactional send (M5b): `POST /tx/send` through to a message at the relay, with
//! `common::smtp_sink` standing in for it.
//!
//! What matters most here: the message carries no unsubscribe headers, a marketing opt-out does not
//! stop it while every other block does, and nothing about a finished message stays in the jobs
//! table.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::{
    PW, TestApp, add_member, api_key, create_user, create_workspace,
    smtp_sink::{AfterData, Script, Sink},
};
use paperwing::{
    config::Config,
    crypto::{secrets::Secrets, suppression_hmac},
    relay::transport::Transports,
    suppressions::erase_address,
    worker::{Worker, confirmation::Ctx},
    workspaces::roles::Role,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const DOMAIN: &str = "brand.test";

fn config() -> Config {
    let mut c = common::test_config("postgres://unused");
    c.public_url = "https://mail.example.test".parse().expect("the public URL");
    c
}

fn id_of(r: &axum_test::TestResponse) -> Uuid {
    r.json::<Value>()["id"].as_str().unwrap().parse().unwrap()
}

struct Fx {
    pool: PgPool,
    app: TestApp,
    ws: Uuid,
    domain: Uuid,
    template: Uuid,
    secrets: Arc<Secrets>,
    transports: Arc<Transports>,
    sink: Sink,
}

async fn fx(pool: &PgPool) -> Fx {
    let owner = create_user(pool, "owner@example.com", PW, false).await;
    let ws = create_workspace(pool, owner, "acme").await;
    let user = create_user(pool, "admin@example.com", PW, false).await;
    add_member(pool, ws, user, Role::Admin).await;
    let mut app = TestApp::with_config(pool.clone(), |c| *c = config()).await;
    app.login("admin@example.com", PW).await;

    app.post(&format!("/api/v1/workspaces/{ws}/custom-fields"))
        .json(&json!({"key": "plan", "label": "Plan", "kind": "text"}))
        .await
        .assert_status(StatusCode::CREATED);
    let r = app
        .post(&format!("/api/v1/workspaces/{ws}/sending-domains"))
        .json(&json!({"domain": DOMAIN, "signing": "relay"}))
        .await;
    r.assert_status(StatusCode::CREATED);
    let domain = id_of(&r);
    sqlx::query("update sending_domains set checks = $2 where id = $1")
        .bind(domain)
        .bind(
            json!({"spf": {"status": "pass"}, "dkim": {"status": "pass"},
                     "dmarc": {"status": "pass"}, "return_path": {"status": "pass"}}),
        )
        .execute(pool)
        .await
        .expect("checks");
    let r = app
        .post(&format!("/api/v1/workspaces/{ws}/templates"))
        .json(
            &json!({"name": "receipt", "kind": "blocks", "tree": {"blocks": [
            {"type": "Text", "runs": [{"type": "Tag", "source": "{{ first_name }}"}]},
            {"type": "Text", "runs": [{"type": "Tag", "source": "{{ plan }}"}]}]}}),
        )
        .await;
    r.assert_status(StatusCode::CREATED);
    let template = id_of(&r);

    let sink = Sink::start(Script::Smtp(AfterData::Reply("250 2.0.0 Ok"))).await;
    sqlx::query(
        "insert into relays (id, workspace_id, name, host, port, security,
                             rate_limit_per_minute, failover_order)
         values ($1, $2, 'primary', $3, $4, 'starttls', 600, 0)",
    )
    .bind(Uuid::now_v7())
    .bind(ws)
    .bind(sink.addr.ip().to_string())
    .bind(i32::from(sink.addr.port()))
    .execute(pool)
    .await
    .expect("relay");
    Fx {
        pool: pool.clone(),
        app,
        ws,
        domain,
        template,
        secrets: Arc::new(Secrets::new(&config().secret_key)),
        transports: Arc::new(Transports::plaintext_for_tests()),
        sink,
    }
}

impl Fx {
    fn ctx(&self) -> Ctx {
        Ctx {
            db: self.pool.clone(),
            secrets: Arc::clone(&self.secrets),
            config: Arc::new(config()),
            transports: Arc::clone(&self.transports),
        }
    }

    fn url(&self, tail: &str) -> String {
        format!("/api/v1/workspaces/{}/{tail}", self.ws)
    }

    fn body(&self, to: &str) -> Value {
        json!({
            "template_id": self.template, "to": to, "subject": "Receipt for {{ first_name }}",
            "sending_domain_id": self.domain, "from_local_part": "receipts",
            "from_name": "Acme", "first_name": "Sam", "data": {"plan": "Pro annual"},
        })
    }

    async fn tick(&self) {
        Worker::new(self.ctx(), 2).tick().await.expect("a tick");
    }

    async fn block(&self, email: &str, reason: &str) {
        sqlx::query(
            "insert into suppressions (id, workspace_id, scope, email, email_hmac, reason)
             values ($1, $2, 'address', $3, $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(self.ws)
        .bind(email)
        .bind(suppression_hmac(&self.secrets, email).as_slice())
        .bind(reason)
        .execute(&self.pool)
        .await
        .expect("suppression");
    }

    fn wires(&self) -> Vec<String> {
        self.sink
            .messages()
            .into_iter()
            .map(|m| String::from_utf8(m).expect("the message is ASCII"))
            .collect()
    }
}

fn header(wire: &str, name: &str) -> Option<String> {
    let head = wire.split("\r\n\r\n").next().unwrap_or(wire);
    let head = head.replace("\r\n ", " ").replace("\r\n\t", " ");
    head.split("\r\n").find_map(|l| {
        let (n, v) = l.split_once(':')?;
        n.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
    })
}

#[sqlx::test]
async fn a_message_is_sent_with_its_data_and_no_unsubscribe_headers(pool: PgPool) {
    let f = fx(&pool).await;
    let r = f
        .app
        .post(&f.url("tx/send"))
        .json(&f.body("Sam@Dest.test"))
        .await;
    r.assert_status(StatusCode::ACCEPTED);
    let id = id_of(&r);
    assert_eq!(r.json::<Value>()["status"], "queued");
    let queued = f.app.get(&f.url(&format!("tx/messages/{id}"))).await;
    assert_eq!(queued.json::<Value>()["status"], "queued");

    f.tick().await;

    let wires = f.wires();
    assert_eq!(wires.len(), 1, "one message, once");
    let wire = &wires[0];
    assert_eq!(header(wire, "To").as_deref(), Some("sam@dest.test"));
    assert_eq!(header(wire, "Subject").as_deref(), Some("Receipt for Sam"));
    assert!(
        header(wire, "From")
            .unwrap()
            .contains("receipts@brand.test")
    );
    assert!(header(wire, "List-Unsubscribe").is_none(), "{wire}");
    assert!(header(wire, "List-Unsubscribe-Post").is_none(), "{wire}");
    assert!(
        !wire.to_ascii_lowercase().contains("/u/"),
        "an unsubscribe link in a receipt: {wire}"
    );
    assert!(
        wire.contains("Pro annual"),
        "the data is not in the body: {wire}"
    );
    assert_eq!(
        header(wire, "Feedback-ID"),
        Some(format!("tx:{}:{}:nm", f.template, f.ws))
    );
    assert!(
        header(wire, "Message-ID")
            .unwrap()
            .contains(&id.simple().to_string()),
        "the job id is not the Message-ID: {wire}"
    );

    let done = f.app.get(&f.url(&format!("tx/messages/{id}"))).await;
    let done: Value = done.json();
    assert_eq!(done["status"], "sent");
    assert!(done["finished_at"].is_string());
    let payload: Value = sqlx::query_scalar("select payload from jobs where id = $1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        payload,
        json!({"template_id": f.template}),
        "the message or its recipient is still in the jobs table"
    );
}

#[sqlx::test]
async fn a_bad_request_is_refused_before_anything_is_queued(pool: PgPool) {
    let f = fx(&pool).await;
    let url = f.url("tx/send");
    let mut b = f.body("sam@dest.test");
    b["data"] = json!({"plan": "x", "nope": "typo"});
    let r = f.app.post(&url).json(&b).await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.text().contains("data.nope"), "{}", r.text());

    let mut b = f.body("sam@dest.test");
    b["from_local_part"] = json!("not an address");
    f.app
        .post(&url)
        .json(&b)
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);

    let mut b = f.body("sam@dest.test");
    b["template_id"] = json!(Uuid::now_v7());
    let r = f.app.post(&url).json(&b).await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.text().contains("template_id"), "{}", r.text());

    let mut b = f.body("sam@dest.test");
    b["subject"] = json!("{{ no_such_field }}");
    f.app
        .post(&url)
        .json(&b)
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);

    f.app
        .post(&url)
        .json(&f.body("not-an-email"))
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);

    sqlx::query("update sending_domains set checks = '{}'::jsonb where id = $1")
        .bind(f.domain)
        .execute(&f.pool)
        .await
        .unwrap();
    let r = f.app.post(&url).json(&f.body("sam@dest.test")).await;
    r.assert_status(StatusCode::CONFLICT);
    assert!(
        r.text().contains("sending-domain-unverified"),
        "{}",
        r.text()
    );

    let queued: i64 = sqlx::query_scalar("select count(*) from jobs where kind = 'tx_send'")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(queued, 0);
}

#[sqlx::test]
async fn a_marketing_opt_out_does_not_block_a_receipt_but_every_other_block_does(pool: PgPool) {
    let f = fx(&pool).await;
    f.block("optout@dest.test", "unsubscribed_all").await;
    f.block("bounced@dest.test", "bounced").await;
    f.block("angry@dest.test", "complained").await;
    let url = f.url("tx/send");

    f.app
        .post(&url)
        .json(&f.body("optout@dest.test"))
        .await
        .assert_status(StatusCode::ACCEPTED);
    for blocked in ["bounced@dest.test", "angry@dest.test"] {
        let r = f.app.post(&url).json(&f.body(blocked)).await;
        r.assert_status(StatusCode::CONFLICT);
        assert!(r.text().contains("recipient-suppressed"), "{}", r.text());
    }

    f.tick().await;
    let wires = f.wires();
    assert_eq!(wires.len(), 1);
    assert_eq!(header(&wires[0], "To").as_deref(), Some("optout@dest.test"));
}

#[sqlx::test]
async fn a_block_that_arrives_after_queueing_stops_the_message_and_wipes_it(pool: PgPool) {
    let f = fx(&pool).await;
    let r = f
        .app
        .post(&f.url("tx/send"))
        .json(&f.body("late@dest.test"))
        .await;
    r.assert_status(StatusCode::ACCEPTED);
    let id = id_of(&r);
    f.block("late@dest.test", "complained").await;

    f.tick().await;

    assert!(f.wires().is_empty(), "mailed a blocked address");
    let s: Value = f.app.get(&f.url(&format!("tx/messages/{id}"))).await.json();
    assert_eq!(s["status"], "failed");
    assert!(s["error"].as_str().unwrap().contains("suppressed"), "{s}");
    let payload: Value = sqlx::query_scalar("select payload from jobs where id = $1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert!(
        payload.get("to").is_none() && payload.get("html").is_none(),
        "{payload}"
    );
}

#[sqlx::test]
async fn erasing_an_address_ends_and_wipes_its_waiting_message(pool: PgPool) {
    let f = fx(&pool).await;
    let r = f
        .app
        .post(&f.url("tx/send"))
        .json(&f.body("gone@dest.test"))
        .await;
    let id = id_of(&r);
    let mut conn = f.pool.acquire().await.unwrap();
    erase_address(&mut conn, &f.secrets, f.ws, "gone@dest.test")
        .await
        .unwrap();
    drop(conn);

    f.tick().await;

    assert!(f.wires().is_empty(), "mailed an erased address");
    let (failed, payload): (bool, Value) =
        sqlx::query_as("select failed_at is not null, payload from jobs where id = $1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(failed);
    assert_eq!(payload, json!({"template_id": f.template}));
}

#[sqlx::test]
async fn a_retried_request_with_the_same_key_sends_once(pool: PgPool) {
    let f = fx(&pool).await;
    let send = || async {
        f.app
            .post(&f.url("tx/send"))
            .add_header("Idempotency-Key", "order-1001")
            .json(&f.body("sam@dest.test"))
            .await
    };
    let first = send().await;
    first.assert_status(StatusCode::ACCEPTED);
    let second = send().await;
    second.assert_status(StatusCode::ACCEPTED);
    assert_eq!(id_of(&first), id_of(&second));

    f.tick().await;
    assert_eq!(f.wires().len(), 1, "mailed twice for one key");
}

#[sqlx::test]
async fn only_an_editor_or_better_may_send_and_status_is_scoped_to_the_workspace(pool: PgPool) {
    let f = fx(&pool).await;
    let viewer = api_key(&f.app, f.ws, "viewer").await;
    let editor = api_key(&f.app, f.ws, "editor").await;
    let anon = TestApp::with_config(pool.clone(), |c| *c = config()).await;

    anon.post(&f.url("tx/send"))
        .authorization_bearer(&viewer)
        .json(&f.body("sam@dest.test"))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    let r = anon
        .post(&f.url("tx/send"))
        .authorization_bearer(&editor)
        .json(&f.body("sam@dest.test"))
        .await;
    r.assert_status(StatusCode::ACCEPTED);
    let id = id_of(&r);
    anon.get(&f.url(&format!("tx/messages/{id}")))
        .authorization_bearer(&viewer)
        .await
        .assert_status_ok();
    f.app
        .get(&f.url(&format!("tx/messages/{}", Uuid::now_v7())))
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn a_bounce_upgrades_an_opt_out_so_receipts_stop_too(pool: PgPool) {
    let f = fx(&pool).await;
    f.block("both@dest.test", "unsubscribed_all").await;
    f.app
        .post(&f.url("tx/send"))
        .json(&f.body("both@dest.test"))
        .await
        .assert_status(StatusCode::ACCEPTED);

    // The address then hard-bounces: the opt-out row becomes a bounce row, not a second row.
    let mut conn = f.pool.acquire().await.unwrap();
    let written = paperwing::suppressions::record_bounces(
        &mut conn,
        &f.secrets,
        &[(f.ws, "both@dest.test", "bounced".to_owned())],
    )
    .await
    .unwrap();
    drop(conn);
    assert_eq!(written, 1);
    let reasons: Vec<String> = sqlx::query_scalar(
        "select reason from suppressions where workspace_id = $1 and lifted_at is null",
    )
    .bind(f.ws)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(reasons, ["bounced"]);

    let r = f
        .app
        .post(&f.url("tx/send"))
        .json(&f.body("both@dest.test"))
        .await;
    r.assert_status(StatusCode::CONFLICT);
}

#[sqlx::test]
async fn the_sweep_wipes_what_a_stopped_worker_left_and_ends_the_orphan(pool: PgPool) {
    let f = fx(&pool).await;
    let readable = json!({"to": "x@dest.test", "html": "<p>reset link</p>", "text": "t",
                          "template_id": f.template});
    // One that finished but kept its message, one orphaned on its last attempt, one healthy.
    let mut ids = Vec::new();
    for (completed, attempts, run_after) in [
        ("now()", 1, "now()"),
        ("null", 10, "now() - interval '1 minute'"),
        ("null", 0, "now() + interval '1 hour'"),
    ] {
        let id = Uuid::now_v7();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into jobs (id, workspace_id, kind, payload, completed_at, attempts, \
                               max_attempts, run_after) \
             values ($1, $2, 'tx_send', $3, {completed}, {attempts}, 10, {run_after})"
        )))
        .bind(id)
        .bind(f.ws)
        .bind(&readable)
        .execute(&f.pool)
        .await
        .unwrap();
        ids.push(id);
    }

    f.tick().await;

    let row = |id: Uuid| {
        let pool = f.pool.clone();
        async move {
            sqlx::query_as::<_, (Value, bool, bool)>(
                "select payload, completed_at is not null, failed_at is not null \
                   from jobs where id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let wiped = json!({"template_id": f.template});
    let (p, done, failed) = row(ids[0]).await;
    assert_eq!((p, done, failed), (wiped.clone(), true, false));
    let (p, done, failed) = row(ids[1]).await;
    assert_eq!((p, done, failed), (wiped, false, true));
    // The healthy one is still waiting, message intact (it is not due yet).
    let (p, done, failed) = row(ids[2]).await;
    assert!(p.get("html").is_some() && !done && !failed);
    assert!(f.wires().is_empty(), "the sweep sent something");
}

#[sqlx::test]
async fn erasure_wipes_a_finished_message_that_was_not_swept(pool: PgPool) {
    let f = fx(&pool).await;
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into jobs (id, workspace_id, kind, payload, completed_at) \
         values ($1, $2, 'tx_send', $3, now())",
    )
    .bind(id)
    .bind(f.ws)
    .bind(json!({"to": "gone@dest.test", "html": "secret", "template_id": f.template}))
    .execute(&f.pool)
    .await
    .unwrap();
    let mut conn = f.pool.acquire().await.unwrap();
    erase_address(&mut conn, &f.secrets, f.ws, "gone@dest.test")
        .await
        .unwrap();
    drop(conn);
    let (p, done, failed): (Value, bool, bool) = sqlx::query_as(
        "select payload, completed_at is not null, failed_at is not null from jobs where id = $1",
    )
    .bind(id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(p, json!({"template_id": f.template}));
    assert!(done && !failed, "a sent message must stay sent");
}
