// SPDX-License-Identifier: AGPL-3.0-only

//! The two bulk endpoints of spec §6: `POST /contacts:batchUpsert` and `POST /events:batch`.
//!
//! Both answer per item. A request is not all-or-nothing: one bad address does not cost the other
//! 9,999 their writes, and the response says which index failed and why. Send an `Idempotency-Key`
//! (see `http::idempotency`) and a retry after a timeout returns the first answer instead of
//! running again; the upsert is also safe to run twice on its own, because a second pass finds
//! every address already there and only re-applies the same fields.
//!
//! **The upsert writes contacts and nothing else.** It never subscribes anybody, adds a tag or
//! touches a suppression: consent comes in through a form, an import with its consent declaration,
//! or an operator's own action, each of which writes the record the law wants. An endpoint that
//! also set a membership would be a way to make a subscriber out of an address with no record of
//! why.

use axum::{Json, Router, extract::DefaultBodyLimit, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Acquire;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{Checked, NewContact, check_with};
use crate::{
    app::AppState,
    audit::{self, AuditEvent, actions},
    auth::{Principal, authorize},
    custom_fields::definitions_for,
    error::{ApiError, ApiJson, ApiPath, ApiResult},
    http::request_meta::RequestMeta,
    suppressions::is_erased,
    users::normalize_email,
    workspaces::roles::Role,
};

/// Spec §6: up to 10k per request.
pub const MAX_BATCH: usize = 10_000;

/// Contacts written per transaction. Each one takes the address's advisory lock until commit, and
/// the lock table is finite, so the batch commits in slices rather than holding 10,000 at once.
const SLICE: usize = 100;

/// A 10,000-contact request is a few megabytes of JSON; the default 2 MB body limit would refuse
/// a full one.
const BODY_LIMIT: usize = 16 * 1024 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/workspaces/{workspace_id}/contacts:batchUpsert",
            post(batch_upsert).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route(
            "/api/v1/workspaces/{workspace_id}/events:batch",
            post(batch_events).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchUpsert {
    /// 1 to 10,000. A contact is matched by its normalised address.
    pub contacts: Vec<NewContact>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ItemError {
    pub field: String,
    pub message: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ItemResult {
    /// Position in the request.
    pub index: usize,
    /// `created`, `updated` or `error`; events say `recorded` or `error`.
    pub status: &'static str,
    pub id: Option<Uuid>,
    /// Why an item failed. A refusal that is not one field's fault (`address-erased`) has an
    /// empty `field`.
    pub errors: Vec<ItemError>,
}

impl ItemResult {
    fn error(index: usize, errors: Vec<ItemError>) -> ItemResult {
        ItemResult {
            index,
            status: "error",
            id: None,
            errors,
        }
    }
    fn refused(index: usize, message: &str) -> ItemResult {
        ItemResult::error(
            index,
            vec![ItemError {
                field: String::new(),
                message: message.to_owned(),
            }],
        )
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BatchResponse {
    pub created: usize,
    pub updated: usize,
    pub failed: usize,
    /// One per item, in request order.
    pub results: Vec<ItemResult>,
}

fn field_errors(e: ApiError) -> Result<Vec<ItemError>, ApiError> {
    match e {
        ApiError::Validation(v) => Ok(v
            .into_iter()
            .map(|f| ItemError {
                field: f.field,
                message: f.message,
            })
            .collect()),
        other => Err(other),
    }
}

fn size_check(len: usize, what: &'static str) -> ApiResult<()> {
    if (1..=MAX_BATCH).contains(&len) {
        return Ok(());
    }
    Err(ApiError::UnprocessableDetail {
        code: "batch-size",
        detail: format!("send between 1 and {MAX_BATCH} {what} per request, not {len}"),
    })
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/contacts:batchUpsert",
    operation_id = "batch_upsert_contacts",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    request_body = BatchUpsert,
    responses(
        (status = 200, body = BatchResponse, description = "Per-item results. A failed item does not undo the others."),
        (status = 403, description = "insufficient-role: this takes editor"),
        (status = 404, description = "not a member, or no such workspace"),
        (status = 422, description = "batch-size: between 1 and 10,000 contacts"),
    ),
)]
pub async fn batch_upsert(
    axum::extract::State(state): axum::extract::State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath(ws): ApiPath<Uuid>,
    ApiJson(input): ApiJson<BatchUpsert>,
) -> ApiResult<Json<BatchResponse>> {
    authorize(&state.pool, &principal, ws, Role::Editor).await?;
    size_check(input.contacts.len(), "contacts")?;
    let defs = definitions_for(&state.pool, ws).await?;

    let mut results: Vec<Option<ItemResult>> = Vec::with_capacity(input.contacts.len());
    let mut work: Vec<(usize, NewContact, Checked)> = Vec::new();
    for (index, new) in input.contacts.into_iter().enumerate() {
        match check_with(&defs, new.clone()) {
            Ok(checked) => {
                results.push(None);
                work.push((index, new, checked));
            }
            Err(e) => results.push(Some(ItemResult::error(index, field_errors(e)?))),
        }
    }

    // In address order, so two batches that share addresses take their locks in the same order
    // and cannot wait on each other. The sort is stable, so one address sent twice keeps its order.
    work.sort_by(|a, b| a.2.email.cmp(&b.2.email));
    for slice in work.chunks(SLICE) {
        let mut tx = state.pool.begin().await?;
        let mut created_here: Vec<Value> = Vec::new();
        for (index, new, checked) in slice {
            // A savepoint per contact: a refused insert must not poison the slice's transaction.
            let mut sp = tx.begin().await?;
            // The address lock first, for a new contact and an existing one alike (ADR 0005:
            // the address lock, then the contact row). The erasure answer comes with it.
            if is_erased(&mut sp, &state.secrets, ws, &checked.email).await? {
                sp.rollback().await?;
                results[*index] = Some(ItemResult::refused(*index, "address-erased"));
                continue;
            }
            let existing: Option<Uuid> = sqlx::query_scalar(
                "select id from contacts where workspace_id = $1 and email = $2 for update",
            )
            .bind(ws)
            .bind(&checked.email)
            .fetch_optional(&mut *sp)
            .await?;
            let outcome = match existing {
                Some(id) => {
                    sqlx::query(
                        "update contacts set first_name = coalesce($3, first_name),
                                last_name = coalesce($4, last_name),
                                timezone = case when $5 then $6 else timezone end,
                                attributes = attributes || $7, updated_at = now()
                          where workspace_id = $1 and id = $2",
                    )
                    .bind(ws)
                    .bind(id)
                    .bind(new.first_name.is_some().then_some(&checked.first))
                    .bind(new.last_name.is_some().then_some(&checked.last))
                    .bind(new.timezone.is_some())
                    .bind(&checked.tz)
                    .bind(if new.attributes.is_some() {
                        checked.attrs.clone()
                    } else {
                        json!({})
                    })
                    .execute(&mut *sp)
                    .await?;
                    Ok(("updated", id))
                }
                None => super::create_checked(&mut sp, &state.secrets, ws, checked)
                    .await
                    .map(|id| ("created", id)),
            };
            match outcome {
                Ok((status, id)) => {
                    sp.commit().await?;
                    if status == "created" {
                        created_here.push(json!({ "contact_id": id }));
                    }
                    results[*index] = Some(ItemResult {
                        index: *index,
                        status,
                        id: Some(id),
                        errors: Vec::new(),
                    });
                }
                Err(ApiError::Conflict(code)) => {
                    sp.rollback().await?;
                    results[*index] = Some(ItemResult::refused(*index, code));
                }
                Err(other) => return Err(other),
            }
        }
        // In the slice's own transaction: a contact that committed has its event, and one that
        // did not has none.
        crate::webhooks::emit_many(&mut *tx, ws, "contact.created", created_here).await?;
        tx.commit().await?;
    }

    let results: Vec<ItemResult> = results.into_iter().flatten().collect();
    let count = |s: &str| results.iter().filter(|r| r.status == s).count();
    let (created, updated, failed) = (count("created"), count("updated"), count("error"));
    audit::record(
        &state.pool,
        &meta,
        AuditEvent {
            workspace_id: Some(ws),
            actor: principal.actor(),
            action: actions::CONTACTS_BATCH_UPSERTED,
            target_type: None,
            target_id: None,
            // Counts only: an address is personal data and the log outlives an erasure.
            metadata: json!({ "created": created, "updated": updated, "failed": failed }),
        },
    )
    .await?;
    Ok(Json(BatchResponse {
        created,
        updated,
        failed,
        results,
    }))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EventsResponse {
    pub recorded: usize,
    pub failed: usize,
    /// One per event, in request order.
    pub results: Vec<ItemResult>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchEvents {
    /// 1 to 10,000.
    pub events: Vec<crate::flows::routes::EventInput>,
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/events:batch",
    operation_id = "batch_events",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    request_body = BatchEvents,
    responses(
        (status = 200, body = EventsResponse, description = "Per-item results; `recorded` or `error`. A live flow whose trigger is the event lets the contact in within a minute."),
        (status = 403, description = "insufficient-role: this takes editor"),
        (status = 404, description = "not a member, or no such workspace"),
        (status = 422, description = "batch-size: between 1 and 10,000 events"),
    ),
)]
pub async fn batch_events(
    axum::extract::State(state): axum::extract::State<AppState>,
    principal: Principal,
    ApiPath(ws): ApiPath<Uuid>,
    ApiJson(input): ApiJson<BatchEvents>,
) -> ApiResult<Json<EventsResponse>> {
    authorize(&state.pool, &principal, ws, Role::Editor).await?;
    size_check(input.events.len(), "events")?;

    let mut results: Vec<Option<ItemResult>> = Vec::with_capacity(input.events.len());
    let mut ids: Vec<Uuid> = Vec::new();
    let mut emails: Vec<String> = Vec::new();
    let mut keyed: Vec<(usize, crate::flows::routes::EventInput, Option<String>)> = Vec::new();
    for (index, event) in input.events.into_iter().enumerate() {
        let mut errors = Vec::new();
        if !crate::flows::routes::event_name_ok(&event.name) {
            errors.push(ItemError {
                field: "name".to_owned(),
                message: crate::flows::routes::EVENT_NAME_RULE.to_owned(),
            });
        }
        if event.contact_id.is_some() == event.email.is_some() {
            errors.push(ItemError {
                field: "contact_id".to_owned(),
                message: "send exactly one of contact_id and email".to_owned(),
            });
        }
        let email = event.email.as_deref().and_then(|e| normalize_email(e).ok());
        if event.email.is_some() && email.is_none() {
            errors.push(ItemError {
                field: "email".to_owned(),
                message: "not a valid address".to_owned(),
            });
        }
        if !errors.is_empty() {
            results.push(Some(ItemResult::error(index, errors)));
            continue;
        }
        results.push(None);
        ids.extend(event.contact_id);
        emails.extend(email.clone());
        keyed.push((index, event, email));
    }

    let found: Vec<(Uuid, String)> = sqlx::query_as(
        "select id, email from contacts where workspace_id = $1 and (id = any($2) or email = any($3))",
    )
    .bind(ws)
    .bind(&ids)
    .bind(&emails)
    .fetch_all(&state.pool)
    .await?;
    let by_id: std::collections::HashMap<Uuid, ()> =
        found.iter().map(|(id, _)| (*id, ())).collect();
    let by_email: std::collections::HashMap<&str, Uuid> =
        found.iter().map(|(id, e)| (e.as_str(), *id)).collect();

    let (mut names, mut contacts) = (Vec::new(), Vec::new());
    for (index, event, email) in keyed {
        let contact = event
            .contact_id
            .filter(|id| by_id.contains_key(id))
            .or_else(|| email.as_deref().and_then(|e| by_email.get(e).copied()));
        match contact {
            Some(id) => {
                names.push(event.name);
                contacts.push(id);
                results[index] = Some(ItemResult {
                    index,
                    status: "recorded",
                    id: Some(id),
                    errors: Vec::new(),
                });
            }
            None => results[index] = Some(ItemResult::refused(index, "no such contact")),
        }
    }
    if !names.is_empty() {
        sqlx::query(
            "insert into flow_events (workspace_id, name, contact_id)
             select $1, n, c from unnest($2::text[], $3::uuid[]) as t(n, c)",
        )
        .bind(ws)
        .bind(&names)
        .bind(&contacts)
        .execute(&state.pool)
        .await?;
    }
    let results: Vec<ItemResult> = results.into_iter().flatten().collect();
    let recorded = results.iter().filter(|r| r.status == "recorded").count();
    Ok(Json(EventsResponse {
        recorded,
        failed: results.len() - recorded,
        results,
    }))
}
