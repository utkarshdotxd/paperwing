-- M3a: what the relay tells us after it has accepted mail (spec 2026-12-09-m3a-feedback-intake §4.9).

create table feedback_sources (
  id uuid primary key,
  workspace_id uuid not null references workspaces (id) on delete cascade,
  relay_id uuid,
  name text not null,
  kind text not null check (kind in ('oci')),
  -- Everything but the key: region, tenancy, user and compartment OCIDs, fingerprint, log OCID and
  -- an optional endpoint override (the fake server, tests).
  config jsonb not null,
  -- A `Secrets` blob, like `relays.password_encrypted`. Write-only: no response carries it.
  private_key_encrypted bytea,
  enabled bool not null default true,
  logs_cursor timestamptz,
  list_cursor timestamptz,
  logs_due_at timestamptz not null default now(),
  list_due_at timestamptz not null default now(),
  lease_until timestamptz,
  last_polled_at timestamptz,
  last_ok_at timestamptz,
  last_error text,
  last_error_at timestamptz,
  consecutive_failures int not null default 0,
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now(),
  constraint feedback_sources_name_key unique (workspace_id, name),
  constraint feedback_sources_workspace_id_id_key unique (workspace_id, id),
  -- A deleted relay leaves its source reading; only the link goes.
  constraint feedback_sources_relay_fk foreign key (workspace_id, relay_id)
    references relays (workspace_id, id) on delete set null (relay_id)
);

create index feedback_sources_due on feedback_sources (least(logs_due_at, list_due_at)) where enabled;

-- The ledger: one row per record ever read, which is what makes a replayed window free. No
-- plaintext recipient: the HMAC matches and proves, and erasure need not chase an address here.
create table feedback_events (
  id uuid primary key,
  workspace_id uuid not null,
  source_id uuid not null references feedback_sources (id) on delete cascade,
  external_id text not null,
  kind text not null,
  class text check (class in ('hard', 'soft')),
  recipient_hmac bytea not null,
  message_id uuid,
  campaign_id uuid,
  occurred_at timestamptz not null,
  category text,
  code text,
  detail text,
  applied text not null default 'pending',
  created_at timestamptz not null default now(),
  constraint feedback_events_source_key unique (source_id, external_id)
);

create index feedback_events_campaign on feedback_events (workspace_id, campaign_id, kind);

-- What later happened to a message the relay had accepted. `status` is untouched by feedback and
-- so are the campaign's counters (their identity is a send-time fact).
alter table messages
  add column bounced_at timestamptz,
  add column bounce_class text check (bounce_class in ('hard', 'soft')),
  add column bounce_category text,
  add column complained_at timestamptz;

create index messages_bounced_late on messages (campaign_id, bounced_at desc, id desc) where bounced_at is not null;
create index messages_complained on messages (campaign_id, complained_at desc, id desc) where complained_at is not null;
