# Operations

PostgreSQL handles database operations. molds exposes setup and status through
the CLI, plus backup and shutdown for its local server.

## Credentials and trust

Role-separated setup creates four authorities:

- admin: schema and provisioning;
- app: ordinary core writes;
- ext: extension schemas and sanctioned API functions;
- ro: stable reads and hook queries.

The operator injects one app URL, or local `init` saves it to the owner-only
`~/.molds/database-url`. molds derives ext and read-only credentials in memory
after reading the installation ID and stores no other password but the local
PostgreSQL's superuser URL. Admin
authority is injected only into `init` for initialization, upgrades, restore
reconciliation, or `--reset-credentials`; the local PostgreSQL keeps its own.
See:

```sh
molds docs setup
molds docs credentials
```

TLS loads the trust store once per process (~90 ms on macOS). A PEM
bundle in `SSL_CERT_FILE` replaces it, faster.

One database is one trust domain. Projects do not provide tenant isolation.
Use separate databases for mutually untrusted teams or installed extensions.
Profiles are cooperative policy among app-credential holders, not enforcement
against a hostile client holding that credential.

## Local PostgreSQL

The server local `init` created runs from `~/.molds/postgres` and logs to
`~/.molds/postgres/postgres.log`, including each statement that ran over one
second. Commands that read the saved app URL start
it when stopped. To back up or stop it without starting it first:

```sh
molds local backup molds-local.tar
molds local stop
```

`local backup` cold-copies the cluster and administrator URL, then restores its
prior running state. `local stop` succeeds when already stopped. Both require a
local cluster; injected URLs do not select one. Stop other callers first: fast
shutdown ends their in-flight commands, and the next ordinary command can
start PostgreSQL again. Safety and recovery: `molds docs restore`.

The binaries are unpacked from the PostgreSQL download cache
(`MOLDS_POSTGRES_CACHE_DIR`, see `molds docs setup`), which molds never prunes.
Its files can be deleted at any time; the next install downloads again. A
download that receives nothing for 30 seconds fails with an `environment`
error; rerun `init`, or provide PostgreSQL and set `MOLDS_ADMIN_URL`. When
molds pins a newer PostgreSQL 16 build, a running server stays up after
`init`; run `molds local stop` so the next command starts the new build on
the same data.

Cold backups need no PostgreSQL client tools. Logical backups need PostgreSQL
16 tools and the owner-only `~/.molds/postgres/admin-url`. The bundled build
contains only `initdb`, `pg_ctl`, and `postgres`.

## Storage

No ordinary write and no timer removes document snapshots, events, or
idempotency receipts. Monitor database capacity, per-project receipt counts,
relation sizes, and write latency. molds never prunes history or expires retry
guarantees. A project retires by `molds projects archive NAME` and a mold by a
terminal state or `delete`; both keep all of their history.

```sh
molds docs storage
```

## Backup and restore

The restore runbook gives a local cold-copy restore and the logical backup,
`pg_restore`, epoch rotation, `init`, and grant checks for an operator-provisioned
empty database. Provider snapshots are supplemental because the provider
control plane is not portable.

```sh
molds docs restore
```

Cross-project or external migration is not restore. Create a fresh target project,
activate its profile while empty, and create new molds through governed
writes, retaining source identifiers as provenance. Once the move is checked,
archive the source project with `molds projects archive NAME`.

## Schema upgrades

Schema changes ship SQL files keyed by source digest. Stop callers before
running this binary's `molds init`. Back up operator-owned PostgreSQL first; its
`init` needs `MOLDS_ADMIN_URL` and the retained app URL. Local `init` uses its
saved URLs and, before upgrading, writes a `molds local backup` cold backup file to
the owner-only `~/.molds/backups/<UTC time>-<source digest>.tar`. It reports
the path, as `result.backup` with `--json`; a failed backup stops `init` before
any change. Restore one with `molds docs restore`; retention is below.
Missing or invalid app credentials are refused before schema changes; use
`--reset-credentials` to replace them.
It takes the init lock, locks `public.molds_installation` exclusively to drain
in-flight operations, and applies known upgrades through to this binary's
digest. SQL and digest updates commit together; failure rolls them back.
Ordinary operations keep their existing schema gate and take no new lock.

The recorded digest is the only upgrade state. Unknown digests are refused.
A database created from an unreleased commit may have no upgrade path. Keep
a binary that can open your database until you verify the upgrade. Mixed
binaries and upgrades of extension-owned schemas are unsupported.

## Retention

molds deletes pre-upgrade backup files and installed profile packages only
when asked. List and prune the backup files:

```sh
molds local backups list
molds local backups prune --keep 1 --dry-run
molds local backups prune --keep 1
```

Beside each archive, `init` writes a `.receipt.json` with its SHA-256. Both
commands see only archives with one; delete any other file there yourself.
`prune` deletes all but the newest N with their receipts, and deletes nothing
if one no longer matches its receipt; `--dry-run` deletes nothing. A
pre-upgrade backup is the way back to the database before that upgrade; it can
go once the upgraded database has served callers and a newer backup covers it.
A backup keeps any text redaction later erases, so redaction must also destroy
every backup made before it: `prune --keep 0`, plus deleting `molds local
backup` files yourself (see `molds docs redaction`).

`molds profile remove NAME@VERSION` deletes an installed package unless a
project of the configured database, archived ones included, pins it; `--force`
skips that check. It cannot see other databases sharing `~/.molds/profiles`, or
backups. A project whose pinned package is missing refuses writes with
`profile_unavailable` until it is installed again, so keep a package while any
database or backup you may restore pins it.

## Redaction

`delete` and archive keep content; nothing purges. Erasing sensitive text is
administrator SQL that replaces it everywhere a project stores it, clears the
write-ahead log, makes followers rebuild, and names the backups that still
hold it.

```sh
molds docs redaction
```

## Watchers

Persist a cursor only after its effect succeeds. Exit 24
(`reset_required`) carries a `start_cursor` on stderr; discard the
derived projection and replay from that cursor. Never use a bare recent event
tail to bootstrap full history.

```sh
molds docs watchers
```

## Uninstall

Removing the core binary leaves local configuration and PostgreSQL intact. The
uninstall runbook makes any local-state or database removal separate and
explicit. Extensions own their residue; profile packages follow Retention.

```sh
molds docs uninstall
```

## Bounds and defaults

These are the caps the current binary enforces:

- `sql` rows / bytes / time: `--limit` default 100 and maximum 1000 rows, 256 KiB, 5 s
- `read` input / query count: 256 KiB, 1–16 uniquely named queries
- `read` per query: `limit` default 100 and maximum 1000 rows, 256 KiB for rows and truncation metadata
- `read` complete JSON envelope: 4 MiB before terminating LF, including names
- `read` total snapshot transaction: 5 s, including lock and query waits
- `list --limit` default / maximum: 100 / 1000 complete molds
- `list --json` envelope: 256 KiB before terminating LF
- `events --limit` default / maximum: 100 / 100 events
- `events --follow` poll backstop: 5 s
- `events emit` raw JSON input / serialized payload: 256 KiB each
- Field value / event payload nesting: 64 levels of arrays and objects
- Batch `emit` serialized payload: 256 KiB
- Document after a write: 4 MiB of title, fields JSON, and section text
- Idempotency key: nonempty, at most 1024 bytes
- Lease TTL default / maximum: 60 s / 86400 s
- Lock wait, any operation: 30 s, then `environment` (1); nothing written
- Idle write transaction: ended after 30 s plus the pre-write hook budget
- Per-hook runtime: 5 s default; configurable up to 31,536,000 s
- Pre-write hook total: 10 s default; configurable up to 31,536,000 s
- Post-write hook total: 10 s default; configurable up to 31,536,000 s
- Profile audit: 60 s / 8 MiB defaults; max 31,536,000 s / 64 MiB
- Post-write hook nesting: 8 deep
- Inline hook operation payload: 8 KiB, then the proposed-state file is authoritative
- Captured hook stderr: 8 KiB
- `status` connection, statement, and lock waits: 5 s each
- Connecting (TCP, TLS, login, all hosts): 10 s, then `environment` (1); URL
  timeout and keepalive settings are ignored
- Attempt past that bound: held until its server answers or closes; it blocks
  new attempts at that server, and 4 block all until the process restarts
- Open connection: lost after 30 s of unanswered TCP keepalives (Linux:
  unacknowledged sends too); a server that acknowledges TCP but never answers
  is not bounded

`read` reports per-query truncation; the aggregate cap or deadline fails the
whole group. Truncated queries remain incomplete even if others complete.
Narrow projections or use keyset predicates for more data; each request gets a
new snapshot. No transactions or snapshot cursors persist between requests.
Consumers combining requests need a consistency protocol, such as
event-cursor fencing. PostgreSQL bounds results before transfer; errors and
cancellation release the transaction. Groups pay setup once. See
`molds docs cli` for input and output shapes.

`apply` and `section` input reads cap at 8 MiB; `batch` caps at 16 MiB.

The `list` byte limit is independent of arbitrary SQL despite sharing its
numeric value. It yields a cursor-resumable longest complete prefix; an
oversized first projection exits `projection_too_large` rather than skipping.
Use named-section projection for application traversals. Use direct read-only
PostgreSQL for arbitrary joins, analytics, and one transactional snapshot
spanning more than one CLI page.

In molds 0.x, limits and JSON formats can change between minor releases even
when `schema_version` stays at `1`. Run `molds schema --json` to check the
limits and schemas for your installed version.

## Health checks

Use the read-only aggregate check:

```sh
molds status --json
```

It reports configuration validity, database identity and compatibility,
selected-project source/readability, the complete active
profile (with config hash and hook budgets), and directory-binding path
and validity.
The aggregate exits zero whenever it can render partial facts, so branch on
`result.issues`, not the process code: empty means healthy. molds has no
extension registry; run each installed extension
package's own status command. See `molds docs status` for the issue-to-recovery
map.

Use `molds docs troubleshooting` for common failures and `molds docs errors`
for retry classification.

## Session ownership and recovery

Long-running callers can own one `molds session` child per independent lane.
Each child processes requests sequentially, one operation at a time; there is
no internal worker pool or request queue. Wait for a
response before sending the next request. Use a separate child for lease and
control operations so they do not queue behind slow reads or mutation hooks.
Lease renewal takes no project lock, so a same-project hook or activation
audit cannot delay it; claims, releases, and mold-scoped writes share the
project lock and wait only on exclusive operations (such as `create`,
project-scoped hooks, renames, or activation). Existing query and hook deadlines apply;
sessions add no shorter mutation or hook deadline.

Closing stdin after a complete request finishes that request and exits. EOF
with a complete final JSON object also works without LF. Terminating the child
closes its connections; PostgreSQL rolls back uncommitted transactions. A
committed write can remain unacknowledged if cancellation or a disconnect
occurs before the response reaches the caller. Lost database connections and
oversized responses end the session with a terminal `environment` (1) where
stdout remains available; a lost stdout response is itself an uncertain
outcome. The child never reconnects, replays, or falls back to a one-shot call.

Keep mutation idempotency keys until outcomes are resolved. After an uncertain
write, inspect durable state and use the existing idempotency contract in a
new explicitly launched child to resolve the original intent. Do not retry
under a fresh key because the old child exited. Request ids only correlate
responses; they are not idempotency keys. Retain stderr for
startup and transport failures, and inspect response warnings even on success.
