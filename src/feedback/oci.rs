// SPDX-License-Identifier: AGPL-3.0-only

//! The OCI reader (spec M3a §4.1, §4.10): Logging search for per-message records and Email
//! Delivery's `ListSuppressions`, both read-only, both signed with OCI's HTTP Signature.
//!
//! # What was confirmed from Oracle's reference, and what was not
//!
//! Confirmed (Email Delivery log reference, "Details for Email Delivery" and "Email Log
//! Searching"): bounces, complaints and unsubscribes are `OutboundRelayed` records and the
//! suppressed accept is an `OutboundAccepted` one; fields are under `data.`: `action`
//! (`bounce`, `complaint`, `unsubscribe`, `accept`, `relay`), `recipient`, `messageId`,
//! `errorType` (`hard` / `soft` on a bounce; `Recipient suppressed` on an accept — Oracle's own
//! table spells it `Recepient` once, so the match is on either), `bounceCategory`, `bounceCode`,
//! `smtpStatus`, `message`, `originalMessageAcceptedTime` (bounces only), `reportGeneratedTime`.
//! The envelope carries `id`, `time`, `type`, `source`. A complaint has no `errorType` and no
//! code. Logging search is `POST /20190909/search` with `timeStart`, `timeEnd`, `searchQuery`,
//! `isReturnFieldInfo`; `limit` and `page` are query parameters and the next page's token is the
//! `opc-next-page` response header.
//!
//! **Not confirmed from a primary page, taken from the SDKs and noted for the live check
//! (spec §8):** the regional hosts (`logging.{region}.oci.oraclecloud.com` and
//! `ctrl.email.{region}.oci.oraclecloud.com`); that a result row's `data` wraps the log record in
//! `logContent` (Oracle's unsubscribe sample does, the others are shown bare, so both are
//! read); that Logging's query language accepts `or` with parentheses; the `ListSuppressions`
//! shape (`GET /20170907/suppressions`, `compartmentId` = the tenancy OCID,
//! `timeCreatedGreaterThanOrEqualTo`, `limit`, `page`, items with `emailAddress`, `reason`
//! `UNKNOWN|HARDBOUNCE|SOFTBOUNCE|COMPLAINT|MANUAL|UNSUBSCRIBE`, `timeCreated`,
//! `timeLastSuppressed`, `messageId`, `errorDetail`). The fake server in the tests speaks exactly
//! these shapes, so a difference shows up as one place to change.
//!
//! **Deviation from the spec text:** the source holds no log OCID. Bounces and suppressed accepts
//! live in two different logs (`outboundrelayed`, `outboundaccepted`), so the search is scoped to
//! the compartment and filtered by record type instead; one credential then covers both.
//!
//! Nothing here keeps or prints the private key: it is parsed once into a signer with no way
//! back to its bytes, and no error text built here contains request headers.

use std::{sync::Once, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, SecondsFormat, Utc};
use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Class, DETAIL_MAX, EventKind, FeedbackEvent, ListReason};
use crate::mail::dkim::{self, SigningKey};

/// How a source is configured, as stored in `feedback_sources.config`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OciConfig {
    pub region: String,
    pub tenancy_ocid: String,
    pub user_ocid: String,
    /// Where the email domain's logs live; the suppression list is the tenancy's.
    pub compartment_ocid: String,
    pub fingerprint: String,
    /// Tests and the fake server only: one base URL for both services. Empty in production.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

/// One page of what the relay reported, and where the next one is.
#[derive(Debug, Default)]
pub struct Page {
    pub events: Vec<FeedbackEvent>,
    pub next: Option<String>,
    /// Records the reader could not use (no recipient, no time): counted, logged, never silent.
    pub unusable: usize,
    /// How far this page read, in the order the query sorts by: the resume point if the poller
    /// stops here. `None` for an empty page.
    pub cursor: Option<DateTime<Utc>>,
}

/// What a connection check could see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Check {
    pub log_records: usize,
    pub list_entries: usize,
}

/// Why a read failed, in the terms the poller acts on.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FetchError {
    /// 401 or 403: the credentials, the key, or the policy. Retrying will not help until fixed.
    #[error("OCI refused the credentials ({status}): {message}")]
    Auth { status: u16, message: String },
    /// Any other 4xx: the request is wrong for this tenancy (a bad compartment, a bad query).
    #[error("OCI rejected the request ({status}): {message}")]
    Rejected { status: u16, message: String },
    /// 429. `retry_after` is OCI's own, when it sent one.
    #[error("OCI is rate limiting this source")]
    RateLimited { retry_after: Option<Duration> },
    #[error("OCI failed on its side ({status})")]
    Server { status: u16 },
    /// A 2xx whose body is not what the API documents. Never an empty window.
    #[error("OCI's response could not be read: {0}")]
    Malformed(String),
    #[error("OCI could not be reached: {0}")]
    Transport(String),
    #[error("this source is configured wrongly: {0}")]
    Config(String),
}

/// A relay's feedback, read page by page. `since` and `until` bound the logs window.
pub trait FeedbackSource {
    fn poll_logs(
        &self,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        page: Option<&str>,
        limit: u32,
    ) -> impl Future<Output = Result<Page, FetchError>> + Send;

    fn list_suppressions(
        &self,
        since: Option<DateTime<Utc>>,
        page: Option<&str>,
        limit: u32,
    ) -> impl Future<Output = Result<Page, FetchError>> + Send;

    /// One small request to each side: proves the credentials and the compartment, changes nothing.
    fn check(&self) -> impl Future<Output = Result<Check, FetchError>> + Send;
}

pub struct OciSource {
    cfg: OciConfig,
    key: SigningKey,
    http: reqwest::Client,
    logging: reqwest::Url,
    control: reqwest::Url,
}

static PROVIDER: Once = Once::new();

impl OciSource {
    /// `private_key_pem` is the decrypted key; it is parsed here and not kept.
    pub fn new(cfg: OciConfig, private_key_pem: &str) -> Result<OciSource, FetchError> {
        let key = dkim::key_from_pem(private_key_pem)
            .map_err(|e| FetchError::Config(format!("the private key: {e}")))?;
        let (logging, control) = hosts(&cfg)?;
        // The mail transport's `ring` provider, installed for the one HTTPS client. An earlier
        // install (the transport's, or another source's) is fine: the first one wins.
        PROVIDER.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("paperwing-feedback")
            .build()
            .map_err(|e| FetchError::Config(e.without_url().to_string()))?;
        Ok(OciSource {
            cfg,
            key,
            http,
            logging,
            control,
        })
    }

    /// The `Authorization` header and friends for one request. `body` is the JSON a POST sends.
    fn signed(
        &self,
        method: reqwest::Method,
        url: &reqwest::Url,
        body: Option<&[u8]>,
    ) -> Result<Vec<(&'static str, String)>, FetchError> {
        let host = match url.port() {
            Some(p) => format!("{}:{p}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_owned(),
        };
        let target = match url.query() {
            Some(q) => format!("{} {}?{q}", method.as_str().to_lowercase(), url.path()),
            None => format!("{} {}", method.as_str().to_lowercase(), url.path()),
        };
        let date = Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        let mut headers = vec![("date", date.clone())];
        let mut lines = vec![
            format!("date: {date}"),
            format!("(request-target): {target}"),
            format!("host: {host}"),
        ];
        let mut names = "date (request-target) host".to_owned();
        if let Some(body) = body {
            let sha = STANDARD.encode(digest::digest(&digest::SHA256, body));
            let len = body.len().to_string();
            lines.push(format!("x-content-sha256: {sha}"));
            lines.push("content-type: application/json".to_owned());
            lines.push(format!("content-length: {len}"));
            names.push_str(" x-content-sha256 content-type content-length");
            headers.push(("x-content-sha256", sha));
        }
        let sig = dkim::sign_sha256(&self.key, lines.join("\n").as_bytes())
            .map_err(|_| FetchError::Config("the private key could not sign".to_owned()))?;
        headers.push((
            "authorization",
            format!(
                "Signature version=\"1\",keyId=\"{}/{}/{}\",algorithm=\"rsa-sha256\",\
                 headers=\"{names}\",signature=\"{}\"",
                self.cfg.tenancy_ocid,
                self.cfg.user_ocid,
                self.cfg.fingerprint,
                STANDARD.encode(sig)
            ),
        ));
        Ok(headers)
    }

    async fn send(
        &self,
        method: reqwest::Method,
        url: reqwest::Url,
        body: Option<Vec<u8>>,
    ) -> Result<(Value, Option<String>), FetchError> {
        let headers = self.signed(method.clone(), &url, body.as_deref())?;
        let mut req = self
            .http
            .request(method, url)
            .header("accept", "application/json");
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if let Some(body) = body {
            req = req.header("content-type", "application/json").body(body);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| FetchError::Transport(transport_reason(&e)))?;
        let status = resp.status();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let next = resp
            .headers()
            .get("opc-next-page")
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| FetchError::Transport(transport_reason(&e)))?;
        match status.as_u16() {
            200..=299 => serde_json::from_slice(&bytes)
                .map(|v| (v, next))
                .map_err(|_| FetchError::Malformed("the body is not JSON".to_owned())),
            401 | 403 => Err(FetchError::Auth {
                status: status.as_u16(),
                message: oci_message(&bytes),
            }),
            429 => Err(FetchError::RateLimited { retry_after }),
            500..=599 => Err(FetchError::Server {
                status: status.as_u16(),
            }),
            s => Err(FetchError::Rejected {
                status: s,
                message: oci_message(&bytes),
            }),
        }
    }
}

impl FeedbackSource for OciSource {
    async fn poll_logs(
        &self,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        page: Option<&str>,
        limit: u32,
    ) -> Result<Page, FetchError> {
        let mut url = self.logging.clone();
        url.set_path("/20190909/search");
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("limit", &limit.to_string());
            if let Some(p) = page {
                q.append_pair("page", p);
            }
        }
        let body = json!({
            "timeStart": since.to_rfc3339_opts(SecondsFormat::Millis, true),
            "timeEnd": until.to_rfc3339_opts(SecondsFormat::Millis, true),
            "searchQuery": log_query(&self.cfg.compartment_ocid),
            "isReturnFieldInfo": false,
        });
        let body = serde_json::to_vec(&body).expect("a JSON value serialises");
        let (v, next) = self.send(reqwest::Method::POST, url, Some(body)).await?;
        let mut page = parse_log_results(&v)?;
        page.next = next;
        Ok(page)
    }

    async fn list_suppressions(
        &self,
        since: Option<DateTime<Utc>>,
        page: Option<&str>,
        limit: u32,
    ) -> Result<Page, FetchError> {
        let mut url = self.control.clone();
        url.set_path("/20170907/suppressions");
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("compartmentId", &self.cfg.tenancy_ocid);
            q.append_pair("limit", &limit.to_string());
            q.append_pair("sortBy", "TIMECREATED");
            q.append_pair("sortOrder", "ASC");
            if let Some(t) = since {
                q.append_pair(
                    "timeCreatedGreaterThanOrEqualTo",
                    &t.to_rfc3339_opts(SecondsFormat::Millis, true),
                );
            }
            if let Some(p) = page {
                q.append_pair("page", p);
            }
        }
        let (v, next) = self.send(reqwest::Method::GET, url, None).await?;
        let mut page = parse_list(&v)?;
        page.next = next;
        Ok(page)
    }

    async fn check(&self) -> Result<Check, FetchError> {
        let now = Utc::now();
        let logs = self
            .poll_logs(now - chrono::Duration::hours(1), now, None, 10)
            .await?;
        let list = self.list_suppressions(None, None, 1).await?;
        Ok(Check {
            log_records: logs.events.len(),
            list_entries: list.events.len(),
        })
    }
}

/// The two base URLs: the override for both, or the regional hosts.
fn hosts(cfg: &OciConfig) -> Result<(reqwest::Url, reqwest::Url), FetchError> {
    let bad = |what: &str| FetchError::Config(what.to_owned());
    if let Some(e) = cfg.endpoint.as_deref().filter(|e| !e.is_empty()) {
        let u = reqwest::Url::parse(e).map_err(|_| bad("the endpoint is not a URL"))?;
        if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
            return Err(bad("the endpoint must be an http or https URL"));
        }
        return Ok((u.clone(), u));
    }
    let r = &cfg.region;
    if r.is_empty()
        || r.len() > 40
        || !r
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(bad("the region is not an OCI region identifier"));
    }
    let make = |host: String| {
        reqwest::Url::parse(&format!("https://{host}")).map_err(|_| bad("the region is not usable"))
    };
    Ok((
        make(format!("logging.{r}.oci.oraclecloud.com"))?,
        make(format!("ctrl.email.{r}.oci.oraclecloud.com"))?,
    ))
}

/// Records of the four kinds M3a reads, oldest first so a page boundary never skips ahead of
/// something unread. The compartment is an OCID, so it needs no escaping.
fn log_query(compartment: &str) -> String {
    format!(
        "search \"{compartment}\" | type='com.oraclecloud.emaildelivery.emaildomain.outbound*' \
         and (data.action='bounce' or data.action='complaint' or data.action='unsubscribe' \
         or (data.action='accept' and data.errorType='Recipient suppressed')) \
         | sort by datetime asc"
    )
}

/// A failure the operator will read, from whatever OCI said: its own `message`, trimmed, with no
/// control characters. Request headers and the key are never part of it.
fn oci_message(body: &[u8]) -> String {
    let text = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| "no message".to_owned());
    text.chars().filter(|c| !c.is_control()).take(200).collect()
}

fn transport_reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "the request timed out".to_owned()
    } else if e.is_connect() {
        "the connection failed".to_owned()
    } else {
        "the request failed".to_owned()
    }
}

fn malformed(what: &str) -> FetchError {
    FetchError::Malformed(what.to_owned())
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn time(v: &Value, key: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text(v, key)?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn clip(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(DETAIL_MAX)
        .collect()
}

/// `{ "results": [ { "data": {…} } ] }`: each row's record is `data.logContent` when it has one
/// and `data` itself otherwise. A body without `results` is malformed; an empty list is an
/// empty window.
pub(crate) fn parse_log_results(v: &Value) -> Result<Page, FetchError> {
    let rows = v
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("there is no results list"))?;
    let mut page = Page::default();
    for row in rows {
        let data = row
            .get("data")
            .ok_or_else(|| malformed("a row has no data"))?;
        let record = data.get("logContent").unwrap_or(data);
        match log_event(record, data) {
            Ok(Some(e)) => {
                page.cursor = page.cursor.max(Some(e.occurred_at));
                page.events.push(e);
            }
            Ok(None) => {}
            Err(()) => {
                tracing::warn!("a feedback log record had no recipient or no time and was skipped");
                page.unusable += 1;
            }
        }
    }
    Ok(page)
}

/// `Ok(None)`: a record kind M3a does not read. `Err`: one it does, without what it needs.
fn log_event(record: &Value, row: &Value) -> Result<Option<FeedbackEvent>, ()> {
    let Some(d) = record.get("data") else {
        return Ok(None);
    };
    let action = text(d, "action").unwrap_or_default().to_ascii_lowercase();
    let error_type = text(d, "errorType")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (kind, class) = match action.as_str() {
        "bounce" if error_type.contains("hard") => (EventKind::Bounce, Some(Class::Hard)),
        // An unrecognised class is soft: nothing is suppressed on a word we did not understand.
        "bounce" => (EventKind::Bounce, Some(Class::Soft)),
        "complaint" => (EventKind::Complaint, None),
        "unsubscribe" => (EventKind::Unsubscribe, None),
        "accept" if error_type.contains("suppressed") => (EventKind::SuppressedSend, None),
        _ => return Ok(None),
    };
    let recipient = text(d, "recipient").ok_or(())?.to_owned();
    let occurred_at = time(record, "time")
        .or_else(|| {
            row.get("datetime")
                .and_then(Value::as_i64)
                .and_then(DateTime::from_timestamp_millis)
        })
        .ok_or(())?;
    let message_ref = text(d, "messageId").map(str::to_owned);
    let external_id = match text(record, "id") {
        Some(id) => id.to_owned(),
        None => derived_id(&action, &recipient, message_ref.as_deref(), occurred_at),
    };
    Ok(Some(FeedbackEvent {
        external_id,
        kind,
        class,
        recipient,
        message_ref,
        accepted_at: time(d, "originalMessageAcceptedTime"),
        occurred_at,
        category: text(d, "bounceCategory").map(str::to_owned),
        code: text(d, "bounceCode").map(str::to_owned),
        detail: text(d, "smtpStatus")
            .or_else(|| text(d, "message"))
            .map(clip),
    }))
}

/// A record with no id of its own gets the same one every time it is read.
fn derived_id(action: &str, recipient: &str, message: Option<&str>, at: DateTime<Utc>) -> String {
    let basis = format!(
        "{action}|{}|{}|{}",
        recipient.to_ascii_lowercase(),
        message.unwrap_or_default(),
        at.to_rfc3339_opts(SecondsFormat::Millis, true)
    );
    let d = digest::digest(&digest::SHA256, basis.as_bytes());
    let hex: String = d.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("h:{hex}")
}

/// `ListSuppressions`: a JSON array of entries.
pub(crate) fn parse_list(v: &Value) -> Result<Page, FetchError> {
    let items = v
        .as_array()
        .ok_or_else(|| malformed("the suppression list is not an array"))?;
    let mut page = Page::default();
    for item in items {
        let (Some(address), Some(at)) = (
            text(item, "emailAddress"),
            time(item, "timeLastSuppressed").or_else(|| time(item, "timeCreated")),
        ) else {
            tracing::warn!("a suppression list entry had no address or no time and was skipped");
            page.unusable += 1;
            continue;
        };
        let reason = match text(item, "reason")
            .unwrap_or_default()
            .to_ascii_uppercase()
            .as_str()
        {
            "HARDBOUNCE" => ListReason::HardBounce,
            "SOFTBOUNCE" => ListReason::SoftBounce,
            "COMPLAINT" => ListReason::Complaint,
            "UNSUBSCRIBE" => ListReason::Unsubscribe,
            _ => ListReason::Other,
        };
        page.cursor = page
            .cursor
            .max(Some(time(item, "timeCreated").unwrap_or(at)));
        page.events.push(FeedbackEvent {
            external_id: format!(
                "list:{}:{}",
                address.to_ascii_lowercase(),
                at.to_rfc3339_opts(SecondsFormat::Millis, true)
            ),
            kind: EventKind::ListEntry(reason),
            class: None,
            recipient: address.to_owned(),
            message_ref: text(item, "messageId").map(str::to_owned),
            accepted_at: None,
            occurred_at: at,
            category: None,
            code: None,
            detail: text(item, "errorDetail").map(clip),
        });
    }
    Ok(page)
}
