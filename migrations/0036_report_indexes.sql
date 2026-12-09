-- SPDX-License-Identifier: AGPL-3.0-only

-- Report v2: the recipient lists page through a campaign's opened and clicked messages, newest
-- first. Without these, each page sorts every opened (or clicked) message of the campaign.
--
-- Partial, so a message nobody opened or clicked costs nothing. Not `concurrently`:
-- `sqlx::migrate!` wraps a migration in a transaction (as `0033` says). `messages` is small at
-- launch, and an index build blocks writes to it only while it runs.
--
-- No column and no foreign key: the graph ADR 0005 rules on is unchanged.

create index messages_opened on messages (campaign_id, opened_at desc, id desc)
  where opened_at is not null;
create index messages_clicked on messages (campaign_id, clicked_at desc, id desc)
  where clicked_at is not null;
