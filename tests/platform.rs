// SPDX-License-Identifier: AGPL-3.0-only

//! M5a: the API platform. Idempotency keys, the bulk endpoints, per-key rate limit headers, and
//! outgoing webhooks from the endpoint API to a signed delivery.

mod common;

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use common::{PW, TestApp, add_member, api_key, create_user, create_workspace};
use paperwing::{webhooks, workspaces::roles::Role};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

struct Fx {
    pool: PgPool,
    owner: TestApp,
    viewer: TestApp,
    ws: Uuid,
}

async fn fx(pool: &PgPool) -> Fx {
    let owner_id = create_user(pool, "owner@example.com", PW, false).await;
    let ws = create_workspace(pool, owner_id, "acme").await;
    let viewer_id = create_user(pool, "viewer@example.com", PW, false).await;
    add_member(pool, ws, viewer_id, Role::Viewer).await;
    let mut owner = TestApp::new(pool.clone()).await;
    owner.login("owner@example.com", PW).await;
    let mut viewer = TestApp::new(pool.clone()).await;
    viewer.login("viewer@example.com", PW).await;
    Fx {
        pool: pool.clone(),
        owner,
        viewer,
        ws,
    }
}

impl Fx {
    fn url(&self, path: &str) -> String {
        format!("/api/v1/workspaces/{}/{path}", self.ws)
    }

    async fn contacts(&self) -> i64 {
        sqlx::query_scalar("select count(*) from contacts where workspace_id = $1")
            .bind(self.ws)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

// ---- idempotency -----------------------------------------------------------------------------

#[sqlx::test]
async fn a_repeated_key_gets_the_first_answer_and_runs_once(pool: PgPool) {
    let f = fx(&pool).await;
    let body = json!({"contacts": [{"email": "a@example.com"}]});
    let first = f
        .owner
        .post(&f.url("contacts:batchUpsert"))
        .add_header("idempotency-key", "k1")
        .json(&body)
        .await;
    first.assert_status_ok();
    assert_eq!(first.json::<Value>()["created"], 1);
    assert!(first.headers().get("idempotency-replayed").is_none());

    let again = f
        .owner
        .post(&f.url("contacts:batchUpsert"))
        .add_header("idempotency-key", "k1")
        .json(&body)
        .await;
    again.assert_status_ok();
    assert_eq!(again.headers()["idempotency-replayed"], "true");
    // The first answer, not a fresh "updated".
    assert_eq!(again.json::<Value>(), first.json::<Value>());
    assert_eq!(f.contacts().await, 1);
}

#[sqlx::test]
async fn the_same_key_on_a_different_request_is_refused(pool: PgPool) {
    let f = fx(&pool).await;
    f.owner
        .post(&f.url("contacts:batchUpsert"))
        .add_header("idempotency-key", "k1")
        .json(&json!({"contacts": [{"email": "a@example.com"}]}))
        .await
        .assert_status_ok();
    let r = f
        .owner
        .post(&f.url("contacts:batchUpsert"))
        .add_header("idempotency-key", "k1")
        .json(&json!({"contacts": [{"email": "b@example.com"}]}))
        .await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        r.json::<Value>()["type"],
        "urn:nm:problem:idempotency-key-reused"
    );
    assert_eq!(f.contacts().await, 1);
}

#[sqlx::test]
async fn a_refused_request_does_not_keep_its_key(pool: PgPool) {
    let f = fx(&pool).await;
    // Refused: a viewer may not upsert. The key must stay free for the real attempt.
    f.viewer
        .post(&f.url("contacts:batchUpsert"))
        .add_header("idempotency-key", "k1")
        .json(&json!({"contacts": [{"email": "a@example.com"}]}))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    let left: i64 = sqlx::query_scalar("select count(*) from idempotency_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[sqlx::test]
async fn one_callers_key_is_not_another_callers(pool: PgPool) {
    let f = fx(&pool).await;
    let key = api_key(&f.owner, f.ws, "editor").await;
    let anon = TestApp::new(pool.clone()).await;
    let body = json!({"contacts": [{"email": "a@example.com"}]});
    f.owner
        .post(&f.url("contacts:batchUpsert"))
        .add_header("idempotency-key", "shared")
        .json(&body)
        .await
        .assert_status_ok();
    // The same key from a different credential runs on its own: it is `updated`, not a replay.
    let r = anon
        .post(&f.url("contacts:batchUpsert"))
        .add_header("authorization", format!("Bearer {key}"))
        .add_header("idempotency-key", "shared")
        .json(&body)
        .await;
    r.assert_status_ok();
    assert!(r.headers().get("idempotency-replayed").is_none());
    assert_eq!(r.json::<Value>()["updated"], 1);
}

#[sqlx::test]
async fn a_bad_key_is_a_validation_error(pool: PgPool) {
    let f = fx(&pool).await;
    let r = f
        .owner
        .post(&f.url("contacts:batchUpsert"))
        .add_header("idempotency-key", "has a space")
        .json(&json!({"contacts": [{"email": "a@example.com"}]}))
        .await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.contacts().await, 0);
}

// ---- bulk ------------------------------------------------------------------------------------

#[sqlx::test]
async fn the_upsert_creates_updates_and_says_which_item_failed(pool: PgPool) {
    let f = fx(&pool).await;
    f.owner
        .post(&f.url("contacts"))
        .json(&json!({"email": "old@example.com", "first_name": "Old", "last_name": "Name"}))
        .await
        .assert_status(StatusCode::CREATED);
    let r = f
        .owner
        .post(&f.url("contacts:batchUpsert"))
        .json(&json!({"contacts": [
            {"email": "new@example.com", "first_name": "New"},
            {"email": "  OLD@example.com ", "first_name": "Changed"},
            {"email": "not-an-address"},
            {"email": "new@example.com", "last_name": "Second"},
        ]}))
        .await;
    r.assert_status_ok();
    let v = r.json::<Value>();
    assert_eq!(
        (
            v["created"].as_i64(),
            v["updated"].as_i64(),
            v["failed"].as_i64()
        ),
        (Some(1), Some(2), Some(1))
    );
    let status: Vec<&str> = v["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert_eq!(status, ["created", "updated", "error", "updated"]);
    assert_eq!(v["results"][2]["errors"][0]["field"], "email");
    // A field left out is kept, a field sent is changed.
    let (first, last): (String, String) = sqlx::query_as(
        "select first_name, last_name from contacts where email = 'old@example.com'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((first.as_str(), last.as_str()), ("Changed", "Name"));
    let (first, last): (String, String) = sqlx::query_as(
        "select first_name, last_name from contacts where email = 'new@example.com'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((first.as_str(), last.as_str()), ("New", "Second"));
}

#[sqlx::test]
async fn the_upsert_never_subscribes_anyone_and_refuses_an_erased_address(pool: PgPool) {
    let f = fx(&pool).await;
    let list = f
        .owner
        .post(&f.url("lists"))
        .json(&json!({"name": "news", "double_optin": false}))
        .await
        .json::<Value>()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = f
        .owner
        .post(&f.url("contacts:batchUpsert"))
        .json(&json!({"contacts": [{"email": "gone@example.com"}]}))
        .await;
    let id = r.json::<Value>()["results"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let members: i64 = sqlx::query_scalar("select count(*) from list_memberships")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(members, 0, "{list}");
    f.owner
        .post(&f.url(&format!("contacts/{id}/erase")))
        .json(&json!({}))
        .await
        .assert_status_success();
    let r = f
        .owner
        .post(&f.url("contacts:batchUpsert"))
        .json(&json!({"contacts": [{"email": "gone@example.com"}]}))
        .await;
    r.assert_status_ok();
    let v = r.json::<Value>();
    assert_eq!(v["failed"], 1);
    assert_eq!(v["results"][0]["errors"][0]["message"], "address-erased");
    assert_eq!(f.contacts().await, 0);
}

#[sqlx::test]
async fn a_batch_has_a_size_and_a_viewer_cannot_send_one(pool: PgPool) {
    let f = fx(&pool).await;
    for body in [json!({"contacts": []}), json!({"events": []})] {
        let path = if body.get("contacts").is_some() {
            "contacts:batchUpsert"
        } else {
            "events:batch"
        };
        let r = f.owner.post(&f.url(path)).json(&body).await;
        r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(r.json::<Value>()["type"], "urn:nm:problem:batch-size");
    }
    f.viewer
        .post(&f.url("contacts:batchUpsert"))
        .json(&json!({"contacts": [{"email": "a@example.com"}]}))
        .await
        .assert_status(StatusCode::FORBIDDEN);
}

#[sqlx::test]
async fn events_are_recorded_per_item_by_id_or_address(pool: PgPool) {
    let f = fx(&pool).await;
    let id = f
        .owner
        .post(&f.url("contacts"))
        .json(&json!({"email": "a@example.com"}))
        .await
        .json::<Value>()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = f
        .owner
        .post(&f.url("events:batch"))
        .json(&json!({"events": [
            {"name": "purchased", "contact_id": id},
            {"name": "purchased", "email": "A@example.com"},
            {"name": "purchased", "email": "nobody@example.com"},
            {"name": "Bad Name", "email": "a@example.com"},
            {"name": "purchased"},
        ]}))
        .await;
    r.assert_status_ok();
    let v = r.json::<Value>();
    assert_eq!(
        (v["recorded"].as_i64(), v["failed"].as_i64()),
        (Some(2), Some(3))
    );
    let n: i64 = sqlx::query_scalar("select count(*) from flow_events where name = 'purchased'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 2);
}

// ---- rate limit ------------------------------------------------------------------------------

#[sqlx::test]
async fn an_api_key_sees_its_quota_and_a_session_does_not(pool: PgPool) {
    let f = fx(&pool).await;
    let key = api_key(&f.owner, f.ws, "viewer").await;
    let anon = TestApp::new(pool.clone()).await;
    let call = async || {
        anon.get(&f.url("webhook-event-types"))
            .add_header("authorization", format!("Bearer {key}"))
            .await
    };
    let a = call().await;
    a.assert_status_ok();
    assert_eq!(a.headers()["ratelimit-limit"], "600");
    let left_a: u32 = a.headers()["ratelimit-remaining"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let b = call().await;
    let left_b: u32 = b.headers()["ratelimit-remaining"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(left_b, left_a - 1);
    let session = f.owner.get(&f.url("webhook-event-types")).await;
    assert!(session.headers().get("ratelimit-limit").is_none());
}

// ---- webhook endpoints -----------------------------------------------------------------------

#[sqlx::test]
async fn an_endpoint_shows_its_secret_once_and_only_to_an_admin(pool: PgPool) {
    let f = fx(&pool).await;
    let r = f
        .owner
        .post(&f.url("webhooks"))
        .json(&json!({"url": "http://127.0.0.1:9/hook", "events": ["contact.created"]}))
        .await;
    r.assert_status(StatusCode::CREATED);
    let v = r.json::<Value>();
    assert!(v["secret"].as_str().unwrap().starts_with("whsec_"));
    let id = v["endpoint"]["id"].as_str().unwrap();
    let listed = f.owner.get(&f.url("webhooks")).await.text();
    assert!(
        !listed.contains("whsec_"),
        "the list must not carry a secret"
    );
    assert!(!listed.contains("secret"));
    f.viewer
        .get(&f.url("webhooks"))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    let rotated = f
        .owner
        .post(&f.url(&format!("webhooks/{id}/rotate-secret")))
        .await;
    rotated.assert_status_ok();
    assert_ne!(rotated.json::<Value>()["secret"], v["secret"]);
    f.owner
        .delete(&f.url(&format!("webhooks/{id}")))
        .await
        .assert_status(StatusCode::NO_CONTENT);
}

#[sqlx::test]
async fn a_private_url_or_an_unknown_event_is_refused_unless_allowed(pool: PgPool) {
    let f = fx(&pool).await;
    // The test config allows private targets; an instance that does not must refuse them.
    let mut strict = TestApp::with_config(pool.clone(), |c| c.webhook_allow_private = false).await;
    strict.login("owner@example.com", PW).await;
    for url in [
        "http://example.com/hook",
        "https://127.0.0.1/hook",
        "https://localhost/hook",
        "https://169.254.169.254/latest",
        "https://10.1.2.3/x",
    ] {
        let r = strict
            .post(&f.url("webhooks"))
            .json(&json!({ "url": url }))
            .await;
        r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    }
    strict
        .post(&f.url("webhooks"))
        .json(&json!({"url": "https://example.com/hook"}))
        .await
        .assert_status(StatusCode::CREATED);
    f.owner
        .post(&f.url("webhooks"))
        .json(&json!({"url": "https://example.com/hook", "events": ["nope"]}))
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
}

// ---- delivery --------------------------------------------------------------------------------

type Seen = Arc<Mutex<Vec<(HeaderMap, Vec<u8>)>>>;

#[derive(Clone)]
struct Receiver {
    seen: Seen,
    status: Arc<Mutex<StatusCode>>,
}

async fn receive(State(r): State<Receiver>, headers: HeaderMap, body: Bytes) -> StatusCode {
    r.seen.lock().unwrap().push((headers, body.to_vec()));
    *r.status.lock().unwrap()
}

/// A receiver on a free loopback port. Returns its URL and what it has seen.
async fn receiver(status: StatusCode) -> (String, Receiver) {
    let r = Receiver {
        seen: Seen::default(),
        status: Arc::new(Mutex::new(status)),
    };
    let app = Router::new()
        .route("/hook", post(receive))
        .with_state(r.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, r)
}

async fn endpoint(f: &Fx, url: &str, events: Value) -> (String, String) {
    let r = f
        .owner
        .post(&f.url("webhooks"))
        .json(&json!({"url": url, "events": events}))
        .await;
    r.assert_status(StatusCode::CREATED);
    let v = r.json::<Value>();
    (
        v["endpoint"]["id"].as_str().unwrap().to_owned(),
        v["secret"].as_str().unwrap().to_owned(),
    )
}

async fn pass(f: &Fx, allow_private: bool) -> usize {
    let secrets = Arc::clone(&TestApp::new(f.pool.clone()).await.state.secrets);
    webhooks::pass(&f.pool, &secrets, allow_private)
        .await
        .unwrap()
}

#[sqlx::test]
async fn an_event_is_delivered_signed_once_and_only_to_those_listening(pool: PgPool) {
    let f = fx(&pool).await;
    let (url, got) = receiver(StatusCode::OK).await;
    let (other_url, other) = receiver(StatusCode::OK).await;
    let (_, secret) = endpoint(&f, &url, json!(["contact.created"])).await;
    endpoint(&f, &other_url, json!(["message.bounced"])).await;

    f.owner
        .post(&f.url("contacts"))
        .json(&json!({"email": "a@example.com"}))
        .await
        .assert_status(StatusCode::CREATED);
    assert_eq!(pass(&f, true).await, 1);

    assert!(other.seen.lock().unwrap().is_empty());
    let seen = got.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let (headers, body) = &seen[0];
    let id = headers["webhook-id"].to_str().unwrap();
    let ts: i64 = headers["webhook-timestamp"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        headers["webhook-signature"].to_str().unwrap(),
        webhooks::sign(&secret, id, ts, body)
    );
    let v: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(v["type"], "contact.created");
    assert_eq!(v["workspace_id"], f.ws.to_string());
    assert_eq!(
        format!(
            "msg_{}",
            v["id"].as_str().unwrap().trim_start_matches("msg_")
        ),
        id
    );
    let state: String = sqlx::query_scalar(
        "select state from webhook_deliveries where event_type = 'contact.created'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "delivered");
    // Nothing left to do.
    assert_eq!(pass(&f, true).await, 0);
}

#[sqlx::test]
async fn a_failing_endpoint_is_retried_later_and_a_replay_sends_it_again(pool: PgPool) {
    let f = fx(&pool).await;
    let (url, got) = receiver(StatusCode::INTERNAL_SERVER_ERROR).await;
    let (id, _) = endpoint(&f, &url, json!([])).await;
    f.owner
        .post(&f.url(&format!("webhooks/{id}/test")))
        .await
        .assert_status(StatusCode::ACCEPTED);
    assert_eq!(pass(&f, true).await, 1);
    let (state, attempts, status, due_later): (String, i32, Option<i32>, bool) = sqlx::query_as(
        "select state, attempts, last_status, next_attempt_at > now() + interval '20 seconds'
           from webhook_deliveries",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (state.as_str(), attempts, status, due_later),
        ("pending", 1, Some(500), true)
    );
    // Backed off, so the next pass finds nothing due.
    assert_eq!(pass(&f, true).await, 0);

    // The endpoint recovers; a replay goes out at once and keeps the event id.
    *got.status.lock().unwrap() = StatusCode::OK;
    let delivery: Uuid = sqlx::query_scalar("select id from webhook_deliveries")
        .fetch_one(&pool)
        .await
        .unwrap();
    // A delivery still waiting its turn cannot be replayed; one that gave up can.
    f.owner
        .post(&f.url(&format!("webhook-deliveries/{delivery}/replay")))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    sqlx::query("update webhook_deliveries set state = 'failed'")
        .execute(&pool)
        .await
        .unwrap();
    f.owner
        .post(&f.url(&format!("webhook-deliveries/{delivery}/replay")))
        .await
        .assert_status(StatusCode::ACCEPTED);
    assert_eq!(pass(&f, true).await, 1);
    let ids: Vec<String> = got
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|(h, _)| h["webhook-id"].to_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], ids[1]);
    let log = f
        .owner
        .get(&f.url(&format!("webhooks/{id}/deliveries?state=delivered")))
        .await;
    log.assert_status_ok();
    assert_eq!(log.json::<Value>()["items"].as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn delivery_refuses_a_private_address_unless_allowed(pool: PgPool) {
    let f = fx(&pool).await;
    let (url, got) = receiver(StatusCode::OK).await;
    let (id, _) = endpoint(&f, &url, json!([])).await;
    f.owner
        .post(&f.url(&format!("webhooks/{id}/test")))
        .await
        .assert_status(StatusCode::ACCEPTED);
    // Loopback is private, and the instance does not allow private targets.
    assert_eq!(pass(&f, false).await, 1);
    assert!(got.seen.lock().unwrap().is_empty());
    let (state, error): (String, Option<String>) =
        sqlx::query_as("select state, last_error from webhook_deliveries")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state, "pending");
    assert!(error.unwrap().contains("private"));
}

#[sqlx::test]
async fn a_delivery_past_its_window_is_failed_and_a_switched_off_endpoint_gets_nothing(
    pool: PgPool,
) {
    let f = fx(&pool).await;
    let (url, got) = receiver(StatusCode::INTERNAL_SERVER_ERROR).await;
    let (id, _) = endpoint(&f, &url, json!([])).await;
    f.owner
        .post(&f.url(&format!("webhooks/{id}/test")))
        .await
        .assert_status(StatusCode::ACCEPTED);
    sqlx::query("update webhook_deliveries set expires_at = now() - interval '1 minute'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(pass(&f, true).await, 1);
    let state: String = sqlx::query_scalar("select state from webhook_deliveries")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "failed");
    assert_eq!(got.seen.lock().unwrap().len(), 1);

    // Off: nothing new is queued for it.
    f.owner
        .patch(&f.url(&format!("webhooks/{id}")))
        .json(&json!({"enabled": false}))
        .await
        .assert_status_ok();
    f.owner
        .post(&f.url("contacts"))
        .json(&json!({"email": "b@example.com"}))
        .await
        .assert_status(StatusCode::CREATED);
    let queued: i64 = sqlx::query_scalar(
        "select count(*) from webhook_deliveries where event_type = 'contact.created'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(queued, 0);
}

#[sqlx::test]
async fn secrets_and_erased_people_are_not_kept_for_replay(pool: PgPool) {
    let f = fx(&pool).await;
    // A route that answers with a secret is never stored.
    f.owner
        .post(&f.url("api-keys"))
        .add_header("idempotency-key", "k-secret")
        .json(&json!({"name": "ci", "role": "viewer"}))
        .await
        .assert_status(StatusCode::CREATED);
    let kept: i64 = sqlx::query_scalar("select count(*) from idempotency_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(kept, 0);

    // An invitation answers with the link that carries its bearer token.
    f.owner
        .post(&f.url("invites"))
        .add_header("idempotency-key", "k-invite")
        .json(&json!({"email": "new@example.com", "role": "viewer"}))
        .await
        .assert_status(StatusCode::CREATED);
    let kept: i64 = sqlx::query_scalar("select count(*) from idempotency_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(kept, 0, "an invite link must not be stored");

    // A stored answer that names a person goes when the person is erased.
    let r = f
        .owner
        .post(&f.url("contacts:batchUpsert"))
        .add_header("idempotency-key", "k-people")
        .json(&json!({"contacts": [{"email": "gone@example.com"}]}))
        .await;
    let id = r.json::<Value>()["results"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.owner
        .post(&f.url(&format!("contacts/{id}/erase")))
        .json(&json!({}))
        .await
        .assert_status_success();
    let kept: i64 = sqlx::query_scalar("select count(*) from idempotency_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(kept, 0);
}

#[sqlx::test]
async fn a_revoked_key_gets_no_replay(pool: PgPool) {
    let f = fx(&pool).await;
    let made = f
        .owner
        .post(&f.url("api-keys"))
        .json(&json!({"name": "ci", "role": "editor"}))
        .await
        .json::<Value>();
    let (key, key_id) = (
        made["key"].as_str().unwrap().to_owned(),
        made["id"].as_str().unwrap().to_owned(),
    );
    let anon = TestApp::new(pool.clone()).await;
    let body = json!({"contacts": [{"email": "a@example.com"}]});
    let send = async || {
        anon.post(&f.url("contacts:batchUpsert"))
            .add_header("authorization", format!("Bearer {key}"))
            .add_header("idempotency-key", "k1")
            .json(&body)
            .await
    };
    send().await.assert_status_ok();
    f.owner
        .delete(&f.url(&format!("api-keys/{key_id}")))
        .await
        .assert_status_success();
    send().await.assert_status(StatusCode::UNAUTHORIZED);
}
