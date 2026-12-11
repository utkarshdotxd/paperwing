# Configuration

Paperwing reads settings from the environment, optionally layered over a TOML file named by `PAPERWING_CONFIG_FILE`. Every variable is also read under its old `NM_` name; when both are set, `PAPERWING_` wins. A missing or unreadable config file is an error, not a silent fallback.

| Variable | Default | What it does |
| --- | --- | --- |
| `PAPERWING_DATABASE_URL` | none, required | Postgres connection string, for example `postgres://user:pass@host:5432/db`. |
| `PAPERWING_SECRET_KEY` | none, required | 32 random bytes, base64 (`paperwing keys generate`). Encrypts relay passwords, DKIM private keys and feedback-source credentials, and keys the address hashes used for suppressions. **Losing it makes all of those unreadable; changing it breaks them.** Keep it out of backups of the database. |
| `PAPERWING_SECRET_KEY_FILE` | none | Read the key from this file instead. Setting both is an error. |
| `PAPERWING_PUBLIC_URL` | `http://localhost:8080` | The address people reach the product at. It goes into every unsubscribe, confirmation, tracking and form link, so set it to the real `https://` address before sending. No query string. |
| `PAPERWING_LISTEN` | `0.0.0.0:8080` | Address the HTTP server binds. |
| `PAPERWING_AUTO_MIGRATE` | `true` | Apply pending database migrations at start. Turn it off to run `paperwing migrate` yourself. |
| `PAPERWING_TRUST_PROXY_HEADERS` | `false` | Read the client address from `X-Forwarded-For`. Set it **only** behind a proxy you control. While it is off, rate limits key on the peer address, so behind a proxy every public-page request shares one limit. |
| `PAPERWING_METRICS_LISTEN` | off | Serve Prometheus metrics on this address, for example `127.0.0.1:9100`. Keep it off the public network. |
| `PAPERWING_LOG_FORMAT` | `json` | `json` or `pretty`. |
| `PAPERWING_LOG` | `info` | A `tracing` filter, for example `info,paperwing=debug`. A malformed value stops the start. |
| `PAPERWING_WORKER_POOL_SIZE` | `10` | Database connections the worker keeps. |
| `PAPERWING_WORKER_CONCURRENCY` | `4` | Messages one worker tick sends at once for transactional and confirmation mail. |
| `PAPERWING_WORKER_CAMPAIGN_CONCURRENCY` | `32` | Campaign messages in flight to a relay at once. |
| `PAPERWING_PREVIEW_TIMEOUT_MS` | `1500` | How long a segment preview may spend on an exact count before it falls back to an estimate. |
| `PAPERWING_SMTP_CONNECT_MAP` | empty | Dial a relay at a different address than its name, `host:port=ip:port` entries. For private networking. |
| `PAPERWING_WEBHOOK_ALLOW_PRIVATE` | `false` | Allow outgoing webhooks to private, loopback and link-local addresses. Off is the SSRF protection; turn it on only to post to a service on your own network. |

## Run modes

`paperwing serve` answers HTTP and does not send. `paperwing worker` sends and does not serve. `paperwing all` does both. Scale the API with more `serve` replicas; scale sending with `worker` processes. See the README for why they are separate.

## Command line

| Command | Purpose |
| --- | --- |
| `paperwing migrate` | Apply pending migrations and exit. |
| `paperwing keys generate` | Print a new secret key. |
| `paperwing admin create-user --email … [--instance-admin]` | Create an account; the password is the first line of stdin. |
| `paperwing admin reset-password --email …` | Set a password from stdin and sign the user out everywhere. |
| `paperwing admin disable-mfa --email …` | Turn off two-factor sign-in for a locked-out user. |
| `paperwing import interspire\|listmonk …` | Move another system into a workspace. See [migrating.md](migrating.md). |
| `paperwing openapi` | Print the API description as JSON. |

The HTTP API is described by `paperwing openapi`; every operation is also an MCP tool at `POST /mcp` (API key required).
