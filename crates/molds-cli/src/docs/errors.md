# Errors and exit codes

Every failure exits with one code below. With `--json`, stderr gets
`{schema_version, error, exit_code, message}`; `error` matches `exit_code`.
Branch on code or slug, never message text.

- `0` `ok`: Success
- `1` `environment`: DB, connection, timeout, lock wait, schema, hook execution, or TLS failure. Fix any cause; a write's outcome may be uncertain
- `2` `invalid`: Malformed input, broken rule, or CLI usage error. Permanent
- `10` `policy_veto`: Pre-write hook, state rule, or edge rule refused the write. Permanent
- `11` `budget_exceeded`: Pre-write hook phase timed out. Transient; failed closed
- `20` `cas_conflict`: Stale `--base-revision` or `apply` header `revision:`. Re-read, or rebase only if `target_changed` is false and your decision still holds
- `21` `lease_held`: `holder` owns `(mold, purpose)` until `deadline` (plus any `note`). Wait or claim another
- `22` `lease_stale`: Lease token malformed or unusable. Fix format or re-claim
- `23` `key_mismatch`: Idempotency key used for different input. Replay the original request or use a fresh key for a new intent
- `24` `reset_required`: Event cursor has an obsolete epoch or names no event. Rebuild from `start_cursor`
- `30` `not_found`: Durable object does not exist
- `31` `profile_unavailable`: Active profile code/config unavailable. Repair package or config, then retry
- `32` `projection_too_large`: First `list` projection exceeds one page. Omit `--fields`, select fewer sections, or `show` `mold`
- `33` `project_archived`: Archived; writes refused, reads work. Permanent until `molds projects unarchive NAME`

Anything unclassified is `environment` (1). Failing batch ops add zero-based
`operation_index` (`$[INDEX]` in message).

A `cas_conflict` envelope adds `current_revision` and, for an earlier base,
`changed` and `target_changed`:

```json
{"error":"cas_conflict","exit_code":20,"current_revision":5,
 "changed":{"title":false,"state":true,"fields":["ext.ci.attempts"],
            "sections":["Log"],"edges":[]},"target_changed":false}
```

`changed` is the net diff from your base (title, state, field keys, section
names, outgoing edge types); `target_changed` guarantees only whether it
overlaps guarded writes (unguarded writes are exempt), never what you read. When
false, retry with `--base-revision <current_revision>` (`base_revision` in
`batch`) or `--rebase` (`title`, `state`, `set`, `unset`, `section set`,
`section remove`, `batch`) only if your decision still holds: fine for an
independent edit (setting a field after a `Log` append), but re-read with `show`
when decision inputs changed (closing a task after `Spec` changed). When true,
re-read. `apply` and `delete` guard the whole mold.

`projection_too_large` adds `mold`; narrow the request or run `molds show ID`,
never advance `--after` past it.

Choose a unique `--idempotency-key` before any write you might retry. Separate
retries into three cases:

- Reads: safe to retry with backoff. One-shot reads (`show`, `list`, `sql`,
  `read`, `schema`, non-`--follow` `events`) already retry brief connection
  failures themselves, never canceled/timed-out queries (e.g. retry a timed-out
  `molds sql ...`).
- Writes that failed closed (molds reports nothing was written): safe to retry
  with backoff — e.g. `budget_exceeded`, or `environment` for a busy write
  lock, killed pre-write hook, or active-profile change while starting (keep
  the same `--idempotency-key` if sent).
- Writes with an uncertain outcome (`environment` after the request may have
  reached PostgreSQL, or a `molds session` response with `terminal: true`):
  replay only the exact original request with its original key (e.g. `molds
  section append ID SECTION --file PATH --idempotency-key KEY --json`). Without
  a key, read durable state first (`molds show ID --json`, `molds events --mold
  ID --json`) before deciding.

Repair `profile_unavailable` before retrying. Never retry `invalid`,
`policy_veto`, `not_found`, or `project_archived` unchanged. Conflict exits
need a re-read, wait, or re-claim.

Post-write hook failures keep success on stdout and warn on stderr
(`failure_event_recorded` says if the durable event exists).

Never collapse a transient failure into a permanent one, or unattended runners
abandon work that would succeed on retry.
