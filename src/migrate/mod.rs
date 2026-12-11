// SPDX-License-Identifier: AGPL-3.0-only

//! Moving an existing mailing system into a workspace (spec section 10).
//!
//! A reader (`interspire`, `listmonk`) turns the other system's rows into the neutral types below
//! and hands them to [`apply::Applier`], which is the only thing that writes. Keeping the two
//! apart is what lets the write rules live once: a source that says "unsubscribed" can never
//! become a subscription, an erased address is never recreated, and every membership gets its
//! consent row in the same transaction (the rule `tests/consent.rs` guards).
//!
//! **What matters most is what must not be lost.** An unsubscribe, a hard bounce or a ban in the
//! old system becomes a suppression here, because mailing someone who opted out is a legal
//! problem and not a data-quality one. Everything the importer cannot map is written to the
//! [`Report`] rather than dropped silently.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value};

pub mod apply;
pub mod interspire;
pub mod listmonk;
pub mod tags;

/// Unmapped items kept in full in the report; the count past this is still exact.
pub const MAX_NOTES: usize = 200;

/// A list in the old system. `key` is its id there, prefixed with the system's name
/// (`interspire:3`), and is stored in `lists.source_ref` so a second run finds the same list.
#[derive(Debug, Clone)]
pub struct SrcList {
    pub key: String,
    pub name: String,
    pub created_at: Option<DateTime<Utc>>,
}

/// A custom field that is not a name column. Values arrive in each contact's `attributes` under
/// `key`.
#[derive(Debug, Clone)]
pub struct SrcField {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Subscribed,
    /// Asked, never confirmed: the person is not mailed.
    Pending,
    Unsubscribed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Subscribed => "subscribed",
            Status::Pending => "pending",
            Status::Unsubscribed => "unsubscribed",
        }
    }
}

/// One contact's place on one list, with whatever evidence the old system kept.
#[derive(Debug, Clone)]
pub struct SrcMember {
    pub list_key: String,
    pub status: Status,
    pub requested_at: Option<DateTime<Utc>>,
    pub requested_ip: Option<String>,
    pub confirmed_at: Option<DateTime<Utc>>,
    pub confirmed_ip: Option<String>,
    pub subscribed_at: Option<DateTime<Utc>>,
    pub unsubscribed_at: Option<DateTime<Utc>>,
    pub unsubscribed_ip: Option<String>,
    /// The person was subscribed outright or confirmed at some point, as opposed to only asking.
    pub ever_confirmed: bool,
}

#[derive(Debug, Clone)]
pub struct SrcContact {
    pub email: String,
    pub first_name: String,
    pub last_name: String,
    pub attributes: Map<String, Value>,
    pub members: Vec<SrcMember>,
    /// When the old system recorded a hard bounce for this address.
    pub hard_bounced_at: Option<DateTime<Utc>>,
    /// When the person reported a message as spam, where the old system recorded it.
    pub complained_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BanKind {
    Address,
    Domain,
}

/// An address or a whole domain the old system must never mail.
#[derive(Debug, Clone)]
pub struct SrcBan {
    pub kind: BanKind,
    /// The address, or the domain without a leading `@`.
    pub value: String,
    pub at: Option<DateTime<Utc>>,
    pub note: String,
}

/// A saved HTML body, from a template or a sent newsletter.
#[derive(Debug, Clone)]
pub struct SrcTemplate {
    pub name: String,
    pub html: String,
}

/// An automatic email sent a fixed time after someone joins a list.
#[derive(Debug, Clone)]
pub struct SrcAutoresponder {
    pub name: String,
    pub list_key: String,
    pub subject: String,
    pub html: String,
    pub hours_after: i64,
    pub active: bool,
    pub from_name: String,
    pub from_email: String,
    pub reply_to: String,
    /// It was paused, or limited to people matching a search; neither is carried over.
    pub has_conditions: bool,
}

/// A thing the importer could not carry over, and why.
#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub what: String,
    pub why: String,
}

/// What a run did, or (with `--dry-run`) would do. Counts come from the statements themselves, so
/// a dry run reports what the real run will do rather than an estimate of it.
#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub dry_run: bool,
    pub lists_created: u64,
    pub lists_found: u64,
    pub fields_created: u64,
    pub contacts_created: u64,
    pub contacts_found: u64,
    pub memberships_added: u64,
    /// An unsubscribe in the source that reached a membership already here.
    pub unsubscribes_carried: u64,
    pub suppressions_added: u64,
    pub templates_created: u64,
    pub flows_created: u64,
    /// Rows whose address is not a valid email; not imported.
    pub invalid_addresses: u64,
    /// Addresses erased in this workspace: never recreated.
    pub erased_skipped: u64,
    pub unmapped_total: u64,
    pub unmapped: Vec<Note>,
}

impl Report {
    pub fn note(&mut self, what: impl Into<String>, why: impl Into<String>) {
        self.unmapped_total += 1;
        if self.unmapped.len() < MAX_NOTES {
            self.unmapped.push(Note {
                what: what.into(),
                why: why.into(),
            });
        }
    }
}

/// A unix timestamp from the old system; `0` and negatives mean "never".
pub fn ts(secs: i64) -> Option<DateTime<Utc>> {
    (secs > 0)
        .then(|| DateTime::from_timestamp(secs, 0))
        .flatten()
}

/// A key for a custom field from its label: lowercase letters, digits and underscores, starting
/// with a letter (`custom_fields::validate_key`). `taken` makes it unique within the run.
pub fn field_key(label: &str, taken: &std::collections::HashSet<String>) -> String {
    let mut key: String = label
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    key = key.trim_matches('_').to_owned();
    while key.contains("__") {
        key = key.replace("__", "_");
    }
    if !key.starts_with(|c: char| c.is_ascii_lowercase()) {
        key = format!("f_{key}");
    }
    key.truncate(60);
    let key = key.trim_end_matches('_').to_owned();
    let key = if key.is_empty() {
        "field".to_owned()
    } else {
        key
    };
    if !taken.contains(&key) {
        return key;
    }
    (2..)
        .map(|n| format!("{key}_{n}"))
        .find(|k| !taken.contains(k))
        .expect("an unbounded range has a free name")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn keys_are_valid_and_unique() {
        let mut taken = HashSet::new();
        for label in ["Company Name", "company name", "  ", "1st Choice", "Ünï"] {
            let k = field_key(label, &taken);
            crate::custom_fields::validate_key(&k).expect(&k);
            assert!(taken.insert(k));
        }
        assert_eq!(field_key("Company Name", &HashSet::new()), "company_name");
    }

    #[test]
    fn zero_is_never() {
        assert!(ts(0).is_none());
        assert!(ts(1_500_000_000).is_some());
    }
}
