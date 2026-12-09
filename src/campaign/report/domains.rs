// SPDX-License-Identifier: AGPL-3.0-only

//! `GET …/report/domains` (spec Report v2 §4.8): which mailbox domains the campaign went to and
//! how each fared. Read only when the screen's Domains tab opens: it joins every message of the
//! campaign to its contact.

use serde::Serialize;
use sqlx::PgPool;
use utoipa::ToSchema;

use super::guard;
use crate::{campaign::Campaign, error::ApiResult};

/// The busiest domains named in the answer; the rest are one `other` row.
const NAMED: usize = 10;

#[derive(Debug, Serialize, ToSchema)]
pub struct ReportDomains {
    pub domains: Vec<DomainRow>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DomainRow {
    /// `None` for messages whose contact has since been erased. `other` is every domain past the
    /// ten busiest (a real domain has a dot, so none is called that).
    pub domain: Option<String>,
    pub sent: i64,
    pub unique_opens: i64,
    pub unique_clicks: i64,
    pub bounced: i64,
}

pub async fn domains(pool: &PgPool, c: &Campaign) -> ApiResult<ReportDomains> {
    let mut tx = guard::begin(pool).await?;
    let rows: Vec<(Option<String>, i64, i64, i64, i64)> = sqlx::query_as(
        "select c.email_domain,
                count(*) filter (where m.status = 'sent'),
                count(*) filter (where m.opened_at is not null),
                count(*) filter (where m.clicked_at is not null),
                count(*) filter (where m.status = 'bounced' or m.bounce_class = 'hard')
         from messages m
         left join contacts c on c.workspace_id = m.workspace_id and c.id = m.contact_id
         where m.workspace_id = $1 and m.campaign_id = $2
         group by c.email_domain
         order by 2 desc, c.email_domain asc nulls last",
    )
    .bind(c.workspace_id)
    .bind(c.id)
    .fetch_all(&mut *tx)
    .await
    .map_err(guard::too_slow(c.id))?;
    tx.commit().await?;
    let mut domains: Vec<DomainRow> = rows
        .into_iter()
        .map(
            |(domain, sent, unique_opens, unique_clicks, bounced)| DomainRow {
                domain,
                sent,
                unique_opens,
                unique_clicks,
                bounced,
            },
        )
        .collect();
    // Erased contacts are their own row, never folded into "other": taken out before the cut and put back after it.
    let erased = domains
        .iter()
        .position(|d| d.domain.is_none())
        .map(|i| domains.remove(i));
    if domains.len() > NAMED {
        let rest = domains.split_off(NAMED);
        domains.push(rest.into_iter().fold(
            DomainRow {
                domain: Some("other".to_owned()),
                sent: 0,
                unique_opens: 0,
                unique_clicks: 0,
                bounced: 0,
            },
            |mut acc, d| {
                acc.sent += d.sent;
                acc.unique_opens += d.unique_opens;
                acc.unique_clicks += d.unique_clicks;
                acc.bounced += d.bounced;
                acc
            },
        ));
    }
    domains.extend(erased);
    Ok(ReportDomains { domains })
}
