// SPDX-License-Identifier: AGPL-3.0-only

//! `GET …/report/recipients.csv` (spec Report v2 §4.6): a recipient list as a file.
//!
//! The streaming, back-pressure, slot, rate limit and audit row are the contacts export's
//! (`contacts::export::stream`). This module is the producer: the same query as the JSON list,
//! unpaged, written through the export's own cell neutraliser so no cell runs as a formula.
//! It is not under the report's ten second statement timeout: a stream outlives that by design.

use std::time::Duration;

use axum::body::Body;
use chrono::SecondsFormat;
use futures_util::StreamExt;
use sqlx::{PgPool, Postgres, pool::PoolConnection};
use tokio::sync::OwnedSemaphorePermit;

use super::recipients::{RecipientsParams, ReportRecipient, rows_query};
use crate::{
    audit::{Actor, actions},
    campaign::Campaign,
    contacts::export::{CHUNK_BYTES, Sink, StreamAudit, push_row, stream},
    http::request_meta::RequestMeta,
};

pub const HEADER: [&str; 6] = ["email", "kind", "at", "count", "variant", "detail"];

#[allow(clippy::too_many_arguments)]
pub fn start(
    pool: PgPool,
    conn: PoolConnection<Postgres>,
    c: Campaign,
    p: RecipientsParams,
    link_url: Option<String>,
    meta: RequestMeta,
    actor: Actor,
    send_timeout: Duration,
    permit: OwnedSemaphorePermit,
) -> Body {
    let audit = StreamAudit {
        meta,
        actor,
        action: actions::CAMPAIGN_REPORT_EXPORTED,
        metadata: serde_json::json!({"campaign_id": c.id, "kind": p.kind.as_str()}),
    };
    let workspace_id = c.workspace_id;
    stream(
        pool,
        conn,
        workspace_id,
        audit,
        send_timeout,
        permit,
        move |mut conn, sink| async move {
            let done = produce(&mut conn, &c, &p, link_url, &sink).await;
            // Before the audit write, which needs a connection of its own.
            drop(conn);
            done
        },
    )
}

/// Writes the file into `sink`; returns the rows sent and whether the stream finished.
async fn produce(
    conn: &mut PoolConnection<Postgres>,
    c: &Campaign,
    p: &RecipientsParams,
    link_url: Option<String>,
    sink: &Sink,
) -> (u64, bool) {
    let mut head = String::new();
    push_row(&mut head, HEADER);
    if !sink.send(Ok(head.into_bytes())).await {
        return (0, false);
    }
    let mut q = rows_query(c, p, link_url, None, None);
    let mut rows = q.build_query_as::<ReportRecipient>().fetch(&mut **conn);
    let kind = p.kind.as_str();
    let mut chunk = String::new();
    let (mut sent, mut in_chunk) = (0u64, 0u64);
    while let Some(row) = rows.next().await {
        let row = match row {
            Ok(row) => row,
            Err(e) => {
                tracing::error!(error = ?e, "report export query failed mid-stream");
                // Aborts the response rather than ending it: a truncated file is an error to the
                // client, not a short file that looks whole.
                sink.send(Err(std::io::Error::other("export failed"))).await;
                return (sent, false);
            }
        };
        let cells = [
            row.email.unwrap_or_default(),
            kind.to_owned(),
            row.at.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            row.count.map(|n| n.to_string()).unwrap_or_default(),
            // One-based, as the screens show it.
            (row.variant + 1).to_string(),
            row.detail.unwrap_or_default(),
        ];
        push_row(&mut chunk, cells.iter().map(String::as_str));
        in_chunk += 1;
        if chunk.len() >= CHUNK_BYTES {
            if !sink.send(Ok(std::mem::take(&mut chunk).into_bytes())).await {
                return (sent, false);
            }
            sent += std::mem::take(&mut in_chunk);
        }
    }
    if !chunk.is_empty() && !sink.send(Ok(chunk.into_bytes())).await {
        return (sent, false);
    }
    (sent + in_chunk, true)
}
