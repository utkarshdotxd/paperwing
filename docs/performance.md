# Performance

Spec section 9 sets targets for a **reference box**: one VM with 8 vCPU and 32 GB RAM, running Paperwing (`all` mode) and Postgres together. **Nothing in the table below has been measured on that box.** Every figure is from a developer laptop: a WSL2 VM with a 4 GB memory cap and Postgres on the same machine as the test, which makes the figures a floor for a dedicated database, but not a proof for the reference box. The release gate in the spec ("the section 9 benchmarks pass") is met when the commands below are run on the reference box and print the figures in the last column.

| Target (section 9) | Measured on the laptop VM | Command |
| --- | --- | --- |
| Send, 1,500 emails/s sustained, with personalisation | 3,173 to 3,403/s, 100,000 messages through a sink relay, DKIM-signed | `cargo test --release --test campaign_bench -- --ignored --nocapture` (see the file for the CPU cap) |
| Click redirect, p99 under 20 ms at 5,000 req/s | **Not met**: 1,100 req/s, p99 224 ms at 64 in flight; with `synchronous_commit` off 1,930 req/s, p99 45 ms | `cargo test --release --test perf_endpoints the_click -- --ignored --nocapture` |
| One-click unsubscribe applied in under 5 s | p99 9 ms, in-process | `… --test perf_endpoints the_one_click -- --ignored --nocapture` |
| API list page, p95 under 150 ms | p95 2 ms server time, 100,000 contacts. Not measured at the target data size | `… --test perf_endpoints the_contacts_list -- --ignored --nocapture` |
| Import, 1M-row CSV under 2 min | **Not met**: 323 to 468 s (2.7 to 3.9 times over). See `.scratch/email-platform/m1c-decisions.md` | `cargo test --test import_perf -- --ignored --nocapture` |
| Memory, idle under 100 MB | 18 MiB resident, `all` mode, freshly started | `docker stats` |
| UI app shell under 150 KB compressed | Checked on every CI run | `pnpm --dir web check:bundle` |
| Campaign launch at 5M recipients, under 5 min | Not measured | |
| Segment count preview at 10M contacts, p95 under 2 s | Not measured | |
| Daily capacity 5M emails | Follows from the send rate if the relay allows it; not run for a day | |
| Install to first test email under 10 minutes | Not timed; the steps are in [run-locally.md](run-locally.md) | |
| UI first load, page switch and INP | Not measured | |

`NM_PERF_REFERENCE=1` and `NM_BENCH_REFERENCE=1` make the benchmarks assert the section 9 figure instead of only printing it. They are `#[ignore]`d so that CI, whose clock is shared, never flakes on them; run them by hand on the reference box and after any change to a hot path.

## Where the click redirect spends its time

A click does two database round trips: a read of the frozen link table, and one statement that updates the message and upserts `message_clicks`. At 64 requests in flight on a 20-connection pool the write is the limit, and turning `synchronous_commit` off (no wait for the disk on each commit) lifts it from 1,100 to 1,930 req/s. If the reference box misses 5,000 req/s, the next step is to take the write off the request path: answer the redirect after the read, and apply clicks from a bounded queue in batches, grouped by message. That changes when a click becomes visible in the report from "before the redirect" to "within a fraction of a second", and it is not built, because it should be driven by a measurement on the reference box and not by this laptop.
