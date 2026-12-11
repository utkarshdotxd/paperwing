// SPDX-License-Identifier: AGPL-3.0-only

//! The MCP server (M5c, spec §6): `POST /mcp`, streamable HTTP, authenticated with an API key.
//!
//! **It is an adapter over the REST API, not a second implementation.** Each tool names one API
//! operation. A tool call becomes that operation's HTTP request, carrying the caller's own API key,
//! and goes through the same router, so roles, validation, audit rows, rate limits and
//! `Idempotency-Key` apply exactly as they do to any other client. A tool's input schema is read
//! from the OpenAPI document at first use, so it cannot drift from the endpoint it calls.
//!
//! **Anything that sends email needs `confirm_send: true`.** Without it the tool does nothing and
//! says so; for scheduling a campaign it also says how many people it would reach. The tool
//! descriptions tell the agent to get the user's explicit approval before setting it.
//!
//! A key belongs to one workspace, so no tool takes a workspace id. Only single JSON-RPC messages
//! are accepted (batching was removed from the protocol), the server never streams or keeps a
//! session, and `GET /mcp` answers 405.

use std::sync::OnceLock;

use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Map, Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    app::AppState,
    auth::{Principal, bearer},
    error::ApiError,
    http::{idempotency, rate_limit, request_meta::RequestMeta},
};

/// Newest first; a client asking for one of the others is answered in kind.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// A tool's answer is cut here, with a note, so one list call cannot fill an agent's context.
const MAX_RESULT_CHARS: usize = 60_000;

const INSTRUCTIONS: &str = "Paperwing email platform. Every tool works on the workspace this API \
key belongs to. Read and draft freely. Anything that sends email takes confirm_send, which must \
stay false or absent until the user has seen what will be sent and to how many people and has \
said yes to exactly that.";

pub fn routes() -> Router<AppState> {
    Router::new().route("/mcp", post(handle).get(not_allowed).delete(not_allowed))
}

async fn not_allowed() -> Response {
    // The server never opens an event stream and keeps no session, which the transport permits.
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response()
}

struct Tool {
    name: &'static str,
    /// The API operation it calls, by `operationId`.
    operation: &'static str,
    description: &'static str,
    sends: bool,
}

const fn read(name: &'static str, operation: &'static str, description: &'static str) -> Tool {
    Tool {
        name,
        operation,
        description,
        sends: false,
    }
}

const fn send(name: &'static str, operation: &'static str, description: &'static str) -> Tool {
    Tool {
        name,
        operation,
        description,
        sends: true,
    }
}

const TOOLS: &[Tool] = &[
    read(
        "search_contacts",
        "list_contacts",
        "Find contacts. `q` is a case-insensitive part of an address or name (3 or more \
         characters); filter by list or tag; page with `cursor`.",
    ),
    read("get_contact", "get_contact", "One contact, by id."),
    read(
        "list_lists",
        "list_lists",
        "The workspace's lists, with ids.",
    ),
    read("list_tags", "list_tags", "The workspace's tags, with ids."),
    read(
        "list_segments",
        "list_segments",
        "Saved segments, with ids.",
    ),
    read(
        "preview_segment",
        "preview_segment",
        "How many contacts a set of segment rules would match, and a sample, without saving it.",
    ),
    read(
        "create_segment",
        "create_segment",
        "Save a segment from rules. Preview the rules first.",
    ),
    read(
        "list_templates",
        "list_templates",
        "Email templates, with ids.",
    ),
    read(
        "get_template",
        "get_template",
        "One template, with its document.",
    ),
    read(
        "list_sending_domains",
        "list_sending_domains",
        "Sending domains and whether each has passed its DNS checks. Mail can only go from a \
         verified one.",
    ),
    read(
        "list_campaigns",
        "list_campaigns",
        "Campaigns, newest first.",
    ),
    read(
        "get_campaign",
        "get_campaign",
        "One campaign: its state, audience and variants.",
    ),
    read(
        "create_campaign",
        "create_campaign",
        "Draft a campaign. It sends nothing: a draft is not sent until scheduled.",
    ),
    read(
        "update_campaign",
        "update_campaign",
        "Change a draft campaign. It sends nothing.",
    ),
    read(
        "estimate_campaign",
        "estimate_campaign",
        "How many people a campaign would reach if it were sent now.",
    ),
    read(
        "preview_campaign",
        "preview_campaign",
        "What a campaign's email looks like to a sample recipient: subject, HTML and text.",
    ),
    read(
        "campaign_report",
        "report_campaign",
        "A campaign's results: sent, delivered, opened, clicked, bounced, complained.",
    ),
    read(
        "pause_campaign",
        "pause_campaign",
        "Stop a sending campaign. Nothing more goes out.",
    ),
    send(
        "schedule_campaign",
        "schedule_campaign",
        "Send a campaign now or at a set time. This mails the whole audience.",
    ),
    send(
        "resume_campaign",
        "resume_campaign",
        "Resume a paused campaign. Sending continues to the rest of its audience.",
    ),
    send(
        "send_test_campaign",
        "test_campaign",
        "Send test copies of a campaign to up to 5 addresses.",
    ),
    send(
        "send_transactional",
        "send_transactional",
        "Send one saved template to one address with per-send data. No unsubscribe link is added.",
    ),
];

/// A tool with its request shape and input schema worked out from the OpenAPI document.
struct Built {
    tool: &'static Tool,
    method: Method,
    path: String,
    /// `(name, in_query)` of every parameter except the workspace.
    params: Vec<(String, bool)>,
    has_body: bool,
    schema: Value,
}

fn catalog() -> &'static [Built] {
    static CATALOG: OnceLock<Vec<Built>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let doc = serde_json::to_value(crate::openapi::spec()).expect("the OpenAPI document");
        TOOLS
            .iter()
            .map(|t| build(&doc, t).unwrap_or_else(|e| panic!("MCP tool {}: {e}", t.name)))
            .collect()
    })
}

fn build(doc: &Value, tool: &'static Tool) -> Result<Built, String> {
    let (path, method, op) = doc["paths"]
        .as_object()
        .into_iter()
        .flatten()
        .find_map(|(path, ops)| {
            ops.as_object()?.iter().find_map(|(m, op)| {
                (op["operationId"] == tool.operation).then(|| (path.clone(), m.clone(), op))
            })
        })
        .ok_or_else(|| format!("no operation {}", tool.operation))?;
    let method =
        Method::from_bytes(method.to_ascii_uppercase().as_bytes()).map_err(|e| e.to_string())?;

    let mut props = Map::new();
    let mut required = Vec::<Value>::new();
    let mut params = Vec::new();
    for p in op["parameters"].as_array().into_iter().flatten() {
        let name = p["name"].as_str().ok_or("a parameter has no name")?;
        if name == "workspace_id" {
            continue;
        }
        let in_query = p["in"] == "query";
        let mut schema = p["schema"].clone();
        if let (Some(d), Some(o)) = (p["description"].as_str(), schema.as_object_mut()) {
            o.entry("description").or_insert(json!(d));
        }
        props.insert(name.to_owned(), schema);
        if p["required"] == true {
            required.push(json!(name));
        }
        params.push((name.to_owned(), in_query));
    }
    let body = &op["requestBody"]["content"]["application/json"]["schema"];
    let has_body = !body.is_null();
    if has_body {
        props.insert("body".to_owned(), body.clone());
        if op["requestBody"]["required"] == true {
            required.push(json!("body"));
        }
    }
    if tool.sends {
        props.insert(
            "confirm_send".to_owned(),
            json!({"type": "boolean", "description":
                "Must be true for this to send. Leave it false or absent until the user has \
                 approved exactly what will go out and to whom; then nothing is sent and you are \
                 told what would be."}),
        );
        props.insert(
            "idempotency_key".to_owned(),
            json!({"type": "string", "description":
                "A unique key for this send, such as an order id. Retrying with the same key \
                 does not send twice."}),
        );
    }

    let mut schema = json!({"type": "object", "properties": props, "required": required});
    let mut defs = Map::new();
    inline_refs(doc, &mut schema, &mut defs);
    if !defs.is_empty() {
        schema["$defs"] = Value::Object(defs);
    }
    Ok(Built {
        tool,
        method,
        path,
        params,
        has_body,
        schema,
    })
}

/// Points every `#/components/schemas/X` in `v` at `#/$defs/X` and copies each schema it reaches
/// into `defs`, so a tool's schema stands alone.
fn inline_refs(doc: &Value, v: &mut Value, defs: &mut Map<String, Value>) {
    match v {
        Value::Object(o) => {
            if let Some(Value::String(r)) = o.get_mut("$ref")
                && let Some(name) = r.strip_prefix("#/components/schemas/").map(str::to_owned)
            {
                *r = format!("#/$defs/{name}");
                if !defs.contains_key(&name) {
                    // A placeholder first: a schema that refers to itself stops here.
                    defs.insert(name.clone(), Value::Null);
                    let mut s = doc["components"]["schemas"][&name].clone();
                    inline_refs(doc, &mut s, defs);
                    defs.insert(name, s);
                }
            }
            for child in o.values_mut() {
                inline_refs(doc, child, defs);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|c| inline_refs(doc, c, defs)),
        _ => {}
    }
}

fn describe(b: &Built) -> Value {
    let description = if b.tool.sends {
        format!(
            "{} SENDS EMAIL: needs confirm_send=true, and only once the user has explicitly \
             approved this send.",
            b.tool.description
        )
    } else {
        b.tool.description.to_owned()
    };
    json!({"name": b.tool.name, "description": description, "inputSchema": b.schema})
}

// ---------------------------------------------------------------------------------------------
// JSON-RPC

fn rpc_ok(id: &Value, result: Value) -> Response {
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

fn rpc_err(id: &Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
        .into_response()
}

/// A tool's own failure: a result the agent reads and acts on, not a protocol error.
fn tool_text(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

async fn handle(
    State(state): State<AppState>,
    principal: Principal,
    meta: RequestMeta,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Principal::ApiKey { workspace_id, .. } = principal else {
        return ApiError::Forbidden("api-key-required").into_response();
    };
    // DNS-rebinding guard the transport asks for: a browser page on another origin may not drive
    // this. An agent is not a browser and sends no `Origin`.
    if let Some(origin) = headers.get(header::ORIGIN)
        && origin.as_bytes()
            != state
                .config
                .public_url
                .origin()
                .ascii_serialization()
                .as_bytes()
    {
        return ApiError::Forbidden("origin-not-allowed").into_response();
    }
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            let mut r = rpc_err(&Value::Null, -32700, "parse error");
            *r.status_mut() = StatusCode::BAD_REQUEST;
            return r;
        }
    };
    let Some(obj) = msg.as_object() else {
        return rpc_err(
            &Value::Null,
            -32600,
            "send one JSON-RPC message, not a batch",
        );
    };
    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // A response from the client to something we never asked: nothing to do with it.
        return StatusCode::ACCEPTED.into_response();
    };
    let Some(id) = id else {
        // A notification, such as `notifications/initialized`: acknowledged, not answered.
        return StatusCode::ACCEPTED.into_response();
    };
    let params = obj.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or_default();
            let version = PROTOCOL_VERSIONS
                .iter()
                .find(|v| **v == asked)
                .unwrap_or(&PROTOCOL_VERSIONS[0]);
            rpc_ok(
                &id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "paperwing", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": INSTRUCTIONS,
                }),
            )
        }
        "ping" => rpc_ok(&id, json!({})),
        "tools/list" => rpc_ok(
            &id,
            json!({"tools": catalog().iter().map(describe).collect::<Vec<_>>()}),
        ),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return rpc_err(&id, -32602, "a tool call names the tool");
            };
            let Some(built) = catalog().iter().find(|b| b.tool.name == name) else {
                return rpc_err(&id, -32602, &format!("unknown tool {name}"));
            };
            let args = match &params["arguments"] {
                Value::Object(o) => o.clone(),
                Value::Null => Map::new(),
                _ => return rpc_err(&id, -32602, "arguments must be an object"),
            };
            rpc_ok(
                &id,
                call(&state, &headers, &meta, workspace_id, built, args).await,
            )
        }
        _ => rpc_err(&id, -32601, "method not found"),
    }
}

// ---------------------------------------------------------------------------------------------
// Tool calls

async fn call(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    workspace_id: Uuid,
    b: &Built,
    mut args: Map<String, Value>,
) -> Value {
    let confirmed = args.remove("confirm_send").is_some_and(|v| v == true);
    let key = args.remove("idempotency_key");
    let body = args.remove("body");
    let unknown: Vec<&str> = args
        .keys()
        .map(String::as_str)
        .filter(|k| !b.params.iter().any(|(p, _)| p == k))
        .collect();
    if !unknown.is_empty() {
        return tool_text(format!("unknown argument: {}", unknown.join(", ")), true);
    }

    let mut path = b.path.replace("{workspace_id}", &workspace_id.to_string());
    // In its own function: the serializer is not `Send`, so it must be gone before any await.
    match fill(&mut path, &b.params, &args) {
        Ok(()) => {}
        Err(e) => return tool_text(e, true),
    }

    if b.tool.sends && !confirmed {
        return unconfirmed(state, headers, meta, b, &path).await;
    }

    let key = match key {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s),
        Some(_) => return tool_text("idempotency_key must be a string".to_owned(), true),
    };
    let body = if b.has_body { body } else { None };
    dispatch(state, headers, meta, &b.method, &path, body, key.as_deref()).await
}

/// Puts the path parameters into `path` and the query parameters after it.
fn fill(
    path: &mut String,
    params: &[(String, bool)],
    args: &Map<String, Value>,
) -> Result<(), String> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (name, in_query) in params {
        let value = args.get(name);
        if *in_query {
            match value {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) => {
                    query.append_pair(name, s);
                }
                Some(v @ (Value::Number(_) | Value::Bool(_))) => {
                    query.append_pair(name, &v.to_string());
                }
                Some(_) => return Err(format!("{name} must be a string, number or boolean")),
            }
        } else {
            // A path segment: held to the characters an id has, so a value cannot add a segment.
            let Some(Value::String(s)) = value else {
                return Err(format!("{name} is required"));
            };
            if s.is_empty()
                || !s
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            {
                return Err(format!("{name} is not an id"));
            }
            *path = path.replace(&format!("{{{name}}}"), s);
        }
    }
    let query = query.finish();
    if !query.is_empty() {
        path.push('?');
        path.push_str(&query);
    }
    Ok(())
}

/// The reply to a send that was not confirmed: nothing went out, and here is what would.
async fn unconfirmed(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    b: &Built,
    path: &str,
) -> Value {
    let mut text = String::from(
        "Nothing was sent. This action sends email. Tell the user what will go out and to whom, \
         and call again with confirm_send set to true once they have said yes to exactly that.",
    );
    if b.tool.operation == "schedule_campaign"
        && let Some(base) = path.strip_suffix("/schedule")
    {
        let estimate = dispatch(
            state,
            headers,
            meta,
            &Method::POST,
            &format!("{base}/estimate"),
            None,
            None,
        )
        .await;
        if estimate["isError"] == false
            && let Some(t) = estimate["content"][0]["text"].as_str()
        {
            text.push_str(&format!(" Audience estimate: {t}"));
        }
    }
    tool_text(text, true)
}

/// The inner router: the API as it is, with the layers a body-carrying API call needs. The CSRF
/// gate is left out because every call here is bearer-authenticated and carries no cookie. Built
/// once per app: assembling every route, and the API documentation with them, is not free.
///
/// A tool call counts once against its key's per-minute budget, for `/mcp` itself: the API call it
/// makes carries [`rate_limit::QuotaCharged`] and is not charged again.
fn inner(state: &AppState) -> &Router {
    state.mcp_router.get_or_init(|| {
        crate::http::routes()
            .layer(middleware::from_fn_with_state(
                state.clone(),
                idempotency::layer,
            ))
            .layer(middleware::from_fn(rate_limit::api_quota))
            .with_state(state.clone())
    })
}

async fn dispatch(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    method: &Method,
    path: &str,
    body: Option<Value>,
    idempotency_key: Option<&str>,
) -> Value {
    let Some(token) = bearer(headers) else {
        return tool_text("the API key is missing".to_owned(), true);
    };
    let mut req = Request::builder()
        .method(method.clone())
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            header::USER_AGENT,
            format!(
                "paperwing-mcp {}",
                meta.user_agent.as_deref().unwrap_or_default()
            )
            .chars()
            .take(200)
            .collect::<String>(),
        );
    if let Some(k) = idempotency_key {
        match HeaderValue::from_str(k) {
            Ok(v) => req = req.header("idempotency-key", v),
            Err(_) => {
                return tool_text("idempotency_key is not usable as a header".to_owned(), true);
            }
        }
    }
    let payload = match body {
        Some(b) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let Ok(mut req) = req.body(payload) else {
        return tool_text("the request could not be built".to_owned(), true);
    };
    req.extensions_mut().insert(rate_limit::QuotaCharged);
    // The caller's address, so the audit rows an agent's writes leave still say where from.
    if let Some(ip) = meta.ip {
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(std::net::SocketAddr::new(ip, 0)));
    }
    let resp = match inner(state).clone().oneshot(req).await {
        Ok(r) => r,
        Err(e) => match e {},
    };
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if text.chars().count() > MAX_RESULT_CHARS {
        text = text.chars().take(MAX_RESULT_CHARS).collect::<String>()
            + "\n[cut: the answer was too long. Narrow the request or page through it.]";
    }
    if text.is_empty() {
        text = format!("{} with no content", status.as_u16());
    }
    tool_text(text, !status.is_success())
}
