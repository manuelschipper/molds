# Troubleshooting

Start with the stable error classification:

```sh
molds docs errors
```

With `--json`, branch on `error` or `exit_code`; message text may improve.

## Retrying failed reads and writes

Choose a unique `--idempotency-key` before sending any write you might retry.
Separate retries into three cases:

- Reads: safe to retry with backoff. One-shot reads already retry brief
  connection failures themselves, never canceled/timed-out queries (e.g. retry
  a failed `molds list --json` or timed-out `molds sql ...`).
- Writes that failed closed (molds reports nothing was written): safe to retry
  with backoff — e.g. `budget_exceeded`, or `environment` for a busy lock,
  killed pre-write hook, or active-profile change while starting (keep the same
  key if sent).
- Writes with an uncertain outcome (`environment` after the request may have
  reached PostgreSQL, or a `molds session` response with `terminal: true`):
  never send a fresh write blindly (a second `section append` or `create` would
  duplicate). Replay the exact original request with its original key:

```sh
molds section append work-1 Notes --file note.md --idempotency-key note-7 --json
```

  Without a key, read durable state first and only then decide:

```sh
molds show work-1 --json
molds events --mold work-1 --json
```

## Database URL is required

Commands use `MOLDS_DATABASE_URL`, else `~/.molds/database-url` from local
`init`. Run `molds init` with neither set for local PostgreSQL, or see `molds
docs setup`. A set `MOLDS_DATABASE_URL` wins even when stale: `molds status`
reports `database_url_source`, and connection/schema errors name it, so unset
or fix it. Group/world-readable credential files are refused (`chmod 600`).
Local server failures log to `~/.molds/postgres/postgres.log`.

If `status` reports `authority_mismatch` while the app URL connects, derived
ext/ro roles or grants drifted. Run `molds init` with the app URL (plus
`MOLDS_ADMIN_URL` unless local) and rerun status. Use `--reset-credentials`
only when the app URL itself is refused.

## Writes fail with a busy lock

Writes take the project's advisory lock (shared for existing molds, leases,
events; exclusive for creates and project-wide changes). A write waits up to
30 s, then fails closed with `environment` (exit 1) reporting nothing was
written — safe to retry with the same key if sent. PostgreSQL ends a frozen
writer after 30 s idle plus pre-write hook budget. `status` reports
`write_lock_held` past 30 s. Find and end the holder as admin with
`pg_terminate_backend(pid)`:

```sql
select a.pid, a.usename, a.state, a.xact_start, l.mode
  from pg_locks l join pg_stat_activity a using (pid)
 where l.locktype = 'advisory' and l.granted
   and l.classid = 1836018788 and l.objsubid = 2;
```

## No project selected

Choose one of:

```sh
molds --project work list
export MOLDS_PROJECT=work
test ! -e .molds-project && printf '%s\n' work >.molds-project
molds status --json
```

An invalid nearest `.molds-project` is terminal; replace it with
`[a-z][a-z0-9]{0,15}` plus one LF byte (never skipped for a parent).

## Incompatible database schema

Run `molds init` to apply known upgrades atomically (with `MOLDS_ADMIN_URL` and
retained app URL for your own DB; local `init` uses saved URLs). For an unknown
digest, keep a compatible binary or recreate the DB. See `molds docs
operations`. Never bypass the schema gate with direct table writes.

## `cas_conflict`

Another writer changed the document. The error reports `current_revision` and,
for an earlier base, `changed` (net diff from your base—revisions that undid
each other leave it empty) and `target_changed`. `target_changed` guarantees
only whether `changed` overlaps the title, state, fields, sections, or edges
this request's guarded operations write (unguarded `section append` is exempt);
it says nothing about what you read. When it is false, retry with
`--base-revision <current_revision>` or `--rebase` (`title`, `state`, `set`,
`unset`, `section set`, `section remove`, `batch`) only if your decision still
holds given `changed`: fine for an independent edit like setting a field after
someone appended to `Log`, but re-read with `show` before closing a task if
`Spec` changed. When true, always re-read and reapply. Never advance the base
revision blindly.

## Lease failures

- `lease_held`: another worker owns that mold and purpose. Back off until
  `deadline` (`holder` and any `note` identify it).
- `lease_stale`: malformed tokens say so; valid ones may be expired, released,
  or for another mold. Discard work, reclaim, and rebuild against the new
  revision. `lease release` fails this way once no lease is held, so replay it
  with its original idempotency key.

Beat about every TTL/3. molds does not detect dead holders; abandoned leases
end at `deadline` (max `--ttl` 86400 s).

## `key_mismatch`

The same idempotency key was used for different input. Keys identify one intent
forever: replay the original request or pick a fresh key. One project namespace
covers every keyed write except `events emit` and `api_v1.emit()` (separate
namespace). `lease claim` keys belong to their actor.

## Hook veto or timeout

`policy_veto` is permanent; inspect hook stderr and change the request or
policy. `budget_exceeded` and a killed pre-write hook (`environment`) both fail
closed (nothing was written); retry with backoff and check slow hooks. `hooks
would nest more than 8 deep` means a post-write hook reacts to its own writes.

Inspect the active profile pin:

```sh
molds profile show --project work
molds profile inspect NAME@VERSION
```

Reinstall missing/modified packages; change hook budgets only by activation.
Post-write hooks run at most once in the writer: a crash after commit skips
them with no `core.hook_failed`, and idempotent replay skips them too. Put
required reactions in an event consumer. A SIGKILLed writer leaves one
`molds-hook-*` temp dir.

## Event cursor reset

Exit 24 (`reset_required`) is not empty: read `start_cursor` from stderr,
discard derived state, and replay from it. See `molds docs watchers`.

## External command not found or refused

Confirm `molds-<name>` is executable on `PATH` or declared by the active
profile. See `molds docs extending`.

## Need exact contract information

```sh
molds <command> --help
molds docs
molds schema --json
```

`schema` exposes vocabulary, JSON Schemas, event types, exit codes, and rules;
`molds status --json` exposes config, compatibility, authority, profile, and
project health.
