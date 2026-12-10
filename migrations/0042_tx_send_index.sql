-- Transactional sends (M5b): the jobs that still hold a message and an address.
--
-- A `tx_send` job's payload is the whole rendered message and its recipient, and is wiped the moment
-- the job ends. This index holds only the rows not yet wiped (a wiped payload has no `to`), so it
-- stays small however many sends there have been, and serves the two things that look for them: an
-- erasure, which must find every waiting or unwiped message to one address, and the sweep that wipes
-- what a stopped worker left behind.
create index jobs_tx_unwiped on jobs (workspace_id) where kind = 'tx_send' and payload ? 'to';
