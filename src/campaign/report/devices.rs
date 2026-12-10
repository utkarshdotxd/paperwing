// SPDX-License-Identifier: AGPL-3.0-only

//! `GET …/report/devices` (spec M3d §4.1): what the people who opened read the email on. One row
//! per device class and one per mail client or browser, counting messages that were opened, by the
//! reader of the first real open or click. Opens before M3d, and opens whose reader was not
//! recorded, are `unrecorded`: not folded into "other", which is a thing the user agent said.

use serde::Serialize;
use sqlx::PgPool;
use utoipa::ToSchema;

use super::guard;
use crate::{campaign::Campaign, error::ApiResult};

#[derive(Debug, Serialize, ToSchema)]
pub struct ReportDevices {
    /// Messages opened by someone, however they read it.
    pub opened: i64,
    /// Of those, ones with no recorded reader.
    pub unrecorded: i64,
    /// `desktop`, `mobile`, `tablet`, `other`; most first, none with a zero count.
    pub devices: Vec<ReaderRow>,
    /// Gmail, Apple Mail, Outlook, Chrome and so on; most first.
    pub clients: Vec<ReaderRow>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReaderRow {
    pub name: String,
    pub unique_opens: i64,
}

pub async fn devices(pool: &PgPool, c: &Campaign) -> ApiResult<ReportDevices> {
    let mut tx = guard::begin(pool).await?;
    let rows: Vec<(Option<String>, Option<String>, i64)> = sqlx::query_as(
        "select open_device, open_client, count(*)
           from messages where workspace_id = $1 and campaign_id = $2 and opened_at is not null
          group by 1, 2",
    )
    .bind(c.workspace_id)
    .bind(c.id)
    .fetch_all(&mut *tx)
    .await
    .map_err(guard::too_slow(c.id))?;
    tx.commit().await?;
    let mut out = ReportDevices {
        opened: 0,
        unrecorded: 0,
        devices: Vec::new(),
        clients: Vec::new(),
    };
    let add = |rows: &mut Vec<ReaderRow>, name: &str, n: i64| match rows
        .iter_mut()
        .find(|r| r.name == name)
    {
        Some(r) => r.unique_opens += n,
        None => rows.push(ReaderRow {
            name: name.to_owned(),
            unique_opens: n,
        }),
    };
    for (device, client, n) in rows {
        out.opened += n;
        match (device, client) {
            (Some(d), Some(cl)) => {
                add(&mut out.devices, &d, n);
                add(&mut out.clients, &cl, n);
            }
            _ => out.unrecorded += n,
        }
    }
    for v in [&mut out.devices, &mut out.clients] {
        v.sort_by(|a, b| {
            b.unique_opens
                .cmp(&a.unique_opens)
                .then(a.name.cmp(&b.name))
        });
    }
    Ok(out)
}
