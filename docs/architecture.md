# molds architecture

molds is one Rust CLI over PostgreSQL. It has no server process, daemon, web
service, or plugin runtime. PostgreSQL stores the data. The CLI performs
bounded transactions, while hooks and extensions run as ordinary executables.

## System shape

```text
 coding agents
       |
       v
  molds CLI  ----------> external commands
       |
       v
 correctness store ----> pre-write and
                         post-write hooks
       |
       v
   PostgreSQL
  private tables
  + stable api_v1
```

The Cargo dependency graph is one-way:

```text
molds -> molds-store -> molds-contract
molds ----------------> molds-contract
```

- `molds-contract` owns wire types, JSON Schemas, document grammar, operation
  names, event names, exit codes, and the hook envelope. It knows nothing about
  PostgreSQL or command-line parsing.
- `molds-store` owns the schema, transactions, concurrency, history,
  idempotency, leases, hooks, events, role provisioning, and `api_v1`. It has
  no rendering or argument-parsing concerns.
- `molds` owns arguments, configuration, credential selection, terminal
  rendering, documentation, and external-command dispatch.

This keeps failures navigable: wire drift belongs in contract,
durability bugs in store, and process/UX bugs in CLI.

## Durable model

A database contains projects. A project supplies a mold-id prefix, mold
types (each with its state vocabulary, transition mode, and rules), a
serialization lock, and its own event-stream epoch.

A mold contains:

- a title, a type fixed at create, and a state of that type;
- free-form JSON fields;
- ordered text sections;
- typed directed edges to molds in the same project;
- immutable full-document revisions.

An edge is part of its `from` mold's revisions. Leases coordinate temporary ownership
of a mold and purpose. Events form a never-pruned, commit-ordered stream with
`<epoch>:<project>:<sequence>` cursors.

## Write path

A write follows one path:

1. Load credentials and select the target project.
2. Check the schema gate: the database's recorded schema digest must match.
3. Take the target project's transaction lock.
4. Verify the caller's exact profile runtime against the locked project.
5. Replay the explicit idempotency key if its result already exists.
6. Check compare-and-swap and lease assertions.
7. If durable state changes, run active-profile pre-write hooks.
8. Persist the snapshot, idempotency result, and events atomically.
9. Commit, then run active-profile post-write hooks.

The project lock uses shared mode for existing-mold writes, leases, and
`api_v1.emit()`, and exclusive mode for `create`, `scope = "project"` pre-write
hooks, vocabulary administration, archiving, and profile activation. Under
shared mode, target mold rows lock in ascending sequence order, idempotency keys
lock per key, and a short commit latch (`EVENT_LOCK_CLASS`) orders final
persistence and event sequences so events stay gapless and commit-ordered. A
no-op still checks CAS and lease assertions but runs no hooks and creates no
revision or event. A batch uses the same path once for all operations and
allocates at most one revision per mold whose final document differs from its
pre-batch value.

Pre-write hooks run synchronously while the project lock is held (`mold` scope
shares it; `project` scope, the default, holds it exclusively) and may only
accept or veto. They receive the read-only database URL and bounded typed
input; timeout fails the write closed. Post-write failures are recorded as
events but cannot undo a committed write. Lease heartbeats are the one write
outside the project lock: they renew a deadline under row locks alone, so a
slow hook cannot starve a lease holder.

## Read and extension surfaces

Core tables are private implementation details. Extensions read stable
`api_v1` views and publish namespaced events through `api_v1.emit()`. SQL
callers cannot be governed, so `ext.*` emits are outside profile policy: hooks
never see them, and `events emit` skips step 4.
Extension-owned data lives in extension-owned PostgreSQL schemas.

An extension command is an executable named `molds-<verb>` on `PATH`. molds passes the
app URL for nested CLI writes and the confined ext URL for direct API access,
plus selected project and actor. Packages own their
manifest, migrations, lifecycle, documentation, and enumerable residue.
There is no registry, download manager, ABI, or in-process code loading.

Every project has one active profile. `default` is built in and unrestricted.
Custom packages are installed under `~/.molds/profiles` and activated by exact
digest, configuration, vocabulary, hooks, and budgets. Activation audits the
project under its write lock and changes those facts in one transaction. Profile
commands and docs are ordinary package executables/assets; profiles add no
privileged core APIs.

Profile activation uses app authority. Profiles are cooperative for
holders of the installation's app credential, not mandatory enforcement
against a hostile app client: that client can activate `default` or another
installed profile. Pre-write hooks are handed only read-only authority;
that routes credentials and does not sandbox same-user code.

## Trust and credentials

Role-separated installations use four PostgreSQL authorities:

- admin for schema installation and provisioning;
- app for core writes and private-table reads;
- ext for extension schemas and sanctioned `api_v1` calls;
- ro for stable reads and hook queries.

The database carries an immutable installation ID. Managed role names include
that ID, and public `CONNECT` is revoked, so roles provisioned for another
database in the same PostgreSQL cluster cannot cross the boundary. Configured
authorities are checked against both the ID and their expected
installation-scoped login before use.

The operator injects one app URL as `MOLDS_DATABASE_URL`, or local `init`
saves it in `~/.molds/database-url`. From it and the installation ID molds
derives ext and ro passwords (domain-separated HMAC-SHA256), so it is the root
runtime credential: ext and ro holders cannot derive upward. Admin authority is
independent (the local cluster keeps its superuser URL with its data), given
only to `init`, and never passed to extensions, profiles, or hooks.

Copying a database also copies its installation ID. Treat a live clone as the
same logical installation, not as a new isolated trust domain: quiesce the
source during a move and never run both copies as independent molds databases.
molds provides no installation-rekey command.

Policy hooks, commands, and non-built-in docs come only from the selected
project's installed active profile; extension commands come from PATH.
A checked-in `.molds-project` file selects context only and carries no code,
credentials, aliases, hooks, or other policy.

A project is not a tenant-security boundary. Extensions can read every project and
shared app credentials can write every project. Mutually untrusted teams,
agents, or extensions require separate databases.

## Caller-owned sessions

`molds session` keeps one explicitly launched stdin/stdout child alive, reusing
TLS/authenticated connections through the same handlers and Store write kernel.
It lazily retains at most one connection per available app/read-only/extension
authority; confined profiles and hooks gain no additional authority.

Requests create fresh Store/profile context. Each operation completes its own
transaction; grouped `read` owns one repeatable-read snapshot. The schema gate
remains per-transaction. Returning a connection clears session settings
and advisory locks; failed cleanup ends the session without reconnecting.
Through a transaction pooler that reset reaches whichever server connection
the pooler assigns, so it promises nothing about state a `sql` or `read`
statement left on the one it ran on. molds does not depend on it: every
transaction sets its canonical settings locally and takes only
transaction-scoped locks. See
`molds docs operations` for scheduling, cancellation, and uncertain outcomes.

## Operations

No ordinary write or timer removes snapshots, events, or receipts.
Operators monitor capacity. Schema changes ship SQL keyed by digest.
Admin `init` upgrades atomically under the init lock, first locking
`public.molds_installation` exclusively. Unknown digests are refused. Mixed
binaries and extension schema upgrades are unsupported.

The CLI never mutates itself automatically, emits telemetry, or requires a
resident process. `molds schema --json` is the machine contract.
`molds docs design-decisions` explains why these boundaries exist.
