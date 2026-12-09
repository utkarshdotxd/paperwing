// SPDX-License-Identifier: AGPL-3.0-only

//! The cost guard on the report's heavier reads (spec Report v2 §4.8.1).
//!
//! A report read scans a campaign's messages per request. One that runs past ten seconds is
//! cancelled by Postgres and answered `503 report-too-slow`, so a very large campaign shows a
//! visible limit and not a pool held by one slow scan. The CSV stream is not under this timeout:
//! it is bounded by the contacts export's send timeout, rate limit and slots instead.

use sqlx::{PgPool, Postgres, Transaction};

use crate::error::{ApiError, ApiResult};

/// A transaction whose statements are cancelled after ten seconds.
pub async fn begin(pool: &PgPool) -> ApiResult<Transaction<'static, Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local statement_timeout = '10s'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// `query_canceled` (a statement timeout) is the 503, logged with the campaign so the slow one can
/// be found; anything else is as `?` would have made it.
pub fn too_slow(campaign: uuid::Uuid) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| match &e {
        sqlx::Error::Database(d) if d.code().as_deref() == Some("57014") => {
            tracing::warn!(%campaign, "a report read passed its timeout");
            ApiError::ServiceUnavailable("report-too-slow")
        }
        _ => e.into(),
    }
}
