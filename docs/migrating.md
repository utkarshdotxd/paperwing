# Moving from Interspire or listmonk

`paperwing import` reads the old system's database, read-only, and writes lists, contacts, consent history and opt-outs into one workspace. It is made for a cutover: run it once with `--dry-run`, read the report, run it for real, then run it again at the moment you switch so the unsubscribes made in between come across.

```
paperwing import interspire --workspace acme --dry-run
paperwing import listmonk   --workspace acme --dry-run
```

The workspace must already exist (the slug is the one in its address). The database URL is read from an environment variable so it does not appear in the process list:

| Command | Variable | Example |
| --- | --- | --- |
| `import interspire` | `PAPERWING_IMPORT_MYSQL_URL` | `mysql://user:pass@host/dbname?ssl-mode=disabled` |
| `import listmonk` | `PAPERWING_IMPORT_LISTMONK_URL` | `postgres://user:pass@host/listmonk` |

Interspire also takes `--table-prefix` (default `email_`). An old MySQL server that only speaks TLS 1.0 or 1.1 cannot be reached over TLS from here; add `?ssl-mode=disabled` and reach it through an SSH tunnel or a private network.

Use a database account that can only `select`. The importer never writes to the old system, but nothing about it should have to be trusted for that.

`--dry-run` does the whole job inside one transaction and rolls it back, so its counts are what the real run will do, not an estimate. Both print the report as JSON: what was added, what was already there, and the items that could not be carried over, with the reason. The first 200 such items are listed; `unmapped_total` is the exact count.

## What is kept

The rule is that nothing is lost that would make it legal or sensible to mail someone you should not.

| In the old system | Here |
| --- | --- |
| An unsubscribe | An unsubscribed membership, a per-list suppression (so a form cannot re-add them) and an `unsubscribed` consent row with the original time and address |
| A hard bounce (Interspire: `bounced` set, or a `hard` row; listmonk: a `hard` bounce) | An address-wide `bounced` suppression. Individual soft bounces are not imported, but Interspire marks an address `bounced` once its soft bounces reach its threshold, and that is imported as a bounce |
| A spam complaint (listmonk) | An address-wide `complained` suppression |
| A ban, or a listmonk blocklisted subscriber | A manual suppression for the address or the whole domain |
| A subscriber who never confirmed (Interspire `confirmed` not `1`; a listmonk `unconfirmed` subscriber on a double opt-in list) | A `pending` membership: on the list, not mailed |
| When and from where someone asked and confirmed | Consent rows (`requested` or `subscribed`, `confirmed`) with those times and addresses, marked as an import |
| The same address on several lists | One contact on each of those lists |
| Custom fields | Text custom fields; the value is kept as written |
| Saved templates and newsletters (listmonk: templates and campaign bodies) | Raw-HTML templates, with merge tags rewritten (see below) |
| Interspire autoresponders | **Draft** flows: list joined, a wait, one email. A draft sends nothing; pick its sending domain and publish it. An autoresponder that was paused or limited to a search is noted in the report: that condition is not carried |

Names over 200 characters and field values over 1000 are cut and the report says how many. Interspire stores sign-up addresses in a 20-character column, so an IPv6 address there is lost from the consent row. A bounce and a complaint on the same address leave one suppression (the first written); either blocks it.

Not imported: send history, open and click statistics, segments, forms, and Interspire triggers (date-based triggers need a person to map them to a date field and a flow).

## Rules a re-run follows

- An address that was erased in this workspace is never recreated and gets no suppression.
- A membership that is unsubscribed here stays unsubscribed, whatever the source says. A source unsubscribe reaches a membership that is still subscribed here, with its suppression and consent row.
- A contact already here keeps its own name and attributes; a blank name or attribute is filled from the source.
- A re-run does not promote a `pending` membership to subscribed, even if the person has since confirmed in the old system. Confirm them here or import again into a fresh workspace.
- Lists are found again by their old id, fields by key, contacts by address, templates and flows by name.

## Merge tags

Interspire `%%emailaddress%%`, `%%FirstName%%`, `%%LastName%%` and `%%Your Field Label%%` become `{{ email }}`, `{{ first_name }}`, `{{ last_name }}` and `{{ your_field_label }}`. listmonk `{{ .Subscriber.Email }}`, `.FirstName`, `.LastName` and `.Attribs.name` map the same way. The old unsubscribe link becomes `#`, because every email Paperwing sends already carries its own footer and unsubscribe link: delete the leftover link. Any other tag is left exactly as written and listed in the report. Interspire's own tags would otherwise reach inboxes as literal `%%text%%`, so read that part of the report.

A template that does not compile (listmonk's `TrackLink`, for example) is not imported and is listed with the reason.

## Cutover, per brand

1. `--dry-run`, then read the report. Fix the source data you disagree with.
2. Run it for real.
3. Check the counts against the old system: lists, subscribed, unsubscribed, bounced.
4. Set up the relay and the sending domain (the same relay account keeps its reputation), then verify the domain.
5. Send a small campaign to yourself and to a seed list.
6. Stop sending from the old system, run the import once more to carry across the unsubscribes made since, and move all sending over.
7. Publish the autoresponder flows you still want.

## Things to know

- Double opt-in is switched on for every imported list. It only governs future sign-ups; existing memberships keep the status the source gave them.
- Interspire dropdown, radio and checkbox fields come over as text, because their choices are stored as PHP-serialised settings. Dates come over as the text Interspire stored.
- A ban that covered one Interspire list now blocks every list. That errs on the safe side and is listed in the report.
- Contacts are written in batches of 2,000, each its own transaction, in the lock order of ADR 0005. The per-address lock is not taken; run the import while nobody is editing the workspace.
