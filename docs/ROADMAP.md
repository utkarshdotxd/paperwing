# Paperwing — roadmap and status

*As of 27 November 2026. The product was called NM until 2 December 2026, and the repository still says so in places.*

Paperwing is a self-hosted email-marketing platform. It replaces our Interspire installation. It covers
contacts and consent, campaigns, automation and an API, and it is built to send at volume with
deliverability rules enforced by the product rather than left to the operator.

## Where we are

Work started on 7 November. Each milestone is split into slices, and each slice ends with
something usable that is merged to `main`.

| Milestone | What it delivers | Status |
|---|---|---|
| **M0 Foundations** | Repository, CI, accounts (passwords, passkeys, TOTP), workspaces and roles, API skeleton with OpenAPI, UI shell and design system | **Done** 11 Nov |
| **M1 Audience** | Contacts and custom fields, lists, tags, the segment engine, CSV import, suppressions, double opt-in, signup forms, preference centre, consent log | **Done** 21 Nov (four slices) |
| **M2a** Relays and sending domains | SMTP relays with failover, sending domains with a live SPF/DKIM/DMARC checker, in-app DKIM signing, the send worker, the first real email | **Done** 22 Nov |
| **M2b** Templates and editor | Block editor, hand-written MJML/HTML, brand kits, safe personalisation (merge tags escaped for where they land), preview with lint and link checks | **Done** 26 Nov |
| **M2c** Campaigns and send pipeline | Campaigns with audiences, scheduling across time zones, test sends, A/B splits, the send pipeline with pause/resume/cancel and progress, and one-click unsubscribe | **Done** 26 Nov |
| **M2d** Tracking (launch cut) | Open and click tracking, send-time hard bounces into suppression, a campaign report, and a local run package | **Done** 27 Nov. Tracking switches and custom tracking domains move to a later slice. |
| **Report v2** Campaign results | Rates and total opens, opens over time, who opened, clicked, bounced or unsubscribed (with a CSV for admins), clicks per link, recipient domains, and opens, clicks and unsubscribes on the campaign list | **Done** 9 Dec |
| **M3a** Feedback intake | Late bounces and spam complaints read from the OCI relay by the worker, into suppression and the campaign report, with an admin screen for feedback sources | **Built** 9 Dec, in review. Not deployed: real polling needs egress from the cluster and a live check against OCI. |
| **M3b** Safety net | Campaigns pause by themselves, once, when spam complaints or hard bounces pass the workspace's limits (default 0.3% and 5%, over at least 1,000 sent), with a reason on the campaign and an in-app notice; limits screen | **Built** 10 Dec. Email and webhook notices need a system sender (M5). |
| **M3c** Bot filtering | Scanner user agents and clicks within 3 seconds of the send are set aside and reported apart | **Built** 10 Dec. Apple Mail privacy opens and a honeypot link are not done. |
| **M3d** Readers and the winner | What device and mail app people opened on (Devices tab), running totals on the opens chart, and an automatic A/B winner (better open or click rate after a wait of 1 to 168 hours) | **Built** 10 Dec. Location is not done: it needs a GeoIP database. |
| **M4** Automation | Flows: a trigger (joins a list, gets a tag, submits a form, clicks a link, an event from your own system, a date field), then waits, emails, branches, tags, field updates and exits; versioned publishing, pause, resume, archive, re-entry rules; a builder screen and a run list | **Built** 11 Dec. No webhook or list steps, no goal exits, and a flow mails one list. Flow emails are not in a campaign report yet, and the safety net does not watch them. |
| **M5a** API platform | `Idempotency-Key` on workspace POSTs, `contacts:batchUpsert` and `events:batch` (up to 10,000, answered item by item), per-key rate limits with `RateLimit` headers, and signed outgoing webhooks (Standard Webhooks signatures, 24 hours of retries, a delivery log with replay, private addresses blocked) with a Webhooks screen | **Built** 11 Dec. Events sent: contact created, contact unsubscribed, message bounced, message complained, campaign paused. Form sign-ups and the API send `contact.created`; the CSV import does not yet. |
| **M5b** Transactional | `POST /tx/send`: a saved template, one recipient and per-send data, queued on the same relay path, with no unsubscribe headers or link and no tracking; `GET /tx/messages/{id}` for its status | **Built** 12 Dec. A marketing opt-out does not block it; a bounce, complaint, manual block or erasure does. The finished message is wiped from the jobs table. `data` keys must be defined custom fields. Whether OCI Email Delivery adds its own unsubscribe header to mail that has none still needs a live check. |
| **M5c** MCP server | `POST /mcp` (streamable HTTP, API key): about 20 tools over the REST API, with schemas read from the OpenAPI document; anything that sends needs `confirm_send: true` | **Built** 12 Dec. No sessions or event stream. Tools run as the caller's own key, so roles and audit apply unchanged. |
| **M6** Migration | `paperwing import interspire` and `import listmonk` (`--dry-run`, safe to re-run): lists, contacts, consent history, unsubscribes, bounces, complaints and bans, templates, and autoresponders as draft flows. See `docs/migrating.md`. | **Built** 11 Dec. Tested against a MySQL 5.7 database built from Interspire's own schema and a hand-built listmonk schema, not against production data. Interspire triggers, send history and statistics are not imported. |
| **M7** Hardening and v1.0 | Security review, operator documentation (`docs/operations.md`, `configuration.md`, `security.md`, `SECURITY.md`), endpoint benchmarks and the measured-versus-target table in `docs/performance.md`, and a release workflow that publishes the image when a `v*.*.*` tag is pushed | **Built** 11 Dec, except that **the section 9 gate is not passed**: nothing has been measured on the 8 vCPU reference box, and on the laptop the click redirect and the 1M-row import miss their targets. v1.0 needs those runs, and the two-week production run the spec asks for. |
| **UI redesign** | An Apple-style interface: the system-gray and #0071e3 palette with a true-black dark theme, SF-style type, capsule buttons, frosted sidebar and bars, a grouped sidebar with icons and a mobile drawer, stat tiles and a segmented control on the report, a Ctrl/⌘ K screen search, a theme switch, eased transitions that stop under reduced motion, and route preloading on hover | **Built** 12 Dec. Every text pair is still checked against WCAG AA by the screen tests. |

## Launch

The first usable product, campaign sending plus tracking, is complete with M2c and M2d. It runs
locally with one command (`docs/run-locally.md`): the app, its database, and a local mail catcher
for trying sends safely. Moving it into our Kubernetes cluster comes next, once the local trial is
signed off. What was deliberately left out of the launch cut is listed in `issues/54`.

## When is v1 done

The build is estimated to complete in **mid January 2027**. v1 is formally done only when the
reference deployment has moved over and has **sustained its full production volume for two
weeks in a row** with no breach of the sending rules. That puts v1 at **early February 2027 at
the earliest**.

**How the estimates are made.** The six slices delivered so far took about three to four days
each. The dates above apply that pace to the remaining work. They are not commitments.
Milestones from M3 on have not been designed in detail yet, and each is re-estimated when it is.

## Known risks to the dates

- **Relay limits.** Our relay (OCI Email Delivery) allows 50,000 emails a day and 300 a second
  by default. The product targets 5 million a day. Raising the limit is a service request to
  Oracle, and it should start early. The product's own throughput is proven against a test
  relay instead.
- **Live-relay checks.** Six questions about OCI's behaviour can only be answered by sending
  through a real OCI account: bounce reporting, suppression replies, and whether its DKIM
  signature covers the unsubscribe headers. They must be answered before M2 is signed off.
- **M4 (automation)** is the largest and least-defined milestone, and the likeliest to move.

## How the work is checked

Every slice goes through the same steps before it reaches `main`:

1. A written spec, then a task-by-task plan.
2. Each task is built with its tests, then reviewed independently. The reviewer deliberately
   breaks the code in the places that matter, such as tenant isolation and escaping, and
   confirms the tests catch it.
3. A full CI gate: Rust tests, the web build, browser tests against a real server, a dependency
   licence and security audit, and an offline build check.
4. A whole-branch review of how the pieces fit together, then a pull request merged to `main`.

## M2c in detail

*Done 26 November. Ten tasks in two tracks, server and web, built in parallel where they do not depend
on each other.*

| Task | What it builds | Depends on |
|---|---|---|
| R1 | Database schema for campaigns and the message queue | — |
| R2 | The send-ready email: footer with postal address, unsubscribe link, content frozen at launch | — |
| R3 | Campaign API: create, edit, schedule (time zones and DST), test-send requests | R1, R2 |
| R4 | The message queue: claiming work, crash safety, never sending twice | R1 |
| R5 | Launch: freezing content and resolving the audience | R2, R3, R4 |
| R6 | The send loop: relay rate limits and failover, pause and resume, test-send delivery | R2, R4, R5 |
| R7 | Concurrency and lock-order checks, throughput benchmark | R3–R6 |
| W1 | Campaign list screen | — |
| W2 | Campaign editor: audience, schedule, A/B, test send | W1 |
| W3 | Live send-progress view, wired to the real API, with browser tests | W2, R3 |

- **Campaigns:** draft, scheduled, sending, sent, paused, cancelled. Changes are role-gated.
- **Audience:** lists and segments, minus suppressed, unsubscribed and non-consenting contacts.
  It is fixed when the send starts, so it cannot change mid-send.
- **Scheduling** in a named time zone.
- **Test sends** to explicit addresses.
- **A/B splits.** Automatic winner selection needs open and click data, so it arrives with M3; at launch the winner is picked by hand, guided by clicks per link.
- **Send pipeline:**
  - Respects each relay's rate limit, with failover between relays.
  - Never mails the same contact twice for one campaign, even after a crash.
  - Supports pause, resume and cancel, and shows live progress.
- **One-click unsubscribe (RFC 8058)** in every campaign email, as Gmail's and Yahoo's
  bulk-sender rules require.
- **Every campaign email carries the sender's postal address**, as anti-spam law requires,
  including hand-written templates.
