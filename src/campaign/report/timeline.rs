// SPDX-License-Identifier: AGPL-3.0-only

//! `GET …/report/timeline` (spec Report v2 §4.4): first opens and first clicks per hour or day.
//!
//! Only the first open and the first click of a message carry a time, so this is a chart of first
//! events. Buckets are UTC and zero-filled here, so the chart is a plain loop.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::{IntoParams, ToSchema};

use super::guard;
use crate::{
    campaign::Campaign,
    error::{ApiError, ApiResult},
};

/// More buckets than this in one answer is `422 range-too-wide`.
const MAX_BUCKETS: i64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Bucket {
    Hour,
    Day,
}

impl Bucket {
    fn secs(self) -> i64 {
        match self {
            Bucket::Hour => 3600,
            Bucket::Day => 86_400,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TimelineParams {
    /// Start of the range; defaults to the campaign's launch.
    pub from: Option<DateTime<Utc>>,
    /// End of the range; defaults to now, or the campaign's finish if that is later.
    pub to: Option<DateTime<Utc>>,
    /// `hour` for a range of seven days or less, otherwise `day`.
    pub bucket: Option<Bucket>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReportTimeline {
    pub bucket: Bucket,
    pub buckets: Vec<TimelinePoint>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TimelinePoint {
    /// The start of the bucket, UTC.
    pub at: DateTime<Utc>,
    /// Messages whose first open fell in the bucket. A click counts as an open.
    pub opens: i64,
    /// Messages whose first click fell in the bucket.
    pub clicks: i64,
}

pub async fn timeline(pool: &PgPool, c: &Campaign, p: TimelineParams) -> ApiResult<ReportTimeline> {
    let now = Utc::now();
    // A request that contradicts itself is refused whether or not anything has been sent.
    if let (Some(from), Some(to)) = (p.from, p.to)
        && to < from
    {
        return Err(ApiError::Unprocessable("to-before-from"));
    }
    let Some(launched) = c.launched_at else {
        return Ok(ReportTimeline {
            bucket: p.bucket.unwrap_or(Bucket::Hour),
            buckets: Vec::new(),
        });
    };
    let from = p.from.unwrap_or(launched);
    let to =
        p.to.unwrap_or_else(|| c.finished_at.map_or(now, |f| f.max(now)));
    if to < from {
        return Err(ApiError::Unprocessable("to-before-from"));
    }
    let bucket = p.bucket.unwrap_or(if to - from <= Duration::days(7) {
        Bucket::Hour
    } else {
        Bucket::Day
    });
    let step = bucket.secs();
    let (first, last) = (
        from.timestamp().div_euclid(step) * step,
        to.timestamp().div_euclid(step) * step,
    );
    let count = (last - first) / step + 1;
    if count > MAX_BUCKETS {
        return Err(ApiError::UnprocessableDetail {
            code: "range-too-wide",
            detail: format!(
                "{count} buckets is more than {MAX_BUCKETS}; ask for days or a narrower range"
            ),
        });
    }

    let mut tx = guard::begin(pool).await?;
    let rows: Vec<(DateTime<Utc>, i64, i64)> = sqlx::query_as(
        "select g.at, coalesce(o.n, 0), coalesce(k.n, 0)
         from generate_series(to_timestamp($3::float8), to_timestamp($4::float8),
                              make_interval(secs => $5::float8)) g(at)
         left join (select to_timestamp(floor(extract(epoch from opened_at) / $5::float8) * $5::float8) b,
                           count(*) n
                    from messages
                    where workspace_id = $1 and campaign_id = $2
                      and opened_at >= $6 and opened_at <= $7
                    group by 1) o on o.b = g.at
         left join (select to_timestamp(floor(extract(epoch from clicked_at) / $5::float8) * $5::float8) b,
                           count(*) n
                    from messages
                    where workspace_id = $1 and campaign_id = $2
                      and clicked_at >= $6 and clicked_at <= $7
                    group by 1) k on k.b = g.at
         order by g.at",
    )
    .bind(c.workspace_id)
    .bind(c.id)
    .bind(first as f64)
    .bind(last as f64)
    .bind(step as f64)
    .bind(from)
    .bind(to)
    .fetch_all(&mut *tx)
    .await
    .map_err(guard::too_slow(c.id))?;
    tx.commit().await?;
    Ok(ReportTimeline {
        bucket,
        buckets: rows
            .into_iter()
            .map(|(at, opens, clicks)| TimelinePoint { at, opens, clicks })
            .collect(),
    })
}
