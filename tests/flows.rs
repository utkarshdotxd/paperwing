// SPDX-License-Identifier: AGPL-3.0-only

//! M4: automation flows. The API (drafts, publishing, the state changes) and the engine (who a
//! trigger lets in, how a run moves, and what a version, a pause and an archive do to it).

mod common;

use axum::http::StatusCode;
use common::{PW, TestApp, add_member, create_user, create_workspace};
use paperwing::{flows::engine, workspaces::roles::Role};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

struct Fx {
    pool: PgPool,
    admin: TestApp,
    viewer: TestApp,
    ws: Uuid,
    domain: Uuid,
    template: Uuid,
    list: Uuid,
}

fn id_of(r: &axum_test::TestResponse) -> Uuid {
    r.json::<Value>()["id"].as_str().unwrap().parse().unwrap()
}

async fn fx(pool: &PgPool) -> Fx {
    let owner = create_user(pool, "owner@example.com", PW, false).await;
    let ws = create_workspace(pool, owner, "acme").await;
    let login = async |email: &str, role: Role| {
        let user = create_user(pool, email, PW, false).await;
        add_member(pool, ws, user, role).await;
        let mut app = TestApp::new(pool.clone()).await;
        app.login(email, PW).await;
        app
    };
    let admin = login("admin@example.com", Role::Admin).await;
    let viewer = login("viewer@example.com", Role::Viewer).await;
    admin
        .put(&format!("/api/v1/workspaces/{ws}/brand-kit"))
        .json(&json!({"logo_url": null, "palette": {}, "font_stack": null,
                      "footer": {"address": "1 Main St, Springfield"}}))
        .await
        .assert_status_ok();
    let r = admin
        .post(&format!("/api/v1/workspaces/{ws}/sending-domains"))
        .json(&json!({"domain": "mail.example.com", "signing": "relay"}))
        .await;
    r.assert_status(StatusCode::CREATED);
    let domain = id_of(&r);
    sqlx::query("update sending_domains set checks = $2 where id = $1")
        .bind(domain)
        .bind(
            json!({"spf": {"status": "pass"}, "dkim": {"status": "pass"},
                     "dmarc": {"status": "pass"}, "return_path": {"status": "pass"}}),
        )
        .execute(pool)
        .await
        .unwrap();
    let r = admin
        .post(&format!("/api/v1/workspaces/{ws}/templates"))
        .json(
            &json!({"name": "welcome", "kind": "blocks", "tree": {"blocks": [
            {"type": "Text", "runs": [{"type": "Tag", "source": "{{ first_name }}"}]}]}}),
        )
        .await;
    r.assert_status(StatusCode::CREATED);
    let template = id_of(&r);
    let r = admin
        .post(&format!("/api/v1/workspaces/{ws}/lists"))
        .json(&json!({"name": "news", "double_optin": false}))
        .await;
    r.assert_status(StatusCode::CREATED);
    let list = id_of(&r);
    Fx {
        pool: pool.clone(),
        admin,
        viewer,
        ws,
        domain,
        template,
        list,
    }
}

impl Fx {
    fn url(&self, tail: &str) -> String {
        format!("/api/v1/workspaces/{}/{tail}", self.ws)
    }

    async fn tag(&self, name: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("insert into tags (id, workspace_id, name) values ($1, $2, $3)")
            .bind(id)
            .bind(self.ws)
            .bind(name)
            .execute(&self.pool)
            .await
            .unwrap();
        id
    }

    /// A contact subscribed to `list` now.
    async fn member(&self, email: &str, list: Uuid) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "insert into contacts (id, workspace_id, email, first_name) values ($1, $2, $3, 'Ann')",
        )
        .bind(id)
        .bind(self.ws)
        .bind(email)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into list_memberships (workspace_id, contact_id, list_id, status, subscribed_at)
             values ($1, $2, $3, 'subscribed', now())",
        )
        .bind(self.ws)
        .bind(id)
        .bind(list)
        .execute(&self.pool)
        .await
        .unwrap();
        id
    }

    /// The draft body for a flow on `self.list`.
    fn body(&self, name: &str, trigger: Value, reentry: Value, steps: Value) -> Value {
        json!({
            "name": name, "list_id": self.list, "sending_domain_id": self.domain,
            "from_local_part": "news", "from_name": "Acme", "reply_to": null,
            "trigger": trigger, "reentry": reentry, "steps": steps,
        })
    }

    async fn draft(&self, body: Value) -> Uuid {
        let r = self
            .admin
            .post(&self.url("flows"))
            .json(&json!({"name": body["name"]}))
            .await;
        r.assert_status(StatusCode::CREATED);
        let id = id_of(&r);
        self.admin
            .put(&self.url(&format!("flows/{id}")))
            .json(&body)
            .await
            .assert_status_ok();
        id
    }

    /// A published flow.
    async fn flow(&self, name: &str, trigger: Value, reentry: Value, steps: Value) -> Uuid {
        let id = self.draft(self.body(name, trigger, reentry, steps)).await;
        self.admin
            .post(&self.url(&format!("flows/{id}/publish")))
            .await
            .assert_status_ok();
        id
    }

    /// Looks at the past: a flow's watch begins a minute ahead, so for a test that starts it now,
    /// whatever it looks for already happened.
    async fn watching(&self, flow: Uuid) {
        sqlx::query("update flows set scan_cursor = now() - interval '5 minutes' where id = $1")
            .bind(flow)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn runs(&self, flow: Uuid) -> Vec<(Uuid, String, Option<String>, i32)> {
        sqlx::query_as(
            "select contact_id, state, step_id, entry_no from flow_runs where flow_id = $1
              order by started_at, id",
        )
        .bind(flow)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn due(&self, flow: Uuid) {
        sqlx::query(
            "update flow_runs set next_run_at = now() where flow_id = $1 and state = 'active'",
        )
        .bind(flow)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn has_tag(&self, contact: Uuid, tag: Uuid) -> bool {
        sqlx::query_scalar(
            "select exists (select 1 from contact_tags where contact_id = $1 and tag_id = $2)",
        )
        .bind(contact)
        .bind(tag)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn messages(&self, flow: Uuid) -> Vec<(Uuid, Uuid, String)> {
        sqlx::query_as(
            "select m.campaign_id, m.contact_id, m.status from messages m
               join campaigns c on c.id = m.campaign_id where c.flow_id = $1 order by m.created_at, m.id",
        )
        .bind(flow)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }
}

fn joined(list: Uuid) -> Value {
    json!({"kind": "list_joined", "list_id": list})
}
fn once() -> Value {
    json!({"policy": "once"})
}
fn add_tag(id: &str, tag: Uuid) -> Value {
    json!({"type": "add_tag", "id": id, "tag_id": tag})
}
fn wait_hours(id: &str, n: u32) -> Value {
    json!({"type": "wait", "id": id, "wait": {"kind": "duration", "amount": n, "unit": "hours"}})
}
fn email(id: &str, template: Uuid) -> Value {
    json!({"type": "send_email", "id": id, "subject": "Hi {{ first_name }}",
           "template_id": template, "from_name": null})
}

#[sqlx::test]
async fn a_draft_is_kept_incomplete_and_publishing_names_every_step_that_is_wrong(pool: PgPool) {
    let f = fx(&pool).await;
    let tag = f.tag("vip").await;
    let id = f
        .draft(f.body("Welcome", json!(null), once(), json!([add_tag("t", tag)])))
        .await;
    // No trigger yet: a draft keeps what it has, a publish says what is missing.
    let r = f.admin.post(&f.url(&format!("flows/{id}/publish"))).await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.text().contains("trigger"));
    f.viewer
        .post(&f.url(&format!("flows/{id}/publish")))
        .await
        .assert_status(StatusCode::FORBIDDEN);

    // Duplicate ids cannot even be saved.
    f.admin
        .put(&f.url(&format!("flows/{id}")))
        .json(&f.body(
            "Welcome",
            joined(f.list),
            once(),
            json!([add_tag("t", tag), add_tag("t", tag)]),
        ))
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);

    // A template that is gone, a tag that is gone and a branch that looks back each name their step.
    let steps = json!([
        email("mail", Uuid::now_v7()),
        add_tag("gone", Uuid::now_v7()),
        {"type": "branch", "id": "b", "condition": {"kind": "opened_email", "step_id": "later"},
         "yes": [], "no": []},
        email("later", f.template),
    ]);
    f.admin
        .put(&f.url(&format!("flows/{id}")))
        .json(&f.body("Welcome", joined(f.list), once(), steps))
        .await
        .assert_status_ok();
    let r = f.admin.post(&f.url(&format!("flows/{id}/publish"))).await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    let text = r.text();
    assert!(text.contains("steps[b]"), "{text}");
    // Shape is judged before the database is read; with the branch fixed, the tag is named.
    let steps = json!([email("mail", f.template), add_tag("gone", Uuid::now_v7())]);
    f.admin
        .put(&f.url(&format!("flows/{id}")))
        .json(&f.body("Welcome", joined(f.list), once(), steps))
        .await
        .assert_status_ok();
    let r = f.admin.post(&f.url(&format!("flows/{id}/publish"))).await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.text().contains("steps[gone]"), "{}", r.text());
    // A refused publish leaves no hidden campaign behind, and nothing live.
    let left: i64 = sqlx::query_scalar("select count(*) from campaigns where flow_id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 0);

    // The missing template is only found by compiling, once the rest is right.
    let steps = json!([email("mail", Uuid::now_v7())]);
    f.admin
        .put(&f.url(&format!("flows/{id}")))
        .json(&f.body("Welcome", joined(f.list), once(), steps))
        .await
        .assert_status_ok();
    let r = f.admin.post(&f.url(&format!("flows/{id}/publish"))).await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.text().contains("steps[mail]"));
    let left: i64 = sqlx::query_scalar("select count(*) from campaigns where flow_id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 0, "the draft campaign made to compile it is dropped");
}

#[sqlx::test]
async fn publishing_makes_a_version_and_the_draft_can_change_after(pool: PgPool) {
    let f = fx(&pool).await;
    let tag = f.tag("vip").await;
    let id = f
        .flow(
            "Welcome",
            joined(f.list),
            once(),
            json!([add_tag("t", tag), email("m", f.template)]),
        )
        .await;
    let flow: Value = f.admin.get(&f.url(&format!("flows/{id}"))).await.json();
    assert_eq!(flow["status"], "live");
    assert_eq!(flow["published_version"], 1);
    assert_eq!(flow["changed_since_publish"], false);

    f.admin
        .put(&f.url(&format!("flows/{id}")))
        .json(&f.body(
            "Welcome",
            joined(f.list),
            once(),
            json!([add_tag("t", tag)]),
        ))
        .await
        .assert_status_ok();
    let flow: Value = f.admin.get(&f.url(&format!("flows/{id}"))).await.json();
    assert_eq!(flow["changed_since_publish"], true);
    assert_eq!(flow["status"], "live");

    f.admin
        .post(&f.url(&format!("flows/{id}/publish")))
        .await
        .assert_status_ok();
    let versions: Value = f
        .viewer
        .get(&f.url(&format!("flows/{id}/versions")))
        .await
        .json();
    assert_eq!(versions.as_array().unwrap().len(), 2);
    assert_eq!(versions[0]["version"], 2);

    // A published flow is archived, never deleted; a draft that never ran can be.
    f.admin
        .delete(&f.url(&format!("flows/{id}")))
        .await
        .assert_status(StatusCode::CONFLICT);
    let other = f
        .draft(f.body("Other", json!(null), once(), json!([])))
        .await;
    f.admin
        .delete(&f.url(&format!("flows/{other}")))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    // Same name twice.
    f.admin
        .post(&f.url("flows"))
        .json(&json!({"name": "Welcome"}))
        .await
        .assert_status(StatusCode::CONFLICT);
    // Hidden from the campaign list, which holds broadcasts.
    let list: Value = f.viewer.get(&f.url("campaigns")).await.json();
    assert_eq!(list["items"].as_array().map_or(0, Vec::len), 0);
}

#[sqlx::test]
async fn a_member_who_joins_after_the_publish_enters_once_and_is_carried_through_the_steps(
    pool: PgPool,
) {
    let f = fx(&pool).await;
    let early = f.member("early@example.com", f.list).await;
    let tag = f.tag("welcomed").await;
    let id = f
        .flow(
            "Welcome",
            joined(f.list),
            once(),
            json!([
                add_tag("t", tag),
                wait_hours("w", 1),
                email("m", f.template)
            ]),
        )
        .await;
    f.watching(id).await;
    // Whoever joined before the publish was never in it.
    sqlx::query("update list_memberships set subscribed_at = now() - interval '1 hour' where contact_id = $1")
        .bind(early)
        .execute(&pool)
        .await
        .unwrap();
    let late = f.member("late@example.com", f.list).await;

    let (began, _) = engine::pass(&pool).await.unwrap();
    assert_eq!(began, 1);
    let runs = f.runs(id).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].0, late);

    // The tag was added and the run waits for the hour: nothing is sent yet.
    assert!(f.has_tag(late, tag).await);
    let waiting: (Option<String>, bool) = sqlx::query_as(
        "select step_id, next_run_at > now() + interval '50 minutes' from flow_runs where flow_id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(waiting, (Some("m".to_owned()), true));
    assert!(f.messages(id).await.is_empty());
    assert_eq!(engine::run_due(&pool).await.unwrap(), 0);

    // The hour passes: the email is queued on the flow's hidden campaign, and the run is done.
    f.due(id).await;
    assert_eq!(engine::run_due(&pool).await.unwrap(), 1);
    let messages = f.messages(id).await;
    assert_eq!(messages.len(), 1);
    assert_eq!((messages[0].1, messages[0].2.as_str()), (late, "queued"));
    assert_eq!(f.runs(id).await[0].1, "completed");

    // Seen again, the same event lets nobody in twice.
    let (began, _) = engine::pass(&pool).await.unwrap();
    assert_eq!(began, 0);
    sqlx::query("update flows set scan_cursor = now() - interval '5 minutes' where id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(engine::scan(&pool).await.unwrap(), 0);
    assert_eq!(f.runs(id).await.len(), 1);
}

#[sqlx::test]
async fn a_branch_follows_the_condition_and_runs_on_to_what_comes_after_it(pool: PgPool) {
    let f = fx(&pool).await;
    let vip = f.tag("vip").await;
    let yes = f.tag("saw-vip").await;
    let no = f.tag("saw-regular").await;
    let after = f.tag("after").await;
    let id = f
        .flow(
            "Branching",
            joined(f.list),
            once(),
            json!([
                {"type": "branch", "id": "b", "condition": {"kind": "has_tag", "tag_id": vip},
                 "yes": [add_tag("y", yes)], "no": [add_tag("n", no)]},
                add_tag("z", after),
            ]),
        )
        .await;
    f.watching(id).await;
    let a = f.member("a@example.com", f.list).await;
    let b = f.member("b@example.com", f.list).await;
    sqlx::query("insert into contact_tags (workspace_id, contact_id, tag_id) values ($1, $2, $3)")
        .bind(f.ws)
        .bind(a)
        .bind(vip)
        .execute(&pool)
        .await
        .unwrap();
    engine::pass(&pool).await.unwrap();
    assert!(f.has_tag(a, yes).await && !f.has_tag(a, no).await);
    assert!(f.has_tag(b, no).await && !f.has_tag(b, yes).await);
    assert!(f.has_tag(a, after).await && f.has_tag(b, after).await);
    assert!(f.runs(id).await.iter().all(|r| r.1 == "completed"));
}

#[sqlx::test]
async fn re_entry_follows_its_policy_and_a_second_entry_sends_from_its_own_copy_of_the_email(
    pool: PgPool,
) {
    let f = fx(&pool).await;
    let tag = f.tag("t").await;
    let contact = f.member("a@example.com", f.list).await;
    let once_flow = f
        .flow(
            "Once",
            json!({"kind": "api_event", "name": "signed-up"}),
            once(),
            json!([add_tag("t", tag)]),
        )
        .await;
    let always = f
        .flow(
            "Always",
            json!({"kind": "api_event", "name": "bought"}),
            json!({"policy": "always"}),
            json!([email("m", f.template)]),
        )
        .await;
    for flow in [once_flow, always] {
        f.watching(flow).await;
    }

    f.viewer
        .post(&f.url("flow-events"))
        .json(&json!({"name": "bought", "contact_id": contact}))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    f.admin
        .post(&f.url("flow-events"))
        .json(&json!({"name": "Bad Name", "contact_id": contact}))
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    f.admin
        .post(&f.url("flow-events"))
        .json(&json!({"name": "bought", "email": "nobody@example.com"}))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    for name in ["signed-up", "bought"] {
        f.admin
            .post(&f.url("flow-events"))
            .json(&json!({"name": name, "email": "A@Example.com"}))
            .await
            .assert_status(StatusCode::ACCEPTED);
    }
    engine::pass(&pool).await.unwrap();
    assert_eq!(f.runs(once_flow).await.len(), 1);
    assert_eq!(f.runs(always).await.len(), 1);

    // The same again: `once` never lets the contact back in, `always` does when no run is active.
    for name in ["signed-up", "bought"] {
        f.admin
            .post(&f.url("flow-events"))
            .json(&json!({"name": name, "contact_id": contact}))
            .await
            .assert_status(StatusCode::ACCEPTED);
    }
    engine::pass(&pool).await.unwrap();
    assert_eq!(f.runs(once_flow).await.len(), 1);
    let runs = f.runs(always).await;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].3, 2, "the second entry");
    let campaigns: Vec<(Uuid,)> = sqlx::query_as(
        "select distinct campaign_id from messages m join campaigns c on c.id = m.campaign_id
          where c.flow_id = $1",
    )
    .bind(always)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        campaigns.len(),
        2,
        "one hidden campaign per entry, the contact being unique in each"
    );
    let frozen_same: bool = sqlx::query_scalar(
        "select count(distinct frozen::text) = 1 from campaigns where flow_id = $1",
    )
    .bind(always)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(frozen_same, "the copy is the email as it was frozen");
}

#[sqlx::test]
async fn a_paused_flow_stands_still_and_a_resumed_one_does_not_go_back_for_what_it_missed(
    pool: PgPool,
) {
    let f = fx(&pool).await;
    let tag = f.tag("t").await;
    let id = f
        .flow(
            "Slow",
            joined(f.list),
            once(),
            json!([
                wait_hours("w", 1),
                add_tag("t", tag),
                email("m", f.template)
            ]),
        )
        .await;
    f.watching(id).await;
    let a = f.member("a@example.com", f.list).await;
    engine::pass(&pool).await.unwrap();
    let never_run = f
        .draft(f.body("Draft", joined(f.list), once(), json!([])))
        .await;
    f.admin
        .post(&f.url(&format!("flows/{never_run}/resume")))
        .await
        .assert_status(StatusCode::CONFLICT);
    f.viewer
        .post(&f.url(&format!("flows/{id}/pause")))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    f.admin
        .post(&f.url(&format!("flows/{id}/pause")))
        .await
        .assert_status_ok();

    f.due(id).await;
    let missed = f.member("missed@example.com", f.list).await;
    let (began, moved) = engine::pass(&pool).await.unwrap();
    assert_eq!((began, moved), (0, 0));
    assert!(!f.has_tag(a, tag).await);

    f.admin
        .post(&f.url(&format!("flows/{id}/resume")))
        .await
        .assert_status_ok();
    let (began, moved) = engine::pass(&pool).await.unwrap();
    assert_eq!(
        (began, moved),
        (0, 1),
        "the waiting run moves; nobody new is let in"
    );
    assert!(f.has_tag(a, tag).await);
    assert!(!f.runs(id).await.iter().any(|r| r.0 == missed));
    let paused: i64 = sqlx::query_scalar(
        "select count(*) from campaigns where flow_id = $1 and state = 'sending'",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(paused, 1, "its campaign went back to sending");
}

#[sqlx::test]
async fn archiving_ends_every_active_run_and_cancels_the_emails(pool: PgPool) {
    let f = fx(&pool).await;
    let id = f
        .flow(
            "Slow",
            joined(f.list),
            once(),
            json!([wait_hours("w", 24), email("m", f.template)]),
        )
        .await;
    f.watching(id).await;
    f.member("a@example.com", f.list).await;
    engine::pass(&pool).await.unwrap();
    assert_eq!(f.runs(id).await[0].1, "active");
    f.admin
        .post(&f.url(&format!("flows/{id}/archive")))
        .await
        .assert_status_ok();
    assert_eq!(f.runs(id).await[0].1, "exited");
    let states: Vec<String> = sqlx::query_scalar("select state from campaigns where flow_id = $1")
        .bind(id)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(states, vec!["cancelled"]);
    f.admin
        .post(&f.url(&format!("flows/{id}/archive")))
        .await
        .assert_status(StatusCode::CONFLICT);
    f.admin
        .post(&f.url(&format!("flows/{id}/publish")))
        .await
        .assert_status(StatusCode::CONFLICT);
    f.admin
        .put(&f.url(&format!("flows/{id}")))
        .json(&f.body("Slow", joined(f.list), once(), json!([])))
        .await
        .assert_status(StatusCode::CONFLICT);
    // Nothing enters an archived flow.
    f.member("b@example.com", f.list).await;
    assert_eq!(engine::pass(&pool).await.unwrap(), (0, 0));
}

#[sqlx::test]
async fn a_contact_who_unsubscribes_or_is_deleted_leaves_the_flow(pool: PgPool) {
    let f = fx(&pool).await;
    let tag = f.tag("t").await;
    let id = f
        .flow(
            "Slow",
            joined(f.list),
            once(),
            json!([wait_hours("w", 1), add_tag("t", tag)]),
        )
        .await;
    f.watching(id).await;
    let gone = f.member("gone@example.com", f.list).await;
    let left = f.member("left@example.com", f.list).await;
    engine::pass(&pool).await.unwrap();
    sqlx::query("update list_memberships set status = 'unsubscribed' where contact_id = $1")
        .bind(left)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("delete from contacts where id = $1")
        .bind(gone)
        .execute(&pool)
        .await
        .unwrap();
    f.due(id).await;
    engine::run_due(&pool).await.unwrap();
    let reasons: Vec<(String, Option<String>)> = sqlx::query_as(
        "select state, exit_reason from flow_runs where flow_id = $1 order by exit_reason",
    )
    .bind(id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(reasons.iter().all(|r| r.0 == "exited"), "{reasons:?}");
    assert!(!f.has_tag(left, tag).await);
}

#[sqlx::test]
async fn a_run_stays_on_the_version_it_began_and_a_new_one_starts_on_the_new(pool: PgPool) {
    let f = fx(&pool).await;
    let old = f.tag("old").await;
    let new = f.tag("new").await;
    let id = f
        .flow(
            "Evolving",
            joined(f.list),
            once(),
            json!([wait_hours("w", 1), add_tag("t", old)]),
        )
        .await;
    f.watching(id).await;
    let a = f.member("a@example.com", f.list).await;
    engine::pass(&pool).await.unwrap();
    f.admin
        .put(&f.url(&format!("flows/{id}")))
        .json(&f.body(
            "Evolving",
            joined(f.list),
            once(),
            json!([add_tag("t", new)]),
        ))
        .await
        .assert_status_ok();
    f.admin
        .post(&f.url(&format!("flows/{id}/publish")))
        .await
        .assert_status_ok();
    let b = f.member("b@example.com", f.list).await;
    f.due(id).await;
    engine::pass(&pool).await.unwrap();
    assert!(
        f.has_tag(a, old).await && !f.has_tag(a, new).await,
        "the first run kept its steps"
    );
    assert!(
        f.has_tag(b, new).await && !f.has_tag(b, old).await,
        "the second began on version 2"
    );
}

#[sqlx::test]
async fn a_date_trigger_lets_in_those_whose_day_has_come_and_passes_over_bad_values(pool: PgPool) {
    let f = fx(&pool).await;
    let tag = f.tag("t").await;
    f.admin
        .post(&f.url("custom-fields"))
        .json(&json!({"key": "renewal", "label": "Renewal", "kind": "date"}))
        .await
        .assert_status(StatusCode::CREATED);
    let id = f
        .flow(
            "Renewal",
            json!({"kind": "date", "field_key": "renewal", "offset_days": 0}),
            once(),
            json!([add_tag("t", tag)]),
        )
        .await;
    let today = chrono::Utc::now().date_naive();
    let day = |ago: i64| (today - chrono::Duration::days(ago)).to_string();
    let mut who = Vec::new();
    for (email, value) in [
        ("yesterday@example.com", day(1)),
        ("old@example.com", day(20)),
        ("future@example.com", day(-5)),
        ("junk@example.com", "not a date".to_owned()),
        ("feb30@example.com", "2027-02-30".to_owned()),
    ] {
        let c = f.member(email, f.list).await;
        sqlx::query(
            "update contacts set attributes = jsonb_build_object('renewal', $2::text) where id = $1",
        )
        .bind(c)
        .bind(value)
        .execute(&pool)
        .await
        .unwrap();
        who.push(c);
    }
    // A zone Postgres does not know falls back to the workspace's.
    sqlx::query("update contacts set timezone = 'Not/AZone' where id = $1")
        .bind(who[0])
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update flows set scan_cursor = now() - interval '48 hours' where id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    engine::pass(&pool).await.unwrap();
    let runs = f.runs(id).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].0, who[0]);
    // An hourly look: the next pass, a moment later, leaves it be.
    let cursor: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("select scan_cursor from flows where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    engine::scan(&pool).await.unwrap();
    let after: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("select scan_cursor from flows where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(cursor, after);
}

#[sqlx::test]
async fn an_email_branch_reads_what_the_contact_did_with_that_runs_own_message(pool: PgPool) {
    let f = fx(&pool).await;
    let opened = f.tag("opened").await;
    let ignored = f.tag("ignored").await;
    let id = f
        .flow(
            "Nurture",
            joined(f.list),
            once(),
            json!([
                email("m", f.template),
                wait_hours("w", 1),
                {"type": "branch", "id": "b", "condition": {"kind": "opened_email", "step_id": "m"},
                 "yes": [add_tag("y", opened)], "no": [add_tag("n", ignored)]},
            ]),
        )
        .await;
    f.watching(id).await;
    let a = f.member("a@example.com", f.list).await;
    let b = f.member("b@example.com", f.list).await;
    engine::pass(&pool).await.unwrap();
    sqlx::query("update messages set opened_at = now() where contact_id = $1")
        .bind(a)
        .execute(&pool)
        .await
        .unwrap();
    f.due(id).await;
    engine::run_due(&pool).await.unwrap();
    assert!(f.has_tag(a, opened).await && !f.has_tag(a, ignored).await);
    assert!(f.has_tag(b, ignored).await && !f.has_tag(b, opened).await);
}

#[sqlx::test]
async fn setting_a_field_writes_the_typed_value_and_the_publish_refuses_one_that_cannot_be_set(
    pool: PgPool,
) {
    let f = fx(&pool).await;
    for (key, kind) in [("score", "number"), ("vip", "boolean")] {
        f.admin
            .post(&f.url("custom-fields"))
            .json(&json!({"key": key, "label": key, "kind": kind}))
            .await
            .assert_status(StatusCode::CREATED);
    }
    let bad = f
        .draft(f.body(
            "Bad",
            joined(f.list),
            once(),
            json!([{"type": "update_field", "id": "u", "field_key": "score", "value": "lots"}]),
        ))
        .await;
    let r = f.admin.post(&f.url(&format!("flows/{bad}/publish"))).await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.text().contains("steps[u]"));

    let id = f
        .flow(
            "Good",
            joined(f.list),
            once(),
            json!([
                {"type": "update_field", "id": "u", "field_key": "score", "value": "42"},
                {"type": "update_field", "id": "v", "field_key": "vip", "value": "true"},
            ]),
        )
        .await;
    f.watching(id).await;
    let a = f.member("a@example.com", f.list).await;
    engine::pass(&pool).await.unwrap();
    let attrs: Value = sqlx::query_scalar("select attributes from contacts where id = $1")
        .bind(a)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(attrs, json!({"score": 42, "vip": true}));
}

#[sqlx::test]
async fn the_runs_screen_lists_who_is_where_and_refuses_a_bad_filter(pool: PgPool) {
    let f = fx(&pool).await;
    let id = f
        .flow(
            "Slow",
            joined(f.list),
            once(),
            json!([wait_hours("w", 24), email("m", f.template)]),
        )
        .await;
    f.watching(id).await;
    f.member("a@example.com", f.list).await;
    engine::pass(&pool).await.unwrap();
    let runs: Value = f
        .viewer
        .get(&f.url(&format!("flows/{id}/runs?state=active")))
        .await
        .json();
    assert_eq!(runs["items"].as_array().unwrap().len(), 1);
    assert_eq!(runs["items"][0]["email"], "a@example.com");
    assert_eq!(runs["items"][0]["step_id"], "m");
    f.viewer
        .get(&f.url(&format!("flows/{id}/runs?state=weird")))
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    let list: Value = f.viewer.get(&f.url("flows")).await.json();
    assert_eq!(list[0]["active_runs"], 1);
    assert_eq!(list[0]["published_version"], 1);
}

#[sqlx::test]
async fn another_workspaces_flow_is_not_found(pool: PgPool) {
    let f = fx(&pool).await;
    let id = f
        .draft(f.body("Mine", json!(null), once(), json!([])))
        .await;
    let owner = create_user(&pool, "o2@example.com", PW, false).await;
    let other = create_workspace(&pool, owner, "other").await;
    let mut app = TestApp::new(pool.clone()).await;
    app.login("o2@example.com", PW).await;
    app.get(&format!("/api/v1/workspaces/{other}/flows/{id}"))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    let _ = f.template;
}

#[sqlx::test]
async fn a_tag_trigger_lets_in_a_member_tagged_after_the_publish(pool: PgPool) {
    let f = fx(&pool).await;
    let tag = f.tag("vip").await;
    let id = f
        .flow(
            "Tagged",
            json!({"kind": "tag_added", "tag_id": tag}),
            once(),
            json!([wait_hours("w", 1)]),
        )
        .await;
    f.watching(id).await;
    let a = f.member("a@example.com", f.list).await;
    let b = f.member("b@example.com", f.list).await;
    sqlx::query("insert into contact_tags (workspace_id, contact_id, tag_id) values ($1, $2, $3)")
        .bind(f.ws)
        .bind(a)
        .bind(tag)
        .execute(&pool)
        .await
        .unwrap();
    let (began, _) = engine::pass(&pool).await.unwrap();
    assert_eq!(began, 1);
    let runs = f.runs(id).await;
    assert_eq!((runs.len(), runs[0].0), (1, a));
    assert!(!runs.iter().any(|r| r.0 == b));
}

#[sqlx::test]
async fn a_form_trigger_lets_in_those_the_form_subscribed_or_confirmed(pool: PgPool) {
    let f = fx(&pool).await;
    let mut forms = Vec::new();
    for slug in ["one", "two"] {
        let form = Uuid::now_v7();
        sqlx::query(
            "insert into forms (id, workspace_id, slug, name, fields, headline, button_label)
             values ($1, $2, $3, 'Signup', '[]'::jsonb, 'Join', 'Join')",
        )
        .bind(form)
        .bind(f.ws)
        .bind(slug)
        .execute(&pool)
        .await
        .unwrap();
        forms.push(form);
    }
    let (form, other) = (forms[0], forms[1]);
    let id = f
        .flow(
            "From the form",
            json!({"kind": "form_submitted", "form_id": form}),
            once(),
            json!([wait_hours("w", 1)]),
        )
        .await;
    f.watching(id).await;
    let a = f.member("a@example.com", f.list).await;
    let b = f.member("b@example.com", f.list).await;
    let c = f.member("c@example.com", f.list).await;
    for (contact, action, source_ref) in [
        (a, "subscribed", form),
        (b, "confirmed", form),
        (c, "subscribed", other),
    ] {
        sqlx::query(
            "insert into consent_log (id, workspace_id, contact_id, list_id, action, source, source_ref)
             values ($1, $2, $3, $4, $5, 'form', $6)",
        )
        .bind(Uuid::now_v7())
        .bind(f.ws)
        .bind(contact)
        .bind(f.list)
        .bind(action)
        .bind(source_ref.to_string())
        .execute(&pool)
        .await
        .unwrap();
    }
    let (began, _) = engine::pass(&pool).await.unwrap();
    assert_eq!(began, 2);
    let who: Vec<Uuid> = f.runs(id).await.into_iter().map(|r| r.0).collect();
    assert!(who.contains(&a) && who.contains(&b) && !who.contains(&c));
}

#[sqlx::test]
async fn a_link_click_trigger_lets_in_the_contact_who_clicked(pool: PgPool) {
    let f = fx(&pool).await;
    let campaign = Uuid::now_v7();
    sqlx::query(
        "insert into campaigns (id, workspace_id, name, state, list_ids, sending_domain_id,
                                from_local_part, variants)
         values ($1, $2, 'blast', 'sent', array[$3]::uuid[], $4, 'news', '[]'::jsonb)",
    )
    .bind(campaign)
    .bind(f.ws)
    .bind(f.list)
    .bind(f.domain)
    .execute(&pool)
    .await
    .unwrap();
    let id = f
        .flow(
            "Clickers",
            json!({"kind": "link_clicked", "campaign_id": campaign, "link": null}),
            once(),
            json!([wait_hours("w", 1)]),
        )
        .await;
    f.watching(id).await;
    let a = f.member("a@example.com", f.list).await;
    let message = Uuid::now_v7();
    sqlx::query(
        "insert into messages (id, workspace_id, campaign_id, contact_id, status, variant)
         values ($1, $2, $3, $4, 'sent', 0)",
    )
    .bind(message)
    .bind(f.ws)
    .bind(campaign)
    .bind(a)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into message_clicks (message_id, link, workspace_id, campaign_id, variant)
         values ($1, 0, $2, $3, 0)",
    )
    .bind(message)
    .bind(f.ws)
    .bind(campaign)
    .execute(&pool)
    .await
    .unwrap();
    let (began, _) = engine::pass(&pool).await.unwrap();
    assert_eq!(began, 1);
    assert_eq!(f.runs(id).await[0].0, a);
}

#[sqlx::test]
async fn an_entry_never_repeats_for_the_same_event_even_when_the_policy_allows_re_entry(
    pool: PgPool,
) {
    let f = fx(&pool).await;
    let id = f
        .flow(
            "Always",
            joined(f.list),
            json!({"policy": "always"}),
            json!([wait_hours("w", 1)]),
        )
        .await;
    f.watching(id).await;
    let a = f.member("a@example.com", f.list).await;
    engine::pass(&pool).await.unwrap();
    // The run ends, and the same join is scanned again.
    sqlx::query("update flow_runs set state = 'completed', finished_at = now() where flow_id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update flows set scan_cursor = now() - interval '5 minutes' where id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(engine::scan(&pool).await.unwrap(), 0);
    let runs = f.runs(id).await;
    assert_eq!((runs.len(), runs[0].0), (1, a));
}

#[sqlx::test]
async fn a_flows_hidden_campaign_is_not_reachable_through_the_campaign_routes(pool: PgPool) {
    let f = fx(&pool).await;
    let id = f
        .flow(
            "Mail",
            joined(f.list),
            once(),
            json!([email("m", f.template)]),
        )
        .await;
    let hidden: Uuid = sqlx::query_scalar("select id from campaigns where flow_id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    f.admin
        .get(&f.url(&format!("campaigns/{hidden}")))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    for action in ["pause", "resume", "cancel", "launch"] {
        f.admin
            .post(&f.url(&format!("campaigns/{hidden}/{action}")))
            .await
            .assert_status(StatusCode::NOT_FOUND);
    }
}

#[sqlx::test]
async fn an_email_that_paused_itself_is_flagged_and_resume_sends_it_again(pool: PgPool) {
    let f = fx(&pool).await;
    let id = f
        .flow(
            "Mail",
            joined(f.list),
            once(),
            json!([email("m", f.template)]),
        )
        .await;
    sqlx::query(
        "update campaigns set state = 'paused', pause_reason = 'the domain failed its checks'
          where flow_id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    let r = f.admin.get(&f.url(&format!("flows/{id}"))).await;
    assert_eq!(
        r.json::<Value>()["attention"],
        "the domain failed its checks"
    );
    f.admin
        .post(&f.url(&format!("flows/{id}/resume")))
        .await
        .assert_status_ok();
    let state: String = sqlx::query_scalar("select state from campaigns where flow_id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "sending");
    let r = f.admin.get(&f.url(&format!("flows/{id}"))).await;
    assert!(r.json::<Value>()["attention"].is_null());
}

#[sqlx::test]
async fn a_pick_left_blank_saves_and_publishing_says_to_choose(pool: PgPool) {
    let f = fx(&pool).await;
    let body = f.body(
        "Blank",
        json!({"kind": "tag_added", "tag_id": ""}),
        once(),
        json!([{"type": "add_tag", "id": "t", "tag_id": ""}]),
    );
    let id = f.draft(body).await;
    let r = f.admin.post(&f.url(&format!("flows/{id}/publish"))).await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    let text = r.text();
    assert!(text.contains("choose what starts the flow"), "{text}");
    assert!(
        text.contains("steps[t]") && text.contains("choose one"),
        "{text}"
    );
}

#[sqlx::test]
async fn publishing_applies_the_sender_and_subject_rules_a_campaign_has(pool: PgPool) {
    let f = fx(&pool).await;
    let mut body = f.body(
        "Rules",
        joined(f.list),
        once(),
        json!([{"type": "send_email", "id": "m", "subject": "  ", "template_id": f.template,
                "from_name": null}]),
    );
    body["from_local_part"] = json!("not a local part");
    body["reply_to"] = json!("nope");
    let id = f.draft(body).await;
    let r = f.admin.post(&f.url(&format!("flows/{id}/publish"))).await;
    r.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    let text = r.text();
    assert!(
        text.contains("from_local_part") && text.contains("reply_to"),
        "{text}"
    );
    assert!(
        text.contains("steps[m]") && text.contains("subject"),
        "{text}"
    );
    let left: i64 = sqlx::query_scalar("select count(*) from campaigns where flow_id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}
