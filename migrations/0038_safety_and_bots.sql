-- M3b and M3c: the safety net under a send, and the machine clicks kept out of the numbers.

-- One row per workspace that has changed the defaults; no row means the defaults. No foreign key,
-- on purpose, like `message_clicks`: nothing deletes a workspace, and a key would add a parent
-- edge to the graph ADR 0005 rules on for a table the send path never locks.
create table workspace_safety (
  workspace_id uuid primary key,
  auto_pause bool not null default true,
  -- Rates are read only over at least this many messages the relay accepted, so three bounces in
  -- the first ten cannot stop a campaign.
  min_sample int not null default 1000 check (min_sample between 100 and 1000000),
  -- Percent of the messages sent.
  max_complaint_rate numeric(6, 3) not null default 0.300
    check (max_complaint_rate > 0 and max_complaint_rate <= 100),
  max_hard_bounce_rate numeric(6, 3) not null default 5.000
    check (max_hard_bounce_rate > 0 and max_hard_bounce_rate <= 100),
  updated_at timestamptz not null default now()
);

-- A campaign is stopped by the net at most once: after that an operator who resumed it has made
-- the call, and the net does not overrule it.
alter table campaigns add column auto_paused_at timestamptz;

-- What the product tells the people of a workspace, in the app. Email and webhooks are later.
create table notices (
  id uuid primary key,
  workspace_id uuid not null,
  kind text not null,
  campaign_id uuid,
  title text not null,
  body text not null,
  created_at timestamptz not null default now(),
  read_at timestamptz
);
create index notices_unread on notices (workspace_id, created_at desc) where read_at is null;
create index notices_by_workspace on notices (workspace_id, created_at desc);

-- Opens and clicks a machine made: security scanners that fetch every link, a click before a
-- person could have read the email. Kept apart so the report can say how many it set aside.
alter table messages
  add column bot_opens int not null default 0,
  add column bot_clicks int not null default 0;
