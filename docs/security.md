# Security model

This describes what Paperwing protects, how, and where the edges are. Report a vulnerability privately through the repository's Security tab ("Report a vulnerability"); do not open a public issue for it. See `SECURITY.md`.

## The invariants

These are tested and are the first thing a change is checked against.

1. **No mail to a suppressed address.** Unsubscribes, bounces, complaints, bans and erasures are suppressions, checked again at send time, not only when a campaign is built. A suppression is keyed by an HMAC of the address, so a leaked table does not name who complained.
2. **One-click unsubscribe is idempotent and needs no login.** Links carry a signed token; replaying one changes nothing.
3. **Secrets never appear in logs or API responses.** API keys and webhook secrets are shown once at creation and stored hashed or encrypted. Relay passwords and DKIM keys are encrypted with `PAPERWING_SECRET_KEY` and never returned.
4. **One workspace never reads or changes another's data.** Every table carries `workspace_id`, every query filters on it, and composite foreign keys keep related rows in one workspace. Roles are viewer, editor, admin, owner, checked on every route.
5. **Erasure is final.** An erased address is tombstoned by hash and is never recreated by an import, a form or an API call.
6. **Consent is provable.** Every list membership change writes an append-only consent row with time, source and, where available, the address and user agent.

## Authentication

Passwords use Argon2. Sessions are cookies with CSRF tokens on unsafe requests. TOTP and passkeys are supported, with recovery codes. Failed logins are rate-limited. API keys are bearer tokens scoped to one workspace and a role, with a per-key rate limit (600 a minute). `paperwing admin disable-mfa` is the recovery path for a locked-out user and needs shell access to the server.

## Outbound requests

Webhooks refuse private, loopback and link-local destinations, resolved at delivery time, unless `PAPERWING_WEBHOOK_ALLOW_PRIVATE` is set. Each delivery is signed in the Standard Webhooks format so the receiver can verify it. Relays are reached over TLS only.

## Public endpoints

Unsubscribe, preference, confirmation, form, open-pixel and click-redirect routes are unauthenticated by design. Their links carry signed tokens, they are rate-limited per client address, and a click redirects only to a URL that was in the sent message.

## Agents and the API

`POST /mcp` accepts an API key only. Each tool call runs one ordinary API operation with that key, so roles, validation and audit apply unchanged. Anything that sends mail needs an explicit `confirm_send: true`.

## Known limits

- The secret key is one key. Rotating it means re-entering the encrypted values.
- Flow run error text is stored as the database reported it and is visible to workspace admins.
- Webhook destinations are checked when saved and again at delivery, and the connection is pinned to the address that was checked. IPv4-in-IPv6 forms (mapped, compatible, NAT64, 6to4) take the verdict of the address they carry.
- A relay's host and port, and a feedback source's endpoint override, are set by workspace admins and are not restricted to public addresses (relays on a private network are normal). Error text that could reveal what such a host answered is shown only to admins, but an admin can still probe the server's own network through them. On a shared instance, treat the admin role as trusted with that.
- Transactional mail (`/tx/send`) is not stopped by an "unsubscribed" record, by design: receipts and password resets must arrive. It is stopped by bounces, complaints, bans and erasures. Only give the editor role to people trusted not to misuse it; the API-key rate limit (600 a minute) is per key, not per workspace.
- Stored idempotency replies are kept for 24 hours and are replayed on the credential that made them even if that user's role was lowered in between. Routes that return a secret are never stored.
- The per-address advisory lock is not taken by the bulk importers (CSV import and `paperwing import`); run them while nobody is editing the same workspace.
- Open tracking is advisory: mail clients that prefetch images and privacy proxies distort it, and the report separates the scanner traffic it can recognise.
