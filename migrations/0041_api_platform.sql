-- M5a: Idempotency-Key replay, outgoing webhooks.
--
-- No foreign keys, on purpose, like `flows` and `message_clicks`: nothing deletes a workspace,
-- and these tables sit outside the send path's lock order (ADR 0005). `webhook_deliveries`
-- reaches `webhook_endpoints` by a plain column and is deleted with it by the code that deletes
-- the endpoint.

-- A POST that carried an `Idempotency-Key`. The row is written before the handler runs, so two
-- calls with one key cannot both run; the stored response is what a retry gets back.
-- `fingerprint` is sha256 of the caller's credential, so one caller's key never matches another's.
create table idempotency_keys (
  workspace_id uuid not null,
  fingerprint bytea not null,
  key text not null,
  -- sha256 of method, path and body. The same key on a different request is a client bug.
  request_hash bytea not null,
  state text not null default 'running' check (state in ('running', 'done')),
  status int,
  content_type text,
  body bytea,
  created_at timestamptz not null default now(),
  primary key (workspace_id, fingerprint, key)
);
create index idempotency_keys_age on idempotency_keys (created_at);

create table webhook_endpoints (
  id uuid primary key,
  workspace_id uuid not null,
  url text not null,
  description text not null default '',
  -- Event types this endpoint hears; an empty array means every type.
  events text[] not null default '{}',
  -- `whsec_` + base64, encrypted with the master key. Shown once, at creation and on rotation.
  secret_encrypted bytea not null,
  enabled boolean not null default true,
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now()
);
create index webhook_endpoints_by_workspace on webhook_endpoints (workspace_id);

create table webhook_deliveries (
  id uuid primary key,
  workspace_id uuid not null,
  endpoint_id uuid not null,
  -- The event, one id however many endpoints hear it. This is the Standard Webhooks `webhook-id`.
  event_id uuid not null,
  event_type text not null,
  payload jsonb not null,
  state text not null default 'pending' check (state in ('pending', 'delivered', 'failed')),
  attempts int not null default 0,
  next_attempt_at timestamptz not null default now(),
  -- A claim pushes this out, like `jobs.run_after`: a worker that dies leaves the row to be retried.
  last_status int,
  last_error text,
  created_at timestamptz not null default now(),
  delivered_at timestamptz,
  -- The retry window. Past it, the delivery is `failed` and stays as the log.
  expires_at timestamptz not null default now() + interval '24 hours'
);
create index webhook_deliveries_due on webhook_deliveries (next_attempt_at) where state = 'pending';
create index webhook_deliveries_log on webhook_deliveries (workspace_id, endpoint_id, created_at desc);
