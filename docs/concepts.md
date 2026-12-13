# Core concepts

A database stores molds, revisions, leases, and events. Extensions define how a
project uses them.

## Database and project

A PostgreSQL database is one trust domain. A **project** is a mold namespace,
coordination boundary, type vocabulary, and commit-ordered event stream within
that database.

Projects organize molds; they do not isolate hostile tenants. Use separate
databases for mutually untrusted teams, agents, or extensions.

## Mold and document

A **mold** is one titled document with an id such as `work-1`, numbered within
project `work`. Its current **document** contains:

- a title;
- one state of its type;
- free-form JSON fields;
- ordered named text sections.

Each document change stores a complete immutable revision. `molds show` prints
the current materialization in round-trippable form; `molds apply` replaces
that document after checking the embedded base revision.

`molds delete` writes a **tombstone** revision without outgoing edges;
edges from other molds block it. Its leases end, it leaves `list`, `show`,
`api_v1.molds`, and `api_v1.molds_meta`, writes fail `not_found`, and its id is
never reused; history stays readable. Only a state rename revises it again,
with a new tombstone.

A write whose result already holds, such as an identical value or a batch
whose operations cancel out, returns `changed=false` at the current revision
and creates no revision, event, or hook invocation.

## Type, state, and transition

A project declares **types**, kinds of molds with their own lifecycles, such
as epics, tasks, and notes. Every mold has one type, chosen at create and
kept: renaming the type renames it. `create` without a type uses the
project's one default type.
A new project has one type, `mold`, with states `open` (default) and
`closed`.

Each type owns its state names, one default, initial markers, transition
rules, and a transition mode; one state name may exist in several types. A
mold's create state and every move are checked against its own type. `open`
(the default) allows every move and create state. `restricted` allows only
allowlisted moves (none if the allowlist is empty) and creates molds only in
initial states; the default state is always initial. molds assigns no
built-in meaning to type or state names.

Names can change in one transaction without a migration. Under `default`,
`states rename` moves a state's markers, rules, and molds, each mold getting
a revision and `core.state` event; `types rename` moves a whole type, its molds
keeping their revisions. A custom profile version declares `renames` from the
version it replaces, applied when it activates.

## Field, section, and edge

**Fields** hold free-form JSON values for structured queries. **Sections** hold
ordered text.

Field values and extension event payloads are **stored JSON values**: they
read back with the value written, and a write that cannot keep that is
refused as `invalid`.

- A number must be an integer from -9223372036854775808 to
  18446744073709551615 or a decimal that survives a round trip through a
  64-bit float: `0.1` is accepted, `1e-400` and `9007199254740993.5` are
  refused. Send other numbers as strings. Spelling is not kept: `1e2` reads
  back `100.0`, `1e19` as `10000000000000000000`, `-0.0` as `0.0`.
- Arrays and objects nest at most 64 levels.
- No string or key holds NUL (`\u0000`); no other text input does either.

An **edge** is a typed directed relation between two molds in one project. Edge
types are open vocabulary. An edge belongs to its `from` mold: adding or
removing one creates a revision of that mold, which records its outgoing edges.
Each type also holds **edge rules**, pairs of an edge type and a target type,
such as a `task` that may be `part-of` only an `epic`. While the type is
`restricted`, its molds start only edges a rule allows; an `open` type allows
every edge. Rules are checked when an edge is added, so changing them never
removes one.

`list` pages by mold id: `--after <ID>` never repeats its boundary, and later
inserts get higher ids. Each page is consistent; a multi-page traversal is not
one snapshot, so updates can change values or membership between pages.

## Revision and compare-and-swap

Every materialization has a positive revision. A write with
`--base-revision N` succeeds only if `N` is still current, so one writer
cannot silently replace another's change.
The guard is checked before no-op detection: a stale writer cannot turn its
request into success because a newer writer reached the same value.

A rejected write says why. The `cas_conflict` error reports `current_revision`
and, for an earlier base, `changed` (net diff in title, state, field keys,
section names, and edge types) and `target_changed`: whether `changed` overlaps
what this request's guarded operations write, and nothing about what you read.
When false, retry at `current_revision` or `--rebase` (`molds docs errors` lists
which verbs accept it) only for an independent edit (setting a status field
after another writer appended to `Log`); if your decision rests on other content
(closing a task after reading `Spec`), re-read when that content changed. When
true, always re-read.

`section append` and `edge` are lock-free: the guard is optional for them.
Every other write to an existing mold requires it (`apply` carries it in its
document header).

## Idempotency key

An explicit idempotency key identifies one logical write. Repeating the same
key and request returns the original result without hooks, events, or another
revision. Reusing the key for different input fails `key_mismatch`.

Keys are nonempty (max 1024 bytes) and never expire. Generate a compact key
once per retryable intent, not once per retry.

## Lease

A lease temporarily claims `(mold, purpose)`. It returns an opaque token and
database-clock deadline. Heartbeats extend it; expiration allows lazy reclaim.
A completion write may assert the token with `--lease`, fencing stale workers.

Different purposes may lease the same mold independently.

## Event and cursor

Event-producing core changes append to the project's commit-ordered event stream.
Lease heartbeats only renew their deadline and do not emit. Cursors have the
shape `<epoch>:<project>:<sequence>`. A watcher processes an event idempotently,
saves the returned resume cursor, and resumes with `--since`. Forward pages set
`has_more` when another event existed in the page query; recent-tail pages
always set `has_more=false`. Every page sets `has_earlier` when events exist
before it: a recent-tail page omitted them, and a forward page resumed from a
cursor past the stream start.
A later commit can appear after a page that reported caught up.

If restore or recovery changes the stream epoch, molds exits with the
`reset_required` error; its JSON error carries `start_cursor`. Projections
discard derived state and rebuild from that cursor.

## Hook, extension, and profile

A **hook** is a bounded synchronous action declared by the active profile.
Pre-write hooks may accept or veto but never alter the request; post-write
hooks run after commit.

An **extension** is an ordinary `molds-<name>` executable plus any package-owned
schema, migrations, docs, and lifecycle. A **profile** is the exact durable
policy identity of one project: built-in `default`, or a locally installed
package pinned by name, version, digest, configuration, vocabulary, and hooks.

These layers may change without changing the durable core.

`molds docs cli` maps the commands. `molds docs agent` is the copy-ready
primer. `molds docs journey` walks one multi-writer mold.
