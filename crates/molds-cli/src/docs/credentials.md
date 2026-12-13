# Credentials

Ordinary commands need one secret, the app role's URL:
`MOLDS_DATABASE_URL` when set, else the owner-only `~/.molds/database-url` (the
URL plus LF) that local `init` writes. `.molds-project` holds no credentials.

The app URL is the root runtime credential. From it and the database's
installation ID, molds derives the ext and read-only passwords with
domain-separated HMAC-SHA256, storing neither.
Ext and read-only holders cannot derive the app password. An app URL holder can
derive both confined credentials, so the roles limit subprocess authority; they
are not three independently revocable secrets.

Administrator authority remains independent. Inject `MOLDS_ADMIN_URL` only
into `init`, which needs it for every database but the local one. molds never
forwards it to an extension, profile command, or hook.

At startup molds erases every database URL from its own process environment,
so a child cannot read a stronger credential from its parent with `ps eww` or
`/proc/<pid>/environ`, and a child never reads the credential file. That is the
whole guarantee. Hooks, auditors, profile commands, and extensions
run as your OS user and can read any other process or file of that user holding
a URL: the shell that exported it, the credential file, or the local
PostgreSQL's superuser URL. The role split routes credentials; it is not a
sandbox, and a process a hook detaches with `setsid` outlives the hook's time
budget. Install only profile code you trust with the app URL, and in local mode
with the superuser.

## Bootstrap

Use a PostgreSQL superuser URL for `MOLDS_ADMIN_URL`. See `molds docs setup`.

```sh
MOLDS_ADMIN_URL='<admin-url>' molds init
```

A fresh initialization prints one `export MOLDS_DATABASE_URL='...'` command.
Copy and retain it. `molds init --json` returns the generated URL in
`result.database_url`. Local `init` saves it to the file and returns null.

If managed roles already exist and no app URL is supplied, `init` refuses to
guess or print a new secret. Supply the retained URL to reconcile, or use the
reset command below.

To restore or reconcile with an app secret you already hold, inject both
values. Success returns a null `database_url` and never echoes the secret:

```sh
MOLDS_ADMIN_URL='<admin-url>' MOLDS_DATABASE_URL='<app-url>' molds init --json
```

## Read with psql

Use the app URL from setup and switch to the installation's read-only role
before querying the `api_v1` views. In local mode, run a molds command first
if the server is stopped. The query below uses the quickstart's `work` project.

```sh
psql -X -v ON_ERROR_STOP=1 "${MOLDS_DATABASE_URL:-$(cat "$HOME/.molds/database-url")}" <<'SQL'
select 'molds_' || installation_id || '_ro' as read_role from api_v1.schema \gset
set role :"read_role";
select id, state, revision from api_v1.molds
where project_id = (select project_id from api_v1.projects where project = 'work') order by seq;
SQL
```

## Rotation and recovery

Rotate all three together:

```sh
MOLDS_ADMIN_URL='<admin-url>' molds init --reset-credentials
```

The reset repairs missing roles, replaces all three passwords atomically, and
prints a replacement app URL; local `init` rewrites the file. Replace it
everywhere: the old URL stops working, and the reset ends the managed roles'
open sessions. `molds session` fails its next request (resolve an in-flight write
by its idempotency key) and `events --follow` exits 1. It then waits the
server's `authentication_timeout` plus 5 s and ends logins that were in
progress with an old password. This is not a hard fence: if the credential may
be compromised, block its network path (`pg_hba.conf`, firewall) until the
reset returns. Use the new URL only then. Do not rotate managed roles manually:
changing ext or read-only passwords independently breaks derivation.

PostgreSQL lets every role change its own password and session defaults, so an
ext or read-only holder can damage its own role. molds sessions pin the
settings they rely on, and `init` with the app URL restores the derived
passwords, role settings, and grants without rotating the app URL.

If the app URL is lost, use retained administrator authority and the reset
command. If that is also lost, recover through the database owner or hosting
provider; molds cannot bypass PostgreSQL.

A logical dump preserves the installation ID but not cluster roles. Point the
retained app URL at the restored database and run `init` with the target admin
URL; molds recreates the roles from that one secret. If the app URL was not
retained, omit it and `init` mints a replacement only when the target cluster
has none of that installation's managed roles. Otherwise use
`--reset-credentials`.
