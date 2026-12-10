// SPDX-License-Identifier: AGPL-3.0-only

//! The safety net under a send (spec M3b): a campaign whose spam complaints or hard bounces are
//! over the workspace's limit is paused, once, with the reason on the campaign and a notice for
//! the people of the workspace. The rates are the report's, read from the same columns, and only
//! over a minimum sample, so a bad first hundred cannot stop a campaign on noise.
//!
//! An operator who resumes a paused campaign has made the call: it is stopped by the net at most
//! once (`campaigns.auto_paused_at`), and the net does not overrule them.

use std::time::Duration;

use sqlx::{FromRow, PgPool};
use uuid::Uuid;

pub mod routes;

/// The defaults a workspace without a `workspace_safety` row gets. Gmail and Yahoo ask for spam
/// complaints under 0.3%; 5% hard bounces is where relays start to act on a sender.
pub const MIN_SAMPLE: i32 = 1000;
pub const MAX_COMPLAINT_RATE: f64 = 0.3;
pub const MAX_HARD_BOUNCE_RATE: f64 = 5.0;

/// How often the net looks. A send of 50 messages a second adds a thousand in twenty.
const EVERY: Duration = Duration::from_secs(30);

#[derive(FromRow)]
struct Candidate {
    id: Uuid,
    workspace_id: Uuid,
    name: String,
    sent: i64,
    send_time_bounced: i64,
    late_hard: i64,
    complaints: i64,
    min_sample: i32,
    max_complaint: f64,
    max_hard: f64,
}

/// The rates of a campaign in percent, or what is wrong with them. `None` while the sample is too
/// small to say.
pub fn breach(c: &CampaignRates) -> Option<String> {
    if c.sent < i64::from(c.min_sample) {
        return None;
    }
    let sent = c.sent as f64;
    let complaint = c.complaints as f64 / sent * 100.0;
    let attempted = (c.sent + c.send_time_bounced) as f64;
    let hard = (c.send_time_bounced + c.late_hard) as f64 / attempted * 100.0;
    if complaint > c.max_complaint {
        return Some(format!(
            "Paused automatically: {complaint:.2}% of the {} emails sent were reported as spam, over your limit of {:.2}%.",
            c.sent, c.max_complaint
        ));
    }
    if hard > c.max_hard {
        return Some(format!(
            "Paused automatically: {hard:.1}% of the addresses mailed bounced for good, over your limit of {:.1}%.",
            c.max_hard
        ));
    }
    None
}

/// What [`breach`] reads.
pub struct CampaignRates {
    pub sent: i64,
    pub send_time_bounced: i64,
    pub late_hard: i64,
    pub complaints: i64,
    pub min_sample: i32,
    pub max_complaint: f64,
    pub max_hard: f64,
}

/// One pass: pauses every sending campaign that is over a limit. Returns how many it paused.
pub async fn evaluate(db: &PgPool) -> sqlx::Result<usize> {
    let rows: Vec<Candidate> = sqlx::query_as(
        "select c.id, c.workspace_id, c.name, c.sent, c.bounced as send_time_bounced,
                coalesce(m.late_hard, 0)::bigint as late_hard,
                coalesce(m.complaints, 0)::bigint as complaints,
                coalesce(s.min_sample, 1000) as min_sample,
                coalesce(s.max_complaint_rate, 0.3)::float8 as max_complaint,
                coalesce(s.max_hard_bounce_rate, 5.0)::float8 as max_hard
           from campaigns c
           left join workspace_safety s on s.workspace_id = c.workspace_id
           cross join lateral (
                select count(*) filter (where status = 'sent' and bounce_class = 'hard') as late_hard,
                       count(*) filter (where complained_at is not null) as complaints
                  from messages where workspace_id = c.workspace_id and campaign_id = c.id) m
          where c.state = 'sending' and c.auto_paused_at is null and c.flow_id is null
            and coalesce(s.auto_pause, true) and c.sent >= coalesce(s.min_sample, 1000)",
    )
    .fetch_all(db)
    .await?;
    let mut paused = 0;
    for c in rows {
        let Some(reason) = breach(&CampaignRates {
            sent: c.sent,
            send_time_bounced: c.send_time_bounced,
            late_hard: c.late_hard,
            complaints: c.complaints,
            min_sample: c.min_sample,
            max_complaint: c.max_complaint,
            max_hard: c.max_hard,
        }) else {
            continue;
        };
        let mut tx = db.begin().await?;
        // Fenced on the state, so a campaign an operator paused or cancelled meanwhile is left.
        let done = sqlx::query(
            "update campaigns set state = 'paused', pause_reason = $3, auto_paused_at = now(),
                    updated_at = now()
              where id = $1 and workspace_id = $2 and state = 'sending' and auto_paused_at is null",
        )
        .bind(c.id)
        .bind(c.workspace_id)
        .bind(&reason)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if done == 1 {
            sqlx::query(
                "insert into notices (id, workspace_id, kind, campaign_id, title, body)
                 values ($1, $2, 'campaign_auto_paused', $3, $4, $5)",
            )
            .bind(Uuid::now_v7())
            .bind(c.workspace_id)
            .bind(c.id)
            .bind(format!("\u{201c}{}\u{201d} was paused", c.name))
            .bind(format!(
                "{reason} Look at the report, fix the cause, and resume it when you are sure: \
                 it will not be paused automatically again."
            ))
            .execute(&mut *tx)
            .await?;
            crate::webhooks::emit(
                &mut *tx,
                c.workspace_id,
                "campaign.paused",
                serde_json::json!({ "campaign_id": c.id, "automatic": true, "reason": reason }),
            )
            .await?;
            paused += 1;
        }
        tx.commit().await?;
    }
    Ok(paused)
}

/// Runs [`evaluate`] until `shutdown` resolves. A failed pass is logged and tried again.
pub async fn run_until(db: &PgPool, shutdown: impl Future<Output = ()>) {
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        match evaluate(db).await {
            Ok(0) => {}
            Ok(n) => tracing::warn!(campaigns = n, "campaigns were paused for their rates"),
            Err(e) => tracing::error!(error = %e, "the safety pass failed"),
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
    use super::*;

    fn rates(sent: i64, complaints: i64, late_hard: i64, bounced: i64) -> CampaignRates {
        CampaignRates {
            sent,
            send_time_bounced: bounced,
            late_hard,
            complaints,
            min_sample: 1000,
            max_complaint: 0.3,
            max_hard: 5.0,
        }
    }

    #[test]
    fn a_small_sample_never_pauses_and_a_large_one_pauses_over_a_limit() {
        assert!(breach(&rates(999, 999, 0, 0)).is_none());
        assert!(
            breach(&rates(1000, 3, 0, 0)).is_none(),
            "0.3% is at the limit"
        );
        assert!(breach(&rates(1000, 4, 0, 0)).unwrap().contains("spam"));
        assert!(
            breach(&rates(1000, 0, 40, 10)).is_none(),
            "50 of 1010 is under 5%"
        );
        assert!(breach(&rates(1000, 0, 60, 0)).unwrap().contains("bounced"));
    }
}
