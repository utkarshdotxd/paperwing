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
pub mod devices;
pub mod domains;
pub mod guard;
pub mod recipients;
pub mod timeline;

use super::{Campaign, frozen_column, frozen_links};

#[derive(Debug, Serialize, ToSchema)]
pub struct CampaignReport {
    pub sent: i64,
    pub failed: i64,
    /// Addresses that are dead: bounced at send time, plus hard bounces the relay reported later
    /// (`late_hard_bounces`). Soft bounces are not in it.
    pub bounced: i64,
    /// Hard bounces reported after the relay accepted the message (M3a). Part of `bounced`.
    pub late_hard_bounces: i64,
    /// Soft bounces reported after acceptance: mailbox full, server down. Not in `bounced`.
    pub soft_bounces: i64,
    /// Messages the recipient reported as spam.
    pub complaints: i64,
    /// Opens and clicks made by security scanners and link checkers, set aside: they are in no
    /// other figure here (M3c).
    pub filtered_opens: i64,
    pub filtered_clicks: i64,
    /// `bounced` over `sent` plus the messages that bounced at send time (those are not in `sent`);
    /// `None` when nothing was attempted.
    pub bounce_rate: Option<f64>,
    /// `complaints` over `sent`. `None` when nothing was sent **or when no feedback is collected**:
    /// no data is not a clean record.
    pub complaint_rate: Option<f64>,
    /// Whether a feedback source reads this workspace's relay: an enabled one that has read
    /// successfully at least once. When `false`, late bounces and complaints are unknown, and the
    /// screen says "not collected" and not 0.
    pub feedback_collected: bool,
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

/// One variant's grouped row. The last three are what the relay reported afterwards (M3a).
#[derive(sqlx::FromRow)]
struct VariantRow {
    variant: i16,
    sent: i64,
    unique_opens: i64,
    unique_clicks: i64,
    total_opens: i64,
    late_hard: i64,
    soft: i64,
    complaints: i64,
    bot_opens: i64,
    bot_clicks: i64,
}

pub async fn report(db: &PgPool, c: &Campaign) -> sqlx::Result<CampaignReport> {
    // One grouped read: the campaign's figures are the sums of the variants', so the two cannot
    // disagree. `greatest(opens, 1)` because a click sets `opened_at` and leaves `opens` at 0. A
    // message that bounced at send time has status `bounced` and is already in the counter, so a
    // late hard bounce is counted only on a message the send itself called `sent`.
    let per_variant: Vec<VariantRow> = sqlx::query_as(
        "select variant,
                count(*) filter (where status = 'sent') sent,
                count(*) filter (where opened_at is not null) unique_opens,
                count(*) filter (where clicked_at is not null) unique_clicks,
                coalesce(sum(greatest(opens, 1)) filter (where opened_at is not null), 0)::bigint
                    total_opens,
                count(*) filter (where status = 'sent' and bounce_class = 'hard') late_hard,
                count(*) filter (where status = 'sent' and bounce_class = 'soft') soft,
                count(*) filter (where complained_at is not null) complaints,
                coalesce(sum(bot_opens), 0)::bigint bot_opens,
                coalesce(sum(bot_clicks), 0)::bigint bot_clicks
         from messages where workspace_id = $1 and campaign_id = $2
         group by variant order by variant",
    )
    .bind(c.workspace_id)
    .bind(c.id)
    .fetch_all(db)
    .await?;
    let late_hard_bounces: i64 = per_variant.iter().map(|r| r.late_hard).sum();
    let soft_bounces: i64 = per_variant.iter().map(|r| r.soft).sum();
    let complaints: i64 = per_variant.iter().map(|r| r.complaints).sum();
    let filtered_opens: i64 = per_variant.iter().map(|r| r.bot_opens).sum();
    let filtered_clicks: i64 = per_variant.iter().map(|r| r.bot_clicks).sum();
    let variants: Vec<VariantReport> = per_variant
        .into_iter()
        .map(|r| VariantReport {
            variant: r.variant,
            sent: r.sent,
            unique_opens: r.unique_opens,
            unique_clicks: r.unique_clicks,
            total_opens: r.total_opens,
            open_rate: rate(r.unique_opens, r.sent),
            click_rate: rate(r.unique_clicks, r.sent),
        })
        .collect();
    // "Collected" is for THIS campaign: a source that reads one of the relays it went through, that
    // began early enough to reach back to its launch, or one that has already reported on it. Any
    // other enabled source says nothing about it, and nothing is not a clean record.
    let feedback_collected: bool = sqlx::query_scalar(
        "select exists (select 1 from feedback_events where workspace_id = $1 and campaign_id = $2)
             or exists (select 1 from feedback_sources s
                        where s.workspace_id = $1 and s.enabled and s.last_ok_at is not null
                          and s.created_at - interval '14 days' <= coalesce($3, now())
                          and (s.relay_id is null or exists (
                                select 1 from messages m
                                where m.workspace_id = $1 and m.campaign_id = $2
                                  and m.relay_id = s.relay_id)))",
    )
    .bind(c.workspace_id)
    .bind(c.id)
    .bind(c.launched_at)
    .fetch_one(db)
    .await?;
    let bounced = c.bounced + late_hard_bounces;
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
        bounced,
        late_hard_bounces,
        soft_bounces,
        complaints,
        filtered_opens,
        filtered_clicks,
        bounce_rate: rate(bounced, c.sent + c.bounced),
        complaint_rate: if feedback_collected {
            rate(complaints, c.sent)
        } else {
            None
        },
        feedback_collected,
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
