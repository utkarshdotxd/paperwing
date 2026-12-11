// SPDX-License-Identifier: AGPL-3.0-only

//! The flow API (spec M4 §4). A viewer reads, an editor keeps drafts and posts events, an admin
//! publishes, pauses, resumes and archives: publishing is what starts mail going out.

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, types::Json as Js};
use utoipa::ToSchema;
use uuid::Uuid;

use super::{
    Condition, Reentry, Snapshot, Step, Trigger, Wait, check_limits, check_shape,
    engine::checked_field, walk,
};
use crate::{
    app::AppState,
    audit::{self, AuditEvent, actions},
    auth::{Principal, authorize},
    campaign::{self, Refusal, Variant},
    custom_fields::{FieldKind, definitions_for},
    error::{ApiError, ApiJson, ApiPath, ApiQuery, ApiResult, FieldError},
    http::request_meta::RequestMeta,
    sending_domains,
    workspaces::roles::Role,
};

const PAUSED_BY_FLOW: &str = "flow paused";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/workspaces/{workspace_id}/flows",
            get(list_flows).post(create_flow),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/flows/{id}",
            get(get_flow).put(put_flow).delete(delete_flow),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/flows/{id}/publish",
            post(publish_flow),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/flows/{id}/pause",
            post(pause_flow),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/flows/{id}/resume",
            post(resume_flow),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/flows/{id}/archive",
            post(archive_flow),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/flows/{id}/versions",
            get(list_versions),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/flows/{id}/runs",
            get(list_runs),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/flow-events",
            post(post_event),
        )
}

// ---------------------------------------------------------------------------------------------
// Shapes

#[derive(Serialize, ToSchema, FromRow)]
pub struct FlowSummary {
    pub id: Uuid,
    pub name: String,
    /// `draft`, `live`, `paused` or `archived`.
    pub status: String,
    pub list_id: Option<Uuid>,
    /// The version running, when published.
    pub published_version: Option<i32>,
    pub active_runs: i64,
    pub completed_runs: i64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct Flow {
    pub id: Uuid,
    pub name: String,
    pub status: String,
    /// The one list the flow mails. A contact enters only while subscribed to it, and every email
    /// is checked against its consent when it goes out.
    pub list_id: Option<Uuid>,
    pub sending_domain_id: Option<Uuid>,
    pub from_local_part: Option<String>,
    pub from_name: Option<String>,
    pub reply_to: Option<String>,
    pub trigger: Option<Trigger>,
    pub reentry: Reentry,
    pub steps: Vec<Step>,
    pub published_version: Option<i32>,
    /// The draft differs from the published version (or there is a draft only).
    pub changed_since_publish: bool,
    /// Why one of its emails stopped sending on its own, when one did. Resume sends it again.
    pub attention: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateFlow {
    pub name: String,
}

/// The whole draft; what is not sent is cleared.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowInput {
    pub name: String,
    pub list_id: Option<Uuid>,
    pub sending_domain_id: Option<Uuid>,
    pub from_local_part: Option<String>,
    pub from_name: Option<String>,
    pub reply_to: Option<String>,
    pub trigger: Option<Trigger>,
    pub reentry: Reentry,
    pub steps: Vec<Step>,
}

#[derive(Serialize, ToSchema, FromRow)]
pub struct Version {
    pub id: Uuid,
    pub version: i32,
    pub published_at: DateTime<Utc>,
    pub published_by: Option<Uuid>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunsQuery {
    /// `active`, `completed`, `exited` or `failed`.
    pub state: Option<String>,
    /// 1 to 200; 50 when absent.
    pub limit: Option<i64>,
}

#[derive(Serialize, ToSchema, FromRow)]
pub struct RunItem {
    pub id: Uuid,
    pub contact_id: Uuid,
    pub email: Option<String>,
    pub version: i32,
    pub state: String,
    /// The step it will run next, while active.
    pub step_id: Option<String>,
    pub next_run_at: DateTime<Utc>,
    pub exit_reason: Option<String>,
    pub last_error: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct Runs {
    pub items: Vec<RunItem>,
}

#[derive(Serialize, ToSchema)]
pub struct Published {
    pub version: i32,
    pub flow: Flow,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EventInput {
    /// Lower case letters, digits, `_`, `.` and `-`; up to 64. A flow whose trigger is this name
    /// lets the contact in.
    pub name: String,
    pub contact_id: Option<Uuid>,
    pub email: Option<String>,
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    name: String,
    status: String,
    list_id: Option<Uuid>,
    sending_domain_id: Option<Uuid>,
    from_local_part: Option<String>,
    from_name: Option<String>,
    reply_to: Option<String>,
    trigger: Option<Js<Trigger>>,
    reentry: Js<Reentry>,
    steps: Js<Vec<Step>>,
    published_version_id: Option<Uuid>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

macro_rules! columns {
    () => {
        "id, name, status, list_id, sending_domain_id, from_local_part, from_name, reply_to, \
         trigger, reentry, steps, published_version_id, created_at, updated_at"
    };
}

async fn load_row(db: &PgPool, ws: Uuid, id: Uuid) -> ApiResult<Row> {
    sqlx::query_as::<_, Row>(concat!(
        "select ",
        columns!(),
        " from flows where workspace_id = $1 and id = $2"
    ))
    .bind(ws)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(ApiError::NotFound)
}

impl Row {
    /// The draft as a version would hold it, once it is complete enough to be one.
    fn snapshot(&self) -> Option<Snapshot> {
        Some(Snapshot {
            list_id: self.list_id?,
            sending_domain_id: self.sending_domain_id?,
            from_local_part: self.from_local_part.clone()?,
            from_name: self.from_name.clone(),
            reply_to: self.reply_to.clone(),
            trigger: self.trigger.as_ref()?.0.clone(),
            reentry: self.reentry.0.clone(),
            steps: self.steps.0.clone(),
        })
    }
}

async fn detail(db: &PgPool, row: Row) -> ApiResult<Flow> {
    let published: Option<(i32, Value)> = match row.published_version_id {
        Some(v) => {
            sqlx::query_as("select version, snapshot from flow_versions where id = $1")
                .bind(v)
                .fetch_optional(db)
                .await?
        }
        None => None,
    };
    let changed = match (&published, row.snapshot()) {
        (None, _) | (Some(_), None) => true,
        (Some((_, stored)), Some(draft)) => {
            serde_json::to_value(draft).ok().as_ref() != Some(stored)
        }
    };
    let attention: Option<String> = sqlx::query_scalar(
        "select pause_reason from campaigns
          where flow_id = $1 and state = 'paused' and pause_reason is distinct from $2
          order by updated_at desc limit 1",
    )
    .bind(row.id)
    .bind(PAUSED_BY_FLOW)
    .fetch_optional(db)
    .await?
    .flatten();
    Ok(Flow {
        id: row.id,
        name: row.name,
        status: row.status,
        list_id: row.list_id,
        sending_domain_id: row.sending_domain_id,
        from_local_part: row.from_local_part,
        from_name: row.from_name,
        reply_to: row.reply_to,
        trigger: row.trigger.map(|t| t.0),
        reentry: row.reentry.0,
        steps: row.steps.0,
        published_version: published.map(|(v, _)| v),
        changed_since_publish: changed,
        attention,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn name_error(name: &str) -> Option<FieldError> {
    let n = name.trim();
    (n.is_empty() || n.chars().count() > 120 || n.chars().any(char::is_control))
        .then(|| FieldError::new("name", "must be 1 to 120 characters"))
}

pub(crate) fn event_name_ok(n: &str) -> bool {
    (1..=64).contains(&n.len())
        && n.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_.-".contains(c))
}

pub(crate) const EVENT_NAME_RULE: &str =
    "an event name is lower case letters, digits, _ . and -, up to 64";

fn taken(e: sqlx::Error) -> ApiError {
    match &e {
        sqlx::Error::Database(d) if d.constraint() == Some("flows_name_key") => {
            ApiError::Conflict("flow-name-taken")
        }
        _ => e.into(),
    }
}

fn state_conflict(what: &str) -> ApiError {
    ApiError::ConflictDetail {
        code: "flow-state",
        detail: what.to_owned(),
    }
}

async fn audit_flow(
    tx: &mut sqlx::PgConnection,
    meta: &RequestMeta,
    principal: &Principal,
    ws: Uuid,
    action: &'static str,
    id: Uuid,
    metadata: Value,
) -> ApiResult<()> {
    audit::record(
        tx,
        meta,
        AuditEvent {
            workspace_id: Some(ws),
            actor: principal.actor(),
            action,
            target_type: Some("flow"),
            target_id: Some(id.to_string()),
            metadata,
        },
    )
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Drafts

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/flows",
    operation_id = "list_flows",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    responses(
        (status = 200, description = "The workspace's flows, newest change first", body = Vec<FlowSummary>),
        (status = 404, description = "not a member"),
    ),
)]
pub async fn list_flows(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath(ws): ApiPath<Uuid>,
) -> ApiResult<Json<Vec<FlowSummary>>> {
    authorize(&state.pool, &principal, ws, Role::Viewer).await?;
    let rows = sqlx::query_as::<_, FlowSummary>(
        "select f.id, f.name, f.status, f.list_id, v.version as published_version,
                (select count(*) from flow_runs r where r.flow_id = f.id and r.state = 'active') as active_runs,
                (select count(*) from flow_runs r where r.flow_id = f.id and r.state = 'completed') as completed_runs,
                f.updated_at
           from flows f left join flow_versions v on v.id = f.published_version_id
          where f.workspace_id = $1 order by f.updated_at desc, f.id",
    )
    .bind(ws)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/flows",
    operation_id = "create_flow",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    request_body = CreateFlow,
    responses(
        (status = 201, description = "An empty draft", body = Flow),
        (status = 403, description = "insufficient-role: this takes editor"),
        (status = 409, description = "flow-name-taken"),
        (status = 422, description = "a name that is empty or too long"),
    ),
)]
pub async fn create_flow(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath(ws): ApiPath<Uuid>,
    ApiJson(input): ApiJson<CreateFlow>,
) -> ApiResult<(StatusCode, Json<Flow>)> {
    authorize(&state.pool, &principal, ws, Role::Editor).await?;
    if let Some(e) = name_error(&input.name) {
        return Err(ApiError::Validation(vec![e]));
    }
    let id = Uuid::now_v7();
    let mut tx = state.pool.begin().await?;
    sqlx::query("insert into flows (id, workspace_id, name) values ($1, $2, $3)")
        .bind(id)
        .bind(ws)
        .bind(input.name.trim())
        .execute(&mut *tx)
        .await
        .map_err(taken)?;
    audit_flow(
        &mut tx,
        &meta,
        &principal,
        ws,
        actions::FLOW_CREATED,
        id,
        json!({}),
    )
    .await?;
    tx.commit().await?;
    let row = load_row(&state.pool, ws, id).await?;
    Ok((StatusCode::CREATED, Json(detail(&state.pool, row).await?)))
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/flows/{id}",
    operation_id = "get_flow",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Flow id"),
    ),
    responses(
        (status = 200, description = "The draft", body = Flow),
        (status = 404, description = "not a member, or no such flow in this workspace"),
    ),
)]
pub async fn get_flow(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Flow>> {
    authorize(&state.pool, &principal, ws, Role::Viewer).await?;
    let row = load_row(&state.pool, ws, id).await?;
    Ok(Json(detail(&state.pool, row).await?))
}

#[utoipa::path(
    put,
    path = "/api/v1/workspaces/{workspace_id}/flows/{id}",
    operation_id = "put_flow",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Flow id"),
    ),
    request_body = FlowInput,
    responses(
        (status = 200, description = "Saved. Nothing changes for contacts until it is published.", body = Flow),
        (status = 403, description = "insufficient-role: this takes editor"),
        (status = 404, description = "not a member, or no such flow in this workspace"),
        (status = 409, description = "flow-name-taken, or flow-state: an archived flow is not edited"),
        (status = 422, description = "a name, a re-entry, a trigger or a step that breaks a limit"),
    ),
)]
pub async fn put_flow(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(input): ApiJson<FlowInput>,
) -> ApiResult<Json<Flow>> {
    authorize(&state.pool, &principal, ws, Role::Editor).await?;
    let mut errors: Vec<FieldError> = name_error(&input.name).into_iter().collect();
    if matches!(input.reentry, Reentry::AfterDays { days } if !(1..=3650).contains(&days)) {
        errors.push(FieldError::new("reentry", "wait between 1 and 3650 days"));
    }
    if matches!(&input.trigger, Some(Trigger::ApiEvent { name }) if !event_name_ok(name)) {
        errors.push(FieldError::new("trigger", EVENT_NAME_RULE));
    }
    errors.extend(check_limits(&input.steps));
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }
    let mut tx = state.pool.begin().await?;
    lock_in(
        &mut tx,
        ws,
        id,
        &["draft", "live", "paused"],
        "an archived flow cannot be edited",
    )
    .await?;
    sqlx::query(
        "update flows set name = $3, list_id = $4, sending_domain_id = $5, from_local_part = $6,
                from_name = $7, reply_to = $8, trigger = $9, reentry = $10, steps = $11,
                updated_at = now()
          where workspace_id = $1 and id = $2",
    )
    .bind(ws)
    .bind(id)
    .bind(input.name.trim())
    .bind(input.list_id)
    .bind(input.sending_domain_id)
    .bind(input.from_local_part.as_deref().map(str::trim))
    .bind(input.from_name.as_deref().map(str::trim))
    .bind(input.reply_to.as_deref().map(str::trim))
    .bind(input.trigger.as_ref().map(Js))
    .bind(Js(&input.reentry))
    .bind(Js(&input.steps))
    .execute(&mut *tx)
    .await
    .map_err(taken)?;
    audit_flow(
        &mut tx,
        &meta,
        &principal,
        ws,
        actions::FLOW_UPDATED,
        id,
        json!({}),
    )
    .await?;
    tx.commit().await?;
    let row = load_row(&state.pool, ws, id).await?;
    Ok(Json(detail(&state.pool, row).await?))
}

#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{workspace_id}/flows/{id}",
    operation_id = "delete_flow",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Flow id"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "insufficient-role: this takes admin"),
        (status = 404, description = "not a member, or no such flow in this workspace"),
        (status = 409, description = "flow-state: a flow that has been published is archived, not deleted"),
    ),
)]
pub async fn delete_flow(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    authorize(&state.pool, &principal, ws, Role::Admin).await?;
    let mut tx = state.pool.begin().await?;
    let published: Option<Option<Uuid>> = sqlx::query_scalar(
        "select published_version_id from flows where workspace_id = $1 and id = $2 for update",
    )
    .bind(ws)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    match published {
        None => return Err(ApiError::NotFound),
        Some(Some(_)) => {
            return Err(state_conflict(
                "a flow that has been published keeps its history; archive it instead",
            ));
        }
        Some(None) => {}
    }
    sqlx::query("delete from flows where workspace_id = $1 and id = $2")
        .bind(ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit_flow(
        &mut tx,
        &meta,
        &principal,
        ws,
        actions::FLOW_DELETED,
        id,
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------------------------
// Publishing

const LIST_EXISTS: &str = "select exists (select 1 from lists where workspace_id = $1 and id = $2)";
const TAG_EXISTS: &str = "select exists (select 1 from tags where workspace_id = $1 and id = $2)";

/// What reading the database can refuse, beyond [`check_shape`]: every list, tag, form, campaign,
/// field and sender the draft names is there and usable.
async fn check_references(db: &PgPool, ws: Uuid, snap: &Snapshot) -> ApiResult<Vec<FieldError>> {
    let mut errors = Vec::new();
    let exists = |sql: &'static str, id: Uuid| async move {
        sqlx::query_scalar::<_, bool>(sql)
            .bind(ws)
            .bind(id)
            .fetch_one(db)
            .await
    };
    if !exists(LIST_EXISTS, snap.list_id).await? {
        errors.push(FieldError::new("list_id", "that list no longer exists"));
    }
    match sending_domains::by_id(db, ws, snap.sending_domain_id).await? {
        None => errors.push(FieldError::new(
            "sending_domain_id",
            "that sending domain no longer exists",
        )),
        Some(d) => {
            if let Err(why) = sending_domains::gate(&d) {
                errors.push(FieldError::new("sending_domain_id", why));
            }
        }
    }
    let defs = definitions_for(db, ws).await?;
    let is_date = |key: &str| {
        defs.iter().any(|d| {
            d.key == key
                && d.archived_at.is_none()
                && matches!(d.kind, FieldKind::Date | FieldKind::DateTime)
        })
    };
    match &snap.trigger {
        Trigger::ListJoined { list_id } if !exists(LIST_EXISTS, *list_id).await? => {
            errors.push(FieldError::new("trigger", "that list no longer exists"));
        }
        Trigger::TagAdded { tag_id } if !exists(TAG_EXISTS, *tag_id).await? => {
            errors.push(FieldError::new("trigger", "that tag no longer exists"));
        }
        Trigger::FormSubmitted { form_id }
            if !exists(
                "select exists (select 1 from forms where workspace_id = $1 and id = $2)",
                *form_id,
            )
            .await? =>
        {
            errors.push(FieldError::new("trigger", "that form no longer exists"));
        }
        Trigger::LinkClicked { campaign_id, .. }
            if !exists(
                "select exists (select 1 from campaigns
                                 where workspace_id = $1 and id = $2 and flow_id is null)",
                *campaign_id,
            )
            .await? =>
        {
            errors.push(FieldError::new("trigger", "that campaign no longer exists"));
        }
        Trigger::ApiEvent { name } if !event_name_ok(name) => {
            errors.push(FieldError::new("trigger", EVENT_NAME_RULE));
        }
        Trigger::Date {
            field_key,
            offset_days,
        } => {
            if !is_date(field_key) {
                errors.push(FieldError::new(
                    "trigger",
                    "name a date field that is not archived",
                ));
            }
            if !(-3650..=3650).contains(offset_days) {
                errors.push(FieldError::new(
                    "trigger",
                    "the offset is at most 3650 days either way",
                ));
            }
        }
        _ => {}
    }
    for (s, _) in walk(&snap.steps) {
        let at = format!("steps[{}]", s.id());
        match s {
            Step::AddTag { tag_id, .. } | Step::RemoveTag { tag_id, .. }
                if !exists(TAG_EXISTS, *tag_id).await? =>
            {
                errors.push(FieldError::new(&at, "that tag no longer exists"));
            }
            Step::Branch {
                condition: Condition::HasTag { tag_id },
                ..
            } if !exists(TAG_EXISTS, *tag_id).await? => {
                errors.push(FieldError::new(&at, "that tag no longer exists"));
            }
            Step::Branch {
                condition: Condition::FieldEquals { field_key, .. },
                ..
            } if !defs.iter().any(|d| d.key == *field_key) => {
                errors.push(FieldError::new(
                    &at,
                    format!("there is no custom field {field_key}"),
                ));
            }
            Step::Wait {
                wait: Wait::UntilDate { field_key },
                ..
            } if !is_date(field_key) => {
                errors.push(FieldError::new(
                    &at,
                    "name a date field that is not archived",
                ));
            }
            Step::UpdateField {
                field_key, value, ..
            } => {
                if let Err(why) = checked_field(&defs, field_key, value) {
                    errors.push(FieldError::new(&at, why));
                }
            }
            _ => {}
        }
    }
    Ok(errors)
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/flows/{id}/publish",
    operation_id = "publish_flow",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Flow id"),
    ),
    responses(
        (status = 200, description = "The draft is now a new version and the flow is live. Contacts already in the flow stay on the version they began.", body = Published),
        (status = 403, description = "insufficient-role: this takes admin"),
        (status = 404, description = "not a member, or no such flow in this workspace"),
        (status = 409, description = "flow-state: an archived flow is not published"),
        (status = 422, description = "the draft is not ready; each error names its step as steps[id]"),
    ),
)]
pub async fn publish_flow(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Published>> {
    authorize(&state.pool, &principal, ws, Role::Admin).await?;
    let row = load_row(&state.pool, ws, id).await?;
    if row.status == "archived" {
        return Err(state_conflict("an archived flow cannot be published"));
    }
    let mut errors = Vec::new();
    for (field, missing) in [
        ("list_id", row.list_id.is_none()),
        ("sending_domain_id", row.sending_domain_id.is_none()),
        (
            "from_local_part",
            row.from_local_part.as_deref().is_none_or(str::is_empty),
        ),
        ("trigger", row.trigger.is_none()),
    ] {
        if missing {
            errors.push(FieldError::new(
                field,
                "is needed before a flow can be published",
            ));
        }
    }
    errors.extend(check_shape(&row.steps.0));
    errors.extend(check_sender(&row));
    errors.extend(check_chosen(&row));
    let Some(snapshot) = row.snapshot().filter(|_| errors.is_empty()) else {
        return Err(ApiError::Validation(errors));
    };
    let errors = check_references(&state.pool, ws, &snapshot).await?;
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }

    // One hidden campaign per email step, frozen now: `prepare` compiles every template, so a
    // broken one is refused here, with its step, and not when the first contact reaches it.
    let mut made: Vec<(String, Uuid)> = Vec::new();
    let mut errors = Vec::new();
    if let Err(e) =
        make_campaigns(&state, ws, id, &row.name, &snapshot, &mut made, &mut errors).await
    {
        discard(&state.pool, &made).await;
        return Err(e);
    }
    if !errors.is_empty() {
        discard(&state.pool, &made).await;
        return Err(ApiError::Validation(errors));
    }

    let version_id = Uuid::now_v7();
    let version = match commit(
        &state.pool,
        &meta,
        &principal,
        ws,
        id,
        version_id,
        &snapshot,
        &made,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            discard(&state.pool, &made).await;
            return Err(e);
        }
    };
    let row = load_row(&state.pool, ws, id).await?;
    Ok(Json(Published {
        version,
        flow: detail(&state.pool, row).await?,
    }))
}

/// A pick the builder left empty is saved as the nil id; publishing says which one to make.
fn check_chosen(row: &Row) -> Vec<FieldError> {
    let mut errors = Vec::new();
    let nil = |id: &Uuid| id.is_nil();
    let unchosen = match row.trigger.as_ref().map(|t| &t.0) {
        Some(Trigger::ListJoined { list_id: id })
        | Some(Trigger::TagAdded { tag_id: id })
        | Some(Trigger::FormSubmitted { form_id: id })
        | Some(Trigger::LinkClicked {
            campaign_id: id, ..
        }) => nil(id),
        _ => false,
    };
    if unchosen {
        errors.push(FieldError::new("trigger", "choose what starts the flow"));
    }
    for (s, _) in walk(&row.steps.0) {
        let missing = match s {
            Step::SendEmail {
                template_id: id, ..
            }
            | Step::AddTag { tag_id: id, .. }
            | Step::RemoveTag { tag_id: id, .. }
            | Step::Branch {
                condition: Condition::HasTag { tag_id: id },
                ..
            } => nil(id),
            _ => false,
        };
        if missing {
            errors.push(FieldError::new(format!("steps[{}]", s.id()), "choose one"));
        }
    }
    errors
}

/// The same rules a campaign's sender and subjects meet, so a flow cannot be published with what a
/// campaign would refuse.
fn check_sender(row: &Row) -> Vec<FieldError> {
    use crate::campaign::routes::{address_ok, display_name, dot_atom};
    let mut errors = Vec::new();
    if let Some(local) = row.from_local_part.as_deref().filter(|l| !l.is_empty())
        && !(dot_atom(local) && address_ok(&format!("{local}@example.com")))
    {
        errors.push(FieldError::new(
            "from_local_part",
            "must be the part of an address before the @: letters, digits and . _ + - with no \
             leading, trailing or doubled dot",
        ));
    }
    if let Some(name) = &row.from_name
        && display_name(name).is_none()
    {
        errors.push(FieldError::new(
            "from_name",
            "must be 1-100 characters with no control characters",
        ));
    }
    if let Some(r) = &row.reply_to
        && !address_ok(r.trim())
    {
        errors.push(FieldError::new("reply_to", "must be an email address"));
    }
    for (s, _) in walk(&row.steps.0) {
        let Step::SendEmail {
            id,
            subject,
            from_name,
            ..
        } = s
        else {
            continue;
        };
        let subject = subject.trim();
        if subject.is_empty() || subject.chars().count() > 300 {
            errors.push(FieldError::new(
                format!("steps[{id}]"),
                "the subject must be 1-300 characters",
            ));
        } else if subject.chars().any(char::is_control) {
            errors.push(FieldError::new(
                format!("steps[{id}]"),
                "the subject cannot hold a line break or any other control character",
            ));
        }
        if let Some(name) = from_name
            && display_name(name).is_none()
        {
            errors.push(FieldError::new(
                format!("steps[{id}]"),
                "the sender name must be 1-100 characters with no control characters",
            ));
        }
    }
    errors
}

/// One hidden, frozen campaign per email step. What is made so far is in `made` even when this
/// fails, so the caller can drop it.
async fn make_campaigns(
    state: &AppState,
    ws: Uuid,
    id: Uuid,
    flow_name: &str,
    snapshot: &Snapshot,
    made: &mut Vec<(String, Uuid)>,
    errors: &mut Vec<FieldError>,
) -> ApiResult<()> {
    for (s, _) in walk(&snapshot.steps) {
        let Step::SendEmail {
            id: step,
            subject,
            template_id,
            from_name,
        } = s
        else {
            continue;
        };
        let campaign_id = Uuid::now_v7();
        let variants = vec![Variant {
            subject: subject.clone(),
            template_id: *template_id,
            from_name: from_name.clone(),
        }];
        sqlx::query(
            "insert into campaigns (id, workspace_id, name, state, list_ids, sending_domain_id,
                                    from_local_part, from_name, reply_to, variants, flow_id)
             values ($1, $2, $3, 'draft', array[$4]::uuid[], $5, $6, $7, $8, $9, $10)",
        )
        .bind(campaign_id)
        .bind(ws)
        .bind(
            format!("{}: {step}", flow_name)
                .chars()
                .take(200)
                .collect::<String>(),
        )
        .bind(snapshot.list_id)
        .bind(snapshot.sending_domain_id)
        .bind(&snapshot.from_local_part)
        .bind(&snapshot.from_name)
        .bind(&snapshot.reply_to)
        .bind(Js(&variants))
        .bind(id)
        .execute(&state.pool)
        .await?;
        made.push((step.clone(), campaign_id));
        let campaign = campaign::load_any(&state.pool, ws, campaign_id).await?;
        match campaign::prepare(&state.pool, &state.config.public_url, &campaign).await {
            Ok(frozen) => {
                let frozen = serde_json::to_value(&frozen).map_err(anyhow::Error::from)?;
                sqlx::query("update campaigns set frozen = $2 where id = $1")
                    .bind(campaign_id)
                    .bind(frozen)
                    .execute(&state.pool)
                    .await?;
            }
            Err(Refusal::Internal(e)) => {
                return Err(anyhow::anyhow!(e).into());
            }
            Err(refusal) => {
                errors.push(FieldError::new(
                    format!("steps[{step}]"),
                    refusal.to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Drops the unlaunched campaigns a refused or failed publish made. They hold no messages.
async fn discard(db: &PgPool, made: &[(String, Uuid)]) {
    let ids: Vec<Uuid> = made.iter().map(|(_, c)| *c).collect();
    if let Err(e) = sqlx::query(
        "delete from campaigns where id = any($1) and state = 'draft' and flow_id is not null",
    )
    .bind(&ids)
    .execute(db)
    .await
    {
        tracing::error!(error = %e, "a refused flow publish left draft campaigns behind");
    }
}

#[allow(clippy::too_many_arguments)]
async fn commit(
    db: &PgPool,
    meta: &RequestMeta,
    principal: &Principal,
    ws: Uuid,
    id: Uuid,
    version_id: Uuid,
    snapshot: &Snapshot,
    made: &[(String, Uuid)],
) -> ApiResult<i32> {
    let mut tx = db.begin().await?;
    // The flow's row first, as the scan and the pause take it.
    let (status, had_cursor): (String, bool) = sqlx::query_as(
        "select status, scan_cursor is not null from flows
          where workspace_id = $1 and id = $2 for update",
    )
    .bind(ws)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::NotFound)?;
    if status == "archived" {
        return Err(state_conflict("an archived flow cannot be published"));
    }
    let version: i32 = sqlx::query_scalar(
        "select coalesce(max(version), 0) + 1 from flow_versions where flow_id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    // A new trigger watches from now: what matched the old one is not the new one's past.
    let previous: Option<Value> = sqlx::query_scalar(
        "select snapshot -> 'trigger' from flow_versions
          where flow_id = $1 order by version desc limit 1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let trigger_changed =
        previous.as_ref() != serde_json::to_value(&snapshot.trigger).ok().as_ref();
    let published_by = match principal.actor() {
        audit::Actor::User(u) => Some(u),
        _ => None,
    };
    sqlx::query(
        "insert into flow_versions (id, workspace_id, flow_id, version, snapshot, published_by)
         values ($1, $2, $3, $4, $5, $6)",
    )
    .bind(version_id)
    .bind(ws)
    .bind(id)
    .bind(version)
    .bind(serde_json::to_value(snapshot).map_err(anyhow::Error::from)?)
    .bind(published_by)
    .execute(&mut *tx)
    .await?;
    for (step, campaign_id) in made {
        sqlx::query(
            "insert into flow_email_campaigns (version_id, step_id, entry_no, campaign_id)
             values ($1, $2, 1, $3)",
        )
        .bind(version_id)
        .bind(step)
        .bind(campaign_id)
        .execute(&mut *tx)
        .await?;
    }
    let ids: Vec<Uuid> = made.iter().map(|(_, c)| *c).collect();
    sqlx::query(
        "update campaigns set state = 'sending', frozen_at = now(), launched_at = now(),
                updated_at = now()
          where id = any($1) and state = 'draft'",
    )
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    // A published flow runs, so the emails of the runs already in it go too, whoever paused them.
    sqlx::query(
        "update campaigns set state = 'sending', pause_reason = null, updated_at = now()
          where flow_id = $1 and state = 'paused'",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    // The first publish starts the watch now; a flow that was live keeps its place, a paused one
    // does not go back for what happened while it was paused.
    sqlx::query(
        "update flows set status = 'live', published_version_id = $3, updated_at = now(),
                scan_cursor = case when status = 'live' and $4 and not $5 then scan_cursor
                                   else now() + interval '60 seconds' end
          where workspace_id = $1 and id = $2",
    )
    .bind(ws)
    .bind(id)
    .bind(version_id)
    .bind(had_cursor)
    .bind(trigger_changed)
    .execute(&mut *tx)
    .await?;
    audit_flow(
        &mut tx,
        meta,
        principal,
        ws,
        actions::FLOW_PUBLISHED,
        id,
        json!({ "version": version }),
    )
    .await?;
    tx.commit().await?;
    Ok(version)
}

// ---------------------------------------------------------------------------------------------
// Pause, resume, archive

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/flows/{id}/pause",
    operation_id = "pause_flow",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Flow id"),
    ),
    responses(
        (status = 200, description = "Nothing enters and nothing moves; its queued emails wait", body = Flow),
        (status = 403, description = "insufficient-role: this takes admin"),
        (status = 404, description = "not a member, or no such flow in this workspace"),
        (status = 409, description = "flow-state: only a live flow pauses"),
    ),
)]
pub async fn pause_flow(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Flow>> {
    authorize(&state.pool, &principal, ws, Role::Admin).await?;
    let mut tx = state.pool.begin().await?;
    lock_in(&mut tx, ws, id, &["live"], "only a live flow can be paused").await?;
    sqlx::query(
        "update flows set status = 'paused', updated_at = now() where id = $1 and workspace_id = $2",
    )
        .bind(id)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "update campaigns set state = 'paused', pause_reason = $2, updated_at = now()
          where flow_id = $1 and state = 'sending'",
    )
    .bind(id)
    .bind(PAUSED_BY_FLOW)
    .execute(&mut *tx)
    .await?;
    audit_flow(
        &mut tx,
        &meta,
        &principal,
        ws,
        actions::FLOW_PAUSED,
        id,
        json!({}),
    )
    .await?;
    tx.commit().await?;
    let row = load_row(&state.pool, ws, id).await?;
    Ok(Json(detail(&state.pool, row).await?))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/flows/{id}/resume",
    operation_id = "resume_flow",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Flow id"),
    ),
    responses(
        (status = 200, description = "Runs move again. What happened while it was paused does not let anyone in.", body = Flow),
        (status = 403, description = "insufficient-role: this takes admin"),
        (status = 404, description = "not a member, or no such flow in this workspace"),
        (status = 409, description = "flow-state: only a live or paused flow resumes"),
    ),
)]
pub async fn resume_flow(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Flow>> {
    authorize(&state.pool, &principal, ws, Role::Admin).await?;
    let mut tx = state.pool.begin().await?;
    // A live flow resumes too: that is how an email paused on its own (see `attention`) goes again.
    lock_in(
        &mut tx,
        ws,
        id,
        &["live", "paused"],
        "only a live or paused flow can be resumed",
    )
    .await?;
    sqlx::query(
        "update flows set status = 'live', updated_at = now(),
                scan_cursor = case when status = 'paused' then now() + interval '60 seconds'
                                   else scan_cursor end
          where id = $1 and workspace_id = $2",
    )
    .bind(id)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "update campaigns set state = 'sending', pause_reason = null, updated_at = now()
          where flow_id = $1 and state = 'paused'",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    audit_flow(
        &mut tx,
        &meta,
        &principal,
        ws,
        actions::FLOW_RESUMED,
        id,
        json!({}),
    )
    .await?;
    tx.commit().await?;
    let row = load_row(&state.pool, ws, id).await?;
    Ok(Json(detail(&state.pool, row).await?))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/flows/{id}/archive",
    operation_id = "archive_flow",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Flow id"),
    ),
    responses(
        (status = 200, description = "Over for good: every active run exits and emails not yet sent are cancelled", body = Flow),
        (status = 403, description = "insufficient-role: this takes admin"),
        (status = 404, description = "not a member, or no such flow in this workspace"),
        (status = 409, description = "flow-state: already archived"),
    ),
)]
pub async fn archive_flow(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Flow>> {
    authorize(&state.pool, &principal, ws, Role::Admin).await?;
    let mut tx = state.pool.begin().await?;
    lock_in(
        &mut tx,
        ws,
        id,
        &["draft", "live", "paused"],
        "the flow is already archived",
    )
    .await?;
    sqlx::query(
        "update flows set status = 'archived', updated_at = now() where id = $1 and workspace_id = $2",
    )
        .bind(id)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
    let exited = sqlx::query(
        "update flow_runs set state = 'exited', exit_reason = 'the flow was archived',
                step_id = null, finished_at = now()
          where flow_id = $1 and state = 'active'",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    sqlx::query(
        "update campaigns set state = 'cancelled', updated_at = now()
          where flow_id = $1 and state in ('draft', 'sending', 'paused')",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    audit_flow(
        &mut tx,
        &meta,
        &principal,
        ws,
        actions::FLOW_ARCHIVED,
        id,
        json!({ "runs_exited": exited }),
    )
    .await?;
    tx.commit().await?;
    let row = load_row(&state.pool, ws, id).await?;
    Ok(Json(detail(&state.pool, row).await?))
}

/// Locks the flow's row and refuses unless it is in one of `allowed`.
async fn lock_in(
    tx: &mut sqlx::PgConnection,
    ws: Uuid,
    id: Uuid,
    allowed: &[&str],
    refusal: &str,
) -> ApiResult<()> {
    let status: Option<String> = sqlx::query_scalar(
        "select status from flows where workspace_id = $1 and id = $2 for update",
    )
    .bind(ws)
    .bind(id)
    .fetch_optional(tx)
    .await?;
    match status {
        None => Err(ApiError::NotFound),
        Some(s) if allowed.contains(&s.as_str()) => Ok(()),
        Some(_) => Err(state_conflict(refusal)),
    }
}

// ---------------------------------------------------------------------------------------------
// History and events

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/flows/{id}/versions",
    operation_id = "list_flow_versions",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Flow id"),
    ),
    responses(
        (status = 200, description = "Every publish, newest first", body = Vec<Version>),
        (status = 404, description = "not a member, or no such flow in this workspace"),
    ),
)]
pub async fn list_versions(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Vec<Version>>> {
    authorize(&state.pool, &principal, ws, Role::Viewer).await?;
    load_row(&state.pool, ws, id).await?;
    let rows = sqlx::query_as::<_, Version>(
        "select id, version, published_at, published_by from flow_versions
          where workspace_id = $1 and flow_id = $2 order by version desc",
    )
    .bind(ws)
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows))
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/flows/{id}/runs",
    operation_id = "list_flow_runs",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Flow id"),
        ("state" = Option<String>, Query, description = "active, completed, exited or failed"),
        ("limit" = Option<i64>, Query, description = "1 to 200; 50 when absent"),
    ),
    responses(
        (status = 200, description = "Runs, newest first", body = Runs),
        (status = 404, description = "not a member, or no such flow in this workspace"),
        (status = 422, description = "a state or limit out of range"),
    ),
)]
pub async fn list_runs(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((ws, id)): ApiPath<(Uuid, Uuid)>,
    ApiQuery(q): ApiQuery<RunsQuery>,
) -> ApiResult<Json<Runs>> {
    authorize(&state.pool, &principal, ws, Role::Viewer).await?;
    load_row(&state.pool, ws, id).await?;
    let mut errors = Vec::new();
    if q.state
        .as_deref()
        .is_some_and(|s| !["active", "completed", "exited", "failed"].contains(&s))
    {
        errors.push(FieldError::new(
            "state",
            "must be active, completed, exited or failed",
        ));
    }
    let limit = q.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        errors.push(FieldError::new("limit", "must be between 1 and 200"));
    }
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }
    let items = sqlx::query_as::<_, RunItem>(
        "select r.id, r.contact_id, k.email, v.version, r.state, r.step_id, r.next_run_at,
                r.exit_reason, r.last_error, r.started_at, r.finished_at
           from flow_runs r
           join flow_versions v on v.id = r.version_id
           left join contacts k on k.workspace_id = r.workspace_id and k.id = r.contact_id
          where r.workspace_id = $1 and r.flow_id = $2 and ($3::text is null or r.state = $3)
          order by r.started_at desc, r.id limit $4",
    )
    .bind(ws)
    .bind(id)
    .bind(q.state)
    .bind(limit)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(Runs { items }))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/flow-events",
    operation_id = "post_flow_event",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    request_body = EventInput,
    responses(
        (status = 202, description = "Recorded. A live flow whose trigger is this event lets the contact in within a minute."),
        (status = 403, description = "insufficient-role: this takes editor"),
        (status = 404, description = "not a member, or no such contact in this workspace"),
        (status = 422, description = "a bad event name, or neither or both of contact_id and email"),
    ),
)]
pub async fn post_event(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath(ws): ApiPath<Uuid>,
    ApiJson(input): ApiJson<EventInput>,
) -> ApiResult<StatusCode> {
    authorize(&state.pool, &principal, ws, Role::Editor).await?;
    let mut errors = Vec::new();
    if !event_name_ok(&input.name) {
        errors.push(FieldError::new("name", EVENT_NAME_RULE));
    }
    if input.contact_id.is_some() == input.email.is_some() {
        errors.push(FieldError::new(
            "contact_id",
            "send exactly one of contact_id and email",
        ));
    }
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }
    let contact: Option<Uuid> = sqlx::query_scalar(
        "select id from contacts where workspace_id = $1
            and (id = $2 or email = lower(btrim($3)))",
    )
    .bind(ws)
    .bind(input.contact_id)
    .bind(input.email)
    .fetch_optional(&state.pool)
    .await?;
    let contact = contact.ok_or(ApiError::NotFound)?;
    sqlx::query("insert into flow_events (workspace_id, name, contact_id) values ($1, $2, $3)")
        .bind(ws)
        .bind(input.name)
        .bind(contact)
        .execute(&state.pool)
        .await?;
    Ok(StatusCode::ACCEPTED)
}
