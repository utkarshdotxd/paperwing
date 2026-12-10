// SPDX-License-Identifier: AGPL-3.0-only

//! The workspace's limits (spec M3b §4.2) and the notices the net writes (§4.4). Reading either
//! takes a member; changing the limits takes an admin.

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::FromRow;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{MAX_COMPLAINT_RATE, MAX_HARD_BOUNCE_RATE, MIN_SAMPLE};
use crate::{
    app::AppState,
    audit::{self, AuditEvent, actions},
    auth::{Principal, authorize},
    error::{ApiError, ApiJson, ApiPath, ApiResult, FieldError},
    http::request_meta::RequestMeta,
    workspaces::roles::Role,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/workspaces/{workspace_id}/safety",
            get(get_safety).put(put_safety),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/notices",
            get(list_notices),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/notices/read",
            axum::routing::post(read_notices),
        )
}

/// The limits that stop a campaign. Percent of the messages sent.
#[derive(Serialize, Deserialize, ToSchema, FromRow)]
#[serde(deny_unknown_fields)]
pub struct Safety {
    /// `false` turns the automatic pause off; the report still shows the rates.
    pub auto_pause: bool,
    /// Rates are judged only over this many messages sent or more. 100 to 1,000,000.
    pub min_sample: i32,
    /// Percent. Over it, the campaign is paused. Above 0, at most 100.
    pub max_complaint_rate: f64,
    /// Percent of the addresses mailed that bounced for good.
    pub max_hard_bounce_rate: f64,
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/safety",
    operation_id = "get_safety",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    responses(
        (status = 200, description = "The limits, or the defaults when none were set", body = Safety),
        (status = 404, description = "not a member, or no such workspace"),
    ),
)]
pub async fn get_safety(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath(workspace_id): ApiPath<Uuid>,
) -> ApiResult<Json<Safety>> {
    authorize(&state.pool, &principal, workspace_id, Role::Viewer).await?;
    let row: Option<Safety> = sqlx::query_as(
        "select auto_pause, min_sample, max_complaint_rate::float8 as max_complaint_rate,
                max_hard_bounce_rate::float8 as max_hard_bounce_rate
           from workspace_safety where workspace_id = $1",
    )
    .bind(workspace_id)
    .fetch_optional(&state.pool)
    .await?;
    Ok(Json(row.unwrap_or(Safety {
        auto_pause: true,
        min_sample: MIN_SAMPLE,
        max_complaint_rate: MAX_COMPLAINT_RATE,
        max_hard_bounce_rate: MAX_HARD_BOUNCE_RATE,
    })))
}

#[utoipa::path(
    put,
    path = "/api/v1/workspaces/{workspace_id}/safety",
    operation_id = "put_safety",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    request_body = Safety,
    responses(
        (status = 200, description = "Saved", body = Safety),
        (status = 403, description = "insufficient-role: the limits take admin"),
        (status = 404, description = "not a member, or no such workspace"),
        (status = 422, description = "a limit out of range"),
    ),
)]
pub async fn put_safety(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath(workspace_id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<Safety>,
) -> ApiResult<Json<Safety>> {
    let mut errors = Vec::new();
    let mut bad = |field: &str, message: &str| {
        errors.push(FieldError {
            field: field.to_owned(),
            message: message.to_owned(),
        })
    };
    if !(100..=1_000_000).contains(&input.min_sample) {
        bad("min_sample", "must be between 100 and 1,000,000");
    }
    for (f, v) in [
        ("max_complaint_rate", input.max_complaint_rate),
        ("max_hard_bounce_rate", input.max_hard_bounce_rate),
    ] {
        if !(v > 0.0 && v <= 100.0) {
            bad(f, "must be above 0 and at most 100");
        }
    }
    let mut tx = state.pool.begin().await?;
    authorize(&mut *tx, &principal, workspace_id, Role::Admin).await?;
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }
    sqlx::query(
        "insert into workspace_safety (workspace_id, auto_pause, min_sample, max_complaint_rate,
                                       max_hard_bounce_rate)
         values ($1, $2, $3, $4::numeric(6,3), $5::numeric(6,3))
         on conflict (workspace_id) do update set auto_pause = $2, min_sample = $3,
             max_complaint_rate = $4::numeric(6,3), max_hard_bounce_rate = $5::numeric(6,3),
             updated_at = now()",
    )
    .bind(workspace_id)
    .bind(input.auto_pause)
    .bind(input.min_sample)
    .bind(input.max_complaint_rate)
    .bind(input.max_hard_bounce_rate)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        &meta,
        AuditEvent {
            workspace_id: Some(workspace_id),
            actor: principal.actor(),
            action: actions::SAFETY_UPDATED,
            target_type: Some("workspace"),
            target_id: Some(workspace_id.to_string()),
            metadata: json!({
                "auto_pause": input.auto_pause,
                "min_sample": input.min_sample,
                "max_complaint_rate": input.max_complaint_rate,
                "max_hard_bounce_rate": input.max_hard_bounce_rate,
            }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(input))
}

/// One thing the product tells the workspace.
#[derive(Serialize, ToSchema, FromRow)]
pub struct Notice {
    pub id: Uuid,
    /// `campaign_auto_paused`.
    pub kind: String,
    pub campaign_id: Option<Uuid>,
    pub title: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
    pub read_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct Notices {
    /// Newest first, at most 50.
    pub data: Vec<Notice>,
    pub unread: i64,
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/notices",
    operation_id = "list_notices",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    responses(
        (status = 200, description = "The newest notices and how many are unread", body = Notices),
        (status = 404, description = "not a member, or no such workspace"),
    ),
)]
pub async fn list_notices(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath(workspace_id): ApiPath<Uuid>,
) -> ApiResult<Json<Notices>> {
    authorize(&state.pool, &principal, workspace_id, Role::Viewer).await?;
    let data: Vec<Notice> = sqlx::query_as(
        "select id, kind, campaign_id, title, body, created_at, read_at from notices
          where workspace_id = $1 order by created_at desc, id desc limit 50",
    )
    .bind(workspace_id)
    .fetch_all(&state.pool)
    .await?;
    let unread: i64 = sqlx::query_scalar(
        "select count(*) from notices where workspace_id = $1 and read_at is null",
    )
    .bind(workspace_id)
    .fetch_one(&state.pool)
    .await?;
    Ok(Json(Notices { data, unread }))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/notices/read",
    operation_id = "read_notices",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    responses(
        (status = 204, description = "Every notice is marked read"),
        (status = 404, description = "not a member, or no such workspace"),
    ),
)]
pub async fn read_notices(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath(workspace_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    authorize(&state.pool, &principal, workspace_id, Role::Viewer).await?;
    sqlx::query("update notices set read_at = now() where workspace_id = $1 and read_at is null")
        .bind(workspace_id)
        .execute(&state.pool)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
