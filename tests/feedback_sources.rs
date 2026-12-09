// SPDX-License-Identifier: AGPL-3.0-only

//! The feedback-source API (spec M3a §4.8): Admin only, a write-only private key that reaches no
//! response, no audit row and no error, another workspace's source a 404, and a connection check
//! that proves the credentials and changes nothing.

mod common;
#[path = "support/fake_oci.rs"]
mod fake_oci;

use axum::http::StatusCode;
use common::{PW, TestApp, add_member, create_user, create_workspace};
use fake_oci::*;
use paperwing::workspaces::roles::Role;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// A line from the middle of the key: nothing else in a response could contain it by accident.
fn key_fragment() -> String {
    KEY_PEM.lines().nth(5).unwrap().trim().to_owned()
}

struct Tenant {
    id: Uuid,
    admin: TestApp,
    editor: TestApp,
    viewer: TestApp,
}

async fn tenant(pool: &PgPool, slug: &str) -> Tenant {
    let owner = create_user(pool, &format!("owner-{slug}@example.com"), PW, false).await;
    let id = create_workspace(pool, owner, slug).await;
    let member = |role: Role| {
        let email = format!("{role:?}-{slug}@example.com").to_lowercase();
        async move {
            let user = create_user(pool, &email, PW, false).await;
            add_member(pool, id, user, role).await;
            let mut app = TestApp::new(pool.clone()).await;
            app.login(&email, PW).await;
            app
        }
    };
    Tenant {
        id,
        admin: member(Role::Admin).await,
        editor: member(Role::Editor).await,
        viewer: member(Role::Viewer).await,
    }
}

fn sources(ws: Uuid) -> String {
    format!("/api/v1/workspaces/{ws}/feedback-sources")
}

fn source(ws: Uuid, id: Uuid) -> String {
    format!("/api/v1/workspaces/{ws}/feedback-sources/{id}")
}

fn body(name: &str, endpoint: Option<&str>) -> Value {
    json!({
        "name": name, "region": "us-ashburn-1", "tenancy_ocid": TENANCY, "user_ocid": USER,
        "compartment_ocid": COMPARTMENT, "fingerprint": FINGERPRINT, "private_key": KEY_PEM,
        "endpoint": endpoint,
    })
}

async fn add(t: &Tenant, name: &str, endpoint: Option<&str>) -> Uuid {
    let r = t
        .admin
        .post(&sources(t.id))
        .json(&body(name, endpoint))
        .await;
    r.assert_status(StatusCode::CREATED);
    r.json::<Value>()["id"].as_str().unwrap().parse().unwrap()
}

#[sqlx::test]
async fn only_an_admin_may_touch_a_feedback_source(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let id = add(&t, "oci", None).await;
    for who in [&t.editor, &t.viewer] {
        who.get(&sources(t.id))
            .await
            .assert_status(StatusCode::FORBIDDEN);
        who.get(&source(t.id, id))
            .await
            .assert_status(StatusCode::FORBIDDEN);
        who.post(&sources(t.id))
            .json(&body("x", None))
            .await
            .assert_status(StatusCode::FORBIDDEN);
        who.patch(&source(t.id, id))
            .json(&json!({"enabled": false}))
            .await
            .assert_status(StatusCode::FORBIDDEN);
        who.delete(&source(t.id, id))
            .await
            .assert_status(StatusCode::FORBIDDEN);
        who.post(&format!("{}/check", source(t.id, id)))
            .await
            .assert_status(StatusCode::FORBIDDEN);
    }
    t.admin.get(&sources(t.id)).await.assert_status_ok();
}

#[sqlx::test]
async fn the_key_is_stored_encrypted_and_reaches_no_response_no_audit_row_and_no_error(
    pool: PgPool,
) {
    let t = tenant(&pool, "a").await;
    let frag = key_fragment();
    let created = t.admin.post(&sources(t.id)).json(&body("oci", None)).await;
    created.assert_status(StatusCode::CREATED);
    let v: Value = created.json();
    assert_eq!(v["has_private_key"], true);
    assert!(v.get("private_key").is_none());
    let id: Uuid = v["id"].as_str().unwrap().parse().unwrap();

    let mut seen = vec![created.text()];
    seen.push(t.admin.get(&source(t.id, id)).await.text());
    seen.push(t.admin.get(&sources(t.id)).await.text());
    // A refused key and a duplicate name: errors must not echo it either.
    let mut bad = body("oci", None);
    seen.push(t.admin.post(&sources(t.id)).json(&bad).await.text());
    bad["name"] = json!("other");
    bad["private_key"] = json!(include_str!("fixtures/dkim/not-rsa-ec.pem"));
    let refused = t.admin.post(&sources(t.id)).json(&bad).await;
    refused.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    seen.push(refused.text());
    for s in &seen {
        assert!(
            !s.contains(&frag) && !s.contains("-----BEGIN"),
            "the key leaked: {s}"
        );
    }
    assert!(refused.text().contains("private_key"));

    // At rest: a blob that is not the PEM, which decrypts to it.
    let blob: Vec<u8> =
        sqlx::query_scalar("select private_key_encrypted from feedback_sources where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!String::from_utf8_lossy(&blob).contains(&frag));
    let plain = t.admin.state.secrets.decrypt(&blob).unwrap();
    assert_eq!(String::from_utf8(plain).unwrap().trim(), KEY_PEM.trim());

    // Nor in the audit log.
    let whole: Vec<String> = sqlx::query_scalar("select a::text from audit_log a")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(whole.iter().all(|r| !r.contains(&frag)));
}

#[sqlx::test]
async fn a_bad_field_is_a_field_error_and_the_endpoint_may_only_be_this_machine(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    for (field, value) in [
        ("tenancy_ocid", json!("not-an-ocid")),
        ("user_ocid", json!("")),
        ("fingerprint", json!("aa:bb")),
        ("region", json!("us-ashburn-1/../evil")),
        ("name", json!("  ")),
        ("endpoint", json!("https://169.254.169.254")),
        ("endpoint", json!("http://internal.svc:8080")),
        ("endpoint", json!("ftp://localhost")),
    ] {
        let mut b = body("oci", None);
        b[field] = value.clone();
        let r = t.admin.post(&sources(t.id)).json(&b).await;
        r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
        assert!(r.text().contains(field), "{field}={value}: {}", r.text());
    }
    // Loopback is fine, and an unknown field is refused.
    let mut b = body("oci", Some("http://127.0.0.1:9999"));
    t.admin
        .post(&sources(t.id))
        .json(&b)
        .await
        .assert_status(StatusCode::CREATED);
    b["name"] = json!("two");
    b["bogus"] = json!(1);
    t.admin
        .post(&sources(t.id))
        .json(&b)
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test]
async fn names_are_unique_per_workspace_and_a_relay_must_be_the_workspaces_own(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let other = tenant(&pool, "b").await;
    add(&t, "oci", None).await;
    t.admin
        .post(&sources(t.id))
        .json(&body("oci", None))
        .await
        .assert_status(StatusCode::CONFLICT);
    // The same name in another workspace is fine.
    add(&other, "oci", None).await;

    let relay = Uuid::now_v7();
    sqlx::query(
        "insert into relays (id, workspace_id, name, host, port, security, rate_limit_per_minute) \
         values ($1, $2, 'r', 'h', 587, 'starttls', 60)",
    )
    .bind(relay)
    .bind(other.id)
    .execute(&pool)
    .await
    .unwrap();
    let mut b = body("tied", None);
    b["relay_id"] = json!(relay);
    let r = t.admin.post(&sources(t.id)).json(&b).await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.text().contains("relay_id"));
    // Its own workspace's relay is accepted.
    let mine = Uuid::now_v7();
    sqlx::query(
        "insert into relays (id, workspace_id, name, host, port, security, rate_limit_per_minute) \
         values ($1, $2, 'r', 'h', 587, 'starttls', 60)",
    )
    .bind(mine)
    .bind(t.id)
    .execute(&pool)
    .await
    .unwrap();
    b["relay_id"] = json!(mine);
    t.admin
        .post(&sources(t.id))
        .json(&b)
        .await
        .assert_status(StatusCode::CREATED);
}

#[sqlx::test]
async fn patch_keeps_replaces_but_never_clears_the_key_and_a_new_credential_forgets_the_old_failure(
    pool: PgPool,
) {
    let t = tenant(&pool, "a").await;
    let id = add(&t, "oci", None).await;
    let blob = |pool: PgPool| async move {
        sqlx::query_scalar::<_, Vec<u8>>("select private_key_encrypted from feedback_sources")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let before = blob(pool.clone()).await;
    sqlx::query("update feedback_sources set last_error = 'boom', consecutive_failures = 4")
        .execute(&pool)
        .await
        .unwrap();

    // A change that is not a credential keeps both the key and the failure.
    let r = t
        .admin
        .patch(&source(t.id, id))
        .json(&json!({"name": "renamed", "enabled": false}))
        .await;
    r.assert_status_ok();
    assert_eq!(r.json::<Value>()["name"], "renamed");
    assert_eq!(blob(pool.clone()).await, before);
    assert_eq!(r.json::<Value>()["last_error"], "boom");

    // null cannot clear the key.
    t.admin
        .patch(&source(t.id, id))
        .json(&json!({"private_key": null}))
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(blob(pool.clone()).await, before);

    // A replacement does, and starts afresh.
    let other = include_str!("fixtures/dkim/other-2048-pkcs8.pem");
    let r = t
        .admin
        .patch(&source(t.id, id))
        .json(&json!({"private_key": other}))
        .await;
    r.assert_status_ok();
    assert!(!r.text().contains("PRIVATE KEY"));
    assert_ne!(blob(pool.clone()).await, before);
    let v: Value = r.json();
    assert!(v["last_error"].is_null());
    assert_eq!(v["consecutive_failures"], 0);

    // A malformed replacement changes nothing.
    let now = blob(pool.clone()).await;
    t.admin
        .patch(&source(t.id, id))
        .json(&json!({"private_key": "nonsense"}))
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(blob(pool.clone()).await, now);

    // The relay link and the endpoint clear with null.
    let r = t
        .admin
        .patch(&source(t.id, id))
        .json(&json!({"relay_id": null, "endpoint": null}))
        .await;
    r.assert_status_ok();
}

#[sqlx::test]
async fn another_workspaces_source_is_a_404_on_every_route(pool: PgPool) {
    let a = tenant(&pool, "a").await;
    let b = tenant(&pool, "b").await;
    let theirs = add(&b, "oci", None).await;
    a.admin
        .get(&source(a.id, theirs))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    a.admin
        .patch(&source(a.id, theirs))
        .json(&json!({"enabled": false}))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    a.admin
        .delete(&source(a.id, theirs))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    a.admin
        .post(&format!("{}/check", source(a.id, theirs)))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    // And through the other workspace's path, the member is a stranger.
    a.admin
        .get(&source(b.id, theirs))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    let still: i64 = sqlx::query_scalar("select count(*) from feedback_sources")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(still, 1);
    let list: Value = a.admin.get(&sources(a.id)).await.json();
    assert!(list["data"].as_array().unwrap().is_empty());
}

#[sqlx::test]
async fn check_proves_the_credentials_counts_what_it_sees_and_changes_nothing(pool: PgPool) {
    let fake = FakeOci::start().await;
    let t = tenant(&pool, "a").await;
    let id = add(&t, "oci", Some(&fake.url())).await;
    let at = chrono::Utc::now() - chrono::Duration::minutes(10);
    fake.set_logs(vec![complaint("c1", at, "mad@x.test", "<m@d.test>")]);
    fake.set_list(vec![list_entry("l@x.test", "MANUAL", at)]);
    let state = |pool: PgPool| async move {
        sqlx::query_as::<
            _,
            (
                Option<chrono::DateTime<chrono::Utc>>,
                Option<chrono::DateTime<chrono::Utc>>,
                Option<String>,
                i32,
                i64,
                i64,
            ),
        >(
            "select logs_cursor, last_polled_at, last_error, consecutive_failures, \
             (select count(*) from feedback_events), (select count(*) from suppressions) \
             from feedback_sources",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let before = state(pool.clone()).await;
    let r = t.admin.post(&format!("{}/check", source(t.id, id))).await;
    r.assert_status_ok();
    let v: Value = r.json();
    assert_eq!(
        (
            v["ok"].clone(),
            v["log_records"].clone(),
            v["list_entries"].clone()
        ),
        (json!(true), json!(1), json!(1))
    );
    assert_eq!(
        state(pool.clone()).await,
        before,
        "a check reads and records nothing"
    );
    assert_eq!(fake.bad_signatures(), 0);
}

#[sqlx::test]
async fn a_failed_check_is_an_answer_with_no_key_in_it(pool: PgPool) {
    let fake = FakeOci::start().await;
    let t = tenant(&pool, "a").await;
    let id = add(&t, "oci", Some(&fake.url())).await;
    // OCI does not know this key.
    let other = include_str!("fixtures/dkim/other-2048-pkcs8.pem");
    t.admin
        .patch(&source(t.id, id))
        .json(&json!({"private_key": other}))
        .await
        .assert_status_ok();
    let r = t.admin.post(&format!("{}/check", source(t.id, id))).await;
    r.assert_status_ok();
    let v: Value = r.json();
    assert_eq!(v["ok"], false);
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("refused the credentials")
    );
    assert!(!r.text().contains("PRIVATE KEY") && !r.text().contains(&key_fragment()));

    // A source with no key at all.
    sqlx::query("update feedback_sources set private_key_encrypted = null")
        .execute(&pool)
        .await
        .unwrap();
    let v: Value = t
        .admin
        .post(&format!("{}/check", source(t.id, id)))
        .await
        .json();
    assert_eq!(v["ok"], false);
}

#[sqlx::test]
async fn audit_rows_name_the_change_and_never_the_key(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let id = add(&t, "oci", None).await;
    t.admin
        .patch(&source(t.id, id))
        .json(&json!({"name": "two"}))
        .await
        .assert_status_ok();
    let other = include_str!("fixtures/dkim/other-2048-pkcs8.pem");
    t.admin
        .patch(&source(t.id, id))
        .json(&json!({"private_key": other}))
        .await
        .assert_status_ok();
    t.admin
        .delete(&source(t.id, id))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    let rows: Vec<(String, String)> = sqlx::query_as(
        "select action, metadata::text from audit_log where action like 'feedback_source.%' order by id",
    ).fetch_all(&pool).await.unwrap();
    let actions: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        actions,
        [
            "feedback_source.created",
            "feedback_source.updated",
            "feedback_source.updated",
            "feedback_source.credentials_replaced",
            "feedback_source.deleted",
        ]
    );
    let whole = rows.iter().map(|r| r.1.as_str()).collect::<String>();
    assert!(!whole.contains("PRIVATE") && !whole.contains(&key_fragment()));
    // The update that replaced the key says that it did, by name.
    assert!(rows[2].1.contains("private_key"));
}

#[sqlx::test]
async fn deleting_a_source_leaves_what_it_applied(pool: PgPool) {
    let t = tenant(&pool, "a").await;
    let id = add(&t, "oci", None).await;
    sqlx::query(
        "insert into feedback_events (id, workspace_id, source_id, external_id, kind, recipient_hmac, occurred_at) \
         values ($1, $2, $3, 'e', 'complaint', '\\x00', now())",
    ).bind(Uuid::now_v7()).bind(t.id).bind(id).execute(&pool).await.unwrap();
    t.admin
        .delete(&source(t.id, id))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    // The ledger rows go with their source; nothing else is touched and the workspace stands.
    let n: i64 = sqlx::query_scalar("select count(*) from feedback_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
    t.admin.get(&sources(t.id)).await.assert_status_ok();
}

#[sqlx::test]
async fn a_new_target_is_read_from_the_beginning_and_a_rename_is_not_a_new_credential(
    pool: PgPool,
) {
    let t = tenant(&pool, "a").await;
    let id = add(&t, "oci", None).await;
    let set = |pool: PgPool| async move {
        sqlx::query(
            "update feedback_sources set logs_cursor = now(), list_cursor = now(), \
             last_error = 'boom', consecutive_failures = 3",
        )
        .execute(&pool)
        .await
        .unwrap();
    };
    let state = |pool: PgPool| async move {
        sqlx::query_as::<_, (bool, bool, Option<String>)>(
            "select logs_cursor is null, list_cursor is null, last_error from feedback_sources",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let current = t.admin.get(&source(t.id, id)).await.json::<Value>();

    // The UI sends every field. Sending the same values changes nothing.
    set(pool.clone()).await;
    t.admin
        .patch(&source(t.id, id))
        .json(&json!({"name": "renamed", "region": current["region"], "tenancy_ocid": current["tenancy_ocid"],
                      "compartment_ocid": current["compartment_ocid"], "fingerprint": current["fingerprint"]}))
        .await
        .assert_status_ok();
    assert_eq!(
        state(pool.clone()).await,
        (false, false, Some("boom".to_owned()))
    );

    // A different region is a different relay to read: start over.
    t.admin
        .patch(&source(t.id, id))
        .json(&json!({"region": "eu-frankfurt-1"}))
        .await
        .assert_status_ok();
    assert_eq!(state(pool.clone()).await, (true, true, None));
}
