# Running Paperwing

## Install

`docker compose up -d --build` with `docker-compose.yml` runs Postgres, Paperwing (`all` mode) and a local Mailpit mail catcher. [run-locally.md](run-locally.md) walks through it, including the first test email. For a real deployment keep the same three parts and replace Mailpit with your relay (Settings, Relays) and put a TLS-terminating proxy in front of Paperwing. [deploy-civo.md](deploy-civo.md) is one worked example on Kubernetes.

Checklist for a real install:

1. A strong `PAPERWING_SECRET_KEY`, stored somewhere other than the database backups (see below).
2. `PAPERWING_PUBLIC_URL` set to the final `https://` address.
3. Postgres 16 with its own password; do not publish its port.
4. A reverse proxy that terminates TLS. If you set `PAPERWING_TRUST_PROXY_HEADERS`, make the proxy overwrite `X-Forwarded-For`, not append to it.
5. SPF, DKIM and DMARC for each sending domain; the product shows what to publish and checks it.
6. `/readyz` as the readiness probe and `/healthz` as the liveness probe. Point Prometheus at `PAPERWING_METRICS_LISTEN` if you want metrics.

## Backups

Back up the Postgres database with `pg_dump` or continuous archiving, and back up `PAPERWING_SECRET_KEY` **separately**. A database dump without the key restores everything except the encrypted values: relay passwords, DKIM private keys and feedback-source credentials would have to be entered again, and suppression hashes could not be recomputed. A key without the dump restores nothing. Test a restore before you need one: restore into an empty database, start `paperwing serve` against it with the same key, and sign in.

Two snapshot tables are `UNLOGGED` on purpose (selection snapshots, ADR 0003 and 0004). A crash empties them and the product answers "your selection expired, select again". That is not data loss.

## Upgrades

Migrations run on start by default and only move forward. To upgrade: back up, pull the new image, start it. With several replicas, set `PAPERWING_AUTO_MIGRATE=false` and run `paperwing migrate` once first. There are no down migrations; rolling back means restoring the backup.

## Scaling

- More API capacity: more `paperwing serve` replicas behind the proxy.
- More send capacity: more `paperwing worker` processes. They claim work from Postgres with `for update skip locked`, so they do not duplicate sends. The relay's own rate limit (set per relay in the product) is the ceiling, and each relay's limit is enforced across all workers.
- The database is the shared limit. Give it SSD storage and enough RAM to hold the contact table's hot indexes.

## What to watch

- `/readyz` failing: the database pool is exhausted or the database is down.
- Campaigns that pause themselves: the notice shows above every page and names the reason. Complaint rate above 0.3% or hard-bounce rate above 5% (after 100 sent) is the default trigger; edit it under Sending limits.
- A feedback source with an error: Feedback sources shows the last error and the time of the last successful read. Without feedback intake, bounces and complaints from the relay are not seen.
- The audit log records every administrative change.

## Limits worth knowing

Contact imports are capped at 512 MiB per file. API keys are limited to 600 requests a minute. Webhook deliveries retry for 24 hours. Selection snapshots expire after a short time and are swept in the background.
