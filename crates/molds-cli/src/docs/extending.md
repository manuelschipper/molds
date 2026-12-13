# Extending

molds has ordinary `molds-<name>` extensions, project-owned profiles,
event-stream watchers, and PostgreSQL objects in extension-owned schemas.
Profiles may declare synchronous pre-write and post-write hooks. Installed code is trusted and
can read every project exposed by its credential. Slow work belongs in a watcher.
The hook and schema examples use `psql` and `jq`; the local PostgreSQL bundles
no client tools.

## Extension commands

Put a `molds-standup` executable in an absolute `PATH` directory; relative
and empty entries are skipped:

```sh
#!/bin/sh
exec molds sql '
select id, title from api_v1.molds_meta
where project_id = (select project_id from api_v1.projects where project = $1)
  and state = $2
order by seq' --param "$MOLDS_PROJECT" --param open
```

After `chmod 700 molds-standup`, `molds standup` works without registration or
a reload. Arguments after `standup` are forwarded unchanged; global `--json`
adds `--json` if absent. Stdout and stderr stream
unchanged, the exit status passes through, and Unix termination signals sent
to molds are forwarded to the child. Builtins win name collisions; a profile
command of the selected project wins an extension command.

The command gets app as `MOLDS_DATABASE_URL` for nested molds commands and ext
as `MOLDS_EXT_URL` for `api_v1` access with `psql` or a driver; admin and ro are
absent. Nested
`sql`/`read` (also in sessions) use ext in read-only transactions. molds also
sets `MOLDS_PROJECT`, `MOLDS_INSTALLATION_ID`, and `MOLDS_BIN` (the molds
executable). The caller's `MOLDS_ACTOR` and ordinary variables remain
inherited; `HOME` is an isolated temporary directory.
`MOLDS_PROFILES_DIR` pins recursive commands to the active package snapshot;
`MOLDS_HOST_PROFILES_DIR` lets nested `profile activate` resolve installed packages.
molds sets `MOLDS_EXTENSION_STATE_DIR`, the persistent operational asset root,
to `~/.molds/extensions`.

## Hooks

Only the project's active profile declares hooks; its manifest arrays define
phase and order.
Hooks get one JSON envelope on stdin with `envelope_version`,
`phase`, `project`, ordered `operations`, `actor`, `proposed_states`, aliases, and
post-write `new_revisions`. Each operation has `op`, `id`,
`base_revision`, and a bounded `payload`. A truncated payload names its
original byte count; each proposed-state file, one per mold the write revises
(an edge revises only its `from` mold), holds the canonical JSON
`document` and `meta` objects of `show --json`; read it directly. A
proposed state's `committed` names a file of the same form holding the mold
as `show --json` printed it before the write, or is null for a mold the write
creates; compare the two instead of running `molds show`. The envelope has no size cap; it grows with a batch. Hooks get
the installation ID. Their `MOLDS_ACTOR`, `hook:<name> for <actor>` cut to
200 bytes, labels their own writes; envelope `actor` is the writer.
Pre-write hooks and auditors get ro as `MOLDS_DATABASE_URL`. Post-write hooks
and profile commands get app there and ro as `MOLDS_RO_URL`: their nested
reads use ro and `api_v1`, their governed writes use app. Admin and ext are
never passed; a hook or auditor running `events emit` or an external command,
or a profile command running `events emit` or an extension command, fails
`invalid`.
Pre-write hooks get `MOLDS_IN_HOOK=1`; exit zero allows the write and nonzero
vetoes it. Post-write hooks run after commit, at most once; their nested
writes run the active profile's hooks. `MOLDS_HOOK_DEPTH` counts nesting from 1; a write at depth
8 fails `invalid`, so hooks must skip their own writes.
`MOLDS_HOOK_DEADLINE` is when the hook is stopped, in Unix ms: SIGTERM,
then SIGKILL after 1 s, or when molds is told to stop. A nested hook gets no
later one. Both bounds are cooperative: pass both variables on.
`molds schema --json` has the exact `hook_envelope` and `event` shapes.

Hooks accept `match` (`ops`, `types`, `to_states`; one op must match all); pre-write hooks also take `scope` (`project` default, or `mold`).

This pre-write hook rejects a create when its actor created a mold
in the project in the last ten seconds. Event times never decrease in seq
order, so it reads only the events after the newest older one:

```sh
#!/bin/sh
set -eu
input=$(cat)
test "$(printf '%s' "$input" | jq -r '.phase')" = pre_write || exit 0
mold=$(printf '%s' "$input" |
  jq -r '[.operations[] | select(.op == "create") | .id][0] // empty')
test -n "$mold" || exit 0
project=${mold%-*}
actor=$(printf '%s' "$input" | jq -r .actor)
recent=$(psql "$MOLDS_DATABASE_URL" -XAt -v ON_ERROR_STOP=1 \
  -v project="$project" -v actor="$actor" <<'SQL'
select project_id from api_v1.projects where project = :'project' \gset
select count(*)
from api_v1.events
where project_id = :project_id
  and seq > coalesce((select seq from api_v1.events
    where project_id = :project_id
      and created_at < clock_timestamp() - interval '10 seconds'
    order by seq desc limit 1), 0)
  and actor = :'actor'
  and event_type = 'core.create';
SQL
)
test "$recent" -eq 0 || {
  echo 'recent create by this actor; retry with the original idempotency key' >&2
  exit 1
}
```

Install with `molds profile install`; `compatibility.core` matches the
profile contract version `0.1.0` (bumped only on breaking changes). Activate
with `molds profile activate`. Digest, config, and hook budgets are durable
project facts verified under the project lock; execution uses a rehashed
snapshot. Activation uses app authority (cooperative policy, not isolation
against a hostile app client).

## Profile versions and renames

An installed version never changes, and vocabulary commands are refused
while a custom profile is active. To rename, publish a new version whose
`profile.renames` maps the names of the version it replaces:

```json
"renames": {
  "from_version": "1",
  "types": {"job": "task"},
  "states": {"task": {"pending": "open"}}
}
```

`types` maps old type names to declared ones; `states` maps, per declared
type, old state names to its declared states. All renames apply at once, so
names may swap. They apply only when the project's active profile is this
profile at `from_version`: activation then moves every mold, deleted ones
included, to its new names before the audit, in the activation transaction.
A mold whose state changes gets one revision; its `core.state` event follows
`core.profile_activated`, whose payload carries `renames`. `profile audit`
judges molds as renamed and lists each rename with the molds it moves under
`renames`. The auditor envelope's `renames` holds what applies, or null: the
molds the auditor reads still carry their old names. To skip a version,
activate each in turn.

## Watchers

A watcher persists the last successfully processed cursor. Bootstrap a
replayable projection with `--from-start`, then resume with `--since`;
bare `events` is only a bounded recent tail. `--follow` uses
LISTEN/NOTIFY only as a hint and polls as a backstop. Process a JSON success
envelope, perform the effect idempotently, and only then atomically replace the
cursor file. Every page exposes `start_cursor`, `resume_cursor`, and
`has_earlier`, plus `has_more`. For finite sync, resume while `has_more` is true
and stop immediately when it is false; do not require a speculative empty
page. `has_earlier` answers only whether events exist before the page. Event
pages default and cap at 100.

Treat the follower as a child process rather than hiding it behind a shell
pipeline. Read stdout and stderr concurrently. Stdout contains one JSON success
envelope per nonempty page. On exit 24, stderr contains a `reset_required`
error with `start_cursor`; discard the projection and restart an explicit
replay from that cursor. Other nonzero exits are ordinary failures. This keeps
an empty successful page distinct from lost-history recovery and prevents a
busy stderr pipe from blocking a long-running watcher.

Run watchers under systemd, launchd, or an equivalent restart policy. A direct
database connection is required because transaction-pooling breaks LISTEN.

## Extension schemas and events

Read core data only through `api_v1`. `molds sql` is deliberately read-only;
extension DDL is ordinary package-owned PostgreSQL SQL, not a molds-specific
language. Ship `bootstrap.sql` beside the executable and migrations in a
`migrations/` directory.

Each project-scoped view also has `project_id`; `molds docs cli` gives the
filters that stay fast on large histories.

The operator first opens an administrator `psql` session through its secret
manager or provider (for the local PostgreSQL, with the superuser URL in
`~/.molds/postgres/admin-url`), then applies the package bootstrap:

```text
\set ON_ERROR_STOP on
\i ./bootstrap.sql
```

The extension then applies migrations with only its ext credential, either
through `psql` or its language's PostgreSQL driver:

```sh
psql "$MOLDS_EXT_URL" -X -v ON_ERROR_STOP=1 -f ./migrations/001.sql
```

Each migration runs in one transaction:

```sql
begin;
create table if not exists ext_standup.runs (
  operation_id text primary key,
  finished_at timestamptz not null
);
create or replace view ext_standup.open_molds as
select project, id, title, state, revision
from api_v1.molds
where state = 'open';
commit;
```

An installer checks `to_regnamespace('ext_standup')` before changing anything.
If absent, it prints the exact admin command above and stops; do not leak the
admin URL into the extension process or fall through to a raw “schema does not
exist” error. The exact shared-role and isolated-role bootstrap recipes are at
the end of this topic.

Publish an `ext.*` event in the same transaction as extension state, calling
`emit()` last and touching one project per transaction:

```sql
begin;
insert into ext_standup.runs(operation_id, finished_at)
values ('run-42', clock_timestamp())
on conflict (operation_id) do nothing;
select * from api_v1.emit(
  'work', 'ext.standup.finished', '{"operation_id":"run-42"}',
  'standup', 'run-42'
);
commit;
```

`emit()` returns named columns `cursor`, `seq`, and `reused`. The first four
arguments are the target project, an `ext.[A-Za-z0-9._-]+` type of at most 200
bytes, a JSON payload of at most 256 KiB, and a nonempty attribution string.
The optional final key identifies the whole extension operation: retry the
whole transaction with the same key after an ambiguous commit. An exact replay
returns the original cursor and sequence with `reused=true`; reusing the key
for a different type or payload fails.

Profile-specific readiness is best expressed as a declared profile command.
For example, a profile may expose `molds ready` whose package-owned query is:

```sh
project=$(molds schema --json | jq -r '.result.project')
molds sql "select r.* from api_v1.molds r
where r.project_id = (select project_id from api_v1.projects where project = '$project')
and r.state in ('open','review')
and not exists (
  select 1 from api_v1.leases l
  where l.project_id = r.project_id and l.mold_seq = r.seq
    and l.deadline > clock_timestamp()
)
order by r.seq limit 100"
```

The active profile, not each runner or directory, owns that definition.

## Self-installing convention

A multi-part extension exposes `molds-<name> install|status|uninstall`.
`install` and upgrades are idempotent; `status --json` reports health, version,
compatible core versions, and every residue item; `uninstall` removes
only its own unmodified, unreferenced vocabulary and reports retained items.
Declare migrations and partial-failure recovery, and enumerate schema objects,
docs, executables, config, and processes.
Declare compatibility once in `molds-package.json`; the executable reads that
manifest for install and status. The exact `extension_package` and
`extension_status` shapes are available from `molds schema --json`.

Anything displaying piped mold bytes must perform its own
terminal sanitization. The shared-role and isolated-role recipes below are
generated by molds.
The operator applies the selected recipe through the separately held admin
credential; that credential is never passed to the extension. Use a password
prompt or operator secret channel for the isolated-role placeholder.

`molds <name>` dispatch always supplies the installation's shared confined ext
role. An isolated role is therefore a building block for a custom executable
invoked directly with its isolated `MOLDS_EXT_URL`, not a transparent mode for
extension commands. The administrator must also apply the matching
isolated uninstall recipe after that executable removes its own state.
