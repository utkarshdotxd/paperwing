// SPDX-License-Identifier: AGPL-3.0-only

//! Transactional send (M5b, spec §6): `POST /tx/send` mails one saved template to one address, with
//! per-send data merged in, and `GET /tx/messages/{id}` says what became of it.
//!
//! It is the campaign engine's rendering and delivery with the list mailing taken out:
//!
//! * **The message carries no unsubscribe headers or link.** A receipt or a password reset is not a
//!   list mailing. The template renders as the operator saved it, so the system footer a campaign
//!   adds is not part of it.
//! * **A marketing opt-out does not block it.** Every other suppression does: a bounce, a complaint,
//!   a block set by hand, an erasure. Checked here for an immediate answer and again at delivery.
//! * **The address need not be a contact.** Nothing is created or looked up; `data` is the
//!   per-message context.
//! * **Tracking is off.** Links stay as written and there is no pixel: a password-reset link is not
//!   routed through, or recorded by, a click tracker.
//!
//! `data` is validated exactly as a contact's custom fields are, so its keys must be fields the
//! workspace has defined (and `first_name`, `last_name` and `timezone` fill those merge tags). A
//! template's merge tags are compiled against those fields; a variable that is not one has nothing
//! to compile against, and a typo'd key is refused here rather than sent as a blank.
//!
//! The message is rendered when the request is accepted and queued as a `tx_send` job
//! (`worker::tx_send`). Send an `Idempotency-Key` and a retried request returns the first answer
//! instead of mailing twice.

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    app::AppState,
    auth::{Principal, authorize},
    campaign::routes::{address_ok, display_name, dot_atom},
    contacts::{NewContact, check_with},
    error::{ApiError, ApiJson, ApiPath, ApiResult, FieldError},
    sending_domains,
    suppressions::blocked_for_transactional,
    template::{
        mjml::CompileError,
        render::Contact,
        tag::Registry,
        text::{compile_subject, render_subject},
    },
    workspaces::roles::Role,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/workspaces/{workspace_id}/tx/send", post(send))
        .route(
            "/api/v1/workspaces/{workspace_id}/tx/messages/{id}",
            get(status),
        )
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SendRequest {
    /// A saved template in this workspace.
    pub template_id: Uuid,
    /// The recipient. One address.
    pub to: String,
    /// The subject, 1 to 300 characters. It may use the same merge tags as the template.
    pub subject: String,
    /// A verified sending domain of this workspace.
    pub sending_domain_id: Uuid,
    /// The part of the From address before the `@`, such as `receipts`.
    pub from_local_part: String,
    /// Shown as the sender's name; 1 to 100 characters.
    pub from_name: Option<String>,
    pub reply_to: Option<String>,
    /// Fills `{{ first_name }}`.
    pub first_name: Option<String>,
    /// Fills `{{ last_name }}`.
    pub last_name: Option<String>,
    /// Fills `{{ timezone }}`; an IANA time zone.
    pub timezone: Option<String>,
    /// Values for the template's merge tags, by custom field key. Checked as a contact's custom
    /// fields are; a key that is not a defined field is refused.
    #[serde(default)]
    pub data: serde_json::Map<String, Value>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Queued {
    /// The message's id; also the local part of its `Message-ID` header.
    pub id: Uuid,
    /// Always `queued`: delivery happens in the background. Read `GET /tx/messages/{id}`.
    pub status: &'static str,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Waiting its turn, or waiting to retry.
    Queued,
    /// The relay accepted it. That is not proof of delivery.
    Sent,
    /// Given up on, with `error` saying why.
    Failed,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MessageStatus {
    pub id: Uuid,
    pub status: Status,
    /// How many times a send was attempted.
    pub attempts: i32,
    /// Why the last attempt did not succeed; present on `failed`, and on `queued` while it retries.
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::Validation(vec![FieldError::new(field, message)])
}

/// `attributes.x` is what the contact checker calls a custom field; here it is `data.x`.
fn rename(e: ApiError) -> ApiError {
    match e {
        ApiError::Validation(errors) => ApiError::Validation(
            errors
                .into_iter()
                .map(|mut f| {
                    if let Some(rest) = f.field.strip_prefix("attributes.") {
                        f.field = format!("data.{rest}");
                    }
                    f
                })
                .collect(),
        ),
        other => other,
    }
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{workspace_id}/tx/send",
    operation_id = "send_transactional",
    params(("workspace_id" = Uuid, Path, description = "Workspace id")),
    request_body = SendRequest,
    responses(
        (status = 202, description = "Queued", body = Queued),
        (status = 403, description = "insufficient-role: a transactional send takes editor"),
        (status = 404, description = "not a member"),
        (status = 409, description = "recipient-suppressed, sending-domain-unverified, or \
            template-stale"),
        (status = 422, description = "a field is invalid, or the template or sending domain is \
            not this workspace's"),
        (status = 429, description = "rate-limited: the API key's per-minute budget"),
    ),
)]
pub async fn send(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath(workspace_id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<SendRequest>,
) -> ApiResult<Response> {
    authorize(&state.pool, &principal, workspace_id, Role::Editor).await?;

    let mut errors = Vec::new();
    if !(dot_atom(&input.from_local_part)
        && address_ok(&format!("{}@example.com", input.from_local_part)))
    {
        errors.push(FieldError::new(
            "from_local_part",
            "must be the part of an address before the @: letters, digits and . _ + - with no \
             leading, trailing or doubled dot",
        ));
    }
    let from_name = match input.from_name.as_deref().map(display_name) {
        Some(None) => {
            errors.push(FieldError::new(
                "from_name",
                "must be 1-100 characters with no control characters",
            ));
            None
        }
        Some(Some(n)) => Some(n),
        None => None,
    };
    let reply_to = input.reply_to.as_deref().map(str::trim);
    if reply_to.is_some_and(|r| !address_ok(r)) {
        errors.push(FieldError::new("reply_to", "must be an email address"));
    }
    let subject = input.subject.trim();
    if subject.is_empty() || subject.chars().count() > 300 {
        errors.push(FieldError::new("subject", "must be 1-300 characters"));
    }
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }

    let (stored, key, defs) =
        match crate::template::routes::current_rendition(&state, workspace_id, input.template_id)
            .await
        {
            Err(ApiError::NotFound) => {
                return Err(invalid(
                    "template_id",
                    "is not a template in this workspace",
                ));
            }
            other => other?,
        };

    let checked = check_with(
        &defs,
        NewContact {
            email: input.to.clone(),
            first_name: input.first_name.clone(),
            last_name: input.last_name.clone(),
            timezone: input.timezone.clone(),
            attributes: Some(Value::Object(input.data.clone())),
        },
    )
    .map_err(rename)?;
    let to = checked.email().to_owned();
    let (first, last, tz, attrs) = checked.parts();

    let subject_nodes = compile_subject(subject, &Registry::from_definitions(&defs))
        .map_err(|e| invalid("subject", &CompileError::Tag(e).to_string()))?;
    let contact = Contact {
        email: &to,
        first_name: first,
        last_name: last,
        timezone: tz,
        attributes: attrs,
        // The template's own rendition has no footer, so nothing reads this.
        unsubscribe_token: "",
        tracking_token: None,
    };
    let rendered = stored
        .ready(&key, &defs)
        .and_then(|r| r.render(&contact))
        .map_err(|e| ApiError::ConflictDetail {
            code: "template-stale",
            detail: e.to_string(),
        })?;
    let subject = render_subject(&subject_nodes, &contact);

    let domain = sending_domains::by_id(&state.pool, workspace_id, input.sending_domain_id)
        .await?
        .ok_or_else(|| {
            invalid(
                "sending_domain_id",
                "is not a sending domain in this workspace",
            )
        })?;
    sending_domains::gate(&domain).map_err(|detail| ApiError::ConflictDetail {
        code: "sending-domain-unverified",
        detail,
    })?;
    let from = format!("{}@{}", input.from_local_part, domain.domain);

    if blocked_for_transactional(&state.pool, &state.secrets, workspace_id, &to).await? {
        return Err(ApiError::ConflictDetail {
            code: "recipient-suppressed",
            detail: "this address has a standing block (a bounce, a complaint, a block set by \
                     hand, or an erasure), so nothing is sent to it"
                .to_owned(),
        });
    }

    let id = Uuid::now_v7();
    sqlx::query(
        "insert into jobs (id, workspace_id, kind, payload, max_attempts) \
         values ($1, $2, 'tx_send', $3, $4)",
    )
    .bind(id)
    .bind(workspace_id)
    .bind(json!({
        "to": to,
        "subject": subject,
        "html": rendered.html,
        "text": rendered.text,
        "from": from,
        "from_name": from_name,
        "reply_to": reply_to,
        "sending_domain_id": input.sending_domain_id,
        "template_id": input.template_id,
    }))
    .bind(crate::worker::tx_send::MAX_ATTEMPTS)
    .execute(&state.pool)
    .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(Queued {
            id,
            status: "queued",
        }),
    )
        .into_response())
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/tx/messages/{id}",
    operation_id = "get_transactional_message",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "The id `send` returned"),
    ),
    responses(
        (status = 200, description = "Where the message is", body = MessageStatus),
        (status = 404, description = "not a member, or no such message in this workspace"),
    ),
)]
pub async fn status(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((workspace_id, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<MessageStatus>> {
    let access = authorize(&state.pool, &principal, workspace_id, Role::Viewer).await?;
    type Row = (
        i32,
        Option<String>,
        DateTime<Utc>,
        Option<DateTime<Utc>>,
        Option<DateTime<Utc>>,
    );
    let row: Option<Row> = sqlx::query_as(
        "select attempts, last_error, created_at, completed_at, failed_at from jobs \
         where id = $1 and workspace_id = $2 and kind = 'tx_send'",
    )
    .bind(id)
    .bind(workspace_id)
    .fetch_optional(&state.pool)
    .await?;
    let (attempts, error, created_at, completed_at, failed_at) = row.ok_or(ApiError::NotFound)?;
    let status = match (completed_at, failed_at) {
        (Some(_), _) => Status::Sent,
        (None, Some(_)) => Status::Failed,
        (None, None) => Status::Queued,
    };
    Ok(Json(MessageStatus {
        id,
        status,
        attempts,
        // The relay's own words (a refused connection, a host name) are for the people who set
        // the relay up: to anyone else they would map the server's network.
        error: match status {
            Status::Sent => None,
            _ if access.role >= Role::Admin => error,
            _ => error.map(|_| "the message could not be delivered".to_owned()),
        },
        created_at,
        finished_at: completed_at.or(failed_at),
    }))
}
