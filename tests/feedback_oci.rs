// SPDX-License-Identifier: AGPL-3.0-only

//! The OCI reader against a fake OCI that checks the request signature and speaks the shapes the
//! module documents.

#[path = "support/fake_oci.rs"]
mod fake_oci;

use std::time::Duration;

use chrono::{Duration as Dur, Utc};
use fake_oci::*;
use paperwing::feedback::{
    Class, EventKind, ListReason,
    oci::{FeedbackSource, FetchError, OciConfig, OciSource},
};
use serde_json::json;

fn cfg(fake: &FakeOci) -> OciConfig {
    OciConfig {
        region: "us-ashburn-1".into(),
        tenancy_ocid: TENANCY.into(),
        user_ocid: USER.into(),
        compartment_ocid: COMPARTMENT.into(),
        fingerprint: FINGERPRINT.into(),
        endpoint: Some(fake.url()),
    }
}

async fn source() -> (FakeOci, OciSource) {
    let fake = FakeOci::start().await;
    let s = OciSource::new(cfg(&fake), KEY_PEM).unwrap();
    (fake, s)
}

fn window() -> (chrono::DateTime<Utc>, chrono::DateTime<Utc>) {
    let now = Utc::now();
    (now - Dur::days(1), now + Dur::minutes(1))
}

#[tokio::test]
async fn requests_are_signed_and_the_fake_verifies_the_signature() {
    let (fake, s) = source().await;
    let (a, z) = window();
    s.poll_logs(a, z, None, 10).await.unwrap();
    s.list_suppressions(None, None, 10).await.unwrap();
    assert_eq!(fake.bad_signatures(), 0);
    let seen = fake.seen();
    assert_eq!(
        (seen[0].method.as_str(), seen[1].method.as_str()),
        ("POST", "GET")
    );
    assert!(
        seen[1]
            .path_and_query
            .contains("compartmentId=ocid1.tenancy")
    );
}

#[tokio::test]
async fn a_wrong_key_is_refused_and_named_as_credentials() {
    let fake = FakeOci::start().await;
    let other = include_str!("fixtures/dkim/other-2048-pkcs8.pem");
    let s = OciSource::new(cfg(&fake), other).unwrap();
    let (a, z) = window();
    let err = s.poll_logs(a, z, None, 10).await.unwrap_err();
    assert!(
        matches!(err, FetchError::Auth { status: 401, .. }),
        "{err:?}"
    );
    // The message says what OCI said and nothing of the key.
    let text = err.to_string();
    assert!(
        !text.contains("PRIVATE") && !text.contains("MIIE"),
        "{text}"
    );
}

#[tokio::test]
async fn a_key_that_is_not_an_rsa_key_is_a_config_error_without_the_key_in_it() {
    let fake = FakeOci::start().await;
    let ec = include_str!("fixtures/dkim/not-rsa-ec.pem");
    let Err(e) = OciSource::new(cfg(&fake), ec) else {
        panic!("an EC key was accepted");
    };
    assert!(matches!(e, FetchError::Config(_)));
    assert!(!e.to_string().contains("MHcCAQ"), "{e}");
}

#[tokio::test]
async fn log_records_normalise() {
    let (fake, s) = source().await;
    let t = Utc::now() - Dur::hours(1);
    fake.set_logs(vec![
        bounce("b-hard", t, "Dead@X.test", "hard", "<m1@d.test>"),
        bounce("b-soft", t, "full@x.test", "soft", "<m2@d.test>"),
        complaint("c1", t, "mad@x.test", "<m3@d.test>"),
        suppressed_accept("a1", t, "held@x.test"),
        record(
            "u1",
            t,
            "outboundrelayed",
            json!({"action": "unsubscribe", "recipient": "u@x.test"}),
        ),
        // Kinds M3a does not read:
        record(
            "r1",
            t,
            "outboundrelayed",
            json!({"action": "relay", "recipient": "fine@x.test"}),
        ),
        record(
            "a2",
            t,
            "outboundaccepted",
            json!({"action": "accept", "recipient": "fine@x.test"}),
        ),
        // A bounce with only the base fields, and one nobody can use:
        record(
            "b-bare",
            t,
            "outboundrelayed",
            json!({"action": "bounce", "recipient": "bare@x.test"}),
        ),
        record("b-none", t, "outboundrelayed", json!({"action": "bounce"})),
    ]);
    let (a, z) = window();
    let page = s.poll_logs(a, z, None, 100).await.unwrap();
    let by = |id: &str| page.events.iter().find(|e| e.external_id == id).unwrap();
    assert_eq!(page.events.len(), 6);
    assert_eq!(page.unusable, 1);

    let h = by("b-hard");
    assert_eq!((h.kind, h.class), (EventKind::Bounce, Some(Class::Hard)));
    assert_eq!(h.recipient, "Dead@X.test");
    assert_eq!(h.message_ref.as_deref(), Some("<m1@d.test>"));
    assert_eq!(h.category.as_deref(), Some("bad-mailbox"));
    assert_eq!(h.code.as_deref(), Some("5.1.1"));
    assert!(h.accepted_at.is_some());
    assert!(h.detail.as_deref().unwrap().starts_with("550 5.1.1"));
    assert_eq!(by("b-soft").class, Some(Class::Soft));
    assert_eq!(by("c1").kind, EventKind::Complaint);
    assert_eq!(by("a1").kind, EventKind::SuppressedSend);
    assert_eq!(by("u1").kind, EventKind::Unsubscribe);
    let bare = by("b-bare");
    assert_eq!(
        bare.class,
        Some(Class::Soft),
        "no class is not a reason to suppress"
    );
    assert!(bare.category.is_none() && bare.code.is_none() && bare.accepted_at.is_none());
}

#[tokio::test]
async fn a_row_that_wraps_its_record_in_logcontent_reads_the_same() {
    let (fake, s) = source().await;
    let t = Utc::now() - Dur::hours(1);
    let inner = bounce("w1", t, "wrapped@x.test", "hard", "<m@d.test>");
    fake.set_logs(vec![
        json!({ "logContent": inner, "datetime": t.timestamp_millis() }),
    ]);
    let (a, z) = window();
    let page = s.poll_logs(a, z, None, 10).await.unwrap();
    assert_eq!(page.events[0].external_id, "w1");
}

#[tokio::test]
async fn a_record_without_an_id_gets_the_same_derived_id_every_time() {
    let (fake, s) = source().await;
    let t = Utc::now() - Dur::hours(1);
    let mut r = complaint("x", t, "mad@x.test", "<m@d.test>");
    r.as_object_mut().unwrap().remove("id");
    fake.set_logs(vec![r]);
    let (a, z) = window();
    let one = s.poll_logs(a, z, None, 10).await.unwrap().events;
    let two = s.poll_logs(a, z, None, 10).await.unwrap().events;
    assert!(one[0].external_id.starts_with("h:"));
    assert_eq!(one[0].external_id, two[0].external_id);
}

#[tokio::test]
async fn pages_follow_opc_next_page_and_the_window_is_sent() {
    let (fake, s) = source().await;
    let t = Utc::now() - Dur::hours(1);
    fake.set_logs(
        (0..5)
            .map(|i| complaint(&format!("c{i}"), t, &format!("u{i}@x.test"), "<m@d.test>"))
            .collect(),
    );
    let (a, z) = window();
    let mut got = vec![];
    let mut page = None;
    loop {
        let p = s.poll_logs(a, z, page.as_deref(), 2).await.unwrap();
        got.extend(p.events.into_iter().map(|e| e.external_id));
        match p.next {
            Some(n) => page = Some(n),
            None => break,
        }
    }
    assert_eq!(got, ["c0", "c1", "c2", "c3", "c4"]);
    let body = fake.seen()[0].body.clone().unwrap();
    assert!(body["timeStart"].as_str().unwrap().ends_with('Z'));
    let q = body["searchQuery"].as_str().unwrap();
    assert!(
        q.contains(COMPARTMENT)
            && q.contains("Recipient suppressed")
            && q.ends_with("datetime asc")
    );
}

#[tokio::test]
async fn list_entries_map_their_reasons() {
    let (fake, s) = source().await;
    let t = Utc::now() - Dur::hours(1);
    fake.set_list(vec![
        list_entry("h@x.test", "HARDBOUNCE", t),
        list_entry("s@x.test", "SOFTBOUNCE", t),
        list_entry("c@x.test", "COMPLAINT", t),
        list_entry("u@x.test", "UNSUBSCRIBE", t),
        list_entry("m@x.test", "MANUAL", t),
        list_entry("k@x.test", "UNKNOWN", t),
        json!({ "reason": "HARDBOUNCE" }),
    ]);
    let page = s.list_suppressions(None, None, 100).await.unwrap();
    let kinds: Vec<_> = page.events.iter().map(|e| e.kind).collect();
    use ListReason::*;
    assert_eq!(
        kinds,
        [HardBounce, SoftBounce, Complaint, Unsubscribe, Other, Other].map(EventKind::ListEntry)
    );
    assert_eq!(page.unusable, 1);
    assert!(page.events[0].external_id.starts_with("list:h@x.test:"));
}

#[tokio::test]
async fn failures_are_told_apart() {
    let (fake, s) = source().await;
    let (a, z) = window();
    fake.fail_next(Fail::RateLimited(Some(30)));
    assert_eq!(
        s.poll_logs(a, z, None, 10).await.unwrap_err(),
        FetchError::RateLimited {
            retry_after: Some(Duration::from_secs(30))
        }
    );
    fake.fail_next(Fail::RateLimited(None));
    assert_eq!(
        s.poll_logs(a, z, None, 10).await.unwrap_err(),
        FetchError::RateLimited { retry_after: None }
    );
    fake.fail_next(Fail::Status(500));
    assert_eq!(
        s.poll_logs(a, z, None, 10).await.unwrap_err(),
        FetchError::Server { status: 500 }
    );
    fake.fail_next(Fail::Status(404));
    assert!(matches!(
        s.poll_logs(a, z, None, 10).await.unwrap_err(),
        FetchError::Rejected { status: 404, .. }
    ));
    fake.fail_next(Fail::Status(403));
    assert!(matches!(
        s.poll_logs(a, z, None, 10).await.unwrap_err(),
        FetchError::Auth { status: 403, .. }
    ));
    fake.fail_next(Fail::Garbage);
    assert!(matches!(
        s.poll_logs(a, z, None, 10).await.unwrap_err(),
        FetchError::Malformed(_)
    ));
    fake.fail_next(Fail::WrongShape);
    assert!(matches!(
        s.poll_logs(a, z, None, 10).await.unwrap_err(),
        FetchError::Malformed(_)
    ));
    fake.fail_next(Fail::WrongShape);
    assert!(matches!(
        s.list_suppressions(None, None, 10).await.unwrap_err(),
        FetchError::Malformed(_)
    ));
}

#[tokio::test]
async fn an_empty_window_is_not_an_error() {
    let (_fake, s) = source().await;
    let (a, z) = window();
    let page = s.poll_logs(a, z, None, 10).await.unwrap();
    assert!(page.events.is_empty() && page.next.is_none());
}

#[tokio::test]
async fn check_counts_what_it_can_see_and_a_failure_on_either_side_fails_it() {
    let (fake, s) = source().await;
    let t = Utc::now() - Dur::minutes(10);
    fake.set_logs(vec![complaint("c1", t, "a@x.test", "<m@d.test>")]);
    fake.set_list(vec![list_entry("l@x.test", "MANUAL", t)]);
    let c = s.check().await.unwrap();
    assert_eq!((c.log_records, c.list_entries), (1, 1));
    fake.fail_next(Fail::Status(401));
    assert!(s.check().await.is_err());
}

#[tokio::test]
async fn configuration_is_checked_before_any_request() {
    let fake = FakeOci::start().await;
    let mut c = cfg(&fake);
    c.endpoint = Some("ftp://x".into());
    assert!(matches!(
        OciSource::new(c, KEY_PEM),
        Err(FetchError::Config(_))
    ));
    let mut c = cfg(&fake);
    c.endpoint = None;
    c.region = "us-ashburn-1/../evil".into();
    assert!(matches!(
        OciSource::new(c, KEY_PEM),
        Err(FetchError::Config(_))
    ));
}
