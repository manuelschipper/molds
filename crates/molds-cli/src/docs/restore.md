# Restore

One database is one restore domain. Stop every writer, runner, watcher, and
follower before backup or restore.

## Local cold backup

```sh
molds local backup molds-local.tar
```

This owner-only, uncompressed tar contains `data/` and `admin-url`, including
all databases, roles, and passwords. An existing destination is refused. molds
holds its server-start lock, fast-stops PostgreSQL, copies it, then restores its
previous running or stopped state, even on copy failure. Other clients' in-flight
commands fail `environment`. No PostgreSQL client tools are needed.

## Restore a local cold copy

Keep every other molds caller stopped throughout replacement: the next ordinary
command can start the server. Use a trusted archive on the same platform and
PostgreSQL major version (currently 16); this is not a major-version upgrade or
cross-platform transfer. The molds binary must match the restored schema digest or know how to upgrade
it.
The archive does not include binaries, profiles, extension files, or the saved
app URL. Retain those separately. With `molds-local.tar` here:

```sh
set -eu
unset MOLDS_ADMIN_URL MOLDS_DATABASE_URL
molds local stop
cluster="$HOME/.molds/postgres"
test ! -e "$cluster/data.before-restore"
test ! -e "$cluster/admin-url.before-restore"
test ! -e "$HOME/.molds/database-url.before-restore"
mv "$cluster/data" "$cluster/data.before-restore"
mv "$cluster/admin-url" "$cluster/admin-url.before-restore"
mv "$HOME/.molds/database-url" "$HOME/.molds/database-url.before-restore"
tar -xf molds-local.tar -C "$cluster"
molds init --reset-credentials
molds status --json
```

`init` starts the restored cluster and saves fresh app credentials. Require an
empty `result.issues` before restarting callers. Keep the replaced files until
verified. Cold copies preserve stream epochs: discard all pre-restore event
cursors and rebuild derived state with `events --from-start` before resuming
watchers. The logical restore below instead rotates epochs to force stale
followers to reset.

## Logical backup and restore tools

Install compatible `pg_dump`, `pg_restore`, `psql`, and `jq` tools (for the local
PostgreSQL, major version 16). Logical archives can cross platforms; use these
tools for a PostgreSQL major-version move.

## Atomic backup

Set `admin_url` from your operator credential source (locally,
`~/.molds/postgres/admin-url`) in the current shell, then run:

```sh
set -eu
: "${admin_url:?set the PostgreSQL administrator URL}"
command -v pg_dump >/dev/null
command -v pg_restore >/dev/null
archive=molds.dump
test ! -L "$archive"
umask 077
temporary=$(mktemp "./.${archive}.XXXXXX")
listing="${temporary}.list"
trap 'rm -f "$temporary" "$listing"' EXIT HUP INT TERM
pg_dump --format=custom "$admin_url" >"$temporary"
pg_restore --list <"$temporary" >"$listing"
test -s "$listing"
mv -f "$temporary" "$archive"
rm -f "$listing"
trap - EXIT HUP INT TERM
```

The owner-only temporary archive is beside the destination for an atomic
rename. Existing symlinks are refused.

## Restore into an operator-provisioned empty database

Create an empty target database and set `admin_url` to its administrator URL.
Point the retained `MOLDS_DATABASE_URL` at that target. Restore without source
ownership or grants so molds can recreate the derived roles and reconcile the
core boundary:

```sh
: "${admin_url:?set the target PostgreSQL administrator URL}"
pg_restore --exit-on-error --single-transaction --no-owner --no-privileges \
  --dbname="$admin_url" molds.dump
psql "$admin_url" -X -v ON_ERROR_STOP=1 \
  -c "update public.projects set stream_epoch=pg_catalog.replace(pg_catalog.gen_random_uuid()::text,'-','')"
```

With the retained app URL pointed at the target, reconcile without echoing it:

```sh
: "${MOLDS_DATABASE_URL:?point the retained app URL at the target database}"
MOLDS_ADMIN_URL="$admin_url" molds init --json | jq -e '.result.database_url == null'
molds status --json | jq -e \
  '.result.compatibility == "compatible" and .result.managed_roles_valid == true'
```

If the app URL was not retained and the target cluster has none of this
installation's managed roles, generate and retain a replacement instead:

```sh
unset MOLDS_DATABASE_URL
MOLDS_DATABASE_URL=$(MOLDS_ADMIN_URL="$admin_url" molds init --json |
  jq -er '.result.database_url')
export MOLDS_DATABASE_URL
molds status --json | jq -e \
  '.result.compatibility == "compatible" and .result.managed_roles_valid == true'
```

If those roles already exist in the target cluster, use the retained URL or
`init --reset-credentials`; molds never guesses an existing password.

## Restore into the local PostgreSQL

The local cluster restores into a new database, then swaps it in by name and
keeps the old one until the restore checks out. With `molds.dump` here:

```sh
set -eu
saved="$HOME/.molds/postgres/admin-url"
cluster_url=$(sed 's#/molds?#/postgres?#' "$saved")
admin_url=$(sed 's#/molds?#/molds_restore?#' "$saved")
psql "$cluster_url" -X -v ON_ERROR_STOP=1 -c 'create database molds_restore'
pg_restore --exit-on-error --single-transaction --no-owner --no-privileges \
  --dbname="$admin_url" molds.dump
psql "$admin_url" -X -v ON_ERROR_STOP=1 \
  -c "update public.projects set stream_epoch=pg_catalog.replace(pg_catalog.gen_random_uuid()::text,'-','')"
psql "$cluster_url" -X -v ON_ERROR_STOP=1 \
  -c 'alter database molds rename to molds_replaced' \
  -c 'alter database molds_restore rename to molds'
molds init
molds status --json | jq -e \
  '.result.compatibility == "compatible" and .result.managed_roles_valid == true'
```

`molds init` reconciles the roles with the saved app URL. A backup of another
installation makes it refuse: remove `~/.molds/database-url` and rerun it.
Then drop `molds_replaced` with `psql`.

For logical restores, never resume watchers before epoch rotation: the archive
contains old epochs, so stale cursors would look plausible. The commands above rotate every restored
project. Followers then exit 24 with `reset_required`, discard derived state, and
resume at `start_cursor`.

Idempotency receipts are historical records and are not rewritten by epoch
rotation. Replaying an `events emit` or `api_v1.emit()` key creates no second
event and returns its original cursor, including the old epoch. Reading from
that cursor exits 24 with `reset_required` and the current `start_cursor`.

`--no-owner --no-privileges` also discards extension ownership and grants.
Repair each extension schema with its package procedure and require its own
status check to pass before clients restart. Test this full restore regularly.
