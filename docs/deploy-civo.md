# Deploying Paperwing to the Civo cluster

`.github/workflows/civo-deploy.yml` builds `docker/Dockerfile`, pushes `ghcr.io/cruxhubin/paperwing:<short sha>`
(and `:latest`), then applies `k8s/app.yaml` to namespace `paperwing` from the jump box's runner. It runs on every
push to `main` and on demand, and only in `cruxhubin/paperwing`: the same code lives in a personal repository
that never builds or deploys.

## GitHub secrets (cruxhubin/paperwing)

| secret | what it is |
| --- | --- |
| `PAPERWING_DATABASE_URL` | `postgres://paperwing:<password>@<db-shared-prod private IP>:5432/paperwing` |
| `PAPERWING_SECRET_KEY` | the master key: `paperwing keys generate`. **Losing it makes every stored relay password unreadable; keep a copy.** |
| `GHCR_PAT` | a token that may read packages, so the cluster can pull the image |
| `KUBE_SERVER`, `KUBE_TOKEN` | not set by hand: `civo-cluster` writes them after each apply, once the repo is in its `apps` list |

The first two become the Secret `paperwing-env`; `GHCR_PAT` becomes the pull secret `ghcr`. Nothing else is secret:
the other settings are in `k8s/app.yaml`.

## One-time steps outside this repo

1. **Infra repos.** In `cruxhubin/civo-cluster` add the repo to `apps` (creates namespace `paperwing`, the deploy
   login and the NetworkPolicy) and add a second relay beside the Zoho one,
   `relays = { "587" = "smtppro.zoho.com:587", "2587" = "smtp.email.us-ashburn-1.oci.oraclecloud.com:587" }`,
   in both `civo-cluster` and `civo-network` (the lists must match). In `civo-network` add `cruxhubin/paperwing` to
   `runner_repos`. Both changes rebuild the workers, so they need a window. Until port 2587 exists on the workers,
   mail from the pods fails to connect and is deferred.
2. **Database.** On `db-shared-prod`, as `postgres`: `create user paperwing with password '...'`,
   `create database paperwing owner paperwing`, then `\c paperwing` and `alter schema public owner to paperwing`.
   Migrations run when the pods start.
3. **DNS.** Cloudflare, zone `cruxhub.com`: a proxied A record `sometool` to the load balancer's public IP. The
   zone's SSL mode is Full (strict) and the cluster's Origin CA certificate must cover `sometool.cruxhub.com`.
4. **First relay.** Sign in at https://sometool.cruxhub.com and add the OCI relay in the UI with the real host
   `smtp.email.us-ashburn-1.oci.oraclecloud.com`, port 587, STARTTLS and the OCI SMTP credentials. Do not enter the
   worker's address: `PAPERWING_SMTP_CONNECT_MAP` sends that host's connections to the worker's relay, and the
   certificate is still checked against the real host name.

## How mail leaves a pod

Pods cannot reach the internet. Each worker forwards its port 2587 to the OCI SMTP host's 587 as plain TCP. The pod's
`PAPERWING_SMTP_CONNECT_MAP` (`host:port=connect_host:connect_port`, comma separated) opens the connection to
`$(HOST_IP):2587` while STARTTLS, the certificate check and the SNI still use the relay's own host.

## Rolling back

Re-run **Civo: deploy** from `main` with the older short sha in `tag`: nothing is rebuilt, the old image is applied.
Or, from a machine with the deploy login, `kubectl -n paperwing rollout undo deployment/paperwing`. A rollback does
not undo migrations: check that the older image still works against the schema the newer one migrated.
