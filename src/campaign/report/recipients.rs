// SPDX-License-Identifier: AGPL-3.0-only

//! `GET …/report/recipients` (spec Report v2 §4.5): who opened, clicked, bounced or unsubscribed.
//!
//! [`rows_query`] is the one query. The JSON list pages it and the CSV streams it unpaged, so the
//! two cannot disagree about which rows exist.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, QueryBuilder};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::guard;
use crate::{
    campaign::{Campaign, frozen_column, frozen_links},
    error::{ApiError, ApiResult},
    pagination::{Page, PageParams, decode_pair_cursor, encode_pair_cursor},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecipientKind {
    Opened,
    Clicked,
    Bounced,
    Unsubscribed,
    /// The recipient marked the message as spam (M3a).
    Complained,
}

impl RecipientKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RecipientKind::Opened => "opened",
            RecipientKind::Clicked => "clicked",
            RecipientKind::Bounced => "bounced",
            RecipientKind::Unsubscribed => "unsubscribed",
            RecipientKind::Complained => "complained",
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RecipientsParams {
    pub kind: RecipientKind,
    /// 0-based. Required with `link`; otherwise narrows to one variant.
    pub variant: Option<i16>,
    /// 0-based position in the variant's link table; only with `kind=clicked`.
    pub link: Option<i32>,
    /// Narrow the event time (`at`), inclusive.
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    /// Page size, 1 to 200 (default 50).
    pub limit: Option<u32>,
    /// Opaque cursor from the previous page's `next_cursor`.
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize, ToSchema, sqlx::FromRow)]
pub struct ReportRecipient {
    pub message_id: Uuid,
    pub contact_id: Uuid,
    /// `None` once the contact has been erased; the message row stays.
    pub email: Option<String>,
    pub variant: i16,
    /// First open, first click (for a link, that link's first click), the bounce, or the
    /// unsubscribe.
    pub at: DateTime<Utc>,
    /// Opens or clicks; `None` for a bounce or an unsubscribe.
    pub count: Option<i64>,
    /// The link's URL for a link filter; for a bounce, the relay text at send time, or the
    /// class and category the relay reported later (`hard: bad-mailbox`).
    pub detail: Option<String>,
}

/// Checks the filters that need the campaign, and returns the filtered link's URL.
pub async fn validate(
    pool: &PgPool,
    c: &Campaign,
    p: &RecipientsParams,
) -> ApiResult<Option<String>> {
    if let (Some(from), Some(to)) = (p.from, p.to)
        && to < from
    {
        return Err(ApiError::Unprocessable("to-before-from"));
    }
    let Some(link) = p.link else {
        return Ok(None);
    };
    let (Some(variant), RecipientKind::Clicked) = (p.variant, p.kind) else {
        return Err(ApiError::Unprocessable("unknown-link"));
    };
    let tables = frozen_column(pool, c.workspace_id, c.id)
        .await?
        .as_ref()
        .map_or_else(Vec::new, frozen_links);
    usize::try_from(variant)
        .ok()
        .and_then(|v| tables.get(v))
        .zip(usize::try_from(link).ok())
        .and_then(|(table, l)| table.get(l))
        .cloned()
        .map(Some)
        .ok_or(ApiError::Unprocessable("unknown-link"))
}

/// The list, in `(at desc, message_id desc)` order, after `after` if given, at most `limit` rows
/// (all of them when `None`). `link_url` is [`validate`]'s answer.
pub fn rows_query(
    c: &Campaign,
    p: &RecipientsParams,
    link_url: Option<String>,
    after: Option<(DateTime<Utc>, Uuid)>,
    limit: Option<i64>,
) -> QueryBuilder<Postgres> {
    let mut q = QueryBuilder::new(
        "select r.message_id, r.contact_id, c.email, r.variant, r.at, r.count, r.detail from (",
    );
    match (p.kind, p.link) {
        (RecipientKind::Opened, _) => {
            q.push(
                "select m.id message_id, m.contact_id, m.variant, m.opened_at at,
                        greatest(m.opens, 1)::bigint count, null::text detail
                 from messages m where m.opened_at is not null and m.workspace_id = ",
            );
            tenant(&mut q, c);
        }
        (RecipientKind::Clicked, None) => {
            q.push(
                "select m.id message_id, m.contact_id, m.variant, m.clicked_at at,
                        m.clicks::bigint count, null::text detail
                 from messages m where m.clicked_at is not null and m.workspace_id = ",
            );
            tenant(&mut q, c);
        }
        (RecipientKind::Clicked, Some(link)) => {
            q.push(
                "select m.id message_id, m.contact_id, m.variant, k.first_at at,
                        k.clicks::bigint count, ",
            )
            .push_bind(link_url)
            .push(
                "::text detail
                 from message_clicks k
                 join messages m on m.id = k.message_id and m.workspace_id = k.workspace_id
                 where k.link = ",
            )
            .push_bind(link)
            .push(" and k.workspace_id = ");
            q.push_bind(c.workspace_id)
                .push(" and k.campaign_id = ")
                .push_bind(c.id);
            q.push(" and m.campaign_id = ").push_bind(c.id);
        }
        // Bounced at send time, or reported later by the relay (hard or soft). A message that is
        // both keeps its send-time time and text.
        (RecipientKind::Bounced, _) => {
            q.push(
                "select m.id message_id, m.contact_id, m.variant,
                        case when m.status = 'bounced' then coalesce(m.sent_at, m.created_at)
                             else m.bounced_at end at,
                        null::bigint count,
                        case when m.status = 'bounced' then m.error
                             else m.bounce_class || coalesce(': ' || m.bounce_category, '') end detail
                 from messages m
                 where (m.status = 'bounced' or m.bounced_at is not null) and m.workspace_id = ",
            );
            tenant(&mut q, c);
        }
        (RecipientKind::Complained, _) => {
            q.push(
                "select m.id message_id, m.contact_id, m.variant, m.complained_at at,
                        null::bigint count, null::text detail
                 from messages m where m.complained_at is not null and m.workspace_id = ",
            );
            tenant(&mut q, c);
        }
        (RecipientKind::Unsubscribed, _) => {
            q.push(
                "select m.id message_id, m.contact_id, m.variant, u.at at,
                        null::bigint count, null::text detail
                 from (select contact_id, min(created_at) at from consent_log
                       where action = 'unsubscribed' and workspace_id = ",
            )
            .push_bind(c.workspace_id)
            .push(" and source_ref = ")
            .push_bind(c.id.to_string())
            .push(
                " group by contact_id) u
                 join messages m on m.contact_id = u.contact_id and m.workspace_id = ",
            );
            tenant(&mut q, c);
        }
    }
    if let Some(variant) = p.variant {
        q.push(" and m.variant = ").push_bind(variant);
    }
    q.push(") r left join contacts c on c.workspace_id = ")
        .push_bind(c.workspace_id)
        .push(" and c.id = r.contact_id where true");
    if let Some(from) = p.from {
        q.push(" and r.at >= ").push_bind(from);
    }
    if let Some(to) = p.to {
        q.push(" and r.at <= ").push_bind(to);
    }
    if let Some((at, id)) = after {
        q.push(" and (r.at, r.message_id) < (")
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    q.push(" order by r.at desc, r.message_id desc");
    if let Some(limit) = limit {
        q.push(" limit ").push_bind(limit);
    }
    q
}

/// `<workspace> and m.campaign_id = <campaign>`: every branch's messages predicate.
fn tenant(q: &mut QueryBuilder<Postgres>, c: &Campaign) {
    q.push_bind(c.workspace_id)
        .push(" and m.campaign_id = ")
        .push_bind(c.id);
}

pub async fn recipients(
    pool: &PgPool,
    c: &Campaign,
    p: RecipientsParams,
) -> ApiResult<Page<ReportRecipient>> {
    let page = PageParams {
        limit: p.limit,
        cursor: p.cursor.clone(),
    };
    let limit = page.limit();
    let after = p.cursor.as_deref().map(decode_pair_cursor).transpose()?;
    let url = validate(pool, c, &p).await?;
    let mut tx = guard::begin(pool).await?;
    let mut rows: Vec<ReportRecipient> = rows_query(c, &p, url, after, Some(limit + 1))
        .build_query_as()
        .fetch_all(&mut *tx)
        .await
        .map_err(guard::too_slow(c.id))?;
    tx.commit().await?;
    let mut next_cursor = None;
    if rows.len() as i64 > limit {
        rows.truncate(limit as usize);
        next_cursor = rows.last().map(|r| encode_pair_cursor(r.at, r.message_id));
    }
    Ok(Page {
        data: rows,
        next_cursor,
    })
}
