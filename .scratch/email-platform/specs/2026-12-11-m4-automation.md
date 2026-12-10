# M4 Automation: flows

Status: decided by the builder on 2026-12-11 under the user's standing "build fast, take the best
decision". Slices: M4a engine and API, M4b builder screens.

## 1. What it is

A flow is a small program that runs once per contact: a trigger puts a contact in, steps run one
after another (waiting, sending an email, branching, changing the contact), and the run ends.
Flows are versioned: publishing makes an immutable version, a run stays on the version it
started on.

## 2. Decisions

1. **A flow mails one list.** Every flow names a list. A contact enters only if subscribed to it,
   and every email is checked against that list's consent at send time by the same pipeline that
   sends campaigns (`queue::eligible`): unsubscribed, suppressed, erased contacts are skipped.
   The unsubscribe link in a flow email unsubscribes from that list.
2. **Flow emails are the campaign pipeline.** Publishing compiles each email step into a hidden
   `campaigns` row (`flow_id` set, `state = 'sending'`, never resolved, so never finished) with
   the same freeze, headers, tracking and relay choice. The engine adds one `messages` row per
   send; the worker that sends campaigns sends it. Hidden campaigns are not in the campaign
   list, and not judged by the M3b safety net (flows have their own pause).
   `messages` is unique per (campaign, contact), so a re-entry gets its own hidden campaign for
   each email step (the `entry_no`th), copied from the first.
3. **Triggers are found by scanning, not by hooks.** The engine scans, per live flow, for events
   after its cursor with a 60 second overlap: list joined (`list_memberships.subscribed_at`), tag
   added (`contact_tags.created_at`), form submitted (`consent_log`, source `form`), link clicked
   (`message_clicks.first_at`, one campaign and optionally one link), an API event
   (`POST /flow-events`), and a date field plus an offset (hourly, in the contact's time zone,
   falling back to the workspace's). Entry is idempotent per event: `flow_runs` is unique per
   (flow, contact, entry_key). A new flow reacts only to events after it was first published.
4. **Re-entry policy per flow:** `once`, `after_days` (N), or `always`. Never two active runs of
   one flow for one contact.
5. **Steps** (a tree: a branch holds two lists of steps): `wait` (a duration; until a time of day,
   optionally on a weekday; until a date field), `send_email`, `branch` (has tag; field equals;
   opened or clicked an earlier email step of this run), `add_tag`, `remove_tag`,
   `update_field`, `exit`. Not in M4: webhook steps (outgoing HTTP needs the SSRF-safe sender of
   M5), add or remove list.
6. **A step's effect and the move to the next step commit in one transaction**, under a row lock
   on the run, so a crash neither skips nor repeats a step. A send inserts its message
   `on conflict do nothing`.
7. **Pause** a flow: no entries, no steps, its hidden campaigns paused (so queued mail holds).
   Resume undoes it. **Archive** ends it: active runs are exited.
8. **Validation at publish:** a list that exists, a sending domain that passes the gate, templates
   that compile (the freeze runs), tags, fields and tag ids that exist, at least one step, at
   most 50 steps, branch depth 5, an `opened`/`clicked` reference that names an earlier email
   step, wait between 1 minute and 365 days.

## 3. API (all under /api/v1/workspaces/{ws})

`flows` list/create; `flows/{id}` get/patch (draft: name, list, sender, trigger, re-entry,
steps)/delete (only never published); `flows/{id}/publish`; `…/pause`, `…/resume`, `…/archive`;
`flows/{id}/versions`; `flows/{id}/runs?state=` (who is where); `flow-events` POST. Reading
takes a viewer, drafting an editor, publishing/pausing/archiving an admin.

## 4. Screens (M4b)

Flows list with state, runs and a New flow button; a builder: settings (name, list, sender,
re-entry), the trigger, and the steps as an indented list with Add step menus and nested
Yes/No lists in branches; Publish with validation errors shown at their step; a Runs table.

## 5. Not in this slice

Goals and exit conditions, flow analytics beyond run counts, ready-made templates, webhook steps,
a canvas editor, per-flow safety net.
