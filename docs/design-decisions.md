# molds design decisions

This is the public rationale for molds' current boundaries. It explains the
choices that shape the product without reproducing its internal design
history. `molds docs architecture` describes the current system.

## Core primitives and extension meaning

molds stores documents, states, fields, edges, leases, revisions, and events.
It does not define what those primitives mean. Interpretation belongs in
profiles, hooks, extensions, and conventions.

A feature belongs in core only when multiple real extensions cannot implement
it safely through existing primitives.

## No molds daemon

molds adds no daemon between clients and PostgreSQL. PostgreSQL already
provides transactions, locks, durable indexes, authentication, backup tooling,
and remote multi-writer access. One static CLI keeps local installation and
failure diagnosis small.

The tradeoff is explicit: network latency is part of write latency, and
someone operates PostgreSQL. For one user on one machine that is molds itself:
`init` with no URLs downloads pinned PostgreSQL binaries and creates a private
loopback cluster that commands start on demand. That is a supervisor-free
convenience, not a daemon: clients still talk to PostgreSQL directly, and a
team or hosted database stays operator-owned.

## History is full and permanent

No ordinary write and no timer ever removes or rewrites a revision, an event,
or an idempotency receipt; only an administrator's redaction erases content
(`molds docs redaction`). Each document revision is a complete immutable
snapshot. Complete snapshots rather than deltas keep historical reads,
hashing, restore, and corruption diagnosis simple. Revisions share section
content as stored blocks, so an append stores only its own text and an
unchanged section adds nothing.

Idempotency receipts are permanent for the same reason: expiring one could
turn a late retry into a duplicate write. molds provides monitoring guidance
instead of a TTL whose behavior varies by deployment.

Retiring therefore freezes or hides instead of removing: a project by
`projects archive`, which refuses its writes and keeps every read; a mold by a
terminal state or a tombstone `delete`; everything else with its mold or
project.

## Concurrency is serialized per project

Writes take a PostgreSQL advisory transaction lock for one project. This gives
authoritative same-project hook checks and commit-ordered event sequences without
a distributed coordinator. Different projects continue independently.

The tradeoff is that slow pre-write hooks reduce throughput for that project.
Evidence from real deployments will decide whether this boundary must evolve;
asynchronous policy would weaken the guarantee and is not a transparent
optimization.

## Retry safety is explicit

Clients opt into replay safety with a caller-stable idempotency key. The key is
checked inside the write transaction and project lock. Compare-and-swap rejects
stale document edits, and leases fence temporary work ownership.

molds does not deduplicate equal content automatically. Two identical titles
may represent two real intentions; only the caller can identify a retry.

## Hooks and extensions

Hooks are synchronous, bounded profile actions. Pre-write hooks receive typed
proposed state, may accept or veto, and cannot mutate the request. Post-write
hooks run after commit. Keeping both in the active profile makes policy a durable
project fact instead of machine or repository configuration.

Larger behavior belongs in out-of-process extensions. Executables avoid a
language-specific ABI, isolate dependencies, remain replaceable, and work with
ordinary packaging tools. Packages own installation, migrations, upgrades,
status, and removal because only the package knows its residue.

There is deliberately no molds-owned extension registry or in-process plugin
system.

## The database API is explicit; tables are private

Extensions use the `api_v1` views and functions. Physical tables remain private
so the store can evolve without turning every index and column into a public
promise. In molds 0.x, minor releases may change the views and functions in
`api_v1` without changing its version number. Once molds guarantees compatibility,
a breaking change to the public database API will require a parallel version.

The same principle applies to JSON: typed Rust results and committed JSON
Schemas are checked together. Core CLI success, error, and warning envelopes
carry `schema_version`; hook envelopes use `envelope_version`, while extension
artifacts follow their own committed schemas.

## Security boundaries

Role-separated credentials limit subprocess authority: admin, app, ext, and
read-only work have distinct PostgreSQL roles. A `.molds-project` file carries
only context selection; executable trust is an explicit profile installation
or ordinary PATH installation.

The operator injects one root runtime app URL, or local `init` saves it to an
owner-only file that top-level commands read when none is injected. molds
derives ext and read-only passwords from it and the immutable installation ID,
and stores no other database password but the local cluster's superuser URL. A file at rest is no weaker than the
shell profile most users would otherwise export the URL from. molds never hands
it to a child runtime, so confinement for ext/read-only subprocesses is as
before: credential routing among cooperating code, not a sandbox against code
running as the same user, which can read the file. It deliberately gives an
app holder the ability to derive both child credentials. Administrator
authority remains separate and command-scoped, except that the local cluster
keeps its own superuser URL beside its data, readable by that same user.

Each database has an immutable identity that scopes its managed roles.
molds rejects a role-separated URL that reaches another identity or
authenticates as the wrong managed role, and removes the cluster-wide default
`CONNECT` grant during provisioning.

Profile policy is cooperative among app-credential holders because app
authority can activate another installed profile or `default`. A mandatory
policy against hostile app clients would require a separate database-enforced
authority boundary.

This does not sandbox same-user installed software. Installed code can read the
user's files, and projects do not isolate mutually hostile tenants. Separate
databases are the security boundary for untrusted teams or extensions.
Profile subprocesses nevertheless receive an isolated configuration home and
only the required non-admin authorities: ro, app, or app+ro for a command that
may launch governed writes. Installation remains the explicit trust action;
this process isolation is not a host-filesystem security sandbox.

## One schema file, digest-based upgrades

molds 0.x makes no mixed-binary promise. Supporting old and new binaries over
an evolving contract would permanently add compatibility branches and
mixed-version testing. That cost is deferred until real fleets require
zero-downtime upgrades. One schema file defines a fresh database. Schema
changes ship SQL upgrade files keyed by digest. Admin `init` applies
known upgrades atomically under the init lock, first locking
`public.molds_installation` exclusively to drain callers. The digest tracks
upgrades. Unknown digests are refused.

## Rendered and machine interfaces are separate

Rendered output is concise and safe to display; `show` uses an exact
round-trippable document format. Agents and automation use `--json`, stable
exits, `molds schema --json`, and versioned event cursors. Machine consumers
should never parse column spacing or prose.

Documentation is available through bounded `molds docs` topics so an agent can
load one operational concern without ingesting a manual.

`molds docs philosophy` gives the shorter statement of the durability and
extension principles behind these decisions.

## Criteria for changing these decisions

Public evidence, not hypothetical flexibility:

- measured workloads exceeding the committed hook or lock budgets;
- deployments that cannot schedule schema maintenance;
- extension patterns that repeatedly need unsafe private-table access;
- storage measurements showing permanent receipts dominate real databases;
- a security requirement that cannot be met with separate databases.

Until then, the smaller contract is intentional.
