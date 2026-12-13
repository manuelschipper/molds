# CLI guide

Run `molds <command> --help` for exact arguments. Global `--json` and
`--project <project>` work before or after an ordinary project-scoped command.

## Commands

- `init`: Install, upgrade, and provision molds in local or operator-owned PostgreSQL
- `local`: Back up, stop, or prune upgrade backups of the local PostgreSQL
- `projects`: Create, archive, unarchive, or list projects without changing local selection
- `profile`: Install, inspect, audit, activate, show, or remove profiles
- `create`: Create a mold
- `show`: Read a current mold, section, revision, or revision list
- `list`: Page materialized molds with opt-in fields and named sections
- `title`: Change a title
- `state`: Move a mold to another state
- `states`: Manage one type's states, defaults, initial markers, transition mode and rules, or rename a state
- `types`: Add, remove, rename, list, or choose the default mold type, and manage its edge rules
- `section`: Set, append, or remove a text section
- `set`: Set free-form JSON fields
- `unset`: Remove JSON fields
- `apply`: Replace a complete materialized document
- `edge`: Add or remove a typed directed edge
- `delete`: End a mold with a tombstone revision
- `lease`: Claim, heartbeat, or release work ownership
- `events`: Read, follow, or emit events
- `batch`: Apply multiple operations atomically
- `sql`: Run one bounded read-only query
- `read`: Run named read-only queries in one bounded snapshot
- `session`: Reuse connections through a caller-owned JSON Lines child
- `docs`: List or read built-in and active-profile documentation
- `status`: Report read-only aggregate health and resolved configuration
- `schema`: Print the executable contract and project vocabulary

## Frequently used flags

- `create --type <name>`: Give the mold this type, not the default; only renaming the type changes it
- `create --state <name>`: Start in this state of its type, not the default (initial if restricted)
- `states --type <name>`: Scope any `states` subcommand to this type, not the default
- `types edges allow <type> <edge type> <target type>`: Let the type's molds start these edges; `deny` removes the rule, keeping existing edges
- `states rename <old> <new>`: Rename a state with its markers, rules, and molds, deleted ones included; each mold gets one revision and a `core.state` event after the `core.states` event
- `types rename <old> <new>`: Rename a type with its states, rules, default marker, the edge rules targeting it, and its molds; no mold gets a revision, as its type is not part of its document
- `show --section <name>`: Print only that section's raw content
- `show --revision <n>`: Print the stored snapshot as of revision `n`, without live metadata
- `show --revisions`: List the mold's revisions, not its content
- `list --type <name>`: Only molds of this type; combines with `--state`
- `list --state <name>`: Only molds currently in this state; an unknown name is `invalid`
- `list --since <rfc3339>`: Only molds whose `updated_at` is at or after this timezone-qualified timestamp
- `list --after <id>`: Resume exclusively after this mold in ID order
- `list --limit <n>`: Cap the id-ascending page; default 100, maximum 1000
- `list --fields`: Include each mold's fields object; otherwise omit the key
- `list --section <name>`: Include this exact section name; repeat for more
- `events --limit <n>`: Cap each event page; default and maximum 100
- `lease claim --ttl <secs>`: Seconds until the lease expires by the database clock; default 60, max 86400
- `lease claim --note <text>`: Describe the holder beyond its actor label, on one line of at most 1024 bytes; shown beside `holder` in the claim result, `lease_held`, and `api_v1.leases`. A replay returns the original note; `beat` and `release` keep it

`events --since` takes an `<epoch>:<project>:<sequence>` cursor and is the
lossless change feed. `list --since` filters current molds by `updated_at`:
the database clock read under the project lock, non-decreasing in commit
order, and before the commit. To poll `list`, keep one `--since`
per scan, then resume from its first page's greatest `updated_at` (unchanged
if empty).

The `list` timestamp is full RFC 3339: uppercase `T`, seconds, optional
fraction, and `Z` or a numeric offset (`2026-08-01T10:00:00Z`). Other
forms are refused. A sub-microsecond boundary rounds upward, never admitting
an earlier mold.

## Selecting a project

molds selects a project in this order:

1. `--project <project>`
2. `MOLDS_PROJECT`
3. the nearest parent `.molds-project`

`.molds-project` must contain exactly one valid project name and one LF byte. The
nearest entry is authoritative: malformed, unreadable, symlink, directory, and
other non-regular candidates fail instead of falling through.

A mold id begins with its project and selects it (`batch` by its first id,
`events --mold` by its mold id, `lease claim`/`beat`/`release` by mold id or
token; `lease claim-next` uses normal project selection) over `MOLDS_PROJECT`
and `.molds-project`; only a conflicting `--project` fails.

Project lifecycle commands name their object positionally and do not accept
`--project`. These examples start from a local `molds init`:

```sh
molds init
molds projects create work
test ! -e .molds-project && printf '%s\n' work >.molds-project
molds status --json
molds projects create other
molds projects list
molds --project other list
```

`init` alone uses command-scoped administrator authority. `projects create`
requires an initialized installation and uses app authority; it never installs
the schema. `projects list` uses the read-only API. None of the `projects`
commands writes or removes `.molds-project`.

`projects archive NAME` retires a project without destroying anything, and
`projects unarchive NAME` undoes it; neither runs profile hooks or needs the
profile package. Archive is refused `lease_held` while a lease is live. While
archived, every read works, including `events --follow`; every write except
`lease release`, `api_v1.emit()` included, fails `project_archived`, though a
key stored before the archive still replays. The project leaves
`projects list` (`--archived` lists it), keeps its name, still resolves as a
selection (`status` reports it), and keeps pinning its profile package, which
`profile remove` therefore refuses; activate `default` before archiving to free
it.

`init`, `local`, `projects`, `sql`, `read`, `session` (pass it per request
instead), and `profile install/inspect/remove` reject `--project`. `docs`
accepts it when resolving documentation declared by an active profile.

`status` accepts `--project` and reports the source of the selected project. Its
JSON aggregate exits zero even when `result.issues` is nonempty so partial facts
remain available. Branch on `result.issues` alone: empty means healthy and any
item means unhealthy. See `molds docs status`.

## Rendered and JSON output

`MOLDS_ACTOR` is optional audit text stored on revisions and events. It defaults
to the operating-system username; it is not authentication or authorization.

A JSON section read returns:

```json
{"schema_version":1,"result":"text"}
```

Errors use:

```json
{"schema_version":1,"error":"not_found","exit_code":30,"message":"..."}
```

Branch on `error` or `exit_code`, never the message. See `molds docs errors`.
Use `molds schema --json` for exact result, operation, event, hook, and
extension artifact schemas. It also reports the selected project's durable
profile as `profile` and the current machine's `profile_local` state; this same
state is shared by `status` and `profile show`. `built_in` and `ready` permit
writes, while `missing` and `modified` do not.

Post-write hook failures leave committed results on stdout and emit
schema-backed warnings on stderr.

`molds docs` lists curated entries and any topics from the selected project's
active profile. Specialist built-ins remain linked from them. JSON contains
`name` and `summary`.

## Safe writes

Most writes accept:

- `--idempotency-key <key>` for retry safety (max 1024 bytes);
- `--base-revision <n>` to reject stale changes;
- `--lease <token>` to prove the caller still owns claimed work.

A lease covers one mold. `edge --lease` checks the token against `<from>`
only; one claimed on `<to>` fails `lease_stale`. `batch --lease` must touch
exactly one existing mold and create none, plus any moldless `emit`
operations; otherwise it is `invalid`.

Document writes to an existing mold require `--base-revision`, which reads
and write results report. Only `section append` and `edge` (an edge revises
`<from>`) are lock-free and take it optionally. Append joins nonempty
normalized old and new content with `\n\n`. `apply` compare-and-swaps on its
header and reports what it deleted in `removed`. A failed guard exits 20 with
`current_revision` and, for an earlier base, `changed` and `target_changed`
(overlap with guarded writes only, not what you read). When false, `--rebase`
(`title`, `state`, `set`, `unset`, `section set`, `section remove`, `batch`)
applies at `current_revision`; use it only if `changed` leaves your decision
valid.
A `batch` applies its JSON operation array in one transaction, runs hooks once,
and creates at most one revision per changed mold. Each of its document
operations on a mold that already existed must carry `base_revision`, and
every operation touching that mold repeats the same pre-batch value; omitting
it rejects the whole batch as `invalid`, naming the operation and mold. Only
`section_append`, edges, and molds the batch itself creates omit the guard,
and an aliased new mold refuses one. A failing operation, even a malformed
value, reports its zero-based `operation_index`, named `$[INDEX]` in the
message. Document-write JSON results contain `id`, `revision`, `changed`, and
`reused`. Batch `writes` give each mold's final `revision` and whether it
differs from its pre-batch value (`changed`). Each
document operation separately reports whether it changed the staged document,
so canceling operations may report `true` while the aggregate is `false`. A
net no-op retains the current revision and emits no document-change event.

An edge whose `from` mold's type is `restricted` is added only when one of
that type's edge rules names its edge type and the `to` mold's type;
otherwise `edge add` and batch `edge_add` exit `policy_veto`. Rules are
checked only when an edge is added, so changing them removes no edge.

A write whose requested end state already holds, such as `edge add` of an
existing edge, `types add` or `states add` of an existing name, a repeated
`types rename` or `states rename` (old name absent, new one present), or `edge
remove`, `types remove`, `states deny`, `unset`, or `section remove` of an
absent target, exits 0 with
`changed: false` once its guards pass; it emits no event and runs no hooks.
`lease release` is the exception: a token that holds no lease fails
`lease_stale`. `edge` returns
`<from>`'s document-write result; `types` and `states` results contain `changed` and
`reused`, and a `rename` adds `molds`, the number of molds it moved; batch edge
results contain `from`, `to`, and `changed`. Renames need the `default`
profile; a custom profile renames through a new version (`molds docs extending`).

## Reading and querying

`list` enumerates a project's materialized molds in numeric-ID order, with
inclusive `--state`/`--since` filters and an exclusive `--after <id>` cursor.
Its JSON result contains `molds`, `has_more`, and `next_after`. While `has_more` is true,
repeat unchanged filters and projection flags with
`next_after`; it is null exactly when complete.

Fields are absent unless `--fields` is present. Sections are absent unless at
least one exact `--section <name>` is requested. Duplicate names are harmless,
missing names produce `"sections":[]`, and matches retain stored order rather
than flag order. Empty requested fields remain `"fields":{}`. Every mold
always includes `id`, `title`, `type`, `state`, `revision`, `created_at`, and
`updated_at`.

```bash
after=
while :; do
  page=$(molds list --fields --section Output --limit 20 \
    ${after:+--after "$after"} --json) || exit
  printf '%s\n' "$page" # consume this complete page
  jq -e '.result.has_more' >/dev/null <<<"$page" || break
  after=$(jq -er '.result.next_after' <<<"$page")
done
```

A `list --json` success envelope is at most 256 KiB before its terminating
LF and contains the longest complete nonempty prefix that fits. Byte-limited
pages set `has_more` and resume after the last returned mold; no mold is
split or skipped. If the first requested projection cannot fit, exit 32
`projection_too_large` names it in `mold`; omit fields, select fewer sections,
or use `show`. Human mode writes one complete mold JSON object per stdout
line and writes a continuation notice to stderr only while incomplete; JSON
mode writes one envelope and no pagination notice.

Each page is one transactionally consistent snapshot, not a cross-page
snapshot. Mold sequence numbers never change, later inserts may appear, and updates
may change projected values or filter membership. Filtered traversal is
complete only while membership is quiescent. Pre-write hooks read `list`
through `api_v1` and see committed state without waiting for the in-flight
project writer. Ordinary application calls use private storage.

`show` reads one complete mold or its history. Arbitrary queries use
database-wide `sql`, which rejects `--project`. To stay fast on large
histories, filter by `project_id = (select project_id from api_v1.projects
where project = …)` and `seq` or `mold_seq`, never the computed `project`,
`id`, or `mold` text, and read the newest row with `order by seq desc limit 1`,
not `max(seq)`. Filter events by `project_id`, `mold_seq`, `event_type`, and a
seq cursor. An unanchored `payload->>'content' like '%…%'` scans every row:
bound it to events after your last processed seq. `project_id` is
installation-local: never carry one to another database.
Queries are read-only with row, byte, and time caps. Sessions pin
`TimeZone=UTC` and ISO `DateStyle`: casts and date arithmetic use UTC.

```sh
molds sql 'select id, title from api_v1.molds_meta where project_id =
  (select project_id from api_v1.projects where project = $1) order by id limit 20' --param work --json
```

Repeat `--param TEXT` to bind text values to `$1`, `$2`, … in order. Values
are sent separately from SQL; quotes and SQL syntax in them stay data. The
parameter count must match or the query fails `invalid`. Single-quote SQL in
the shell to preserve `$1`; use `--param="$value"` for values starting with
`-`. PostgreSQL must be able to infer placeholder types when validating the
statement: use an explicit cast such as `$1::text` where needed. Values bind
as text; SQL can cast them, for example `$1::integer`. `read` has no parameters.

Each row is PostgreSQL's `jsonb` for it, compact but undecoded: a `numeric`
keeps every digit (read large ones with an exact parser) and keys follow
`jsonb` order. Duplicate column names are refused as `invalid`. One trailing
semicolon is allowed; nothing may follow it, not even a comment. The pinned
settings are starting values: a query may change settings with `set_config`
for the rest of its transaction; the timeout already armed for it and the
read-only transaction still bound it.

The JSON result's `truncation` field is `null` when the result is
complete, `row_cap` at the row cap (`--limit N`: default 100, at most 1000),
and `byte_cap` at the 256-KiB cap. A
query with syntax, permission, or malformed-input errors fails `invalid`.
Cancellation or the 5-second cap fails `environment` (exit 1), and molds
does not repeat the query itself: retry with backoff; if it repeats, bound the
scan with `project_id`. Use
`list` for cursor-paged selected fields/sections. Bulk analytics, arbitrary
joins, or one cross-page snapshot still belong on a direct read-only
PostgreSQL connection.

These scripts follow the README's `molds-ready` pattern. Set `MOLDS_PROJECT`
explicitly; `sql` does not use the directory binding. Each bounds its scan
with `project_id` and its rows with `limit`.

Search titles and current section content for a case-insensitive literal
substring, supplied as the script's first argument (`%` and `_` stay literal):

```sh
#!/bin/sh
exec molds sql '
select m.id, m.title
from api_v1.molds m
where m.project_id = (select project_id from api_v1.projects where project = $1)
  and (strpos(lower(m.title), lower($2)) > 0
    or exists (select 1 from jsonb_array_elements(m.sections) as s(section)
               where strpos(lower(s.section ->> 1), lower($2)) > 0))
order by m.seq
limit 20' --param "$MOLDS_PROJECT" --param="$1"
```

Read the project's most recently updated molds, with sequence breaking ties:

```sh
#!/bin/sh
exec molds sql '
select m.id, m.title, m.updated_at
from api_v1.molds m
where m.project_id = (select project_id from api_v1.projects where project = $1)
order by m.updated_at desc, m.seq desc
limit 20' --param "$MOLDS_PROJECT"
```

Page through the project's leases by their key, `(mold_seq, purpose)`. Start
with `0` and an empty purpose, then pass the last row's `mold_seq` and
`purpose`. The last page is the one whose `truncation` is `null` with fewer
than 500 rows; a `byte_cap` page is shorter but not last:

```sh
#!/bin/sh
exec molds sql '
select l.mold, l.mold_seq, l.purpose, l.holder, l.deadline
from api_v1.leases l
where l.project_id = (select project_id from api_v1.projects where project = $1)
  and (l.mold_seq, l.purpose) > ($2::bigint, $3::text)
order by l.mold_seq, l.purpose
limit 500' --limit 500 --json --param "$MOLDS_PROJECT" --param "${1:-0}" --param "$2"
```

### Grouped snapshot reads

`read --stdin` or `read --file PATH` takes an object with 1–16 ordered queries.
Names must be nonempty and unique. Like `sql`, it rejects `--project`.

```sh
molds read --stdin --json <<'EOF'
{"queries":[{"name":"molds","sql":"select id, title from api_v1.molds where project_id = (select project_id from api_v1.projects where project = 'work')"}]}
EOF
```

A query may set `"limit"`, its row cap like `sql --limit` (default 100, at
most 1000). The envelope contains `result.results` in request order, each with
`name`, `rows`, and `truncation` (`null`, `row_cap`, or `byte_cap`). Rendered output is named JSON Lines. Failures leave stdout empty. Queries share one read-only REPEATABLE READ
transaction, never shared across requests. Cancellation or the five-second
group deadline fails `environment`, with the same retry guidance as `sql`.
Bounds: `molds docs operations`.

## Events

Bare `events` returns a bounded recent tail, not complete history.

```sh
molds events --from-start --limit 100 --json
molds events --since '<epoch>:work:<sequence>' --limit 100 --json
molds events --follow --since '<cursor>' --limit 100 --json
molds events --type ext.ci.finished --since '<cursor>' --json
molds events --section Review --since '<cursor>' --json
molds events emit ext.ci.finished '{"mold":"work-1"}'
printf '%s' '{"mold":"work-1"}' | molds events emit ext.ci.finished --stdin
molds events emit ext.ci.finished --file payload.json
```

Event emission requires exactly one JSON source: the positional `<JSON>` value,
`--stdin`, or `--file <path>`. Each source is capped at 256 KiB of raw UTF-8
input, including JSON whitespace, and must contain exactly one JSON value.
`--file -` names a literal file; use `--stdin` for standard input.

`--follow` requires a direct connection because transaction-mode poolers do
not preserve LISTEN state. Treat notifications as wake-up hints; cursors carry
correctness. A cursor from an obsolete epoch, one ahead of the stream head, or
one at or below the head that names no event exits 24 with `reset_required` and
`start_cursor` on stderr.

Every event result contains `resume_cursor`, `has_earlier`, and `has_more`.
Forward readers continue from `resume_cursor` while `has_more` is true. Bare
recent-tail reads always set `has_more` false. `has_earlier` says events exist
before the page: a recent tail omitted them, or a forward read resumed past
them. A commit after a caught-up page can still appear on the next request. Rendered output labels all three after the events.

`--type TYPE` and `--section NAME` filter every read, also with `--mold` and
each other. `--section` keeps the `core.section_set`, `core.section_append`,
and `core.section_remove` events that wrote that section name; a `--type`
beside it must be one of the three. Unless `has_more`, a typed or section
page's `resume_cursor` is the stream tail, past skipped events: empty pages
move it too.

## Local files

- Directory binding: `.molds-project`
- App URL saved by local `init`: `~/.molds/database-url`
- Local PostgreSQL binaries, cluster, superuser URL, and log: `~/.molds/postgres/`
- Installed profiles: `~/.molds/profiles/`
- Extension state: `~/.molds/extensions/`

## External commands

PATH executable `molds-standup` becomes the extension command `molds standup`.
A profile command of the same name, declared by the active profile, wins;
built-ins cannot be shadowed. `molds docs extending` gives the dispatch,
input/output, and credential contract.
`molds docs concepts` explains the data model. `molds docs agent` is the
copy-ready primer.

## Caller-owned sessions

`molds session` reads UTF-8 JSON Lines requests on stdin and writes only response
frames on stdout. Arguments are literal CLI arguments without the executable
name; no shell is involved. Each request has a nonempty `id` (at most 128 UTF-8
bytes, unique for the lifetime of that child), `argv`, and optional `stdin`
text. Supply `stdin` exactly when the command uses `--stdin`. All operations
use JSON output regardless of whether argv includes `--json`.

```sh
printf '%s\n' '{"id":"1","argv":["sql","select 1"]}' | molds session
```

A response contains `id`, numeric `exit_code`, the usual version-1 `envelope`,
a separate `warnings` array of post-write hook warnings, and `terminal`. Frames without a usable
id return `id: null`; duplicate ids fail without dispatch. Ordinary
errors return `terminal: false`, so the caller can issue another request.
`terminal: true` ends the session and can indicate an uncertain write outcome.
An input frame is at most 4 MiB including LF; a response frame is at most 16 MiB
including LF. Oversize input or output terminates explicitly, without a
successful truncated response. Existing per-command input and result limits
also apply. A response overflow can occur after a write commits.

Supported commands are `schema`, `status`, `sql`, `read`, `show`, `list`,
every mold write, `events` (including `emit`, excluding `--follow`), `lease`,
`batch`, and `profile show/inspect/audit/activate`. Interactive commands, help,
external command dispatch, installation/provisioning, and
recursive sessions are unsupported. `molds schema --json` exposes
`session_commands` and the `session_request` and `session_response` JSON Schemas.

Pass `--project` per request, not at launch. Without it, ordinary selection
applies; one request's `--project` never becomes the next one's default. Actor and credential authority are
fixed at startup. Startup configuration errors go to stderr and exit nonzero.
See `molds docs operations` for scheduling and disconnect recovery.

`molds session --lifetime-fd N` ties the session to its owner: pass the read
end of a pipe whose write end only the owner holds, at any descriptor but 0
(requests). When N reaches EOF or fails to read, the session stops at once,
even mid-request: it terminates every hook and auditor it started with its
process group and the descendants that left it by `setsid` while their
parent lived, then ends as SIGTERM would end it. Uncommitted work rolls back;
a write that already committed loses its response, so resolve it with the
original idempotency key. Bytes written to N are ignored and no child
inherits it. An N not open for reading fails `invalid` (2) before any request
is read. Without the flag, stdin EOF between requests still ends the session.
