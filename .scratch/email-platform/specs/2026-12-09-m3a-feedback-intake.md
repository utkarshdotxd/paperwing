# M3a — Feedback intake: learn what happened to mail after it was accepted

Status: draft for approval, 2026-12-09. First slice of M3 (Feedback loop). Later slices, M3b
(auto-pause and owner notices) and M3c (bot filtering, Apple Mail privacy opens), are out of scope
here and are outlined in §10 only so this slice does not block them.

## 1. Intent

Today the product learns about a bounce in exactly one way: the relay refuses the message on the
submission connection (M2d §4.5, send-time hard bounces). Everything that happens after the relay
says `250` is invisible:

- a message the receiving server bounces later (the usual case for a dead mailbox);
- a soft bounce (full mailbox, temporary refusal) that never turns into anything;
- a spam complaint from Gmail, Yahoo or Microsoft;
- a send to an address OCI had already suppressed. OCI answers `250` with a suppression notice
  and delivers nothing. M2d records that as a failure at send time, but only for sends made
  through us, and only when the notice is in the reply.

So the report says "sent" for mail that never arrived, a complaining recipient keeps getting mail
until their provider blocks the sending domain, and the operator cannot see their own reputation
sliding. OCI has no webhooks: bounces and complaints exist only as OCI Logging records and in
OCI's suppression list (`research/m2-oci-email-delivery.md` §4). They have to be **pulled**.

M3a pulls them, ties each to the message it belongs to, suppresses the address when the rules say
so, and shows the result in the report. It is the data M3b's auto-pause will read.

The user has no OCI API login for the app yet. M3a is therefore built and verified against a
**fake OCI server that speaks the real API's shapes**; connecting the real account later is
configuration (a region, some OCIDs and a key), not code. That is the point of building the real
client now.

## 2. Non-goals

1. Auto-pause, owner notifications, webhooks out. M3b.
2. Bot-click filtering and Apple Mail privacy opens. M3c.
3. Webhook receivers for SES, Postmark, Mailgun, SendGrid, and IMAP/POP3 mailbox polling for DSNs
   and ARF. OCI is the only relay in use and has neither. A second relay type reuses the
   normalized event of §4.2 and adds an adapter.
4. Reading OCI Monitoring metrics. Per-message logs and the suppression list are enough.
5. Sending anything to OCI's suppression list (`CreateSuppression`, `DeleteSuppression`). Intake
   is read-only; lifting a suppression in our product does not touch OCI's list (§4.6 says what
   the operator is told).
6. Analytics beyond what the report already shows plus bounce class and complaints.
7. A relay-type abstraction beyond one trait with one real implementation.

## 3. Anti-goals

1. **Never lose an event, never apply one twice.** A poll that fails halfway, a replayed window,
   and two workers polling the same source must all end in the same state as one clean poll.
2. **Never suppress an address in the wrong workspace.** A source belongs to one workspace; an
   event can only touch that workspace.
3. **Never read "no bounce record" as "delivered".** M3a records what was reported. It does not
   add a delivered figure.
4. **Never put a credential in a response, a log line, an audit row or an error message.** The
   private key is write-only.
5. **Never hammer OCI.** Bounded request count per tick, a polite interval, and back-off on errors.
6. **Never un-suppress automatically**, and never let a late event resurrect a lifted suppression
   without a new bounce or complaint to justify it.

## 4. Rulings

### 4.1 What is read

Two OCI sources per feedback source (§4.3), both read-only:

1. **Logging search**, the per-message records: `action=bounce` (`errorType` soft or hard,
   `bounceCategory`, `bounceCode`, `smtpStatus`, `originalMessageAcceptedTime`), `action=complaint`
   (base fields only: no code, no ARF), `action=accept` with `errorType = "Recipient suppressed"`,
   and `action=unsubscribe`. Window per query is capped at 14 days by OCI; M3a never asks for more.
2. **The suppression list** (`ListSuppressions`), polled less often. It catches addresses OCI
   suppressed before Logging was switched on, for mail we did not send, or whose log records aged
   out. It has no per-message correlation, only address, reason, time and `messageId`.

Logging is **opt-in on OCI and not retroactive**. M3a cannot recover bounces from before it was
enabled and says so in the screen (§4.8).

### 4.2 The normalized event

Everything the client reads becomes one `FeedbackEvent` before any database work. Intake knows
nothing about OCI.

```
FeedbackEvent {
  external_id: String,        // stable per record; the idempotency key within a source
  kind: Bounce | Complaint | SuppressedSend | Unsubscribe | ListEntry,
  class: Option<Hard | Soft>, // Bounce only; ListEntry carries its reason in `reason`
  recipient: String,          // address as the relay reports it
  message_ref: Option<String>,// the Message-ID the relay saw, if it reports one
  accepted_at: Option<DateTime>, // when the relay accepted the original send
  occurred_at: DateTime,
  category: Option<String>,   // OCI bounceCategory
  code: Option<String>,       // enhanced status code, e.g. 5.1.1
  detail: Option<String>,     // smtpStatus / errorDetail, truncated to 500 chars
}
```

`external_id` for a log record is OCI's record id; for a list entry it is
`list:<address>:<timeLastSuppressed>`. A record without a usable id gets a hash of its identifying
fields, so the same record always yields the same id.

### 4.3 The source (configuration)

A **feedback source** belongs to one workspace and, optionally, to one relay of that workspace. It
holds, for kind `oci`: region, the tenancy, user and compartment OCIDs, the API key fingerprint,
the private key (encrypted like a relay password: `crypto::secrets`), the log OCID to search, an
optional endpoint override (for the fake server and for tests; empty in production), and `enabled`.

It also holds state: `logs_cursor`, `list_cursor`, `last_polled_at`, `last_ok_at`, `last_error`,
`last_error_at`, `consecutive_failures`.

One workspace may have several sources (two OCI regions: spec §13 item 6, one sync per region).
A source never reads another workspace's data because it carries no other workspace's id.

### 4.4 Polling

- **Who:** the worker. A source is claimed with a lease like a job, so two workers never poll it
  at once. The lease is shorter than the poll's own timeout budget and renewed per page.
- **When:** logs every 60 s ± jitter; the suppression list every 15 minutes. A failed poll backs
  off exponentially to 15 minutes and resets on success.
- **Window:** from `logs_cursor − 10 minutes` (overlap, because OCI can index late) to now,
  never wider than 14 days. First poll: the last 14 days (idempotent, so harmless, and it picks up
  whatever was logged before the source was created).
- **Bounded work per tick:** at most 20 result pages of 1,000 records per source per tick. If it
  stops at the cap it continues next tick from where the oldest unread record is; the cursor is
  the `occurred_at` of the last record **committed**, never "now".
- **Cursor advance is in the same transaction as the events it covers.** A crash re-reads the
  window; idempotency (§4.5) makes the re-read free.
- **Errors:** an auth, authorization or 4xx error is stored in `last_error` with OCI's message
  (credentials redacted) and is shown on the screen. A 429 or 5xx honours `Retry-After` and
  backs off. A response that does not parse is an error, not an empty window: it must never
  advance the cursor.

### 4.5 Intake

For each event, in one transaction per batch:

1. **Idempotency:** insert into `feedback_events (source_id, external_id, …)` `on conflict do
   nothing`. If nothing was inserted, the event is skipped entirely. The row is the ledger of what
   was read and what it did (`applied` column, below).
2. **Match to a message**, in this order, within the source's workspace only:
   a. `message_ref` equals the `Message-ID` we generated, `<{message_id.simple()}@domain>`:
      the message id is the UUID inside it. This is the documented key; whether OCI logs our
      header value or its own is unverified (research §4, item 8 area) and is the first thing the
      live check proves.
   b. else the most recent message to that **recipient** (by contact address) in this workspace
      whose `sent_at` is within 36 hours before `accepted_at` (or before `occurred_at` when it is
      absent), campaign sent through this source's relay when the source has one.
   c. else unmatched: the event is kept (`message_id` null) and still drives suppression (§4.6),
      because the address is the thing that matters. It is not shown against any campaign.
3. **Record on the message** (when matched), without changing `status` (§4.7):
   hard bounce sets `bounced_at`, `bounce_class = 'hard'`, `bounce_category`; soft sets class
   `'soft'` and does **not** overwrite an existing hard; complaint sets `complained_at`. The first
   report wins for the timestamp; a later hard upgrades a soft.
4. **Suppress** per §4.6.

### 4.6 Suppression rules

| event | suppression written | reason | note |
|---|---|---|---|
| hard bounce | immediately | `bounced` | `async hard bounce <code> <category>, campaign <id>` |
| complaint | immediately | `complained` | `complaint, campaign <id>` |
| suppressed send | immediately | `bounced` | `relay had already suppressed this address` |
| soft bounce | when the contact's **last 3 sent messages in this workspace** all carry `bounce_class = 'soft'`, i.e. 3 in a row | `bounced` | `3 soft bounces in a row` |
| unsubscribe at the relay | immediately | `unsubscribed_all` | `unsubscribed via the relay's link` |
| list entry HARDBOUNCE / COMPLAINT / UNSUBSCRIBE | as the row above | as above | `from the relay's suppression list` |
| list entry SOFTBOUNCE, MANUAL, UNKNOWN | none for SOFTBOUNCE (a soft bounce is not a permanent block; the log events drive it); MANUAL and UNKNOWN as `manual` | | |

All are workspace-scoped address suppressions with `source = 'feedback'`, written through the
existing suppression writer so the live-row uniqueness, the address HMAC and ADR 0005's lock order
(address advisory lock first, then suppressions, then the campaign family) all apply unchanged.
An address that is already suppressed is left alone (`do nothing`); the event row records
`applied = 'already_suppressed'`.

A suppression that an operator **lifted** stays lifted until a **new** event (a different
`external_id`, `occurred_at` after the lift) justifies it. The window overlap must not re-suppress
a lifted address from a record the operator has already seen: the event ledger's idempotency is
what prevents it, and a test pins it.

Lifting a suppression in the product does not lift it at OCI, which keeps refusing delivery to
that address. The suppressions screen says so on a feedback-sourced row (copy in §4.8).

### 4.7 What the message and the counters mean

- `messages.status` is unchanged by feedback. A message OCI accepted was `sent`; a later bounce
  is something that happened to it. Rates keep dividing by `sent`.
- The campaign counters (`campaigns.sent/failed/bounced/...`) stay **send-time facts** and are
  not touched: they satisfy `total = sent + failed + bounced + unknown + skipped + queued`, and a
  late bounce would break that identity. The progress screen keeps meaning "what the send did".
- The **report** is "what happened after": it gains, from the new message columns,
  **hard bounced (late)**, **soft bounced**, **complained** and their rates (of `sent`). The
  existing **Bounced** figure becomes send-time bounces plus late hard bounces, so one number
  answers "which addresses are dead". Soft bounces are shown separately and are not in Bounced.
- Recipient lists gain kind `complained`; the Bounces list includes late hard and soft bounces,
  with class and category in the detail column; the CSV follows (same query, same neutralising).
- The domains breakdown's `bounced` column uses the same widened definition.

### 4.9 Data

Migration `0037_feedback.sql`:

- `feedback_sources` as §4.3, with a foreign key `(workspace_id, relay_id) → relays` (nullable
  relay, `on delete set null`) and a unique `(workspace_id, name)`.
- `feedback_events (id uuid pk, workspace_id, source_id, external_id, kind, class, recipient_hmac
  bytea, message_id uuid null, campaign_id uuid null, occurred_at, category, code, detail,
  applied text, created_at)`. **No plaintext recipient**: the HMAC (`suppression_hmac`) is enough
  to match and to prove idempotency, and a recipient is personal data that erasure must not have
  to chase here. Unique `(source_id, external_id)`. Index `(workspace_id, campaign_id, kind)`.
- `messages`: `bounced_at timestamptz`, `bounce_class text check in ('hard','soft')`,
  `bounce_category text`, `complained_at timestamptz`. No foreign key, no default. Partial
  indexes `(campaign_id, bounced_at desc, id desc) where bounced_at is not null` and the same for
  `complained_at`, shaped like `0036`'s so the recipient lists page on them.
- `suppressions.source` already exists as free text; `feedback` is a new value. No change.

Retention: M3a keeps `feedback_events` for ever (rows are small and are the audit of why an
address was suppressed). A retention rule belongs to the partitioned `events` table the main spec
plans, and is out of scope here.

### 4.8 Screens and API

**API** (all under `/api/v1/workspaces/{workspace_id}`, operation ids `*_feedback_source*`):

- `GET/POST /feedback-sources`, `GET/PATCH/DELETE /feedback-sources/{id}`: **Admin**. The response
  never contains the private key; it carries `has_private_key: bool`, the fingerprint, the
  status fields and a `message` describing what was last read.
- `POST /feedback-sources/{id}/check`: **Admin**. One bounded request to OCI that proves the
  credentials and the log OCID work, and reports counts of what it could see. No state change.
- Another workspace's source id is 404 on every route.
- Audit rows: source created, changed, deleted, and "feedback source credentials replaced". Not
  per event.

**Screen** (Settings, beside Relays): a list of sources with status (OK / failing since…, last
polled), an add and edit form (key as a write-only textarea), a **Check connection** button, and a
standing notice: *"OCI only records mail sent after Logging is turned on for the email domain.
Earlier bounces cannot be recovered."* The suppressions list marks feedback-sourced rows and says,
on those, *"The relay still has this address suppressed, and it stays so when you lift it here."*

**Report** (extends Report v2): the overview, the Bounces tab, a new Complaints tab, the domains
table and the campaign list as §4.7 says. A campaign with no feedback source configured shows no
complaint figure at all ("not collected"), never a 0: absence of data must not read as a clean
record (anti-goal 3).

### 4.10 The OCI client

A `FeedbackSource` trait: `async fn poll_logs(&self, since, until) -> Result<Page>` and
`async fn list_suppressions(&self, since) -> Result<Page>`, returning `FeedbackEvent`s and a
continuation token. The one implementation is `OciSource`:

- **Request signing**: OCI's HTTP Signature (draft-cavage, RSA-SHA256 over `(request-target)`,
  `host`, `date`, and for bodies `x-content-sha256`, `content-type`, `content-length`). The private
  key is PKCS#1 or PKCS#8 PEM. Reuse an RSA crate already in the dependency tree if one is; adding
  one needs the supply-chain check (`cargo deny`) like any other.
- **Endpoints**: Logging search (`POST …/20190909/search` on the regional data-plane host) and
  Email `ListSuppressions` (regional control-plane host). The builder confirms exact hosts, paths
  and field names from Oracle's current reference **before writing the client**, and records them
  in the module doc; the research file's table is the starting point, not the authority.
- **Pagination**: `opc-next-page`. **Timeouts**: connect 5 s, total 20 s. **TLS**: system roots.
- The endpoint override is honoured only when set on the source, so tests and the fake server use
  the same client code that production will.

### 4.11 The fake OCI server

A test-support axum app (`tests/support/fake_oci.rs`) that serves both endpoints, with the
response shapes taken from Oracle's reference, and can be scripted per test: records to return
(bounce hard and soft, complaint, suppressed accept, unsubscribe, a record with missing optional
fields, a duplicated record, a record for an address we never mailed), pagination, an artificial
401, 429 with `Retry-After`, 500, a malformed body, and an empty window. It **verifies that a
well-formed `Authorization: Signature` header is present and that the signature validates against
the public half of a test key**, so signing is tested and not merely present.

## 5. Wire and schema summary

See §4.9 and §4.8. New OpenAPI schemas: `FeedbackSource`, `NewFeedbackSource`,
`UpdateFeedbackSource`, `FeedbackCheck`. `RecipientKind` gains `complained`; `CampaignReport`
gains `late_hard_bounces`, `soft_bounces`, `complaints`, `complaint_rate: Option<f64>`,
`bounce_rate: Option<f64>` and `feedback_collected: bool`. The recipients CSV `kind` column gains
`complained`.

## 6. Correctness invariants

1. Replaying any window any number of times, in any order, with two workers, leaves the same rows
   as reading it once.
2. An event touches only its source's workspace, whatever address or message id it names.
3. Intake never changes `messages.status` or any `campaigns` counter.
4. Every suppression feedback writes goes through the suppression writer and ADR 0005's lock
   order; `tests/lock_order.rs` is extended with the new path.
5. The cursor never passes a record that was not committed.
6. No credential, and no plaintext recipient in `feedback_events`, appears in any response, log
   line, audit row or error.
7. A 3-in-a-row soft-bounce suppression counts only messages that were `sent` to that contact in
   this workspace, newest first, and breaks on the first one without `bounce_class = 'soft'`.
8. A lifted suppression is not re-created by a record the ledger has already seen.

## 7. Review Focus — the five likeliest failures

1. **Idempotency under overlap and concurrency:** the 10-minute overlap, two workers, a crash
   between the events and the cursor. Duplicate suppressions, duplicate `bounced_at` overwrites.
2. **Cross-tenant leakage:** the match fallback (§4.5 b) and the list entries are the dangerous
   paths; both must be scoped by workspace in the SQL, and tested with the same address in two
   workspaces.
3. **Signing:** a canonicalization slip (header order, `date` skew, body hash) yields a client
   that works against the fake and fails against OCI. The fake must validate the signature, and
   the client must use a clock the tests can check.
4. **The message match:** `message_ref` format assumptions, case, angle brackets, and a recipient
   with several messages in the window.
5. **Soft-bounce counting** across campaigns and the lift-then-replay case.

## 8. Acceptance

With the fake OCI scripted: hard, soft, complaint, suppressed-send, unsubscribe and list-entry
records are ingested; the report shows the new figures; the right addresses are suppressed once;
a second poll changes nothing; a 401 is shown on the screen and does not advance the cursor; the
key never appears in any API response or log. `cargo test`, clippy, fmt, sqlx prepare, OpenAPI,
`cargo deny`, the web gate and e2e are green.

**Live check, later, with the real OCI account:** create a read-only IAM user and key, turn on
Logging for the email domain, add the source, press **Check connection**, send a seed message to a
non-existent mailbox at a real domain, and confirm within a few polls that (a) the log record
arrives, (b) it matches the message by `Message-ID` (if it does not, the fallback is used and the
mismatch is reported so §4.5 a can be corrected), and (c) the address is suppressed.

## 9. Known constraints inherited

OCI's suppression list is tenancy-wide within a region (research §5, item 6): with two workspaces
sharing one tenancy, each workspace's source would read the same list. M3a suppresses only in the
source's own workspace and does not try to split them; two workspaces on one tenancy is a known
limitation. OCI's logs hold a message for 90 days at most in Monitoring and 14 days per search
query, so intake must run at least every few days or events are lost.

## 10. Later slices (not specified here)

- **M3b:** rates from this slice's columns over a minimum sample (1,000 delivered), per campaign
  and per workspace, a configurable threshold (default complaint 0.3%, hard bounce 5%), pause via
  the existing pause machinery with a reason, and an owner notice (email, in-app, outgoing
  webhook). Needs a notification mechanism the product does not have yet.
- **M3c:** bot-click flags (impossibly early click, scanner user agents and networks, honeypot
  link), Apple Mail privacy opens marked unreliable, and the report separating them.
