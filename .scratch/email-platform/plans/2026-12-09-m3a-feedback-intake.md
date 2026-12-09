# M3a Feedback intake Implementation Plan

> **For agentic workers:** native execution (one session, no per-task review), then one whole-branch audit. Steps use checkboxes.

**Goal:** Pull OCI bounces, complaints and suppressions, tie them to messages, suppress addresses, and show the result in the report. Built against a fake OCI server.

**Architecture:** A `feedback` module: normalized `FeedbackEvent`, an `ingest` core (idempotent ledger, message match, suppression), an `OciSource` client (signed requests) behind a `FeedbackSource` trait, a poller on the worker, admin API/screens for sources, and report changes over new `messages` columns.

**Tech Stack:** Rust (axum, sqlx runtime queries, utoipa), RSA signing crate already in tree or added after `cargo deny`; React/TanStack web.

**Spec:** `.scratch/email-platform/specs/2026-12-09-m3a-feedback-intake.md`

## Global Constraints

- Migration `0037_feedback.sql` (latest is `0036`). No plaintext recipient in `feedback_events` (HMAC only).
- `messages.status` and `campaigns` counters are never touched by intake (spec §4.7).
- Suppressions go through the existing writer, ADR 0005 lock order (address advisory lock first).
- Private key write-only, never in a response, log, audit row or error.
- Poll: logs every 60 s, suppression list every 15 min, 10 min overlap, window ≤ 14 days, ≤ 20 pages × 1,000 per tick, back-off to 15 min.
- Soft bounce suppresses when the contact's last 3 sent messages in the workspace are all soft.

## Review Focus

1. Replay/overlap/two workers leave the same rows. (F1, F3 tests)
2. Same address in two workspaces: an event touches only its source's workspace. (F1 test)
3. Signature validated by the fake. (F2 test)
4. Message match: Message-ID form, then recipient + 36 h fallback. (F1 tests)
5. Lift then replay does not re-suppress. (F1 test)

---

### Task F1: schema, normalized event, intake core

**Files:** Create `migrations/0037_feedback.sql`, `src/feedback/mod.rs`, `src/feedback/ingest.rs`, `tests/feedback_ingest.rs`. Modify `src/lib.rs` (`pub mod feedback;`).

**Interfaces — Produces:**
```rust
pub struct FeedbackEvent { external_id, kind: EventKind, class: Option<Class>, recipient: String,
  message_ref: Option<String>, accepted_at: Option<DateTime<Utc>>, occurred_at: DateTime<Utc>,
  category: Option<String>, code: Option<String>, detail: Option<String> }
pub enum EventKind { Bounce, Complaint, SuppressedSend, Unsubscribe, ListEntry(ListReason) }
pub async fn ingest(pool: &PgPool, secrets: &Secrets, source: &SourceRow, events: &[FeedbackEvent]) -> sqlx::Result<IngestStats>
```
Tables: `feedback_sources`, `feedback_events`, new `messages` columns and indexes per spec §4.9.

- [ ] Tests: hard bounce by Message-ID sets columns and suppresses; replay is a no-op; complaint; suppressed-send; soft×3 in a row suppresses and a non-soft message breaks the run; hard upgrades soft; unmatched event still suppresses; fallback match by recipient within 36 h; same address in two workspaces untouched; lifted suppression not re-created by a replayed event but re-created by a new one; status and campaign counters unchanged.
- [ ] Implement; add the path to `tests/lock_order.rs` if it enumerates paths.
- [ ] Commit `Add the feedback ledger and intake`.

### Task F2: OCI client and fake OCI

**Files:** Create `src/feedback/oci.rs`, `tests/support/fake_oci.rs` (or inside the test file), `tests/feedback_oci.rs`.

**Interfaces:** `trait FeedbackSource { poll_logs(since, until, page: Option<String>) -> Result<(Vec<FeedbackEvent>, Option<String>)>; list_suppressions(since, page) -> same; check() -> Result<Check> }`; `OciSource::new(cfg: OciConfig)` with an endpoint override.

- [ ] Tests (against the fake): signature validates; hard/soft bounce, complaint, suppressed accept, unsubscribe, missing optional fields, list entries (reason mapping) all normalize; pagination via `opc-next-page`; 401, 429 with `Retry-After`, 500 and malformed body are distinct errors; error text carries no key material.
- [ ] Implement; confirm field names against Oracle's current reference and record them in the module doc.
- [ ] Commit `Add the OCI feedback client and a fake OCI`.

### Task F3: poller

**Files:** Create `src/feedback/poll.rs`; modify `src/worker/mod.rs` to run it; `tests/feedback_poll.rs`.

**Interfaces:** `pub async fn poll_once(pool, secrets, source_id, now) -> sqlx::Result<PollOutcome>`; `pub async fn tick(...)` claims due sources with a lease.

- [ ] Tests: first poll reads 14 days; cursor advances only to the last committed record; a failing poll records `last_error`, backs off and does not move the cursor; malformed body does not advance; two concurrent ticks poll once; overlap re-read is idempotent.
- [ ] Implement; wire into the worker loop with jitter.
- [ ] Commit `Poll feedback sources from the worker`.

### Task F4: API for sources

**Files:** Create `src/feedback/routes.rs`, `tests/feedback_sources.rs`; modify `src/app.rs`/router, `src/openapi.rs`, `src/audit/mod.rs`.

- [ ] Tests: Admin only (Viewer/Editor 403); private key never in any response (`has_private_key`); PATCH replaces key; another workspace's id 404; `check` returns counts without state change; audit rows for create/change/delete/credentials replaced, none contain the key.
- [ ] Implement the routes per spec §4.8; encrypt with `crypto::secrets`.
- [ ] Commit `Add the feedback source API`.

### Task F5: report changes

**Files:** Modify `src/campaign/report/{mod,domains,recipients,csv}.rs`, `src/campaign/routes.rs` (list), `src/campaign/mod.rs` as needed; tests in `tests/campaign_report*.rs`.

- [ ] Tests: `CampaignReport` gains `late_hard_bounces`, `soft_bounces`, `complaints`, `bounce_rate`, `complaint_rate`, `feedback_collected`; Bounced = send-time + late hard; no source for the workspace gives `feedback_collected = false` and null rates; recipients `kind=complained`; bounces list includes late hard and soft with class and category in `detail`; CSV neutralises; domains `bounced` uses the widened rule.
- [ ] Implement; regenerate OpenAPI (`pnpm --dir web gen:api`).
- [ ] Commit `Show late bounces and complaints in the report`.

### Task W1: screens

**Files:** Create `web/src/routes/feedback-sources.tsx` (+ test), model/source/mock additions; modify the router and workspace nav, `suppressions.tsx` (the note on feedback rows), report components (overview figures, Complaints tab, "not collected").

- [ ] Tests: list shows status and last error; add form never shows the key back; Check connection result; non-admin sees no screen controls; suppressions note on `source=feedback` rows; report shows "not collected" with no source and complaints when collected; axe.
- [ ] Implement; web gate (`typecheck`, `build`, `check:bundle`, tests).
- [ ] Commit `Add the feedback source screens and report figures`.

## Finishing

1. One whole-branch audit (single reviewer): tenancy, idempotency, signing, secrets, lock order, web.
2. Fix wave. Full gate: fmt, clippy, `cargo test`, sqlx prepare, OpenAPI drift, `cargo deny`, web gate, e2e.
3. Update `docs/ROADMAP.md` (M3a done; M3b, M3c remain). PR to `main`, merge. No deploy without the user's go.
