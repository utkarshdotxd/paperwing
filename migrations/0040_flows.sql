-- M4: automation flows (spec 2026-12-11-m4-automation).
--
-- No foreign keys between these tables or to `workspaces`, on purpose, like `message_clicks` and
-- `workspace_safety`: nothing deletes a workspace, a flow's runs are deleted only with it, and
-- every key here would add an edge to the graph ADR 0005 rules on for tables the send path never
-- locks. The one key that matters, `messages -> campaigns`, already exists.

create table flows (
  id uuid primary key,
  workspace_id uuid not null,
  name text not null,
  -- draft: never published. live: running. paused: nothing enters or advances. archived: over.
  status text not null default 'draft' check (status in ('draft', 'live', 'paused', 'archived')),
  -- The one list the flow mails: contacts enter only while subscribed to it, and every email is
  -- checked against its consent when it is sent.
  list_id uuid,
  sending_domain_id uuid,
  from_local_part text,
  from_name text,
  reply_to text,
  -- {"kind": "list_joined", "list_id": ...} and the like.
  trigger jsonb,
  -- {"policy": "once" | "after_days" | "always", "days": n}
  reentry jsonb not null default '{"policy": "once"}',
  -- The draft: a tree of steps, edited freely. Publishing copies it into a version.
  steps jsonb not null default '[]' check (jsonb_typeof(steps) = 'array'),
  published_version_id uuid,
  -- Events at or before this (less an overlap) have been looked at. Set when first published.
  scan_cursor timestamptz,
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now(),
  constraint flows_name_key unique (workspace_id, name)
);
create index flows_live on flows (status) where status = 'live';

create table flow_versions (
  id uuid primary key,
  workspace_id uuid not null,
  flow_id uuid not null,
  version int not null,
  -- Everything a run needs, as published: list, sender, trigger, re-entry, steps. Immutable.
  snapshot jsonb not null,
  published_at timestamptz not null default now(),
  published_by uuid,
  constraint flow_versions_key unique (flow_id, version)
);

-- The hidden campaign that sends an email step to the contacts on their `entry_no`th entry.
create table flow_email_campaigns (
  version_id uuid not null,
  step_id text not null,
  entry_no int not null,
  campaign_id uuid not null,
  primary key (version_id, step_id, entry_no)
);

create table flow_runs (
  id uuid primary key,
  workspace_id uuid not null,
  flow_id uuid not null,
  version_id uuid not null,
  contact_id uuid not null,
  -- What let the contact in, so a re-read of the same event enters nobody twice.
  entry_key text not null,
  entry_no int not null,
  state text not null default 'active' check (state in ('active', 'completed', 'exited', 'failed')),
  -- The step to run next; null once over.
  step_id text,
  next_run_at timestamptz not null default now(),
  lease_until timestamptz,
  exit_reason text,
  last_error text,
  started_at timestamptz not null default now(),
  finished_at timestamptz,
  constraint flow_runs_entry_key unique (flow_id, contact_id, entry_key)
);
create unique index flow_runs_one_active on flow_runs (flow_id, contact_id) where state = 'active';
create index flow_runs_due on flow_runs (next_run_at) where state = 'active';
create index flow_runs_by_flow on flow_runs (flow_id, state, started_at desc);

create table flow_events (
  seq bigserial primary key,
  workspace_id uuid not null,
  name text not null,
  contact_id uuid not null,
  created_at timestamptz not null default now()
);
create index flow_events_by_time on flow_events (created_at);

-- A flow's emails are hidden campaigns. They are not in the campaign list and the M3b net, which
-- judges broadcasts, leaves them alone.
alter table campaigns add column flow_id uuid;
