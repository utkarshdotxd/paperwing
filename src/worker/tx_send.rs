// SPDX-License-Identifier: AGPL-3.0-only

//! The `tx_send` handler (M5b): one transactional message, already rendered when the API accepted
//! it, delivered to one explicit address.
//!
//! It is `test_send`'s steps with three differences. The message carries **no unsubscribe
//! headers**: a receipt or a password reset is not a list mailing. The suppression check
//! **ignores a marketing opt-out** (`unsubscribed_all`) and honours everything else, so a person
//! who stopped the newsletter still gets their receipt, and one who bounced or complained does not.
//! And the payload, which holds the whole rendered message, is **wiped the moment the job ends**,
//! sent or given up: a password-reset link has no business sitting in the jobs table.
//!
//! The job id is the `Message-ID`, so a bounce can be traced to it and `GET /tx/messages/{id}`
//! answers for it.

use lettre::address::Envelope;
use serde::Deserialize;
use uuid::Uuid;

use super::confirmation::Ctx;
use crate::{
    mail::{self, Outgoing},
    relay::{self, transport::Outcome},
    sending_domains,
    suppressions::blocked_for_transactional,
    users::normalize_email,
    worker::{
        Claimed, defer,
        deliver::{Creds, signed, signing_key, submit},
    },
};

pub const KIND: &str = "tx_send";

/// What `tx::send` queues.
#[derive(Deserialize)]
struct Payload {
    to: String,
    subject: String,
    html: String,
    text: String,
    from: String,
    from_name: Option<String>,
    reply_to: Option<String>,
    sending_domain_id: Uuid,
    template_id: Uuid,
}

/// How many tries a transactional message gets, which is more than the default of 5: a receipt or a
/// password reset that meets a relay incident should outlast it (with the usual backoff, about an
/// hour and a half), not be given up on after a few minutes. `tx::send` writes it on the row.
pub const MAX_ATTEMPTS: i32 = 10;

/// What a finished job keeps: what answers "what was this", and nothing the message said or who it
/// went to.
const WIPED: &str = "jsonb_build_object('template_id', payload->'template_id')";

/// Sends one claimed `tx_send` job and records what became of it on the row. The message is wiped in
/// the same statement that ends the job, so a stop between the two cannot leave one without the other.
pub async fn handle(ctx: &Ctx, job: &Claimed, paid_for: Option<Uuid>) -> Outcome {
    let outcome = attempt(ctx, job, paid_for).await;
    if let Outcome::Bounced(_) = &outcome {
        suppress_bounced(ctx, job).await;
    }
    let last = job.attempts >= job.max_attempts;
    let recorded = match &outcome {
        Outcome::Sent { .. } => end(&ctx.db, job.id, None).await,
        Outcome::Transient(reason) | Outcome::Deferred { reason, .. } if !last => {
            defer(&ctx.db, job, reason).await
        }
        Outcome::Transient(reason) | Outcome::Deferred { reason, .. } => {
            end(&ctx.db, job.id, Some(reason)).await
        }
        Outcome::Failed(reason) | Outcome::Bounced(reason) | Outcome::Unknown(reason) => {
            end(&ctx.db, job.id, Some(reason)).await
        }
    };
    if let Err(e) = recorded {
        tracing::error!(job = %job.id, error = %e, "a transactional send's outcome could not be recorded");
    }
    outcome
}

/// A hard bounce at send blocks the address, as it does for a campaign message, so the next send to
/// it does not repeat the damage. Without a campaign message there is nothing else to record.
async fn suppress_bounced(ctx: &Ctx, job: &Claimed) {
    let Some(to) = job.payload.get("to").and_then(|v| v.as_str()) else {
        return;
    };
    let note = "a transactional message was refused by the relay as undeliverable".to_owned();
    let done = async {
        let mut tx = ctx.db.begin().await?;
        crate::suppressions::record_bounces(&mut tx, &ctx.secrets, &[(job.workspace_id, to, note)])
            .await?;
        tx.commit().await
    }
    .await;
    if let Err(e) = done {
        tracing::error!(job = %job.id, error = %e, "a bounced transactional address could not be suppressed");
    }
}

/// Ends the job as sent (`failure` is `None`) or as given up on, and wipes the message with it.
async fn end(db: &sqlx::PgPool, id: Uuid, failure: Option<&str>) -> sqlx::Result<()> {
    let sql = match failure {
        None => format!("update jobs set completed_at = now(), payload = {WIPED} where id = $1"),
        Some(_) => format!(
            "update jobs set failed_at = now(), last_error = $2, payload = {WIPED} where id = $1"
        ),
    };
    let q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id);
    match failure {
        None => q.execute(db).await?,
        Some(reason) => q.bind(reason).execute(db).await?,
    };
    Ok(())
}

/// Wipes every `tx_send` message that is still readable after its job ended, and ends any whose
/// worker stopped on its last attempt (the claim only offers a row with an attempt left, so nothing
/// else would ever touch it). Cheap enough to run every tick: it reads only `jobs_tx_unwiped`.
pub async fn sweep(db: &sqlx::PgPool) -> sqlx::Result<u64> {
    let sql = format!(
        "update jobs set payload = {WIPED},
                failed_at = coalesce(failed_at, case when completed_at is null then now() end),
                last_error = coalesce(last_error, case when completed_at is null
                    then 'the worker stopped before this was sent' end)
          where kind = 'tx_send' and payload ? 'to'
            and (completed_at is not null or failed_at is not null
                 or (attempts >= max_attempts and run_after < now()))"
    );
    Ok(sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(db)
        .await?
        .rows_affected())
}

fn db_error(what: &str, e: &impl std::fmt::Debug) -> Outcome {
    tracing::warn!(error = ?e, "{what}");
    Outcome::Transient(what.to_owned())
}

async fn attempt(ctx: &Ctx, job: &Claimed, paid_for: Option<Uuid>) -> Outcome {
    let p: Payload = match serde_json::from_value(job.payload.clone()) {
        Ok(p) => p,
        Err(e) => return Outcome::Failed(format!("the payload is not a transactional send: {e}")),
    };
    let Ok(to) = normalize_email(&p.to) else {
        return Outcome::Failed("the address is not a usable email address".to_owned());
    };

    match blocked_for_transactional(&ctx.db, &ctx.secrets, job.workspace_id, &to).await {
        // The address is not quoted: an erasure tombstone exists because the plaintext was
        // destroyed, and `last_error` is stored and shown.
        Ok(true) => return Outcome::Failed("the address is suppressed".to_owned()),
        Ok(false) => {}
        Err(e) => return db_error("the suppression check failed", &e),
    }

    let domain = match sending_domains::by_id(&ctx.db, job.workspace_id, p.sending_domain_id).await
    {
        Ok(Some(domain)) => domain,
        Ok(None) => return Outcome::Failed("the sending domain no longer exists".to_owned()),
        Err(e) => return db_error("the sending domain could not be read", &e),
    };
    if let Err(reason) = sending_domains::gate(&domain) {
        return Outcome::Failed(reason);
    }

    let relays = match relay::enabled_relays(&ctx.db, job.workspace_id).await {
        Ok(relays) => relays,
        Err(e) => return db_error("the relays could not be read", &e),
    };
    if relays.is_empty() {
        return Outcome::Transient("the workspace has no enabled relay".to_owned());
    }

    let message = match mail::build(&Outgoing {
        from: &p.from,
        from_name: p.from_name.as_deref(),
        to: &to,
        subject: &p.subject,
        text: &p.text,
        html: Some(&p.html),
        unsubscribe_url: None,
        feedback_id: &format!("tx:{}:{}:nm", p.template_id, job.workspace_id),
        message_id_domain: &domain.domain,
        reply_to: p.reply_to.as_deref(),
        message_id: job.id,
    }) {
        Ok(message) => message,
        Err(e) => return Outcome::Failed(format!("the message could not be built: {e}")),
    };
    let key = match signing_key(ctx, &domain).await {
        Ok(key) => key,
        Err(outcome) => return outcome,
    };
    let bytes = match signed(&domain, key.as_ref(), &message).await {
        Ok(bytes) => bytes,
        Err(outcome) => return outcome,
    };
    let envelope = match (p.from.parse(), to.parse()) {
        (Ok(from), Ok(to)) => match Envelope::new(Some(from), vec![to]) {
            Ok(envelope) => envelope,
            Err(e) => return Outcome::Failed(format!("the envelope could not be built: {e}")),
        },
        _ => return Outcome::Failed("the envelope's addresses could not be parsed".to_owned()),
    };
    // Again, as close to the send as it can be put: an erasure or a block that landed while the
    // message was being signed still stops it. A block that lands after this line does not; that
    // window is the length of one SMTP session.
    match blocked_for_transactional(&ctx.db, &ctx.secrets, job.workspace_id, &to).await {
        Ok(true) => return Outcome::Failed("the address is suppressed".to_owned()),
        Ok(false) => {}
        Err(e) => return db_error("the suppression check failed", &e),
    }
    let creds = Creds::load(ctx, job.workspace_id, &relays).await;
    submit(
        ctx,
        job.workspace_id,
        &relays,
        paid_for,
        &creds,
        &envelope,
        &bytes,
    )
    .await
    .0
}
