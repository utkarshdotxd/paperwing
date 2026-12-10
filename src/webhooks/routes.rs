// SPDX-License-Identifier: AGPL-3.0-only

//! The webhook endpoint API. An endpoint holds a secret and points at a URL that may carry a
//! token, so every route here takes an admin and nothing returns the secret except the call that
//! made or rotated it.

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{delete, get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::FromRow;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{EVENT_TYPES, new_secret, url_problem};
use crate::{
    app::AppState,
    audit::{self, AuditEvent, actions},
    auth::{Principal, authorize},
    error::{ApiError, ApiJson, ApiPath, ApiQuery, ApiResult, FieldError},
    http::request_meta::RequestMeta,
    workspaces::roles::Role,
};

/// Endpoints per workspace. Every event fans out to each, so this bounds the multiplier.
const MAX_ENDPOINTS: i64 = 20;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/workspaces/{workspace_id}/webhook-event-types",
            get(event_types),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/webhooks",
            get(list_endpoints).post(create_endpoint),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/webhooks/{id}",
            get(get_endpoint).patch(update_endpoint),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/webhooks/{id}",
            delete(delete_endpoint),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/webhooks/{id}/rotate-secret",
            post(rotate_secret),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/webhooks/{id}/test",
            post(send_test),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/webhooks/{id}/deliveries",
            get(list_deliveries),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/webhook-deliveries/{id}/replay",
            post(replay),
        )
}

#[derive(Serialize, ToSchema)]
pub struct EventTypes {
    pub types: Vec<&'static str>,
}

#[derive(Serialize, ToSchema, FromRow)]
pub struct Endpoint {
    pub id: Uuid,
    pub url: String,
    pub description: String,
    /// Empty means every event type.
    pub events: Vec<String>,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct Endpoints {
    pub items: Vec<Endpoint>,
}

#[derive(Serialize, ToSchema)]
pub struct CreatedEndpoint {
    pub endpoint: Endpoint,
    /// `whsec_…`. Shown this once.
    pub secret: String,
}

#[derive(Serialize, ToSchema)]
pub struct RotatedSecret {
    /// `whsec_…`. Shown this once; the old one stops working at once.
    pub secret: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewEndpoint {
    pub url: String,
    pub description: Option<String>,
    /// Event types to hear. Leave out, or send none, for all of them.
    pub events: Option<Vec<String>>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EndpointPatch {
    pub url: Option<String>,
    pub description: Option<String>,
    pub events: Option<Vec<String>>,
    pub enabled: Option<bool>,
}

const COLUMNS: &str = "id, url, description, events, enabled, created_at, updated_at";

fn check(
    state: &AppState,
    url: Option<&str>,
    description: Option<&str>,
    events: Option<&[String]>,
) -> ApiResult<()> {
    let mut errors = Vec::new();
    if let Some(u) = url {
        if u.len() > 2000 {
            errors.push(FieldError::new("url", "must be at most 2000 characters"));
        } else if let Some(why) = url_problem(u, state.config.webhook_allow_private) {
            errors.push(FieldError::new("url", why));
        }
    }
    if description.is_some_and(|d| d.chars().count() > 200) {
        errors.push(FieldError::new(
            "description",
            "must be at most 200 characters",
        ));
    }
    for e in events.unwrap_or_default() {
        if !EVENT_TYPES.contains(&e.as_str()) {
            errors.push(FieldError::new(
                "events",
                format!("{e} is not an event type"),
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ApiError::Validation(errors))
    }
}

async fn audited(
    db: impl sqlx::PgExecutor<'_>,
    meta: &RequestMeta,
    principal: &Principal,
    ws: Uuid,
    action: &'static str,
    id: Uuid,
) -> ApiResult<()> {
    audit::record(
        db,
        meta,
        AuditEvent {
            workspace_id: Some(ws),
            actor: principal.actor(),
            action,
            target_type: Some("webhook"),
            target_id: Some(id.to_string()),
            // Not the URL: a path can carry a token.
            metadata: json!({}),
        },
    )
    .await?;
    Ok(())
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/webhook-event-types",
    operation_id = "list_webhook_event_types",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    responses((status = 200, body = EventTypes)),
)]
pub async fn event_types(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath(ws): ApiPath<Uuid>,
) -> ApiResult<Json<EventTypes>> {
    authorize(&state.pool, &principal, ws, Role::Viewer).await?;
    Ok(Json(EventTypes {
        types: EVENT_TYPES.to_vec(),
    }))
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/webhooks",
    operation_id = "list_webhooks",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    responses(
        (status = 200, body = Endpoints),
        (status = 403, description = "insufficient-role: this takes admin"),
    ),
)]
pub async fn list_endpoints(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath(ws): ApiPath<Uuid>,
) -> ApiResult<Json<Endpoints>> {
    authorize(&state.pool, &principal, ws, Role::Admin).await?;
    let items = sqlx::query_as::<_, Endpoint>(sqlx::AssertSqlSafe(format!(
        "select {COLUMNS} from webhook_endpoints where workspace_id = $1 order by created_at, id"
    )))
    .bind(ws)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(Endpoints { items }))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/webhooks",
    operation_id = "create_webhook",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    request_body = NewEndpoint,
    responses(
        (status = 201, body = CreatedEndpoint),
        (status = 403, description = "insufficient-role: this takes admin"),
        (status = 409, description = "too-many-webhooks: twenty is the most"),
        (status = 422, description = "a URL that is not https, or is private; an unknown event type"),
    ),
)]
pub async fn create_endpoint(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath(ws): ApiPath<Uuid>,
    ApiJson(input): ApiJson<NewEndpoint>,
) -> ApiResult<(StatusCode, Json<CreatedEndpoint>)> {
    let mut tx = state.pool.begin().await?;
    authorize(&mut *tx, &principal, ws, Role::Admin).await?;
    check(
        &state,
        Some(&input.url),
        input.description.as_deref(),
        input.events.as_deref(),
    )?;
    let have: i64 =
        sqlx::query_scalar("select count(*) from webhook_endpoints where workspace_id = $1")
            .bind(ws)
            .fetch_one(&mut *tx)
            .await?;
    if have >= MAX_ENDPOINTS {
        return Err(ApiError::Conflict("too-many-webhooks"));
    }
    let secret = new_secret();
    let id = Uuid::now_v7();
    let endpoint = sqlx::query_as::<_, Endpoint>(sqlx::AssertSqlSafe(format!(
        "insert into webhook_endpoints (id, workspace_id, url, description, events, secret_encrypted)
         values ($1, $2, $3, $4, $5, $6) returning {COLUMNS}"
    )))
    .bind(id)
    .bind(ws)
    .bind(input.url.trim())
    .bind(input.description.unwrap_or_default().trim())
    .bind(input.events.unwrap_or_default())
    .bind(state.secrets.encrypt(secret.as_bytes()))
    .fetch_one(&mut *tx)
    .await?;
    audited(
        &mut *tx,
        &meta,
        &principal,
        ws,
        actions::WEBHOOK_CREATED,
        id,
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedEndpoint { endpoint, secret }),
    ))
}

async fn load(db: impl sqlx::PgExecutor<'_>, ws: Uuid, id: Uuid) -> ApiResult<Endpoint> {
    sqlx::query_as::<_, Endpoint>(sqlx::AssertSqlSafe(format!(
        "select {COLUMNS} from webhook_endpoints where workspace_id = $1 and id = $2"
    )))
    .bind(ws)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(ApiError::NotFound)
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/webhooks/{id}",
    operation_id = "get_webhook",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Endpoint id"),
    ),
    responses((status = 200, body = Endpoint), (status = 404, description = "no such endpoint")),
)]
pub async fn get_endpoint(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Endpoint>> {
    authorize(&state.pool, &principal, ws, Role::Admin).await?;
    Ok(Json(load(&state.pool, ws, id).await?))
}

#[utoipa::path(
    patch,
    path = "/api/v1/workspaces/{workspace_id}/webhooks/{id}",
    operation_id = "update_webhook",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Endpoint id"),
    ),
    request_body = EndpointPatch,
    responses(
        (status = 200, body = Endpoint),
        (status = 404, description = "no such endpoint"),
        (status = 422, description = "a URL that is not https, or is private; an unknown event type"),
    ),
)]
pub async fn update_endpoint(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(input): ApiJson<EndpointPatch>,
) -> ApiResult<Json<Endpoint>> {
    let mut tx = state.pool.begin().await?;
    authorize(&mut *tx, &principal, ws, Role::Admin).await?;
    check(
        &state,
        input.url.as_deref(),
        input.description.as_deref(),
        input.events.as_deref(),
    )?;
    let endpoint = sqlx::query_as::<_, Endpoint>(sqlx::AssertSqlSafe(format!(
        "update webhook_endpoints
            set url = coalesce($3, url), description = coalesce($4, description),
                events = coalesce($5, events), enabled = coalesce($6, enabled), updated_at = now()
          where workspace_id = $1 and id = $2
      returning {COLUMNS}"
    )))
    .bind(ws)
    .bind(id)
    .bind(input.url.as_deref().map(str::trim))
    .bind(input.description.as_deref().map(str::trim))
    .bind(input.events)
    .bind(input.enabled)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::NotFound)?;
    audited(
        &mut *tx,
        &meta,
        &principal,
        ws,
        actions::WEBHOOK_UPDATED,
        id,
    )
    .await?;
    tx.commit().await?;
    Ok(Json(endpoint))
}

#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{workspace_id}/webhooks/{id}",
    operation_id = "delete_webhook",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Endpoint id"),
    ),
    responses((status = 204, description = "Deleted, with its delivery log"), (status = 404, description = "no such endpoint")),
)]
pub async fn delete_endpoint(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let mut tx = state.pool.begin().await?;
    authorize(&mut *tx, &principal, ws, Role::Admin).await?;
    let gone = sqlx::query("delete from webhook_endpoints where workspace_id = $1 and id = $2")
        .bind(ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    sqlx::query("delete from webhook_deliveries where workspace_id = $1 and endpoint_id = $2")
        .bind(ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audited(
        &mut *tx,
        &meta,
        &principal,
        ws,
        actions::WEBHOOK_DELETED,
        id,
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/webhooks/{id}/rotate-secret",
    operation_id = "rotate_webhook_secret",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Endpoint id"),
    ),
    responses((status = 200, body = RotatedSecret), (status = 404, description = "no such endpoint")),
)]
pub async fn rotate_secret(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<RotatedSecret>> {
    let mut tx = state.pool.begin().await?;
    authorize(&mut *tx, &principal, ws, Role::Admin).await?;
    let secret = new_secret();
    let done = sqlx::query(
        "update webhook_endpoints set secret_encrypted = $3, updated_at = now()
          where workspace_id = $1 and id = $2",
    )
    .bind(ws)
    .bind(id)
    .bind(state.secrets.encrypt(secret.as_bytes()))
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    audited(
        &mut *tx,
        &meta,
        &principal,
        ws,
        actions::WEBHOOK_SECRET_ROTATED,
        id,
    )
    .await?;
    tx.commit().await?;
    Ok(Json(RotatedSecret { secret }))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/webhooks/{id}/test",
    operation_id = "test_webhook",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Endpoint id"),
    ),
    responses(
        (status = 202, description = "A `webhook.test` event is queued for this endpoint alone; see its delivery log."),
        (status = 404, description = "no such endpoint"),
    ),
)]
pub async fn send_test(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    authorize(&state.pool, &principal, ws, Role::Admin).await?;
    load(&state.pool, ws, id).await?;
    let event_id = Uuid::now_v7();
    let payload = json!({
        "id": format!("msg_{}", event_id.simple()),
        "type": "webhook.test",
        "created_at": Utc::now().to_rfc3339(),
        "workspace_id": ws,
        "data": { "message": "This is a test event from Paperwing." },
    });
    sqlx::query(
        "insert into webhook_deliveries (id, workspace_id, endpoint_id, event_id, event_type, payload)
         values ($1, $2, $3, $4, 'webhook.test', $5)",
    )
    .bind(Uuid::now_v7())
    .bind(ws)
    .bind(id)
    .bind(event_id)
    .bind(payload)
    .execute(&state.pool)
    .await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveriesQuery {
    /// `pending`, `delivered` or `failed`.
    pub state: Option<String>,
    /// 1 to 200; 50 when absent.
    pub limit: Option<i64>,
}

#[derive(Serialize, ToSchema, FromRow)]
pub struct Delivery {
    pub id: Uuid,
    /// The event's id, the same on every endpoint and every retry.
    pub event_id: Uuid,
    pub event_type: String,
    pub state: String,
    pub attempts: i32,
    pub last_status: Option<i32>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub next_attempt_at: DateTime<Utc>,
    pub delivered_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct Deliveries {
    pub items: Vec<Delivery>,
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/webhooks/{id}/deliveries",
    operation_id = "list_webhook_deliveries",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Endpoint id"),
        ("state" = Option<String>, Query, description = "pending, delivered or failed"),
        ("limit" = Option<i64>, Query, description = "1 to 200; 50 when absent"),
    ),
    responses(
        (status = 200, body = Deliveries, description = "Newest first"),
        (status = 404, description = "no such endpoint"),
        (status = 422, description = "a state or limit out of range"),
    ),
)]
pub async fn list_deliveries(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
    ApiQuery(q): ApiQuery<DeliveriesQuery>,
) -> ApiResult<Json<Deliveries>> {
    authorize(&state.pool, &principal, ws, Role::Admin).await?;
    load(&state.pool, ws, id).await?;
    let mut errors = Vec::new();
    if q.state
        .as_deref()
        .is_some_and(|s| !["pending", "delivered", "failed"].contains(&s))
    {
        errors.push(FieldError::new(
            "state",
            "must be pending, delivered or failed",
        ));
    }
    let limit = q.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        errors.push(FieldError::new("limit", "must be between 1 and 200"));
    }
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }
    let items = sqlx::query_as::<_, Delivery>(
        "select id, event_id, event_type, state, attempts, last_status, last_error, created_at,
                next_attempt_at, delivered_at
           from webhook_deliveries
          where workspace_id = $1 and endpoint_id = $2 and ($3::text is null or state = $3)
          order by created_at desc, id limit $4",
    )
    .bind(ws)
    .bind(id)
    .bind(q.state)
    .bind(limit)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(Deliveries { items }))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/webhook-deliveries/{id}/replay",
    operation_id = "replay_webhook_delivery",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Delivery id"),
    ),
    responses(
        (status = 202, description = "Queued to be sent again, with the same event id, for another 24 hours of retries."),
        (status = 404, description = "no such delivery, or it is still waiting to be sent"),
    ),
)]
pub async fn replay(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    authorize(&state.pool, &principal, ws, Role::Admin).await?;
    let done = sqlx::query(
        "update webhook_deliveries
            set state = 'pending', attempts = 0, next_attempt_at = now(),
                expires_at = now() + interval '24 hours', delivered_at = null,
                last_status = null, last_error = null
          where workspace_id = $1 and id = $2 and state <> 'pending'",
    )
    .bind(ws)
    .bind(id)
    .execute(&state.pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(StatusCode::ACCEPTED)
}
