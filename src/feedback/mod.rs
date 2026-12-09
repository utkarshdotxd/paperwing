// SPDX-License-Identifier: AGPL-3.0-only

//! M3a: what the relay reports after it has accepted mail (spec
//! `2026-12-09-m3a-feedback-intake`): bounces, complaints, sends it refused to deliver, and its
//! suppression list. A relay-specific reader turns its records into [`FeedbackEvent`]s; [`ingest`]
//! knows nothing about any relay.

use chrono::{DateTime, Utc};
use uuid::Uuid;

pub mod ingest;
pub mod oci;
pub mod poll;
pub mod routes;

/// A hard bounce is permanent; a soft one is not, and suppresses only after three in a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Hard,
    Soft,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Hard => "hard",
            Class::Soft => "soft",
        }
    }
}

/// Why an address is on the relay's own suppression list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListReason {
    HardBounce,
    SoftBounce,
    Complaint,
    Unsubscribe,
    /// `MANUAL` and `UNKNOWN`.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Bounce,
    Complaint,
    /// The relay accepted the message and delivered nothing, because the address was on its list.
    SuppressedSend,
    Unsubscribe,
    ListEntry(ListReason),
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Bounce => "bounce",
            EventKind::Complaint => "complaint",
            EventKind::SuppressedSend => "suppressed_send",
            EventKind::Unsubscribe => "unsubscribe",
            EventKind::ListEntry(_) => "list_entry",
        }
    }
}

/// One thing the relay reported, in no relay's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackEvent {
    /// Stable per record: the idempotency key within a source.
    pub external_id: String,
    pub kind: EventKind,
    /// `Bounce` only.
    pub class: Option<Class>,
    /// The address as the relay reports it.
    pub recipient: String,
    /// The `Message-ID` the relay saw, if it reports one.
    pub message_ref: Option<String>,
    /// When the relay accepted the original send.
    pub accepted_at: Option<DateTime<Utc>>,
    pub occurred_at: DateTime<Utc>,
    pub category: Option<String>,
    /// The enhanced status code, e.g. `5.1.1`.
    pub code: Option<String>,
    /// Truncated to [`DETAIL_MAX`] by the reader.
    pub detail: Option<String>,
}

pub const DETAIL_MAX: usize = 500;

/// The part of a feedback source intake needs: whose it is, and which relay it reads for.
#[derive(Debug, Clone, Copy)]
pub struct Source {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub relay_id: Option<Uuid>,
}
