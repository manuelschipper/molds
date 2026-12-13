## molds CLI

The molds CLI stores **molds** in named projects: titled documents with a
type, a state, JSON fields, ordered sections, typed edges, and revisions. Use
`--json` when a program reads the output.

### Project selection

Order:

1. `--project NAME`
2. `MOLDS_PROJECT`
3. nearest parent `.molds-project`

A mold ID begins with its project and selects it over `MOLDS_PROJECT` and
`.molds-project`; only a conflicting `--project` is refused. Project lifecycle
commands (`molds projects create NAME`, `molds projects archive NAME`,
`molds projects unarchive NAME`, `molds projects list`) take the project
positionally, not `--project`.

Check `molds status --json` before writing `.molds-project` (`NAME` plus LF) so
you never overwrite an existing binding. Descendants inherit the nearest file;
an invalid one fails rather than falling through. It holds no credentials or
policy and may be checked in.

### Read molds

```sh
molds --project NAME list --json
molds --project NAME list --type TYPE --state STATE --limit N --json
molds --project NAME list --since 2026-08-01T10:00:00Z --json
molds --project NAME list --after ID --limit N --json
molds --project NAME list --fields --section SECTION --limit N --json
molds --project NAME list --after ID --section SECTION --limit N --json
molds show ID --json
molds show ID --section SECTION
molds show ID --revisions --json
molds show ID --revision N --json
molds --project NAME types list --json
molds --project NAME states list --type TYPE --json
molds --project NAME types edges list TYPE --json
molds sql "select id, title from api_v1.molds where project_id = (select project_id from api_v1.projects where project = 'NAME') limit 20" --json
molds read --file PATH --json
```

`list` is ordered by mold ID, defaults to 100, and caps at 1000. Fields appear
only with `--fields`; sections only for repeated exact `--section` names, in
stored order. JSON results carry `molds`, `has_more`, and `next_after`. While
`has_more` is true, repeat filters and projections with exclusive `--after
<next_after>`. `--since` takes RFC 3339 with seconds and explicit timezone. To
poll, keep one `--since` per scan, then start the next at the greatest
`updated_at` on its first page (unchanged if empty). Deleted molds leave
`list`; watch `core.delete` events. JSON envelopes hold only complete molds, at
most 256 KiB before LF. Exit 32 `projection_too_large` carries `mold`; narrow
the projection or use `show`, never skip it with `--after`. Pages are not a
cross-request snapshot.

`show --revisions` lists history and `--revision N` prints one snapshot; after
`delete`, they are the only way to read it. Project **types** each own their
states, rules, and mode; `types list` names them and the default. `states list`
shows one type's states and, in `restricted` mode, allowed moves (default type
without `--type`). `types edges list` shows edge rules: in `restricted` mode
molds start only listed `(edge type, target type)` pairs.

`sql` runs one read-only statement over `api_v1` views (`molds`, `molds_meta`,
`documents`, `edges`, `events`, `blocks`, `leases`, `types`, `states`,
`transitions`, `edge_rules`); `read` runs up to 16 named queries in one
snapshot from `{"queries":[{"name":"...","sql":"..."}]}`. Both are
database-wide: filter `project_id` (`molds docs cli` has fast forms). Queries
cap at 100 rows (`sql --limit N` or `"limit"`, max 1000), 256 KiB, and 5 s, and
report truncation.

### Read events

```sh
molds --project NAME events --from-start --limit N --json
molds --project NAME events --since CURSOR --limit N --json
molds --project NAME events --follow --since CURSOR --limit N --json
molds events --mold ID --follow --json
molds --project NAME events emit ext.ci.finished --file PATH --idempotency-key KEY --json
```

Event pages default and cap at 100. Resume from `resume_cursor` while
`has_more` is true. `has_earlier` means events exist before the page (a recent
tail omitted them, or a forward page resumed past them). Exit 24 carries
`start_cursor`; discard derived state and rebuild from it. `emit` publishes
only `ext.*` event types.

### Write molds

```sh
molds --project NAME create "TITLE" --type TYPE --state STATE --idempotency-key KEY --json
molds title ID "TITLE" --base-revision REVISION --json
molds state ID STATE --base-revision REVISION --json
molds set ID KEY=JSON --base-revision REVISION --json
molds unset ID KEY --base-revision REVISION --json
molds section set ID SECTION \
  --stdin --base-revision REVISION --idempotency-key KEY --json
molds section append ID SECTION --file PATH --idempotency-key KEY --json
molds section remove ID SECTION --base-revision REVISION --json
molds edge add FROM TYPE TO --json
molds edge remove FROM TYPE TO --json
molds delete ID --base-revision REVISION --json
```

`section set` replaces or creates; `section append` joins nonempty old and new
content with `\n\n`. Pass exactly one of `--stdin` or `--file PATH`. Prefer
them to `apply` for one section. `set` values are JSON (`KEY=null` stores null;
`unset` removes the key). `core.` keys are reserved; name yours
`ext.<name>.<key>`. Edge endpoints share a project. `create` defaults to the
project's default type and that type's default state. Type never changes;
`state` moves only among its type's states.

`delete` tombstones a mold: it leaves `list` and `show`, later writes fail
`not_found`, outgoing edges and leases end, and its ID is never reused. Refused
while other molds have edges to it.

Every write result carries the new `revision`; pass it as the next
`--base-revision` instead of re-reading. A no-op write succeeds with
`changed: false` and no new revision.

For a whole-document edit, edit exact `show` output, then apply:

```sh
molds show ID >mold.md
molds apply ID --file mold.md --idempotency-key KEY --json
```

To add a section, insert before `<!-- molds:end -->`:

```text
<!-- molds:section "SECTION" -->
Content
```

The marker starts at column 0; its name is a unique case-sensitive JSON string,
and content runs to the next marker. Keep the `revision:` header and
`<!-- molds:end -->` intact. `apply` replaces the whole document, deleting
absent fields and sections (listed in `removed`). See `molds docs grammar`
before changing other structure.

### Atomic multi-operation writes

```sh
molds --project NAME batch --stdin --idempotency-key KEY --json
```

`batch` applies a JSON array of operations in one transaction under one
idempotency key. Every document operation on an existing mold must carry that
mold's pre-batch `base_revision` (omitting it fails `invalid`); only
`section_append`, edges, and molds created in the batch (`"as": "child"`, later
`"$child"`) omit it.

```json
[{"op":"create","title":"TITLE","as":"child"},
 {"op":"edge_add","from":"$child","edge_type":"part-of","to":"ID"}]
```

`molds batch --help` lists operations; `molds schema --json` has their shapes.

### Concurrency and idempotency

Document writes to an existing mold require `--base-revision REVISION` (`apply`
reads it from the document header; `section append` and `edge`, which revises
FROM, are lock-free) and fail `cas_conflict` when stale. The error reports
`current_revision` and, for an earlier base, `changed` and `target_changed`:
whether changes since the base overlap the title, state, fields, sections, or
edges its guarded writes touch, and nothing about what you read. When false,
retry at `current_revision` or `--rebase` (`apply` and `delete` lack it) only
if your decision still holds given `changed`: fine for an independent edit
(setting a field after a `Log` append), but re-read before acting on changed
content (closing a task after `Spec` changed). When true, re-read.

With several writers: append to shared logs with unguarded `section append`,
and claim a lease when one worker must own a `(mold, purpose)`. Prefer one mold
per unit of work over many writers on one hot mold.

Choose a unique `--idempotency-key` before sending any write you might retry.
Keys are nonempty (max 1024 bytes), project-scoped, and permanent. An exact
replay returns the stored result; different input fails `key_mismatch`. A
failed request binds no key. `events emit` and `api_v1.emit()` keys use a
separate namespace.

### Leases

```sh
molds lease claim ID PURPOSE --ttl SECONDS --note TEXT --json
molds --project NAME lease claim-next PURPOSE --type TYPE --state STATE --ttl SECONDS --json
molds lease beat TOKEN --json
molds lease release TOKEN --idempotency-key KEY --json
```

`claim` returns a token, deadline, and `claimed_revision` for `(mold,
purpose)`. `--ttl` defaults to 60 (max 86400); beat about every TTL/3. PURPOSE
defaults to `work`. `--note` describes the holder (one line, max 1024 bytes)
and appears in `api_v1.leases` and `lease_held` (with `holder` and `deadline`).
A claim's key belongs to its actor (another actor fails `key_mismatch`). A
replayed claim reports `live: false` once gone. Only `beat` renews; `--lease
TOKEN` asserts the lease after `--base-revision` and fails `lease_stale` when
expired or released. Empty `claim-next` (`claim: null`) binds no key, so poll
again; it skips locked molds, so queues can look briefly empty.

### Profiles

Every project has one profile (`default` is unrestricted; custom profiles own
vocabulary, commands, docs, and hooks):

```sh
molds profile show --project NAME --json
molds profile install PATH --json
molds profile inspect NAME@VERSION --json
molds profile audit NAME@VERSION --project NAME --json
molds profile activate NAME@VERSION --project NAME --idempotency-key KEY --json
molds profile activate default --project NAME --json
molds profile remove NAME@VERSION --json
```

Install/remove are local and reject `--project`. Activation uses app authority.
If the exact active package is unavailable, reads and `events emit` work, but
other mutations fail `profile_unavailable`.

### JSON and errors

`MOLDS_ACTOR` labels revisions and events (one line, max 200 bytes; defaults to
OS username); give each agent its own and keep any value a launcher set. It is
not authentication or authority.

A JSON section read prints to stdout:

```json
{"schema_version":1,"result":"text"}
```

With `--json`, failure goes to stderr:

```json
{"schema_version":1,"error":"not_found","exit_code":30,"message":"..."}
```

Branch on `error` or `exit_code`, never `message`. Failed writes exit nonzero
and explain why only on stderr; committed writes exit 0 and emit post-write
hook warnings only on stderr. Never discard stderr from a write.

Three retry cases (`molds docs errors`):

- Reads: retry with backoff (one-shot reads already retry brief connection
  failures; e.g., failed `molds show ID --json` or timed-out `molds sql ...`).
- Writes that failed closed (molds reports nothing written): retry with backoff
  (e.g., `budget_exceeded`, or `environment` for a busy write lock; reuse
  `--idempotency-key` if sent).
- Writes with an uncertain outcome (`environment` after the request may have
  reached the database, or a `molds session` response with `terminal: true`):
  retry only by replaying the exact original request with its original
  `--idempotency-key` (e.g., repeat `molds section append ID SECTION --file
  PATH --idempotency-key KEY --json`). For a write sent without a key, read
  durable state first (`molds show ID --json`, `molds events --mold ID --json`)
  and only then decide.

Never retry `invalid`, `not_found`, `project_archived`, or `policy_veto`
(pre-write hook, state rule, or edge rule refusal) unchanged. `cas_conflict`,
`lease_held`, and `lease_stale` need a re-read, wait, or new claim.

### Reference

```sh
molds COMMAND --help
molds docs
molds docs concepts
molds docs cli
molds docs journey
molds docs errors
molds docs grammar
molds status --json
molds schema --json
```

`status` preserves partial facts without writes (exit 0 for renderable facts).
Inspect `result.issues` (empty means healthy, any item unhealthy) and
`result.project` (`null` means pass `--project` or set `MOLDS_PROJECT`).
