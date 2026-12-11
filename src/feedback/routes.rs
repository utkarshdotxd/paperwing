// SPDX-License-Identifier: AGPL-3.0-only

//! Feedback sources (spec M3a §4.8): where a workspace's relay reports bounces and complaints
//! from. Admin only on every route, because a source holds a credential. The private key is
//! write-only: it is stored encrypted, nothing returns it, and `has_private_key` is all anybody
//! learns about it. Another workspace's source is a 404.

use axum::{Json, Router, extract::State, http::StatusCode};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{FromRow, PgConnection};
use utoipa::ToSchema;
use uuid::Uuid;

use super::oci::{Check, FeedbackSource, FetchError, OciConfig, OciSource};
use crate::{
    app::AppState,
    audit::{self, AuditEvent, actions},
    auth::{Principal, authorize},
    error::{ApiError, ApiJson, ApiPath, ApiQuery, ApiResult, FieldError},
    http::request_meta::RequestMeta,
    mail::dkim,
    pagination::{Page, PageParams},
    workspaces::roles::Role,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/workspaces/{workspace_id}/feedback-sources",
            axum::routing::get(list_feedback_sources).post(create_feedback_source),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/feedback-sources/{id}",
            axum::routing::get(get_feedback_source)
                .patch(update_feedback_source)
                .delete(delete_feedback_source),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/feedback-sources/{id}/check",
            axum::routing::post(check_feedback_source),
        )
}

/// A source as the API shows it. There is no private key field, on purpose.
#[derive(Serialize, ToSchema)]
pub struct FeedbackSourceView {
    pub id: Uuid,
    pub workspace_id: Uuid,
    /// Unique in the workspace.
    pub name: String,
    /// The relay this reads for, if it is tied to one.
    pub relay_id: Option<Uuid>,
    /// `oci`.
    pub kind: String,
    pub region: String,
    pub tenancy_ocid: String,
    pub user_ocid: String,
    /// Where the email domain's logs live.
    pub compartment_ocid: String,
    pub fingerprint: String,
    /// Tests and local development only; empty in production.
    pub endpoint: Option<String>,
    /// Whether a private key is stored. The key itself is never returned.
    pub has_private_key: bool,
    pub enabled: bool,
    pub last_polled_at: Option<DateTime<Utc>>,
    pub last_ok_at: Option<DateTime<Utc>>,
    /// What went wrong on the last read, if it did. OCI's own words, trimmed; never a credential.
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTime<Utc>>,
    pub consecutive_failures: i32,
    /// Logs have been read up to here.
    pub read_up_to: Option<DateTime<Utc>>,
    /// One line on where the source stands.
    pub message: String,
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    workspace_id: Uuid,
    relay_id: Option<Uuid>,
    name: String,
    kind: String,
    config: serde_json::Value,
    has_private_key: bool,
    enabled: bool,
    logs_cursor: Option<DateTime<Utc>>,
    last_polled_at: Option<DateTime<Utc>>,
    last_ok_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
    last_error_at: Option<DateTime<Utc>>,
    consecutive_failures: i32,
}

/// A macro and not a const, so queries are built with `concat!` and stay literals.
macro_rules! columns {
    () => {
        "id, workspace_id, relay_id, name, kind, config, \
         private_key_encrypted is not null as has_private_key, enabled, logs_cursor, \
         last_polled_at, last_ok_at, last_error, last_error_at, consecutive_failures"
    };
}

impl Row {
    fn view(self) -> FeedbackSourceView {
        let cfg: OciConfig = serde_json::from_value(self.config).unwrap_or(OciConfig {
            region: String::new(),
            tenancy_ocid: String::new(),
            user_ocid: String::new(),
            compartment_ocid: String::new(),
            fingerprint: String::new(),
            endpoint: None,
        });
        let message = if !self.enabled {
            "Paused.".to_owned()
        } else if let Some(e) = &self.last_error {
            format!("The last read failed: {e}")
        } else if self.last_ok_at.is_none() {
            "Not read yet.".to_owned()
        } else {
            "Reading normally.".to_owned()
        };
        FeedbackSourceView {
            id: self.id,
            workspace_id: self.workspace_id,
            name: self.name,
            relay_id: self.relay_id,
            kind: self.kind,
            region: cfg.region,
            tenancy_ocid: cfg.tenancy_ocid,
            user_ocid: cfg.user_ocid,
            compartment_ocid: cfg.compartment_ocid,
            fingerprint: cfg.fingerprint,
            endpoint: cfg.endpoint,
            has_private_key: self.has_private_key,
            enabled: self.enabled,
            last_polled_at: self.last_polled_at,
            last_ok_at: self.last_ok_at,
            last_error: self.last_error,
            last_error_at: self.last_error_at,
            consecutive_failures: self.consecutive_failures,
            read_up_to: self.logs_cursor,
            message,
        }
    }
}

// Neither request type derives `Debug`, so a `{:?}` of one cannot put the key in a log.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewFeedbackSource {
    /// Unique in the workspace.
    pub name: String,
    pub relay_id: Option<Uuid>,
    /// An OCI region identifier such as `us-ashburn-1`.
    pub region: String,
    pub tenancy_ocid: String,
    pub user_ocid: String,
    pub compartment_ocid: String,
    /// The API key's fingerprint, as OCI shows it: sixteen hex pairs with colons.
    pub fingerprint: String,
    /// An unencrypted RSA private key in PEM form. Stored encrypted and never returned.
    pub private_key: String,
    /// A loopback URL, for tests and local development only.
    pub endpoint: Option<String>,
    /// Default `true`.
    pub enabled: Option<bool>,
}

/// A field left out is left alone. `relay_id` and `endpoint` may be `null`, which clears them; on
/// any other field `null` is `422`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateFeedbackSource {
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, required = false)]
    pub name: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<Uuid>)]
    pub relay_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, required = false)]
    pub region: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, required = false)]
    pub tenancy_ocid: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, required = false)]
    pub user_ocid: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, required = false)]
    pub compartment_ocid: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, required = false)]
    pub fingerprint: Option<Option<String>>,
    /// Absent keeps the stored key; a string replaces it. It cannot be cleared.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, required = false)]
    pub private_key: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub endpoint: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = bool, required = false)]
    pub enabled: Option<Option<bool>>,
}

/// What a connection check could see, or why it could not.
#[derive(Serialize, ToSchema)]
pub struct FeedbackCheck {
    pub ok: bool,
    /// Log records seen in the last hour that the reader keeps. `null` when the check failed.
    pub log_records: Option<usize>,
    /// Entries seen on the relay's suppression list (one is fetched). `null` on failure.
    pub list_entries: Option<usize>,
    pub error: Option<String>,
}

fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

fn keep<T>(r: Result<T, FieldError>, errors: &mut Vec<FieldError>) -> Option<T> {
    r.map_err(|e| errors.push(e)).ok()
}

fn not_null<T>(
    field: &'static str,
    v: Option<Option<T>>,
    errors: &mut Vec<FieldError>,
) -> Option<T> {
    if matches!(v, Some(None)) {
        errors.push(FieldError::new(field, "cannot be null"));
    }
    v.flatten()
}

fn name(v: &str) -> Result<String, FieldError> {
    let v = v.trim();
    if v.is_empty() || v.chars().count() > 100 {
        return Err(FieldError::new("name", "must be 1 to 100 characters"));
    }
    Ok(v.to_owned())
}

fn ocid(field: &'static str, v: &str) -> Result<String, FieldError> {
    let v = v.trim();
    if !v.starts_with("ocid1.") || v.len() > 255 || v.contains(char::is_whitespace) {
        return Err(FieldError::new(
            field,
            "must be an OCI identifier, starting ocid1.",
        ));
    }
    Ok(v.to_owned())
}

fn fingerprint(v: &str) -> Result<String, FieldError> {
    let v = v.trim().to_ascii_lowercase();
    let pairs: Vec<&str> = v.split(':').collect();
    if pairs.len() != 16
        || !pairs
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(FieldError::new(
            "fingerprint",
            "must be sixteen hex pairs separated by colons, as OCI shows it",
        ));
    }
    Ok(v)
}

/// The key is parsed here only to be refused early; the refusal never echoes it.
fn private_key(v: &str) -> Result<String, FieldError> {
    if v.len() > 16 * 1024 {
        return Err(FieldError::new("private_key", "is too long"));
    }
    dkim::key_from_pem(v).map_err(|e| FieldError::new("private_key", e.to_string()))?;
    Ok(v.trim().to_owned())
}

/// The endpoint override reaches only this machine: it exists for the fake OCI in tests and for
/// local development, and an admin must not be able to aim signed requests at the network from
/// inside the cluster. An empty value clears it.
fn endpoint(v: &str) -> Result<Option<String>, FieldError> {
    let v = v.trim();
    if v.is_empty() {
        return Ok(None);
    }
    let bad = |m: &'static str| FieldError::new("endpoint", m);
    let u = url::Url::parse(v).map_err(|_| bad("is not a URL"))?;
    let loopback = match u.host() {
        Some(url::Host::Ipv4(a)) => a.is_loopback(),
        Some(url::Host::Ipv6(a)) => a.is_loopback(),
        Some(url::Host::Domain(d)) => d == "localhost",
        None => false,
    };
    if !matches!(u.scheme(), "http" | "https") || !loopback {
        return Err(bad("may only point at this machine, and is for testing"));
    }
    Ok(Some(u.as_str().trim_end_matches('/').to_owned()))
}

/// Whether the settings are ones the OCI reader will accept, as field errors. The reader checks
/// the region and the endpoint when it is built; a throwaway key stands in for the real one,
/// which is checked on its own.
fn check_config(cfg: &OciConfig, errors: &mut Vec<FieldError>) {
    // A copy of the test key, kept under `src/` because the release image's build context holds no
    // `tests/`: reaching into it stopped `cargo build --release` in the image from compiling.
    let pem = include_str!("config-check-key.pem");
    if let Err(FetchError::Config(m)) = OciSource::new(cfg.clone(), pem) {
        let field = if m.contains("region") {
            "region"
        } else {
            "endpoint"
        };
        errors.push(FieldError::new(field, m));
    }
}

fn write_error(e: sqlx::Error) -> ApiError {
    match e.as_database_error() {
        Some(d) if d.is_unique_violation() => ApiError::Conflict("feedback-source-name-taken"),
        Some(d) if d.is_foreign_key_violation() => ApiError::Validation(vec![FieldError::new(
            "relay_id",
            "is not a relay in this workspace",
        )]),
        _ => e.into(),
    }
}

async fn get(db: &mut PgConnection, workspace_id: Uuid, id: Uuid) -> ApiResult<FeedbackSourceView> {
    let row: Option<Row> = sqlx::query_as(concat!(
        "select ",
        columns!(),
        " from feedback_sources where workspace_id = $1 and id = $2"
    ))
    .bind(workspace_id)
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.ok_or(ApiError::NotFound)?.view())
}

/// Names the source and its region. Never the key: the audit log is read by admins and kept.
async fn record(
    db: &mut PgConnection,
    meta: &RequestMeta,
    principal: &Principal,
    action: &'static str,
    (workspace_id, id): (Uuid, Uuid),
    metadata: serde_json::Value,
) -> ApiResult<()> {
    audit::record(
        db,
        meta,
        AuditEvent {
            workspace_id: Some(workspace_id),
            actor: principal.actor(),
            action,
            target_type: Some("feedback_source"),
            target_id: Some(id.to_string()),
            metadata,
        },
    )
    .await?;
    Ok(())
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/feedback-sources",
    operation_id = "list_feedback_sources",
    params(("workspace_id" = Uuid, Path, description = "Workspace id"), PageParams),
    responses(
        (status = 200, description = "Newest first. Never carries a private key.", body = Page<FeedbackSourceView>),
        (status = 403, description = "insufficient-role: feedback sources take admin"),
        (status = 404, description = "not a member, or no such workspace"),
        (status = 422, description = "a malformed cursor"),
    ),
)]
pub async fn list_feedback_sources(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath(workspace_id): ApiPath<Uuid>,
    ApiQuery(page): ApiQuery<PageParams>,
) -> ApiResult<Json<Page<FeedbackSourceView>>> {
    authorize(&state.pool, &principal, workspace_id, Role::Admin).await?;
    let limit = page.limit();
    let rows: Vec<Row> = sqlx::query_as(concat!(
        "select ",
        columns!(),
        " from feedback_sources \
         where workspace_id = $1 and ($2::uuid is null or id < $2) order by id desc limit $3"
    ))
    .bind(workspace_id)
    .bind(page.after()?)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await?;
    let views: Vec<FeedbackSourceView> = rows.into_iter().map(Row::view).collect();
    Ok(Json(Page::from_rows(views, limit, |r| r.id)))
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/feedback-sources/{id}",
    operation_id = "get_feedback_source",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Feedback source id"),
    ),
    responses(
        (status = 200, body = FeedbackSourceView),
        (status = 403, description = "insufficient-role: feedback sources take admin"),
        (status = 404, description = "not a member, or no such source in this workspace"),
    ),
)]
pub async fn get_feedback_source(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((workspace_id, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<FeedbackSourceView>> {
    let mut conn = state.pool.acquire().await?;
    authorize(&mut *conn, &principal, workspace_id, Role::Admin).await?;
    Ok(Json(get(&mut conn, workspace_id, id).await?))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/feedback-sources",
    operation_id = "create_feedback_source",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    request_body = NewFeedbackSource,
    responses(
        (status = 201, body = FeedbackSourceView),
        (status = 403, description = "insufficient-role: feedback sources take admin"),
        (status = 404, description = "not a member, or no such workspace"),
        (status = 409, description = "feedback-source-name-taken"),
        (status = 422, description = "an invalid or missing field, or an unknown field"),
    ),
)]
pub async fn create_feedback_source(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath(workspace_id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<NewFeedbackSource>,
) -> ApiResult<(StatusCode, Json<FeedbackSourceView>)> {
    let mut tx = state.pool.begin().await?;
    authorize(&mut *tx, &principal, workspace_id, Role::Admin).await?;
    let mut errors = Vec::new();
    let name = keep(name(&input.name), &mut errors);
    let tenancy = keep(ocid("tenancy_ocid", &input.tenancy_ocid), &mut errors);
    let user = keep(ocid("user_ocid", &input.user_ocid), &mut errors);
    let compartment = keep(
        ocid("compartment_ocid", &input.compartment_ocid),
        &mut errors,
    );
    let fp = keep(fingerprint(&input.fingerprint), &mut errors);
    let key = keep(private_key(&input.private_key), &mut errors);
    let endpoint_value = match input.endpoint.as_deref().map(endpoint) {
        Some(Ok(e)) => e,
        Some(Err(e)) => {
            errors.push(e);
            None
        }
        None => None,
    };
    let (
        Some(name),
        Some(tenancy_ocid),
        Some(user_ocid),
        Some(compartment_ocid),
        Some(fp),
        Some(key),
    ) = (name, tenancy, user, compartment, fp, key)
    else {
        return Err(ApiError::Validation(errors));
    };
    let cfg = OciConfig {
        region: input.region.trim().to_owned(),
        tenancy_ocid,
        user_ocid,
        compartment_ocid,
        fingerprint: fp,
        endpoint: endpoint_value,
    };
    check_config(&cfg, &mut errors);
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into feedback_sources (id, workspace_id, relay_id, name, kind, config, \
         private_key_encrypted, enabled) values ($1, $2, $3, $4, 'oci', $5, $6, coalesce($7, true))",
    )
    .bind(id)
    .bind(workspace_id)
    .bind(input.relay_id)
    .bind(&name)
    .bind(serde_json::to_value(&cfg).expect("a config serialises"))
    .bind(state.secrets.encrypt(key.as_bytes()))
    .bind(input.enabled)
    .execute(&mut *tx)
    .await
    .map_err(write_error)?;
    record(
        &mut tx,
        &meta,
        &principal,
        actions::FEEDBACK_SOURCE_CREATED,
        (workspace_id, id),
        json!({ "name": name, "region": cfg.region }),
    )
    .await?;
    let view = get(&mut tx, workspace_id, id).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(view)))
}

#[utoipa::path(
    patch,
    path = "/api/v1/workspaces/{workspace_id}/feedback-sources/{id}",
    operation_id = "update_feedback_source",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Feedback source id"),
    ),
    request_body = UpdateFeedbackSource,
    responses(
        (status = 200, body = FeedbackSourceView),
        (status = 403, description = "insufficient-role: feedback sources take admin"),
        (status = 404, description = "not a member, or no such source in this workspace"),
        (status = 409, description = "feedback-source-name-taken"),
        (status = 422, description = "an invalid field, a null for a field that cannot be \
            cleared, or an unknown field"),
    ),
)]
pub async fn update_feedback_source(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((workspace_id, id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(input): ApiJson<UpdateFeedbackSource>,
) -> ApiResult<Json<FeedbackSourceView>> {
    let mut tx = state.pool.begin().await?;
    authorize(&mut *tx, &principal, workspace_id, Role::Admin).await?;
    // Which keys were sent, by name. `private_key` here says that it changed, never to what.
    let fields: Vec<&str> = [
        ("name", input.name.is_some()),
        ("relay_id", input.relay_id.is_some()),
        ("region", input.region.is_some()),
        ("tenancy_ocid", input.tenancy_ocid.is_some()),
        ("user_ocid", input.user_ocid.is_some()),
        ("compartment_ocid", input.compartment_ocid.is_some()),
        ("fingerprint", input.fingerprint.is_some()),
        ("private_key", input.private_key.is_some()),
        ("endpoint", input.endpoint.is_some()),
        ("enabled", input.enabled.is_some()),
    ]
    .into_iter()
    .filter(|(_, sent)| *sent)
    .map(|(f, _)| f)
    .collect();
    let UpdateFeedbackSource {
        name: new_name,
        relay_id,
        region,
        tenancy_ocid,
        user_ocid,
        compartment_ocid,
        fingerprint: new_fp,
        private_key: new_key,
        endpoint: new_endpoint,
        enabled,
    } = input;

    let current: Option<(serde_json::Value, String)> = sqlx::query_as(
        "select config, name from feedback_sources where workspace_id = $1 and id = $2 for update",
    )
    .bind(workspace_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let (config, old_name) = current.ok_or(ApiError::NotFound)?;
    let mut cfg: OciConfig = serde_json::from_value(config).map_err(|_| ApiError::NotFound)?;
    let before = cfg.clone();

    let mut errors = Vec::new();
    let new_name =
        not_null("name", new_name, &mut errors).and_then(|v| keep(name(&v), &mut errors));
    if let Some(v) = not_null("region", region, &mut errors) {
        cfg.region = v.trim().to_owned();
    }
    if let Some(v) = not_null("tenancy_ocid", tenancy_ocid, &mut errors)
        .and_then(|v| keep(ocid("tenancy_ocid", &v), &mut errors))
    {
        cfg.tenancy_ocid = v;
    }
    if let Some(v) = not_null("user_ocid", user_ocid, &mut errors)
        .and_then(|v| keep(ocid("user_ocid", &v), &mut errors))
    {
        cfg.user_ocid = v;
    }
    if let Some(v) = not_null("compartment_ocid", compartment_ocid, &mut errors)
        .and_then(|v| keep(ocid("compartment_ocid", &v), &mut errors))
    {
        cfg.compartment_ocid = v;
    }
    if let Some(v) = not_null("fingerprint", new_fp, &mut errors)
        .and_then(|v| keep(fingerprint(&v), &mut errors))
    {
        cfg.fingerprint = v;
    }
    match new_endpoint {
        Some(None) => cfg.endpoint = None,
        Some(Some(v)) => cfg.endpoint = keep(endpoint(&v), &mut errors).flatten(),
        None => {}
    }
    let key = not_null("private_key", new_key, &mut errors)
        .and_then(|v| keep(private_key(&v), &mut errors));
    let enabled = not_null("enabled", enabled, &mut errors);
    check_config(&cfg, &mut errors);
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }
    // What was read belongs to the old target: a different region, tenancy, compartment or
    // endpoint starts reading again from the beginning. A changed credential restarts the
    // failure count: the old failure is not the new key's. Values are compared, not field names.
    let target_changed = before.region != cfg.region
        || before.tenancy_ocid != cfg.tenancy_ocid
        || before.compartment_ocid != cfg.compartment_ocid
        || before.endpoint != cfg.endpoint;
    let credentials_changed = key.is_some()
        || target_changed
        || before.user_ocid != cfg.user_ocid
        || before.fingerprint != cfg.fingerprint;
    sqlx::query(
        "update feedback_sources set name = coalesce($3, name), config = $4, \
         enabled = coalesce($5, enabled), \
         relay_id = case when $6 then $7 else relay_id end, \
         private_key_encrypted = coalesce($8, private_key_encrypted), \
         last_error = case when $9 then null else last_error end, \
         consecutive_failures = case when $9 then 0 else consecutive_failures end, \
         logs_due_at = case when $9 then now() else logs_due_at end, \
         list_due_at = case when $9 then now() else list_due_at end, \
         logs_cursor = case when $10 then null else logs_cursor end, \
         list_cursor = case when $10 then null else list_cursor end, \
         updated_at = now() where workspace_id = $1 and id = $2",
    )
    .bind(workspace_id)
    .bind(id)
    .bind(&new_name)
    .bind(serde_json::to_value(&cfg).expect("a config serialises"))
    .bind(enabled)
    .bind(relay_id.is_some())
    .bind(relay_id.flatten())
    .bind(key.as_deref().map(|k| state.secrets.encrypt(k.as_bytes())))
    .bind(credentials_changed)
    .bind(target_changed)
    .execute(&mut *tx)
    .await
    .map_err(write_error)?;
    let shown = new_name.unwrap_or(old_name);
    record(
        &mut tx,
        &meta,
        &principal,
        actions::FEEDBACK_SOURCE_UPDATED,
        (workspace_id, id),
        json!({ "name": shown, "region": cfg.region, "fields": fields }),
    )
    .await?;
    if key.is_some() {
        record(
            &mut tx,
            &meta,
            &principal,
            actions::FEEDBACK_SOURCE_CREDENTIALS_REPLACED,
            (workspace_id, id),
            json!({ "name": shown }),
        )
        .await?;
    }
    let view = get(&mut tx, workspace_id, id).await?;
    tx.commit().await?;
    Ok(Json(view))
}

/// A hard delete. What the source already applied to messages and the blocklist stays.
#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{workspace_id}/feedback-sources/{id}",
    operation_id = "delete_feedback_source",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Feedback source id"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "insufficient-role: feedback sources take admin"),
        (status = 404, description = "not a member, or no such source in this workspace"),
    ),
)]
pub async fn delete_feedback_source(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((workspace_id, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let mut tx = state.pool.begin().await?;
    authorize(&mut *tx, &principal, workspace_id, Role::Admin).await?;
    let gone: Option<(String,)> = sqlx::query_as(
        "delete from feedback_sources where workspace_id = $1 and id = $2 returning name",
    )
    .bind(workspace_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let (gone,) = gone.ok_or(ApiError::NotFound)?;
    record(
        &mut tx,
        &meta,
        &principal,
        actions::FEEDBACK_SOURCE_DELETED,
        (workspace_id, id),
        json!({ "name": gone }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// One bounded look at OCI with this source's credentials: proves the key, the user and the
/// compartment work, and counts what it could see. It changes nothing.
#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/feedback-sources/{id}/check",
    operation_id = "check_feedback_source",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Feedback source id"),
    ),
    responses(
        (status = 200, description = "The result, good or bad: a refused credential is an answer.", body = FeedbackCheck),
        (status = 403, description = "insufficient-role: feedback sources take admin"),
        (status = 404, description = "not a member, or no such source in this workspace"),
    ),
)]
pub async fn check_feedback_source(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((workspace_id, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<FeedbackCheck>> {
    // The row is read and the connection returned before OCI is asked anything: a slow answer
    // must not hold one.
    let (config, blob): (serde_json::Value, Option<Vec<u8>>) = {
        let mut conn = state.pool.acquire().await?;
        authorize(&mut *conn, &principal, workspace_id, Role::Admin).await?;
        sqlx::query_as(
            "select config, private_key_encrypted from feedback_sources \
             where workspace_id = $1 and id = $2",
        )
        .bind(workspace_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(ApiError::NotFound)?
    };
    let opened = serde_json::from_value::<OciConfig>(config)
        .map_err(|_| FetchError::Config("the stored settings are not readable".to_owned()))
        .and_then(|cfg| {
            let pem = blob
                .as_deref()
                .and_then(|b| state.secrets.decrypt(b).ok())
                .and_then(|b| String::from_utf8(b).ok())
                .ok_or_else(|| FetchError::Config("no private key is stored".to_owned()))?;
            OciSource::new(cfg, &pem)
        });
    let result = match opened {
        Ok(src) => src.check().await,
        Err(e) => Err(e),
    };
    Ok(Json(match result {
        Ok(Check {
            log_records,
            list_entries,
        }) => FeedbackCheck {
            ok: true,
            log_records: Some(log_records),
            list_entries: Some(list_entries),
            error: None,
        },
        Err(e) => FeedbackCheck {
            ok: false,
            log_records: None,
            list_entries: None,
            error: Some(e.to_string()),
        },
    }))
}
