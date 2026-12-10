-- M3d: what people read the email on, and the A/B winner chosen by the numbers.

-- Set once, by the first open or click a person made (never a scanner's): what device and mail
-- client or browser the user agent says. The user agent itself is not kept.
alter table messages
  add column open_device text check (open_device in ('desktop', 'mobile', 'tablet', 'other')),
  add column open_client text;

-- A campaign told to pick its own A/B winner: after `wait_hours` since the last message of the
-- test cohort went out, the variant with the better rate of `metric` takes the rest. One row per
-- campaign. No foreign keys, on purpose, like `workspace_safety`.
create table campaign_auto_winner (
  campaign_id uuid primary key,
  workspace_id uuid not null,
  metric text not null check (metric in ('opens', 'clicks')),
  wait_hours int not null check (wait_hours between 1 and 168),
  created_at timestamptz not null default now()
);
create index campaign_auto_winner_by_workspace on campaign_auto_winner (workspace_id);
