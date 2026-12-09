// SPDX-License-Identifier: AGPL-3.0-only

//! A scripted stand-in for OCI's two read APIs (Logging search and `ListSuppressions`), speaking
//! the shapes `src/feedback/oci.rs` documents. It **verifies the request signature** against the
//! public half of the test key, so signing is tested and not merely present.
//!
//! Included by `#[path]` from the tests that use it; each uses a different subset.
#![allow(dead_code)]

use std::{
    collections::VecDeque,
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use paperwing::mail::dkim;
use ring::{digest, signature};
use serde_json::{Value, json};

pub const TENANCY: &str = "ocid1.tenancy.oc1..tenancy";
pub const USER: &str = "ocid1.user.oc1..user";
pub const FINGERPRINT: &str = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99";
pub const COMPARTMENT: &str = "ocid1.compartment.oc1..comp";
pub const KEY_PEM: &str = include_str!("../fixtures/dkim/signing-2048-pkcs8.pem");

/// What the next request gets instead of an answer.
#[derive(Debug, Clone)]
pub enum Fail {
    Status(u16),
    RateLimited(Option<u64>),
    /// A 200 that is not JSON.
    Garbage,
    /// A 200 that is JSON but not the documented shape.
    WrongShape,
}

#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    pub path_and_query: String,
    pub body: Option<Value>,
}

#[derive(Default)]
struct Script {
    logs: Vec<Value>,
    list: Vec<Value>,
    fail: VecDeque<Fail>,
    seen: Vec<Seen>,
    /// Refuse every request whose signature does not verify, and count them.
    bad_signatures: usize,
}

pub struct FakeOci {
    pub addr: SocketAddr,
    script: Arc<Mutex<Script>>,
}

#[derive(Clone)]
struct Shared {
    script: Arc<Mutex<Script>>,
    public: Arc<Vec<u8>>,
}

impl FakeOci {
    pub async fn start() -> FakeOci {
        let key = dkim::key_from_pem(KEY_PEM).expect("the fixture key");
        let script = Arc::new(Mutex::new(Script::default()));
        let shared = Shared {
            script: script.clone(),
            public: Arc::new(dkim::public_pkcs1(&key)),
        };
        let app = Router::new().fallback(handle).with_state(shared);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        FakeOci { addr, script }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Rows as Logging search returns them: each `{ "data": <record> }`.
    pub fn set_logs(&self, records: Vec<Value>) {
        self.script.lock().unwrap().logs = records;
    }

    pub fn set_list(&self, entries: Vec<Value>) {
        self.script.lock().unwrap().list = entries;
    }

    pub fn fail_next(&self, f: Fail) {
        self.script.lock().unwrap().fail.push_back(f);
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.script.lock().unwrap().seen.clone()
    }

    pub fn bad_signatures(&self) -> usize {
        self.script.lock().unwrap().bad_signatures
    }
}

/// An envelope as Oracle's reference shows one, around the `data` of a record.
pub fn record(id: &str, time: DateTime<Utc>, kind: &str, data: Value) -> Value {
    json!({
        "specversion": "1.0",
        "type": format!("com.oraclecloud.emaildelivery.emaildomain.{kind}"),
        "source": "example.com",
        "time": time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "id": id,
        "oracle": { "logid": "ocid1.log.oc1.iad.x" },
        "data": data,
    })
}

pub fn bounce(id: &str, time: DateTime<Utc>, to: &str, class: &str, message_id: &str) -> Value {
    record(
        id,
        time,
        "outboundrelayed",
        json!({
            "action": "bounce",
            "messageId": message_id,
            "recipient": to,
            "errorType": class,
            "bounceCategory": "bad-mailbox",
            "bounceCode": "5.1.1",
            "originalMessageAcceptedTime": (time - chrono::Duration::minutes(5))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "smtpStatus": "550 5.1.1 unknown or illegal alias",
            "message": "Suppressed recipient",
        }),
    )
}

pub fn complaint(id: &str, time: DateTime<Utc>, to: &str, message_id: &str) -> Value {
    record(
        id,
        time,
        "outboundrelayed",
        json!({ "action": "complaint", "messageId": message_id, "recipient": to }),
    )
}

pub fn suppressed_accept(id: &str, time: DateTime<Utc>, to: &str) -> Value {
    record(
        id,
        time,
        "outboundaccepted",
        json!({ "action": "accept", "recipient": to, "errorType": "Recipient suppressed",
                "message": "Suppressed email" }),
    )
}

pub fn list_entry(to: &str, reason: &str, at: DateTime<Utc>) -> Value {
    json!({
        "id": format!("ocid1.emailsuppression.oc1..{to}"),
        "emailAddress": to,
        "reason": reason,
        "timeCreated": at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "timeLastSuppressed": at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    })
}

fn param(uri: &Uri, name: &str) -> Option<String> {
    url::form_urlencoded::parse(uri.query()?.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

async fn handle(
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let pq = uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("")
        .to_owned();
    let parsed = serde_json::from_slice::<Value>(&body).ok();
    let verified = verify(&s.public, &method, &pq, &headers, &body);
    let mut script = s.script.lock().unwrap();
    script.seen.push(Seen {
        method: method.to_string(),
        path_and_query: pq,
        body: parsed.clone(),
    });
    if let Err(why) = verified {
        script.bad_signatures += 1;
        return (
            StatusCode::UNAUTHORIZED,
            json!({ "code": "NotAuthenticated", "message": why }).to_string(),
        )
            .into_response();
    }
    if let Some(f) = script.fail.pop_front() {
        return match f {
            Fail::Status(c) => (
                StatusCode::from_u16(c).unwrap(),
                json!({ "code": "Boom", "message": "scripted failure" }).to_string(),
            )
                .into_response(),
            Fail::RateLimited(after) => {
                let mut r = (StatusCode::TOO_MANY_REQUESTS, "{}").into_response();
                if let Some(a) = after {
                    r.headers_mut()
                        .insert("retry-after", a.to_string().parse().unwrap());
                }
                r
            }
            Fail::Garbage => (StatusCode::OK, "<html>not json</html>").into_response(),
            Fail::WrongShape => (StatusCode::OK, "{\"unexpected\":true}").into_response(),
        };
    }
    let limit: usize = param(&uri, "limit")
        .and_then(|l| l.parse().ok())
        .unwrap_or(1000);
    let offset: usize = param(&uri, "page")
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    let (rows, is_logs): (Vec<Value>, bool) = match uri.path() {
        "/20190909/search" => {
            let b = parsed.unwrap_or_default();
            let start = b["timeStart"]
                .as_str()
                .and_then(|t| t.parse::<DateTime<Utc>>().ok());
            let end = b["timeEnd"]
                .as_str()
                .and_then(|t| t.parse::<DateTime<Utc>>().ok());
            let rows = script
                .logs
                .iter()
                .filter(|r| {
                    let t = r["time"]
                        .as_str()
                        .and_then(|t| t.parse::<DateTime<Utc>>().ok());
                    match (t, start, end) {
                        (Some(t), Some(a), Some(z)) => t >= a && t <= z,
                        _ => true,
                    }
                })
                .cloned()
                .collect();
            (rows, true)
        }
        "/20170907/suppressions" => {
            let since = param(&uri, "timeCreatedGreaterThanOrEqualTo")
                .and_then(|t| t.parse::<DateTime<Utc>>().ok());
            let rows = script
                .list
                .iter()
                .filter(|e| {
                    let t = e["timeCreated"]
                        .as_str()
                        .and_then(|t| t.parse::<DateTime<Utc>>().ok());
                    match (t, since) {
                        (Some(t), Some(a)) => t >= a,
                        _ => true,
                    }
                })
                .cloned()
                .collect();
            (rows, false)
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let end = (offset + limit).min(rows.len());
    let page: Vec<Value> = rows.get(offset..end).unwrap_or_default().to_vec();
    let body = if is_logs {
        json!({
            "fields": null,
            "results": page.into_iter().map(|r| json!({ "data": r })).collect::<Vec<_>>(),
            "summary": { "resultCount": end.saturating_sub(offset) },
        })
    } else {
        Value::Array(page)
    };
    let mut r = (StatusCode::OK, body.to_string()).into_response();
    if end < rows.len() {
        r.headers_mut()
            .insert("opc-next-page", end.to_string().parse().unwrap());
    }
    r
}

/// OCI's HTTP Signature (draft-cavage, rsa-sha256), checked as OCI checks it.
fn verify(
    public: &[u8],
    method: &Method,
    path_and_query: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), String> {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or("no Authorization header")?;
    let params = auth
        .strip_prefix("Signature ")
        .ok_or("not a Signature header")?;
    let field = |name: &str| -> Option<String> {
        let marker = format!("{name}=\"");
        let start = params.find(&marker)? + marker.len();
        let end = params[start..].find('"')? + start;
        Some(params[start..end].to_owned())
    };
    if field("version").as_deref() != Some("1") {
        return Err("version is not 1".into());
    }
    if field("algorithm").as_deref() != Some("rsa-sha256") {
        return Err("algorithm is not rsa-sha256".into());
    }
    if field("keyId").as_deref() != Some(&format!("{TENANCY}/{USER}/{FINGERPRINT}")) {
        return Err("the key id is not tenancy/user/fingerprint".into());
    }
    let names = field("headers").ok_or("no headers list")?;
    let names: Vec<&str> = names.split(' ').collect();
    let required: &[&str] = if method == Method::GET {
        &["date", "(request-target)", "host"]
    } else {
        &[
            "(request-target)",
            "host",
            "date",
            "x-content-sha256",
            "content-type",
            "content-length",
        ]
    };
    for r in required {
        if !names.contains(r) {
            return Err(format!("{r} is not signed"));
        }
    }
    let mut lines = Vec::new();
    for n in &names {
        let value = if *n == "(request-target)" {
            format!("{} {}", method.as_str().to_lowercase(), path_and_query)
        } else {
            headers
                .get(*n)
                .and_then(|v| v.to_str().ok())
                .ok_or(format!("{n} is signed but absent"))?
                .to_owned()
        };
        lines.push(format!("{n}: {value}"));
    }
    if names.contains(&"x-content-sha256") {
        let want = STANDARD.encode(digest::digest(&digest::SHA256, body));
        if headers
            .get("x-content-sha256")
            .and_then(|v| v.to_str().ok())
            != Some(&want)
        {
            return Err("x-content-sha256 does not match the body".into());
        }
        if headers.get("content-length").and_then(|v| v.to_str().ok())
            != Some(&body.len().to_string())
        {
            return Err("content-length does not match the body".into());
        }
    }
    let date = headers
        .get("date")
        .and_then(|v| v.to_str().ok())
        .and_then(|d| DateTime::parse_from_rfc2822(d).ok())
        .ok_or("the date is not RFC 7231")?;
    if (Utc::now() - date.with_timezone(&Utc)).num_seconds().abs() > 300 {
        return Err("the date is more than five minutes off".into());
    }
    let sig = STANDARD
        .decode(field("signature").ok_or("no signature")?)
        .map_err(|_| "the signature is not base64")?;
    signature::UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, public)
        .verify(lines.join("\n").as_bytes(), &sig)
        .map_err(|_| "the signature does not verify".to_owned())
}
