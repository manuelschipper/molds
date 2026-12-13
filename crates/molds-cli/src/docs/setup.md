# Setup

`molds init` installs the schema, creates the immutable installation ID,
generates one runtime credential, and reconciles roles and grants, either in a
local PostgreSQL that molds manages or in one you operate.

## Install

Install a verified release to `~/.local/bin` without sudo (macOS or Linux,
arm64 or x86_64; set `MOLDS_VERSION=v0.4.2` to pin, rerun to update):

```sh
curl -fsSL https://molds.dev/install | sh
```

Or build from source (Rust 1.91+, native build tools, Cargo bin on `PATH`):
`cargo install --git https://github.com/manuelschipper/molds --tag v0.4.2 --locked`.

## Local PostgreSQL

Local mode requires macOS or Linux (glibc 2.25 or newer) on arm64 or x86_64
and a non-root user.
Keep a working `ps` on PATH (`ps -ww -o command= -p PID`; Debian/Ubuntu:
`procps`); `molds init` checks it before downloading.

With neither `MOLDS_ADMIN_URL` nor `MOLDS_DATABASE_URL` set:

```sh
molds init
molds projects create work --json
export MOLDS_PROJECT=work
```

`init` downloads PostgreSQL 16 from zonky's embedded-postgres-binaries on
Maven Central, checks the SHA-256 molds pins, and creates one cluster for
your OS user under `~/.molds/postgres`. The build bundles its libraries.
A download that receives nothing for 30 seconds fails; rerun `init`, or
provide PostgreSQL and set `MOLDS_ADMIN_URL`. Verified downloads are kept in
`MOLDS_POSTGRES_CACHE_DIR`, by default `molds` in the platform cache
directory (`~/Library/Caches` on macOS, `$XDG_CACHE_HOME` or `~/.cache` on
Linux), so other molds homes reuse them; each use re-checks the SHA-256.
The server listens on
127.0.0.1 only, with password authentication and no Unix socket. Its superuser
URL stays in the owner-only `~/.molds/postgres/admin-url`; the app URL is saved
to `~/.molds/database-url`. A command that reads that file starts the server
when it is stopped. Rerun `init` to upgrade known older schemas and reconcile
roles and grants; it first backs up the cluster to `~/.molds/backups/`. When
molds pins a newer PostgreSQL 16 build, a running server stays up after `init`;
run `molds local stop` so the next command starts the new build on the same
data. Use `molds local backup FILE` or `molds local stop`; molds never removes
the server. See `molds docs operations` and `molds docs uninstall`.

## Your PostgreSQL

Provision a dedicated empty database and connect as a PostgreSQL superuser
for `molds init`. Provisioning runs `ALTER ROLE ... NOSUPERUSER` when it
enforces the managed roles' privileges, which PostgreSQL reserves for
superusers. Ordinary molds commands use the app credential that `init` prints.
Connections require trusted, hostname-matching TLS. Local plaintext needs
`sslmode=disable`. URL-encode credential components.

Point the app URL at PostgreSQL or at a pooler in session or transaction
mode; the pooler must also accept the read-only and extension roles derived
from it. molds pins its settings with startup options. When a pooler
such as PgBouncer rejects them, molds connects without them and sets the same
settings in every transaction, so role defaults never change them. `init` and
`events --follow` need a direct connection. Through a transaction pooler,
`molds session` resets whichever server connection the pooler assigns, so
state a `sql` or `read` statement left on another stays there.

```sh
MOLDS_ADMIN_URL='<admin-url>' molds init
# Copy the printed export command, then:
molds projects create work --json
export MOLDS_PROJECT=work
```

For reconciliation and rotation, see `molds docs credentials`; for database
moves and recovery, use the exact `molds docs restore` runbook.

## Trust boundary

Projects organize molds; they do not isolate them. One database is one trust
domain. Put mutually untrusted teams, agents, or extensions in separate
databases; molds deliberately has no per-project grants. `init` refuses foreign
objects unless passed `--allow-shared-database`.
