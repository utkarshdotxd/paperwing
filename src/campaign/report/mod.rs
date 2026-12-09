// SPDX-License-Identifier: AGPL-3.0-only

//! The campaign report (spec M2d §4.4, §4.6, §5.2): what was sent, what came of it, and which
//! links were clicked.
//!
//! Three plain reads, each with `workspace_id` in its predicate, and no transaction: the figures
//! are a running tally, so a click landing between two reads costs nothing a refresh does not fix.
//! The caller has already passed the campaign through [`super::load`], which is the 404.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use utoipa::ToSchema;

pub mod csv;
pub mod domains;
pub mod guard;
pub mod recipients;
pub mod timeline;

use super::{Campaign, frozen_column, frozen_links};

#[derive(Debug, Serialize, ToSchema)]
pub struct CampaignReport {
    pub sent: i64,
    pub failed: i64,
    pub bounced: i64,
    /// Messages opened at least once. A click also counts as an open, so a recipient whose mail
    /// app blocks images is counted once they click. Approximate: a mail client may preload the
    /// pixel, and one that blocks images never loads it.
    pub unique_opens: i64,
    /// Messages with at least one click.
    pub unique_clicks: i64,
    /// Contacts who unsubscribed through this campaign's message, counted once however many lists.
    pub unsubscribed: i64,
    /// Every link in every variant's frozen table, ordered by `(variant, link)`; empty before a
    /// launch.
    pub links: Vec<LinkReport>,
    /// Opens, repeats included. A message that was only clicked counts one.
    pub total_opens: i64,
    /// Fractions of `sent`, in `[0, 1]`; `None` when nothing was sent.
    pub open_rate: Option<f64>,
    pub click_rate: Option<f64>,
    /// `unique_clicks` over `unique_opens`; `None` when nobody opened.
    pub click_to_open_rate: Option<f64>,
    pub launched_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// One row per variant that has messages, ordered by `variant`.
    pub variants: Vec<VariantReport>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VariantReport {
    /// 0-based.
    pub variant: i16,
    pub sent: i64,
    pub unique_opens: i64,
    pub unique_clicks: i64,
    pub total_opens: i64,
    pub open_rate: Option<f64>,
    pub click_rate: Option<f64>,
}

/// `n` over `d` as a fraction, or `None` when there is nothing to divide by. Capped at 1: the
/// counters it divides are read at slightly different moments, and a rate above 100% is worse
/// than a rate that is briefly rounded down.
pub fn rate(n: i64, d: i64) -> Option<f64> {
    (d > 0).then(|| (n as f64 / d as f64).min(1.0))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LinkReport {
    /// 0-based.
    pub variant: i16,
    /// 0-based position in the variant's link table.
    pub link: i32,
    pub url: String,
    /// Clicks, repeats included.
    pub clicks: i64,
    /// Messages that clicked this link.
    pub unique_clicks: i64,
}

pub async fn report(db: &PgPool, c: &Campaign) -> sqlx::Result<CampaignReport> {
    // One grouped read: the campaign's figures are the sums of the variants', so the two cannot
    // disagree. `greatest(opens, 1)` because a click sets `opened_at` and leaves `opens` at 0.
    let per_variant: Vec<(i16, i64, i64, i64, i64)> = sqlx::query_as(
        "select variant,
                count(*) filter (where status = 'sent'),
                count(*) filter (where opened_at is not null),
                count(*) filter (where clicked_at is not null),
                coalesce(sum(greatest(opens, 1)) filter (where opened_at is not null), 0)::bigint
         from messages where workspace_id = $1 and campaign_id = $2
         group by variant order by variant",
    )
    .bind(c.workspace_id)
    .bind(c.id)
    .fetch_all(db)
    .await?;
    let variants: Vec<VariantReport> = per_variant
        .into_iter()
        .map(
            |(variant, sent, unique_opens, unique_clicks, total_opens)| VariantReport {
                variant,
                sent,
                unique_opens,
                unique_clicks,
                total_opens,
                open_rate: rate(unique_opens, sent),
                click_rate: rate(unique_clicks, sent),
            },
        )
        .collect();
    let unique_opens: i64 = variants.iter().map(|v| v.unique_opens).sum();
    let unique_clicks: i64 = variants.iter().map(|v| v.unique_clicks).sum();
    let total_opens: i64 = variants.iter().map(|v| v.total_opens).sum();

    let clicked: Vec<(i16, i32, i64, i64)> = sqlx::query_as(
        "select variant, link, sum(clicks)::bigint, count(*)
         from message_clicks where workspace_id = $1 and campaign_id = $2
         group by variant, link",
    )
    .bind(c.workspace_id)
    .bind(c.id)
    .fetch_all(db)
    .await?;
    let clicked: HashMap<(i16, i32), (i64, i64)> = clicked
        .into_iter()
        .map(|(v, l, n, u)| ((v, l), (n, u)))
        .collect();

    let unsubscribed: i64 = sqlx::query_scalar(
        "select count(distinct contact_id) from consent_log
         where workspace_id = $1 and source_ref = $2 and action = 'unsubscribed'",
    )
    .bind(c.workspace_id)
    .bind(c.id.to_string())
    .fetch_one(db)
    .await?;

    // The raw tables, so a rendition of another `marker_format_version` still lists its links.
    let tables = frozen_column(db, c.workspace_id, c.id)
        .await?
        .as_ref()
        .map_or_else(Vec::new, frozen_links);
    let links = tables
        .into_iter()
        .enumerate()
        .flat_map(|(v, table)| {
            table
                .into_iter()
                .enumerate()
                .map(move |(l, url)| (v as i16, l as i32, url))
        })
        .map(|(variant, link, url)| {
            let (clicks, unique_clicks) = clicked.get(&(variant, link)).copied().unwrap_or((0, 0));
            LinkReport {
                variant,
                link,
                url,
                clicks,
                unique_clicks,
            }
        })
        .collect();

    Ok(CampaignReport {
        sent: c.sent,
        failed: c.failed,
        bounced: c.bounced,
        unique_opens,
        unique_clicks,
        unsubscribed,
        links,
        total_opens,
        open_rate: rate(unique_opens, c.sent),
        click_rate: rate(unique_clicks, c.sent),
        click_to_open_rate: rate(unique_clicks, unique_opens),
        launched_at: c.launched_at,
        finished_at: c.finished_at,
        variants,
    })
}
