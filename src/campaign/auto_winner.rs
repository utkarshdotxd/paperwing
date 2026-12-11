// SPDX-License-Identifier: AGPL-3.0-only

//! The A/B winner, chosen by the numbers (spec M3d §4.2). An admin tells a campaign to pick its own
//! winner: once the test cohort has been out for `wait_hours`, the variant with the better rate of
//! the metric takes the remainder, exactly as if an admin had posted to `…/winner`. A tie goes to
//! the lowest variant; scanner opens and clicks are not in the numbers (M3c set them aside).
//!
//! Nothing here is the decision's only record: the pick is the same `campaigns` update the manual
//! route makes, an audit row by the system, and a notice for the workspace.

use std::time::Duration;

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{FromRow, PgPool};
use utoipa::ToSchema;
use uuid::Uuid;

use super::{
    State as CampaignState, load,
    routes::{LAUNCH_JOB, WINNER},
};
use crate::{
    app::AppState,
    audit::{self, Actor, AuditEvent, actions},
    auth::{Principal, authorize},
    error::{ApiError, ApiJson, ApiPath, ApiResult, FieldError},
    http::request_meta::RequestMeta,
    workspaces::roles::Role,
};

const EVERY: Duration = Duration::from_secs(60);

pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/workspaces/{workspace_id}/campaigns/{id}/auto-winner",
        get(get_auto_winner)
            .put(put_auto_winner)
            .delete(delete_auto_winner),
    )
}

/// How a campaign picks its own winner.
#[derive(Serialize, Deserialize, ToSchema, FromRow, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub struct AutoWinner {
    /// `opens` or `clicks`: the rate, of the emails sent, to compare the variants by.
    pub metric: String,
    /// 1 to 168. Hours after the last message of the test cohort was sent.
    pub wait_hours: i32,
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{workspace_id}/campaigns/{id}/auto-winner",
    operation_id = "get_campaign_auto_winner",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Campaign id"),
    ),
    responses(
        (status = 200, description = "How it picks, or null when an admin picks by hand", body = Option<AutoWinner>),
        (status = 404, description = "not a member, or no such campaign in this workspace"),
    ),
)]
pub async fn get_auto_winner(
    State(state): State<AppState>,
    principal: Principal,
    ApiPath((workspace_id, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Option<AutoWinner>>> {
    authorize(&state.pool, &principal, workspace_id, Role::Viewer).await?;
    load(&state.pool, workspace_id, id).await?;
    let row: Option<AutoWinner> = sqlx::query_as(
        "select metric, wait_hours from campaign_auto_winner
          where workspace_id = $1 and campaign_id = $2",
    )
    .bind(workspace_id)
    .bind(id)
    .fetch_optional(&state.pool)
    .await?;
    Ok(Json(row))
}

#[utoipa::path(
    put,
    path = "/api/v1/workspaces/{workspace_id}/campaigns/{id}/auto-winner",
    operation_id = "put_campaign_auto_winner",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Campaign id"),
    ),
    request_body = AutoWinner,
    responses(
        (status = 200, description = "Saved", body = AutoWinner),
        (status = 403, description = "insufficient-role: this takes admin"),
        (status = 404, description = "not a member, or no such campaign in this workspace"),
        (status = 409, description = "campaign-state: a campaign with no A/B test below 100%, one \
            that is over, or one whose winner is already chosen has nothing to pick"),
        (status = 422, description = "a metric or a wait out of range"),
    ),
)]
pub async fn put_auto_winner(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((workspace_id, id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(input): ApiJson<AutoWinner>,
) -> ApiResult<Json<AutoWinner>> {
    authorize(&state.pool, &principal, workspace_id, Role::Admin).await?;
    let mut errors = Vec::new();
    if !matches!(input.metric.as_str(), "opens" | "clicks") {
        errors.push(FieldError::new("metric", "must be opens or clicks"));
    }
    if !(1..=168).contains(&input.wait_hours) {
        errors.push(FieldError::new("wait_hours", "must be between 1 and 168"));
    }
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }
    let c = load(&state.pool, workspace_id, id).await?;
    let testable = c.variants.0.len() > 1
        && c.ab_test_percent.is_some_and(|p| p < 100)
        && c.winner.is_none()
        && matches!(
            c.state,
            CampaignState::Draft
                | CampaignState::Scheduled
                | CampaignState::Sending
                | CampaignState::Paused
        );
    if !testable {
        return Err(ApiError::ConflictDetail {
            code: "campaign-state",
            detail: "this campaign has no A/B test waiting for a winner".to_owned(),
        });
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "insert into campaign_auto_winner (campaign_id, workspace_id, metric, wait_hours)
         values ($1, $2, $3, $4)
         on conflict (campaign_id) do update set metric = $3, wait_hours = $4",
    )
    .bind(id)
    .bind(workspace_id)
    .bind(&input.metric)
    .bind(input.wait_hours)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        &meta,
        AuditEvent {
            workspace_id: Some(workspace_id),
            actor: principal.actor(),
            action: actions::CAMPAIGN_AUTO_WINNER_SET,
            target_type: Some("campaign"),
            target_id: Some(id.to_string()),
            metadata: json!({ "metric": input.metric, "wait_hours": input.wait_hours }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(input))
}

#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{workspace_id}/campaigns/{id}/auto-winner",
    operation_id = "delete_campaign_auto_winner",
    params(
        ("workspace_id" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Campaign id"),
    ),
    responses(
        (status = 204, description = "An admin picks by hand again"),
        (status = 403, description = "insufficient-role: this takes admin"),
        (status = 404, description = "not a member, or no such campaign in this workspace"),
    ),
)]
pub async fn delete_auto_winner(
    State(state): State<AppState>,
    meta: RequestMeta,
    principal: Principal,
    ApiPath((workspace_id, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    authorize(&state.pool, &principal, workspace_id, Role::Admin).await?;
    load(&state.pool, workspace_id, id).await?;
    let mut tx = state.pool.begin().await?;
    let gone = sqlx::query(
        "delete from campaign_auto_winner where workspace_id = $1 and campaign_id = $2",
    )
    .bind(workspace_id)
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if gone > 0 {
        audit::record(
            &mut *tx,
            &meta,
            AuditEvent {
                workspace_id: Some(workspace_id),
                actor: principal.actor(),
                action: actions::CAMPAIGN_AUTO_WINNER_CLEARED,
                target_type: Some("campaign"),
                target_id: Some(id.to_string()),
                metadata: json!({}),
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(FromRow)]
struct Waiting {
    id: Uuid,
    workspace_id: Uuid,
    name: String,
    metric: String,
}

/// The variant that wins on `metric`, from `(variant, sent, opens, clicks)` rows: the best rate of
/// the metric over the emails sent, the lowest variant on a tie, `None` when nothing was sent.
pub fn pick(rows: &[(i16, i64, i64, i64)], metric: &str) -> Option<(i16, f64)> {
    let mut best: Option<(i16, f64)> = None;
    for &(variant, sent, opens, clicks) in rows {
        if sent == 0 {
            continue;
        }
        let rate = (if metric == "clicks" { clicks } else { opens }) as f64 / sent as f64;
        if best.is_none_or(|(v, r)| rate > r || (rate == r && variant < v)) {
            best = Some((variant, rate));
        }
    }
    best
}

/// One pass: gives the remainder to the winner of every test that has waited long enough. Returns
/// how many it decided.
pub async fn evaluate(db: &PgPool) -> sqlx::Result<usize> {
    let waiting: Vec<Waiting> = sqlx::query_as(
        "select c.id, c.workspace_id, c.name, a.metric
           from campaign_auto_winner a
           join campaigns c on c.id = a.campaign_id and c.workspace_id = a.workspace_id
          where c.state = 'sending' and c.phase = 1 and c.resolved and c.winner is null
            and c.ab_test_percent < 100
            and c.total = c.sent + c.failed + c.bounced + c.unknown + c.skipped
            and (select max(m.sent_at) from messages m
                  where m.workspace_id = c.workspace_id and m.campaign_id = c.id)
                <= now() - make_interval(hours => a.wait_hours)",
    )
    .fetch_all(db)
    .await?;
    let mut decided = 0;
    for w in waiting {
        let rows: Vec<(i16, i64, i64, i64)> = sqlx::query_as(
            "select variant, count(*) filter (where status = 'sent'),
                    count(*) filter (where opened_at is not null),
                    count(*) filter (where clicked_at is not null)
               from messages where workspace_id = $1 and campaign_id = $2 group by variant",
        )
        .bind(w.workspace_id)
        .bind(w.id)
        .fetch_all(db)
        .await?;
        let Some((variant, rate)) = pick(&rows, &w.metric) else {
            continue;
        };
        let job = Uuid::now_v7();
        let mut tx = db.begin().await?;
        // The manual route's own statements, `campaigns` then `jobs` (ADR 0005).
        let n = sqlx::query(WINNER)
            .bind(w.workspace_id)
            .bind(w.id)
            .bind(variant)
            .bind(job)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n == 1 {
            sqlx::query(LAUNCH_JOB)
                .bind(job)
                .bind(w.workspace_id)
                .bind(w.id)
                .bind(Utc::now())
                .execute(&mut *tx)
                .await?;
            audit::record(
                &mut *tx,
                &RequestMeta {
                    ip: None,
                    user_agent: None,
                },
                AuditEvent {
                    workspace_id: Some(w.workspace_id),
                    actor: Actor::System,
                    action: actions::CAMPAIGN_WINNER_CHOSEN,
                    target_type: Some("campaign"),
                    target_id: Some(w.id.to_string()),
                    metadata: json!({ "variant": variant, "metric": w.metric, "automatic": true }),
                },
            )
            .await?;
            sqlx::query(
                "insert into notices (id, workspace_id, kind, campaign_id, title, body)
                 values ($1, $2, 'campaign_winner_chosen', $3, $4, $5)",
            )
            .bind(Uuid::now_v7())
            .bind(w.workspace_id)
            .bind(w.id)
            .bind(format!("\u{201c}{}\u{201d} has a winner", w.name))
            .bind(if rate == 0.0 {
                format!(
                    "No {} were recorded in the test, so variant {} was chosen by default. The rest of the audience is being sent it now.",
                    w.metric,
                    variant + 1
                )
            } else {
                format!(
                    "Variant {} won on {} ({:.1}% of the emails sent). The rest of the audience is being sent it now.",
                    variant + 1,
                    w.metric,
                    rate * 100.0
                )
            })
            .execute(&mut *tx)
            .await?;
            decided += 1;
        }
        tx.commit().await?;
    }
    Ok(decided)
}

/// Runs [`evaluate`] until `shutdown` resolves. A failed pass is logged and tried again.
pub async fn run_until(db: &PgPool, shutdown: impl Future<Output = ()>) {
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        match evaluate(db).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(campaigns = n, "A/B winners were chosen"),
            Err(e) => tracing::error!(error = %e, "the A/B winner pass failed"),
        }
        let wait = EVERY + Duration::from_millis(crate::worker::jitter(5_000) as u64);
        tokio::select! {
            biased;
            () = &mut shutdown => return,
            () = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pick;

    #[test]
    fn the_better_rate_wins_a_tie_goes_to_the_lowest_and_nothing_sent_picks_nothing() {
        let rows = [(0, 100, 20, 5), (1, 100, 30, 2)];
        assert_eq!(pick(&rows, "opens").map(|p| p.0), Some(1));
        assert_eq!(pick(&rows, "clicks").map(|p| p.0), Some(0));
        assert_eq!(
            pick(&[(0, 50, 10, 0), (1, 100, 20, 0)], "opens").map(|p| p.0),
            Some(0)
        );
        assert_eq!(pick(&[(0, 0, 0, 0)], "opens"), None);
        // Rates, not counts: 10 of 20 beats 30 of 100.
        assert_eq!(
            pick(&[(0, 100, 30, 0), (1, 20, 10, 0)], "opens").map(|p| p.0),
            Some(1)
        );
    }
}
