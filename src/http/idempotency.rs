// SPDX-License-Identifier: AGPL-3.0-only

//! `Idempotency-Key` on every workspace POST (spec §6).
//!
//! A POST under `/api/v1/workspaces/{id}/` that carries the header is claimed in
//! `idempotency_keys` before its handler runs. The same caller sending the same key and the same
//! request again gets the first answer back, marked `Idempotency-Replayed: true`, and the handler
//! does not run twice; the same key on a different request is `422 idempotency-key-reused`, and a
//! retry that lands while the first is still running is `409 request-in-progress`.
//!
//! Only a 2xx is kept. A refusal is released, so fixing the request and retrying with the same key
//! works, and nothing a handler refused is ever replayed to someone else.
//!
//! The row is keyed by the caller's credential too (a hash of the bearer token or the session
//! cookie), so a key is a private namespace: nobody can read another caller's stored response by
//! guessing a key. A request whose credential does not resolve right now, a revoked key included,
//! passes through to its handler's 401: it gets no replay and writes nothing.
//!
//! Some routes are never kept (`never_kept`): the ones that answer with a secret shown once. And
//! erasing a person deletes the workspace's stored answers, since they can hold their address.
//!
//! Sits inside the CSRF gate and outside the handlers, so a replay has already passed CSRF.

use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use axum_extra::extract::CookieJar;
use uuid::Uuid;

use crate::{
    app::AppState,
    auth::{self, api_keys, sessions},
    crypto::tokens::sha256,
    error::{ApiError, FieldError},
};

const HEADER: &str = "idempotency-key";
/// The longest request body kept in memory to hash it. A batch of 10,000 contacts is a few MB.
const MAX_BODY: usize = 16 * 1024 * 1024;
/// The longest response kept to replay.
const MAX_REPLAY: usize = 8 * 1024 * 1024;
/// A `running` row this old belongs to a handler that died, and the next call takes it over.
const STALE_SECS: i32 = 300;

/// `{workspace}` out of `/api/v1/workspaces/{workspace}/...`.
fn workspace_of(path: &str) -> Option<Uuid> {
    path.strip_prefix("/api/v1/workspaces/")?
        .split('/')
        .next()?
        .parse()
        .ok()
}

/// Routes whose answer is a secret shown once, or a whole export. Never stored: an API key or a
/// signing secret must not sit in a table for a day, and an export is streamed and large.
fn never_kept(path: &str) -> bool {
    [
        "/api-keys",
        "/rotate-secret",
        "/webhooks",
        "/invitations",
        // The invite link carries the bearer token itself.
        "/invites",
        "/export",
    ]
    .iter()
    .any(|tail| path.ends_with(tail))
}

/// A hash of the credential, and only if it is good right now. A key that has been revoked, or a
/// session that has ended, gets no replay and no claim: the request goes to its handler's 401.
/// Only the bearer token or the session cookie counts, so callers who share a proxy's `Basic`
/// header do not share a namespace.
async fn credential(state: &AppState, headers: &HeaderMap) -> Option<Vec<u8>> {
    if let Some(key) = auth::bearer(headers) {
        let found = api_keys::resolve(&state.pool, key).await.ok().flatten();
        return found.map(|_| sha256(key.as_bytes()).to_vec());
    }
    let jar = CookieJar::from_headers(headers);
    let cookie = jar.get(sessions::COOKIE_NAME)?;
    let live = sessions::resolve(&state.pool, cookie.value())
        .await
        .ok()
        .flatten();
    live.map(|_| sha256(cookie.value().as_bytes()).to_vec())
}

pub async fn layer(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if req.method() != Method::POST {
        return next.run(req).await;
    }
    let Some(raw_key) = req.headers().get(HEADER).cloned() else {
        return next.run(req).await;
    };
    let Some(workspace_id) = workspace_of(req.uri().path()) else {
        return next.run(req).await;
    };
    // An upload is streamed to disk by its handler; buffering it here would defeat that.
    let multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/"));
    if multipart || never_kept(req.uri().path()) {
        return next.run(req).await;
    }
    // Checked before the body is read, so a stranger cannot make this buffer megabytes or write
    // a row.
    let Some(fingerprint) = credential(&state, req.headers()).await else {
        return next.run(req).await;
    };
    let key = match raw_key.to_str() {
        Ok(k) if (1..=255).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_graphic()) => {
            k.to_owned()
        }
        _ => {
            return ApiError::Validation(vec![FieldError::new(
                "Idempotency-Key",
                "must be 1 to 255 visible ASCII characters",
            )])
            .into_response();
        }
    };

    let (parts, body) = req.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_BODY).await else {
        return ApiError::PayloadTooLarge {
            code: "payload-too-large",
            detail: format!("a request with an Idempotency-Key may be at most {MAX_BODY} bytes"),
        }
        .into_response();
    };
    let mut hashed = Vec::with_capacity(bytes.len() + 128);
    hashed.extend_from_slice(
        parts
            .uri
            .path_and_query()
            .map_or("", |p| p.as_str())
            .as_bytes(),
    );
    hashed.push(0);
    hashed.extend_from_slice(&bytes);
    let request_hash = sha256(&hashed).to_vec();

    let claimed = sqlx::query_scalar::<_, bool>(
        "insert into idempotency_keys (workspace_id, fingerprint, key, request_hash)
         values ($1, $2, $3, $4)
         on conflict (workspace_id, fingerprint, key) do update
            set request_hash = excluded.request_hash, created_at = now()
          where idempotency_keys.state = 'running'
            and idempotency_keys.created_at < now() - make_interval(secs => $5)
         returning true",
    )
    .bind(workspace_id)
    .bind(&fingerprint)
    .bind(&key)
    .bind(&request_hash)
    .bind(STALE_SECS)
    .fetch_optional(&state.pool)
    .await;
    match claimed {
        Err(e) => return ApiError::from(e).into_response(),
        Ok(Some(_)) => {}
        Ok(None) => return replay(&state, workspace_id, &fingerprint, &key, &request_hash).await,
    }

    // Run and record in a task of its own. A client that gives up drops this future, and a
    // handler cut off half way would leave the key `running` until the takeover, with the work
    // done or not done and nothing to say which.
    let req = Request::from_parts(parts, Body::from(bytes));
    let task = tokio::spawn(async move {
        let res = next.run(req).await;
        keep(&state, workspace_id, &fingerprint, &key, res).await
    });
    task.await.unwrap_or_else(|_| {
        ApiError::Internal(anyhow::anyhow!("a request task failed")).into_response()
    })
}

/// Stores a 2xx, releases anything else, and hands the response back.
async fn keep(
    state: &AppState,
    workspace_id: Uuid,
    fingerprint: &[u8],
    key: &str,
    res: Response,
) -> Response {
    let (head, body) = res.into_parts();
    let Ok(out) = to_bytes(body, MAX_REPLAY).await else {
        release(state, workspace_id, fingerprint, key).await;
        return ApiError::Internal(anyhow::anyhow!("a response too large to keep")).into_response();
    };
    if head.status.is_success() {
        let content_type = head
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let saved = sqlx::query(
            "update idempotency_keys set state = 'done', status = $4, content_type = $5, body = $6
              where workspace_id = $1 and fingerprint = $2 and key = $3",
        )
        .bind(workspace_id)
        .bind(fingerprint)
        .bind(key)
        .bind(i32::from(head.status.as_u16()))
        .bind(content_type)
        .bind(out.to_vec())
        .execute(&state.pool)
        .await;
        if let Err(e) = saved {
            // The handler already ran. Free the key so a retry runs it again rather than hang on
            // a row that will never finish; the caller got its answer either way.
            tracing::warn!(error = ?e, "could not keep an idempotent response");
            release(state, workspace_id, fingerprint, key).await;
        }
    } else {
        release(state, workspace_id, fingerprint, key).await;
    }
    Response::from_parts(head, Body::from(out))
}

async fn release(state: &AppState, workspace_id: Uuid, fingerprint: &[u8], key: &str) {
    let _ = sqlx::query(
        "delete from idempotency_keys where workspace_id = $1 and fingerprint = $2 and key = $3",
    )
    .bind(workspace_id)
    .bind(fingerprint)
    .bind(key)
    .execute(&state.pool)
    .await;
}

type Stored = (
    Vec<u8>,
    String,
    Option<i32>,
    Option<String>,
    Option<Vec<u8>>,
);

async fn replay(
    state: &AppState,
    workspace_id: Uuid,
    fingerprint: &[u8],
    key: &str,
    request_hash: &[u8],
) -> Response {
    let row = sqlx::query_as::<_, Stored>(
        "select request_hash, state, status, content_type, body from idempotency_keys
          where workspace_id = $1 and fingerprint = $2 and key = $3",
    )
    .bind(workspace_id)
    .bind(fingerprint)
    .bind(key)
    .fetch_optional(&state.pool)
    .await;
    let (stored_hash, state_name, status, content_type, body) = match row {
        Ok(Some(r)) => r,
        // Released between the claim and this read: the caller can simply send it again.
        Ok(None) => return ApiError::Conflict("request-in-progress").into_response(),
        Err(e) => return ApiError::from(e).into_response(),
    };
    if stored_hash != request_hash {
        return ApiError::Unprocessable("idempotency-key-reused").into_response();
    }
    if state_name != "done" {
        let mut res = ApiError::Conflict("request-in-progress").into_response();
        res.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return res;
    }
    let status = status
        .and_then(|s| u16::try_from(s).ok())
        .and_then(|s| StatusCode::from_u16(s).ok())
        .unwrap_or(StatusCode::OK);
    let mut res = Response::new(Body::from(body.unwrap_or_default()));
    *res.status_mut() = status;
    if let Some(ct) = content_type.and_then(|c| HeaderValue::from_str(&c).ok()) {
        res.headers_mut().insert(header::CONTENT_TYPE, ct);
    }
    res.headers_mut()
        .insert("idempotency-replayed", HeaderValue::from_static("true"));
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_workspace_is_read_from_the_path() {
        let id = Uuid::now_v7();
        assert_eq!(
            workspace_of(&format!("/api/v1/workspaces/{id}/contacts:batchUpsert")),
            Some(id)
        );
        assert_eq!(workspace_of("/api/v1/workspaces/not-a-uuid/contacts"), None);
        assert_eq!(workspace_of("/api/v1/auth/login"), None);
    }
}
