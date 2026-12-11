// SPDX-License-Identifier: AGPL-3.0-only

//! The MCP server (M5c): `POST /mcp` as an agent would use it, with an API key.
//!
//! The things that matter: nothing sends without `confirm_send`, a tool is the API call it names
//! with the caller's own key (so a viewer key cannot write), and the endpoint refuses anything but
//! an API key.

mod common;

use axum::http::StatusCode;
use common::{PW, TestApp, add_member, api_key, create_user, create_workspace};
use paperwing::{config::Config, workspaces::roles::Role};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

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
    admin: TestApp,
    anon: TestApp,
    ws: Uuid,
    domain: Uuid,
    template: Uuid,
    editor: String,
    viewer: String,
}

async fn fx(pool: &PgPool) -> Fx {
    let owner = create_user(pool, "owner@example.com", PW, false).await;
    let ws = create_workspace(pool, owner, "acme").await;
    let user = create_user(pool, "admin@example.com", PW, false).await;
    add_member(pool, ws, user, Role::Admin).await;
    let mut admin = TestApp::with_config(pool.clone(), |c| *c = config()).await;
    admin.login("admin@example.com", PW).await;
    let anon = TestApp::with_config(pool.clone(), |c| *c = config()).await;

    let r = admin
        .post(&format!("/api/v1/workspaces/{ws}/sending-domains"))
        .json(&json!({"domain": "brand.test", "signing": "relay"}))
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
    let r = admin
        .post(&format!("/api/v1/workspaces/{ws}/templates"))
        .json(
            &json!({"name": "receipt", "kind": "blocks", "tree": {"blocks": [
            {"type": "Text", "runs": [{"type": "Tag", "source": "{{ first_name }}"}]}]}}),
        )
        .await;
    r.assert_status(StatusCode::CREATED);
    let template = id_of(&r);
    let editor = api_key(&admin, ws, "editor").await;
    let viewer = api_key(&admin, ws, "viewer").await;
    Fx {
        pool: pool.clone(),
        admin,
        anon,
        ws,
        domain,
        template,
        editor,
        viewer,
    }
}

impl Fx {
    async fn rpc(&self, key: &str, method: &str, params: Value) -> Value {
        let r = self
            .anon
            .post("/mcp")
            .add_header("authorization", format!("Bearer {key}"))
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .await;
        r.assert_status_ok();
        r.json()
    }

    /// A tool call's result object.
    async fn tool(&self, key: &str, name: &str, args: Value) -> Value {
        let v = self
            .rpc(key, "tools/call", json!({"name": name, "arguments": args}))
            .await;
        assert!(v["error"].is_null(), "a protocol error: {v}");
        v["result"].clone()
    }

    fn text(result: &Value) -> String {
        result["content"][0]["text"].as_str().unwrap().to_owned()
    }

    async fn jobs(&self) -> i64 {
        sqlx::query_scalar("select count(*) from jobs where kind = 'tx_send'")
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[sqlx::test]
async fn it_speaks_the_protocol_and_wants_an_api_key(pool: PgPool) {
    let f = fx(&pool).await;
    let key = &f.editor;

    let init = f
        .rpc(
            key,
            "initialize",
            json!({"protocolVersion": "2025-03-26", "capabilities": {},
                   "clientInfo": {"name": "t", "version": "1"}}),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "paperwing");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    let newer = f
        .rpc(key, "initialize", json!({"protocolVersion": "2099-01-01"}))
        .await;
    assert_eq!(newer["result"]["protocolVersion"], "2025-06-18");
    assert!(f.rpc(key, "ping", json!({})).await["result"].is_object());
    assert_eq!(f.rpc(key, "nope", json!({})).await["error"]["code"], -32601);

    // A notification is acknowledged with nothing; GET has no stream; a batch is refused.
    let post = || {
        f.anon
            .post("/mcp")
            .add_header("authorization", format!("Bearer {key}"))
    };
    post()
        .json(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await
        .assert_status(StatusCode::ACCEPTED);
    f.anon
        .get("/mcp")
        .add_header("authorization", format!("Bearer {key}"))
        .await
        .assert_status(StatusCode::METHOD_NOT_ALLOWED);
    let batch: Value = post()
        .json(&json!([{"jsonrpc": "2.0", "id": 1, "method": "ping"}]))
        .await
        .json();
    assert_eq!(batch["error"]["code"], -32600);
    post()
        .text("{not json")
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    post()
        .add_header("origin", "https://evil.example")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .await
        .assert_status(StatusCode::FORBIDDEN);

    // No key, a bad key, and a signed-in person's cookie are all refused.
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    f.anon
        .post("/mcp")
        .json(&body)
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    f.anon
        .post("/mcp")
        .add_header("authorization", "Bearer pw_not_a_key")
        .json(&body)
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    f.admin
        .post("/mcp")
        .json(&body)
        .await
        .assert_status(StatusCode::FORBIDDEN);
}

#[sqlx::test]
async fn every_tool_has_a_standalone_schema_and_sending_tools_ask_for_confirmation(pool: PgPool) {
    let f = fx(&pool).await;
    let list = f.rpc(&f.editor, "tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.len() >= 20, "{}", tools.len());
    for t in tools {
        let name = t["name"].as_str().unwrap();
        let schema = &t["inputSchema"];
        assert_eq!(schema["type"], "object", "{name}");
        assert!(schema["properties"].get("workspace_id").is_none(), "{name}");
        // Every $ref resolves inside the schema itself.
        let mut refs = Vec::new();
        collect_refs(schema, &mut refs);
        for r in refs {
            let target = r
                .strip_prefix("#/$defs/")
                .unwrap_or_else(|| panic!("{name}: {r}"));
            assert!(
                schema["$defs"].get(target).is_some(),
                "{name}: {r} is not defined"
            );
        }
        let sends = schema["properties"].get("confirm_send").is_some();
        let says = t["description"].as_str().unwrap().contains("SENDS EMAIL");
        assert_eq!(sends, says, "{name}");
    }
    for sending in [
        "schedule_campaign",
        "resume_campaign",
        "send_test_campaign",
        "send_transactional",
    ] {
        let t = tools
            .iter()
            .find(|t| t["name"] == sending)
            .unwrap_or_else(|| panic!("{sending}"));
        assert!(
            t["inputSchema"]["properties"].get("confirm_send").is_some(),
            "{sending}"
        );
    }
    let create = tools
        .iter()
        .find(|t| t["name"] == "create_campaign")
        .unwrap();
    assert!(create["inputSchema"]["properties"].get("body").is_some());
}

fn collect_refs(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            if let Some(Value::String(r)) = o.get("$ref") {
                out.push(r.clone());
            }
            o.values().for_each(|c| collect_refs(c, out));
        }
        Value::Array(a) => a.iter().for_each(|c| collect_refs(c, out)),
        _ => {}
    }
}

#[sqlx::test]
async fn a_tool_is_the_api_call_with_the_callers_own_key(pool: PgPool) {
    let f = fx(&pool).await;
    f.admin
        .post(&format!("/api/v1/workspaces/{}/contacts", f.ws))
        .json(&json!({"email": "ada@dest.test", "first_name": "Ada"}))
        .await
        .assert_status(StatusCode::CREATED);
    f.admin
        .post(&format!("/api/v1/workspaces/{}/contacts", f.ws))
        .json(&json!({"email": "bob@dest.test", "first_name": "Bob"}))
        .await
        .assert_status(StatusCode::CREATED);

    let found = f
        .tool(&f.viewer, "search_contacts", json!({"q": "ada@"}))
        .await;
    assert_eq!(found["isError"], false, "{found}");
    let page: Value = serde_json::from_str(&Fx::text(&found)).unwrap();
    assert_eq!(page["data"].as_array().unwrap().len(), 1, "{page}");
    assert_eq!(page["data"][0]["email"], "ada@dest.test");

    // A viewer's key may read and may not write: the API says so and the tool relays it.
    let denied = f
        .tool(
            &f.viewer,
            "create_campaign",
            json!({"body": {"name": "x", "list_ids": [], "variants": []}}),
        )
        .await;
    assert_eq!(denied["isError"], true);
    assert!(Fx::text(&denied).contains("insufficient-role"), "{denied}");

    // A write the key may make goes through and is audited as that key.
    let made = f
        .tool(
            &f.editor,
            "create_campaign",
            json!({"body": {"name": "Spring", "list_ids": [], "sending_domain_id": f.domain,
                            "from_local_part": "news",
                            "variants": [{"subject": "Hi", "template_id": f.template,
                                          "from_name": null}]}}),
        )
        .await;
    assert_eq!(made["isError"], false, "{made}");
    let n: i64 = sqlx::query_scalar("select count(*) from campaigns where workspace_id = $1")
        .bind(f.ws)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(n, 1);

    // Bad input is a tool error the agent can read, never a protocol error or a different route.
    let unknown = f
        .tool(&f.editor, "search_contacts", json!({"nope": 1}))
        .await;
    assert!(Fx::text(&unknown).contains("unknown argument"), "{unknown}");
    for bad in ["../../x", "a/b", "", "a?b=c"] {
        let r = f.tool(&f.editor, "get_contact", json!({"id": bad})).await;
        assert_eq!(r["isError"], true, "{bad}");
    }
    let r = f
        .rpc(
            &f.editor,
            "tools/call",
            json!({"name": "drop_everything", "arguments": {}}),
        )
        .await;
    assert_eq!(r["error"]["code"], -32602);
}

#[sqlx::test]
async fn nothing_sends_without_confirm_send(pool: PgPool) {
    let f = fx(&pool).await;
    let list = f
        .admin
        .post(&format!("/api/v1/workspaces/{}/lists", f.ws))
        .json(&json!({"name": "news", "double_optin": false}))
        .await;
    list.assert_status(StatusCode::CREATED);
    let list = id_of(&list);
    let c = f
        .tool(
            &f.editor,
            "create_campaign",
            json!({"body": {
                "name": "c", "list_ids": [list], "sending_domain_id": f.domain,
                "from_local_part": "news", "from_name": "Acme",
                "variants": [{"subject": "Hi", "template_id": f.template, "from_name": null}]}}),
        )
        .await;
    assert_eq!(c["isError"], false, "{c}");
    let campaign = serde_json::from_str::<Value>(&Fx::text(&c)).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Scheduling without confirmation does nothing, and says who it would have reached.
    let unconfirmed = f
        .tool(
            &f.admin_key().await,
            "schedule_campaign",
            json!({"id": campaign, "body": {"mode": "fixed", "zone": "UTC", "local": null}}),
        )
        .await;
    assert_eq!(unconfirmed["isError"], true);
    let t = Fx::text(&unconfirmed);
    assert!(t.contains("Nothing was sent"), "{t}");
    assert!(t.contains("Audience estimate"), "no estimate: {t}");
    let state: String = sqlx::query_scalar("select state from campaigns where id = $1::uuid")
        .bind(&campaign)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(state, "draft");

    // A transactional send likewise: nothing queued until confirmed, then once per key.
    let send = |confirm: Value, key: Value| {
        let mut a = json!({"body": {
            "template_id": f.template, "to": "sam@dest.test", "subject": "Receipt",
            "sending_domain_id": f.domain, "from_local_part": "receipts", "first_name": "Sam"}});
        a["confirm_send"] = confirm;
        a["idempotency_key"] = key;
        a
    };
    let r = f
        .tool(
            &f.editor,
            "send_transactional",
            send(json!(false), Value::Null),
        )
        .await;
    assert_eq!(r["isError"], true);
    let r = f
        .tool(
            &f.editor,
            "send_transactional",
            send(Value::Null, Value::Null),
        )
        .await;
    assert_eq!(r["isError"], true);
    let r = f
        .tool(
            &f.editor,
            "send_transactional",
            send(json!("true"), Value::Null),
        )
        .await;
    assert_eq!(r["isError"], true, "a string is not a confirmation");
    assert_eq!(
        f.jobs().await,
        0,
        "something was queued without confirmation"
    );

    for _ in 0..2 {
        let r = f
            .tool(
                &f.editor,
                "send_transactional",
                send(json!(true), json!("order-7")),
            )
            .await;
        assert_eq!(r["isError"], false, "{r}");
    }
    assert_eq!(f.jobs().await, 1, "the same key queued twice");
}

impl Fx {
    async fn admin_key(&self) -> String {
        api_key(&self.admin, self.ws, "admin").await
    }
}

/// A tool call is charged to its key once, for `/mcp`: the API call it makes is not charged again,
/// so a key gets the whole 600 a minute. 350 calls would have used 700 if each counted twice.
#[sqlx::test]
async fn a_tool_call_is_charged_to_the_key_once(pool: PgPool) {
    let f = fx(&pool).await;
    for i in 0..350 {
        let r = f
            .tool(&f.viewer, "search_contacts", json!({"q": "ada@"}))
            .await;
        assert_eq!(r["isError"], false, "call {i} was refused: {r}");
    }
}
