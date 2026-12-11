// SPDX-License-Identifier: AGPL-3.0-only

//! Outgoing webhooks (spec §6): signed per the Standard Webhooks spec, retried with exponential
//! backoff for 24 hours, kept in a delivery log that can replay, and never sent to a private or
//! link-local address unless the operator turned that on.
//!
//! **How an event travels.** Code that has something to tell calls [`emit`], inside the
//! transaction that did the thing. That writes one `webhook_deliveries` row per endpoint that
//! listens for the type, so an event exists exactly when its cause committed. The worker
//! ([`run_until`]) claims due rows like it claims jobs, signs and posts each, and either marks it
//! `delivered`, or reschedules it, or, once the 24 hours are up, marks it `failed`. The row stays
//! as the log either way.
//!
//! **What an endpoint receives.** `POST` with a JSON body
//! `{"id", "type", "created_at", "workspace_id", "data"}` and the three Standard Webhooks headers:
//! `webhook-id` (the event, the same on every retry and on every endpoint, so a receiver can
//! dedupe), `webhook-timestamp` (seconds, fresh on every attempt) and `webhook-signature`
//! (`v1,` + base64 of HMAC-SHA256 over `{id}.{timestamp}.{body}`, keyed by the secret's bytes).
//!
//! **SSRF.** The host is resolved here, every address it resolves to must be public, and the
//! request is pinned to the address that was checked, so a name that answers differently the
//! second time cannot walk the request into the network. Redirects are not followed.

pub mod routes;

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Once},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{PgExecutor, PgPool};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::{
    crypto::{secrets::Secrets, tokens::hmac_sha256},
    worker,
};

/// What an endpoint can subscribe to. A type is added here and at the call that emits it.
pub const EVENT_TYPES: &[&str] = &[
    "contact.created",
    "contact.unsubscribed",
    "message.bounced",
    "message.complained",
    "campaign.paused",
    "webhook.test",
];

/// Deliveries claimed per pass.
const BATCH: i64 = 32;
/// A claim holds a delivery this long. A worker that dies mid-post leaves it to be retried.
const LEASE_SECS: i32 = 120;
const FIRST_BACKOFF_SECS: i64 = 30;
const MAX_BACKOFF_SECS: i64 = 2 * 3600;
const POST_TIMEOUT: Duration = Duration::from_secs(10);
const EVERY: Duration = Duration::from_secs(2);
/// Idempotency keys and old delivery log rows are swept at this age.
const KEEP_LOG_DAYS: i32 = 30;

/// Tells every listening endpoint of `workspace_id` about one event. Run it in the transaction
/// that caused the event.
pub async fn emit(
    db: impl PgExecutor<'_>,
    workspace_id: Uuid,
    event_type: &str,
    data: Value,
) -> sqlx::Result<()> {
    emit_many(db, workspace_id, event_type, vec![data]).await
}

/// [`emit`] for many events of one type in one statement (a bulk upsert creating contacts).
pub async fn emit_many(
    db: impl PgExecutor<'_>,
    workspace_id: Uuid,
    event_type: &str,
    data: Vec<Value>,
) -> sqlx::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    let now = Utc::now().to_rfc3339();
    let (ids, payloads): (Vec<Uuid>, Vec<Value>) = data
        .into_iter()
        .map(|d| {
            let id = Uuid::now_v7();
            (
                id,
                json!({
                    "id": format!("msg_{}", id.simple()),
                    "type": event_type,
                    "created_at": now,
                    "workspace_id": workspace_id,
                    "data": d,
                }),
            )
        })
        .unzip();
    sqlx::query(
        "insert into webhook_deliveries (id, workspace_id, endpoint_id, event_id, event_type, payload)
         select gen_random_uuid(), $1, e.id, t.event_id, $2, t.payload
           from webhook_endpoints e
          cross join unnest($3::uuid[], $4::jsonb[]) as t(event_id, payload)
          where e.workspace_id = $1 and e.enabled
            and (cardinality(e.events) = 0 or $2 = any(e.events))",
    )
    .bind(workspace_id)
    .bind(event_type)
    .bind(&ids)
    .bind(&payloads)
    .execute(db)
    .await?;
    Ok(())
}

/// A new endpoint secret, `whsec_` and standard base64 of 32 random bytes, as the Standard
/// Webhooks libraries expect.
pub fn new_secret() -> String {
    use rand::{TryRng, rngs::SysRng};
    let mut buf = [0u8; 32];
    SysRng.try_fill_bytes(&mut buf).expect("OS RNG unavailable");
    format!("whsec_{}", STANDARD.encode(buf))
}

/// The `webhook-signature` header value for one attempt.
pub fn sign(secret: &str, id: &str, timestamp: i64, body: &[u8]) -> String {
    let key = secret
        .strip_prefix("whsec_")
        .and_then(|b| STANDARD.decode(b).ok())
        // A secret that is not in the whsec form signs with its own bytes, so a hand-set one
        // still works rather than silently sending nothing.
        .unwrap_or_else(|| secret.as_bytes().to_vec());
    let mut msg = format!("{id}.{timestamp}.").into_bytes();
    msg.extend_from_slice(body);
    format!("v1,{}", STANDARD.encode(hmac_sha256(&key, &msg)))
}

/// Whether a request may be made to this address. Everything that is not a public unicast
/// address is refused: private, loopback, link-local, CGNAT, documentation, benchmarking,
/// multicast, broadcast, unspecified and the IPv4-mapped forms of all of them.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => public_v4(v4),
            None => public_v6(v6),
        },
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        // 100.64.0.0/10 carrier-grade NAT.
        || (a == 100 && (64..128).contains(&b))
        // 192.0.0.0/24 protocol assignments.
        || (a == 192 && b == 0 && c == 0)
        // 198.18.0.0/15 benchmarking.
        || (a == 198 && (18..20).contains(&b))
        // 240.0.0.0/4 reserved.
        || a >= 240)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let embedded =
        |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    // Forms that carry an IPv4 address take that address's verdict: ::a.b.c.d (also `::1`),
    // NAT64 64:ff9b::/96 and 6to4 2002::/16. On a network that translates them, they reach it.
    if s[..6].iter().all(|x| *x == 0) {
        return public_v4(embedded(s[6], s[7]));
    }
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6].iter().all(|x| *x == 0) {
        return public_v4(embedded(s[6], s[7]));
    }
    if s[0] == 0x2002 {
        return public_v4(embedded(s[1], s[2]));
    }
    let first = s[0];
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // fc00::/7 unique local, fe80::/10 link local.
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80
        // 2001:db8::/32 documentation, 2001::/32 Teredo.
        || (first == 0x2001 && (s[1] == 0x0db8 || s[1] == 0))
        // fec0::/10 site local, 100::/64 discard.
        || (first & 0xffc0) == 0xfec0
        || (first == 0x0100 && s[1..4].iter().all(|x| *x == 0)))
}

/// Why a URL cannot be an endpoint, or `None`. Checked when it is saved; delivery checks again,
/// against the addresses the name resolves to by then.
pub fn url_problem(url: &str, allow_private: bool) -> Option<&'static str> {
    let Ok(u) = url::Url::parse(url) else {
        return Some("is not a URL");
    };
    if u.scheme() != "https" && !(allow_private && u.scheme() == "http") {
        return Some("must start with https://");
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Some("must not carry a user name or password");
    }
    match u.host() {
        None => Some("has no host"),
        Some(url::Host::Ipv4(ip)) if !allow_private && !is_public(IpAddr::V4(ip)) => {
            Some("is a private address")
        }
        Some(url::Host::Ipv6(ip)) if !allow_private && !is_public(IpAddr::V6(ip)) => {
            Some("is a private address")
        }
        Some(url::Host::Domain(d))
            if !allow_private && (d == "localhost" || d.ends_with(".localhost")) =>
        {
            Some("is a private address")
        }
        _ => None,
    }
}

static PROVIDER: Once = Once::new();

/// What one attempt came to.
enum Attempt {
    Delivered(u16),
    /// Not 2xx, or not reached. `status` is the response's, if there was one.
    Failed {
        status: Option<u16>,
        error: String,
    },
}

async fn post(
    url: &str,
    allow_private: bool,
    headers: &[(&str, String)],
    body: Vec<u8>,
) -> Attempt {
    let fail = |error: String| Attempt::Failed {
        status: None,
        error,
    };
    let Ok(u) = url::Url::parse(url) else {
        return fail("the address is not a URL".to_owned());
    };
    let port = u.port_or_known_default().unwrap_or(443);
    // An address written as a literal is used as it is: `host_str` brackets an IPv6 one, and a
    // lookup of that fails. A name is resolved here, within a time limit, so a resolver that never
    // answers cannot hold the whole pass and outlive its lease.
    let (host, addrs): (String, Vec<SocketAddr>) = match u.host() {
        None => return fail("the address has no host".to_owned()),
        Some(url::Host::Ipv4(ip)) => (ip.to_string(), vec![SocketAddr::new(ip.into(), port)]),
        Some(url::Host::Ipv6(ip)) => (ip.to_string(), vec![SocketAddr::new(ip.into(), port)]),
        Some(url::Host::Domain(d)) => {
            let found = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::net::lookup_host((d.to_owned(), port)),
            )
            .await;
            match found {
                Ok(Ok(a)) => (d.to_owned(), a.collect()),
                _ => return fail("the host name did not resolve".to_owned()),
            }
        }
    };
    if addrs.is_empty() {
        return fail("the host name did not resolve".to_owned());
    }
    if !allow_private && addrs.iter().any(|a| !is_public(a.ip())) {
        return fail("the address is private, and private addresses are blocked".to_owned());
    }
    PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(POST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("paperwing-webhooks")
        // The pin below is the checked address; a proxy named in the environment would be dialled
        // by host name instead.
        .no_proxy()
        // Pinned to what was just checked.
        .resolve(&host, addrs[0])
        .build()
    {
        Ok(c) => c,
        Err(e) => return fail(e.without_url().to_string()),
    };
    let mut req = client
        .post(u)
        .header("content-type", "application/json")
        .body(body);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    match req.send().await {
        Ok(r) if r.status().is_success() => Attempt::Delivered(r.status().as_u16()),
        Ok(r) => Attempt::Failed {
            status: Some(r.status().as_u16()),
            error: format!("the endpoint answered {}", r.status().as_u16()),
        },
        Err(e) => fail(if e.is_timeout() {
            "the endpoint did not answer in time".to_owned()
        } else {
            "the endpoint could not be reached".to_owned()
        }),
    }
}

/// `30 * 2^(attempts - 1)` seconds, capped.
fn backoff_secs(attempts: i32) -> i64 {
    let n = u32::try_from(attempts.saturating_sub(1))
        .unwrap_or(0)
        .min(20);
    (FIRST_BACKOFF_SECS << n).min(MAX_BACKOFF_SECS)
}

#[derive(sqlx::FromRow)]
struct Due {
    id: Uuid,
    endpoint_id: Uuid,
    event_id: Uuid,
    payload: Value,
    attempts: i32,
    expired: bool,
}

/// Claims and delivers what is due. Returns how many it took.
pub async fn pass(db: &PgPool, secrets: &Arc<Secrets>, allow_private: bool) -> sqlx::Result<usize> {
    let due: Vec<Due> = sqlx::query_as(
        "update webhook_deliveries
            set attempts = attempts + 1, next_attempt_at = now() + make_interval(secs => $2)
          where id in (select id from webhook_deliveries
                        where state = 'pending' and next_attempt_at <= now()
                        order by next_attempt_at, id
                        for update skip locked
                        limit $1)
        returning id, endpoint_id, event_id, payload, attempts, (expires_at <= now()) as expired",
    )
    .bind(BATCH)
    .bind(LEASE_SECS)
    .fetch_all(db)
    .await?;
    let taken = due.len();
    let mut set = JoinSet::new();
    for d in due {
        let (db, secrets) = (db.clone(), Arc::clone(secrets));
        set.spawn(async move {
            if let Err(e) = deliver(&db, &secrets, allow_private, d).await {
                tracing::warn!(error = ?e, "a webhook delivery could not be recorded");
            }
        });
    }
    while set.join_next().await.is_some() {}
    Ok(taken)
}

async fn deliver(db: &PgPool, secrets: &Secrets, allow_private: bool, d: Due) -> sqlx::Result<()> {
    let endpoint: Option<(String, Vec<u8>, bool)> = sqlx::query_as(
        "select url, secret_encrypted, enabled from webhook_endpoints where id = $1",
    )
    .bind(d.endpoint_id)
    .fetch_optional(db)
    .await?;
    let Some((url, secret, enabled)) = endpoint else {
        return finish(db, d.id, false, None, Some("the endpoint was deleted")).await;
    };
    if !enabled {
        return finish(db, d.id, false, None, Some("the endpoint is switched off")).await;
    }
    let Ok(secret) = secrets
        .decrypt(&secret)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
    else {
        return finish(
            db,
            d.id,
            false,
            None,
            Some("the endpoint's secret cannot be read"),
        )
        .await;
    };
    let body = serde_json::to_vec(&d.payload).unwrap_or_default();
    let id = format!("msg_{}", d.event_id.simple());
    let ts = Utc::now().timestamp();
    let headers = [
        ("webhook-id", id.clone()),
        ("webhook-timestamp", ts.to_string()),
        ("webhook-signature", sign(&secret, &id, ts, &body)),
    ];
    match post(&url, allow_private, &headers, body).await {
        Attempt::Delivered(status) => finish(db, d.id, true, Some(status), None).await,
        Attempt::Failed { status, error } => {
            if d.expired {
                return finish(db, d.id, false, status, Some(&error)).await;
            }
            sqlx::query(
                "update webhook_deliveries
                    set next_attempt_at = now() + make_interval(secs => $2),
                        last_status = $3, last_error = $4
                  where id = $1",
            )
            .bind(d.id)
            .bind(backoff_secs(d.attempts) as f64)
            .bind(status.map(i32::from))
            .bind(error)
            .execute(db)
            .await?;
            Ok(())
        }
    }
}

async fn finish(
    db: &PgPool,
    id: Uuid,
    ok: bool,
    status: Option<u16>,
    error: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "update webhook_deliveries
            set state = $2, last_status = $3, last_error = $4,
                delivered_at = case when $2 = 'delivered' then now() end
          where id = $1",
    )
    .bind(id)
    .bind(if ok { "delivered" } else { "failed" })
    .bind(status.map(i32::from))
    .bind(error)
    .execute(db)
    .await?;
    Ok(())
}

/// The log and the idempotency table only grow; this keeps them to a month and a day.
async fn sweep(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(
        "delete from webhook_deliveries where state <> 'pending'
            and created_at < now() - make_interval(days => $1)",
    )
    .bind(KEEP_LOG_DAYS)
    .execute(db)
    .await?;
    sqlx::query("delete from idempotency_keys where created_at < now() - interval '24 hours'")
        .execute(db)
        .await?;
    Ok(())
}

pub async fn run_until(
    db: &PgPool,
    secrets: Arc<Secrets>,
    allow_private: bool,
    shutdown: impl Future<Output = ()>,
) {
    let mut shutdown = std::pin::pin!(shutdown);
    let mut swept = std::time::Instant::now() - Duration::from_secs(3600);
    loop {
        let busy = match pass(db, &secrets, allow_private).await {
            Ok(n) => n > 0,
            Err(e) => {
                tracing::error!(error = %e, "the webhook pass failed");
                false
            }
        };
        if swept.elapsed() >= Duration::from_secs(3600) {
            if let Err(e) = sweep(db).await {
                tracing::warn!(error = %e, "the webhook sweep failed");
            }
            swept = std::time::Instant::now();
        }
        if busy {
            continue;
        }
        let wait = EVERY + Duration::from_millis(worker::jitter(500) as u64);
        tokio::select! {
            biased;
            () = &mut shutdown => return,
            () = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_and_special_addresses_are_not_public() {
        for ip in [
            "10.0.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "198.18.0.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:10.0.0.1",
            "::ffff:127.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "2002:a9fe:a9fe::1",
            "::10.0.0.1",
            "2001::1",
            "fec0::1",
            "100::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "93.184.216.34", "2606:4700:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn a_url_must_be_https_and_not_private() {
        assert_eq!(url_problem("https://example.com/hook", false), None);
        assert!(url_problem("http://example.com/hook", false).is_some());
        assert!(url_problem("https://127.0.0.1/hook", false).is_some());
        assert!(url_problem("https://localhost/hook", false).is_some());
        assert!(url_problem("https://user:pw@example.com/", false).is_some());
        assert_eq!(url_problem("http://127.0.0.1:9/hook", true), None);
    }

    #[test]
    fn the_signature_follows_standard_webhooks() {
        // The Standard Webhooks reference vector.
        let secret = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
        let sig = sign(
            secret,
            "msg_p5jXN8AQM9LWM0D4loKWxJek",
            1614265330,
            br#"{"test": 2432232314}"#,
        );
        assert_eq!(sig, "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=");
    }

    #[test]
    fn the_backoff_doubles_and_stops_at_two_hours() {
        assert_eq!(backoff_secs(1), 30);
        assert_eq!(backoff_secs(2), 60);
        assert_eq!(backoff_secs(3), 120);
        assert_eq!(backoff_secs(30), 7200);
    }
}
