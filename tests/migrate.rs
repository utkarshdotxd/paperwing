// SPDX-License-Identifier: AGPL-3.0-only

//! The migration writer (`migrate::apply`), driven with hand-built source rows. The two readers
//! are checked against real databases by hand; what must never regress is here: nothing
//! unsubscribed is revived, nothing erased comes back, every membership has its consent row, and
//! a second run changes nothing.

mod common;

use chrono::{DateTime, TimeZone, Utc};
use common::{PW, create_user, create_workspace};
use paperwing::{
    config::SecretKey,
    crypto::{secrets::Secrets, suppression_hmac},
    migrate::{
        BanKind, SrcAutoresponder, SrcBan, SrcContact, SrcField, SrcList, SrcMember, SrcTemplate,
        Status, apply::Applier,
    },
};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

fn secrets() -> Secrets {
    Secrets::new(&SecretKey([7u8; 32]))
}

fn at(y: i32, m: u32, d: u32) -> Option<DateTime<Utc>> {
    Utc.with_ymd_and_hms(y, m, d, 12, 0, 0).single()
}

fn member(list: &str, status: Status) -> SrcMember {
    SrcMember {
        list_key: format!("test:{list}"),
        status,
        requested_at: at(2019, 1, 1),
        requested_ip: Some("203.0.113.9".into()),
        confirmed_at: (status != Status::Pending)
            .then(|| at(2019, 1, 2))
            .flatten(),
        confirmed_ip: Some("203.0.113.10".into()),
        subscribed_at: at(2019, 1, 1),
        unsubscribed_at: (status == Status::Unsubscribed)
            .then(|| at(2020, 5, 5))
            .flatten(),
        unsubscribed_ip: Some("198.51.100.4".into()),
        ever_confirmed: status != Status::Pending,
    }
}

fn contact(email: &str, members: Vec<SrcMember>) -> SrcContact {
    SrcContact {
        email: email.into(),
        first_name: "Ann".into(),
        last_name: String::new(),
        attributes: Map::from_iter([("company".to_owned(), json!("Acme"))]),
        members,
        hard_bounced_at: None,
        complained_at: None,
    }
}

async fn setup(pool: &PgPool) -> Uuid {
    let owner = create_user(pool, "owner@example.com", PW, false).await;
    create_workspace(pool, owner, "acme").await
}

async fn applier(pool: &PgPool, dry: bool) -> Applier {
    Applier::new(pool.clone(), "acme", secrets(), "import:test", dry)
        .await
        .unwrap()
}

fn lists() -> Vec<SrcList> {
    ["1", "2"]
        .iter()
        .map(|id| SrcList {
            key: format!("test:{id}"),
            name: format!("List {id}"),
            created_at: at(2018, 1, 1),
        })
        .collect()
}

fn people() -> Vec<SrcContact> {
    let mut bounced = contact("bounced@ex.test", vec![member("1", Status::Subscribed)]);
    bounced.hard_bounced_at = at(2021, 2, 2);
    let mut angry = contact("angry@ex.test", vec![member("1", Status::Subscribed)]);
    angry.complained_at = at(2021, 3, 3);
    vec![
        // On both lists, as Interspire stores it: two rows, one person.
        contact("Both@Ex.test", vec![member("1", Status::Subscribed)]),
        contact("both@ex.test", vec![member("2", Status::Subscribed)]),
        contact("left@ex.test", vec![member("1", Status::Unsubscribed)]),
        contact("never@ex.test", vec![member("1", Status::Pending)]),
        contact("erased@ex.test", vec![member("1", Status::Subscribed)]),
        contact("not an address", vec![member("1", Status::Subscribed)]),
        bounced,
        angry,
    ]
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn erase_tombstone(pool: &PgPool, ws: Uuid, email: &str) {
    let hmac = suppression_hmac(&secrets(), email).to_vec();
    sqlx::query(
        "insert into suppressions (id, workspace_id, scope, email_hmac, reason, source) \
         values ($1, $2, 'address', $3, 'gdpr_erasure', 'test')",
    )
    .bind(Uuid::now_v7())
    .bind(ws)
    .bind(hmac)
    .execute(pool)
    .await
    .unwrap();
}

async fn run(pool: &PgPool, dry: bool) -> paperwing::migrate::Report {
    let mut a = applier(pool, dry).await;
    a.lists(lists()).await.unwrap();
    a.fields(vec![SrcField {
        key: "company".into(),
        label: "Company".into(),
    }])
    .await
    .unwrap();
    a.bans(vec![
        SrcBan {
            kind: BanKind::Address,
            value: "Banned@Ex.test".into(),
            at: at(2020, 1, 1),
            note: "banned".into(),
        },
        SrcBan {
            kind: BanKind::Domain,
            value: "spam.test".into(),
            at: None,
            note: "banned".into(),
        },
    ])
    .await
    .unwrap();
    a.contacts(people()).await.unwrap();
    a.finish().await.unwrap()
}

#[sqlx::test]
async fn a_migration_keeps_every_opt_out_and_every_consent_fact(pool: PgPool) {
    let ws = setup(&pool).await;
    erase_tombstone(&pool, ws, "erased@ex.test").await;
    let report = run(&pool, false).await;

    // 6 real people: both, left, never, bounced, angry (erased and invalid are not written).
    assert_eq!(count(&pool, "select count(*) from contacts").await, 5);
    assert_eq!(report.contacts_created, 5);
    assert_eq!(report.invalid_addresses, 1);
    assert_eq!(report.erased_skipped, 1);
    assert_eq!(
        count(
            &pool,
            "select count(*) from contacts where email = 'erased@ex.test'"
        )
        .await,
        0,
        "an erased address is never recreated"
    );

    // The two rows for one person are one contact on two lists, name and attribute kept.
    assert_eq!(
        count(
            &pool,
            "select count(*) from list_memberships m join contacts c on c.id = m.contact_id \
             where c.email = 'both@ex.test' and m.status = 'subscribed'"
        )
        .await,
        2
    );
    let attrs: Value =
        sqlx::query_scalar("select attributes from contacts where email = 'both@ex.test'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(attrs, json!({"company": "Acme"}));

    // The unsubscribe is a membership, a per-list suppression and a consent row.
    assert_eq!(
        count(
            &pool,
            "select count(*) from list_memberships m join contacts c on c.id = m.contact_id \
             where c.email = 'left@ex.test' and m.status = 'unsubscribed' \
               and m.unsubscribed_at = '2020-05-05 12:00:00+00'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &pool,
            "select count(*) from suppressions where scope = 'list' and email = 'left@ex.test' \
               and reason = 'unsubscribed_list' and list_name = 'List 1'"
        )
        .await,
        1
    );
    // A person who never confirmed is pending, not mailable.
    assert_eq!(
        count(
            &pool,
            "select count(*) from list_memberships m join contacts c on c.id = m.contact_id \
             where c.email = 'never@ex.test' and m.status = 'pending' and m.subscribed_at is null"
        )
        .await,
        1
    );
    // Bounces, complaints and bans are suppressions, one each.
    for (reason, email) in [
        ("bounced", "bounced@ex.test"),
        ("complained", "angry@ex.test"),
        ("manual", "banned@ex.test"),
    ] {
        assert_eq!(
            count(
                &pool,
                &format!("select count(*) from suppressions where reason = '{reason}' and email = '{email}'")
            )
            .await,
            1,
            "{reason}"
        );
    }
    assert_eq!(
        count(
            &pool,
            "select count(*) from suppressions where scope = 'domain' and domain = 'spam.test'"
        )
        .await,
        1
    );
    for email in [
        "bounced@ex.test",
        "angry@ex.test",
        "left@ex.test",
        "never@ex.test",
    ] {
        assert_eq!(
            count(
                &pool,
                &format!("select count(*) from mailable_list_members m join contacts c on c.id = m.contact_id where c.email = '{email}'")
            )
            .await,
            0,
            "{email} must not be mailable"
        );
    }

    // Every membership has consent rows, with the old system's dates and addresses.
    assert_eq!(
        count(
            &pool,
            "select count(*) from list_memberships m where not exists \
             (select 1 from consent_log c where c.contact_id = m.contact_id and c.list_id = m.list_id)"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &pool,
            "select count(*) from consent_log where action = 'confirmed' \
               and created_at = '2019-01-02 12:00:00+00' and host(ip) = '203.0.113.10' and source = 'import'"
        )
        .await,
        5,
        "both's two memberships, bounced, angry, and left, who confirmed before leaving"
    );
    assert_eq!(
        count(&pool, "select count(*) from consent_log where action = 'unsubscribed' and host(ip) = '198.51.100.4'").await,
        1
    );
    assert_eq!(
        count(
            &pool,
            "select count(*) from consent_log where action = 'requested'"
        )
        .await,
        6,
        "everyone asked first: the pending one and the five who then confirmed"
    );
}

#[sqlx::test]
async fn a_second_run_adds_nothing_and_never_revives_an_unsubscribe(pool: PgPool) {
    let ws = setup(&pool).await;
    erase_tombstone(&pool, ws, "erased@ex.test").await;
    run(&pool, false).await;
    let before = (
        count(&pool, "select count(*) from contacts").await,
        count(&pool, "select count(*) from list_memberships").await,
        count(&pool, "select count(*) from suppressions").await,
        count(&pool, "select count(*) from consent_log").await,
    );

    // The same file again, plus: the unsubscribed person now says subscribed in the source, and a
    // subscribed one has unsubscribed since.
    let mut a = applier(&pool, false).await;
    a.lists(lists()).await.unwrap();
    a.contacts(vec![
        contact("left@ex.test", vec![member("1", Status::Subscribed)]),
        contact("both@ex.test", vec![member("1", Status::Unsubscribed)]),
    ])
    .await
    .unwrap();
    let r = a.finish().await.unwrap();
    assert_eq!(r.contacts_created, 0);
    assert_eq!(r.memberships_added, 0);
    assert_eq!(r.unsubscribes_carried, 1, "the new unsubscribe is carried");

    let status = |email: &'static str, list: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "select m.status from list_memberships m join contacts c on c.id = m.contact_id \
                 join lists l on l.id = m.list_id where c.email = $1 and l.name = $2",
            )
            .bind(email)
            .bind(list)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(status("left@ex.test", "List 1").await, "unsubscribed");
    assert_eq!(status("both@ex.test", "List 1").await, "unsubscribed");
    assert_eq!(status("both@ex.test", "List 2").await, "subscribed");
    let after = (
        count(&pool, "select count(*) from contacts").await,
        count(&pool, "select count(*) from list_memberships").await,
        count(&pool, "select count(*) from suppressions").await,
        count(&pool, "select count(*) from consent_log").await,
    );
    assert_eq!(after.0, before.0);
    assert_eq!(after.1, before.1);
    assert_eq!(
        after.2,
        before.2 + 1,
        "one more list suppression, for the new unsubscribe"
    );
    assert_eq!(after.3, before.3 + 1, "one more consent row");
}

#[sqlx::test]
async fn a_dry_run_reports_the_counts_and_writes_nothing(pool: PgPool) {
    let ws = setup(&pool).await;
    erase_tombstone(&pool, ws, "erased@ex.test").await;
    let report = run(&pool, true).await;
    assert!(report.dry_run);
    assert_eq!(report.contacts_created, 5);
    assert_eq!(report.lists_created, 2);
    assert_eq!(count(&pool, "select count(*) from contacts").await, 0);
    assert_eq!(count(&pool, "select count(*) from lists").await, 0);
    assert_eq!(count(&pool, "select count(*) from consent_log").await, 0);
    assert_eq!(
        count(
            &pool,
            "select count(*) from suppressions where reason <> 'gdpr_erasure'"
        )
        .await,
        0
    );
}

#[sqlx::test]
async fn templates_get_their_tags_rewritten_and_failures_are_reported(pool: PgPool) {
    setup(&pool).await;
    let mut a = applier(&pool, false).await;
    a.fields(vec![SrcField {
        key: "company".into(),
        label: "Company".into(),
    }])
    .await
    .unwrap();
    a.templates(
        vec![
            SrcTemplate {
                name: "Welcome".into(),
                html:
                    "<html><body><p>Hi %%FirstName%% of %%Company%%, %%listname%%</p></body></html>"
                        .into(),
            },
            SrcTemplate {
                name: "Welcome".into(),
                html: "<p>a second one with the same name is left alone</p>".into(),
            },
        ],
        vec![("Company".into(), "company".into())],
    )
    .await
    .unwrap();
    let r = a.finish().await.unwrap();
    assert_eq!(r.templates_created, 1);
    assert!(r.unmapped.iter().any(|n| n.why.contains("listname")));
    let source: String = sqlx::query_scalar("select source from templates where name = 'Welcome'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(source.contains("{{ first_name }}") && source.contains("{{ company }}"));
}

#[sqlx::test]
async fn an_autoresponder_becomes_a_draft_flow_that_sends_nothing(pool: PgPool) {
    setup(&pool).await;
    let mut a = applier(&pool, false).await;
    a.lists(lists()).await.unwrap();
    let auto = |name: &str, hours: i64| SrcAutoresponder {
        name: name.into(),
        list_key: "test:1".into(),
        subject: "Welcome %%FirstName%%".into(),
        html: "<html><body><p>hi</p></body></html>".into(),
        hours_after: hours,
        active: true,
        from_name: "Acme".into(),
        from_email: "hello@acme.test".into(),
        reply_to: String::new(),
        has_conditions: false,
    };
    a.autoresponders(
        vec![auto("Day 2", 48), auto("Hour 5", 5), auto("Now", 0)],
        vec![],
    )
    .await
    .unwrap();
    let r = a.finish().await.unwrap();
    assert_eq!(r.flows_created, 3);
    let (status, from, steps, trigger): (String, Option<String>, Value, Value) = sqlx::query_as(
        "select status, from_local_part, steps, trigger from flows where name = 'Autoresponder: Day 2'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "draft");
    assert_eq!(from.as_deref(), Some("hello"));
    assert_eq!(trigger["kind"], "list_joined");
    assert_eq!(
        steps[0]["wait"],
        json!({"kind": "duration", "amount": 2, "unit": "days"})
    );
    assert_eq!(steps[1]["subject"], "Welcome {{ first_name }}");
    let hours: Value = sqlx::query_scalar(
        "select steps->0->'wait' from flows where name = 'Autoresponder: Hour 5'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        hours,
        json!({"kind": "duration", "amount": 5, "unit": "hours"})
    );
    let nowait: i32 = sqlx::query_scalar(
        "select jsonb_array_length(steps) from flows where name = 'Autoresponder: Now'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(nowait, 1, "no wait step when it was sent at once");
}

#[sqlx::test]
async fn a_person_who_only_asked_is_never_logged_as_subscribed(pool: PgPool) {
    setup(&pool).await;
    let mut a = applier(&pool, false).await;
    a.lists(lists()).await.unwrap();
    let mut asked_then_left = member("1", Status::Unsubscribed);
    asked_then_left.ever_confirmed = false;
    asked_then_left.confirmed_at = None;
    a.contacts(vec![contact("shy@ex.test", vec![asked_then_left])])
        .await
        .unwrap();
    a.finish().await.unwrap();
    let actions: Vec<String> =
        sqlx::query_scalar("select action from consent_log order by created_at, action")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(actions, ["requested", "unsubscribed"]);
    assert_eq!(
        count(
            &pool,
            "select count(*) from list_memberships where subscribed_at is not null"
        )
        .await,
        0,
        "there was never a subscription to date"
    );
}

#[sqlx::test]
async fn a_live_list_refusal_beats_a_source_that_says_subscribed(pool: PgPool) {
    let ws = setup(&pool).await;
    let mut a = applier(&pool, false).await;
    a.lists(lists()).await.unwrap();
    a.contacts(vec![contact(
        "back@ex.test",
        vec![member("1", Status::Unsubscribed)],
    )])
    .await
    .unwrap();
    a.finish().await.unwrap();
    // The operator deletes the contact; the per-list suppression stays, as designed.
    sqlx::query("delete from contacts where workspace_id = $1 and email = 'back@ex.test'")
        .bind(ws)
        .execute(&pool)
        .await
        .unwrap();
    let mut a = applier(&pool, false).await;
    a.lists(lists()).await.unwrap();
    a.contacts(vec![contact(
        "back@ex.test",
        vec![member("1", Status::Subscribed)],
    )])
    .await
    .unwrap();
    a.finish().await.unwrap();
    assert_eq!(
        count(
            &pool,
            "select count(*) from list_memberships where status <> 'unsubscribed'"
        )
        .await,
        0,
        "no subscribed membership may be written over a live refusal"
    );
}
