# Extensions and profiles

Extensions add workflow behavior through the public CLI and database
interfaces.

## Extension command

Use a `molds-<name>` executable for a bounded operation. Put it on `PATH`.

molds passes app as `MOLDS_DATABASE_URL` for nested molds commands, ext as
`MOLDS_EXT_URL` for `api_v1`, and the selected project and installation ID;
the caller's `MOLDS_ACTOR` is inherited. Admin and ro are absent and config is
isolated. Persistent operational assets belong under
`MOLDS_EXTENSION_STATE_DIR` (`~/.molds/extensions`). `molds docs extending`
lists the full environment.

## Hook

Use a profile-declared pre-write hook for fast synchronous policy that must
atomically allow or veto a mold write. SQL callers of `api_v1.emit()` cannot
be governed, so `ext.*` events are outside profile policy: no hook sees them.
Hooks receive a versioned JSON envelope and typed proposed-state files. They do not rewrite operations.

Pre-write hooks and auditors get ro as `MOLDS_DATABASE_URL`; post-write hooks
and profile commands get app there and ro as `MOLDS_RO_URL`. Hooks and
auditors cannot run `events emit` or external commands, and profile commands
cannot run `events emit` or extension commands (`invalid`).

Post-write hooks may write after commit, as `hook:<name> for <actor>`, nested
8 deep within one budget. Failures are evented but cannot undo the write.
molds keeps the result on stdout and emits a schema-backed warning on stderr.

## Watcher

Use a watcher for slow or asynchronous reactions. Watchers consume bounded
event pages, perform effects idempotently, and persist a resume cursor only
after success. Exit 24 carries the replacement `start_cursor` when an epoch
reset requires a rebuild.

### Core event vocabulary

Everything else on a stream is an `ext.*` extension event.

- `project.registered`: A project name was registered and seeded with its default states
- `core.create`: A mold was created
- `core.title_set`: A mold's title changed
- `core.state`: A mold moved to another state, or its state was renamed
- `core.section_set`: A section was replaced; carries its content
- `core.section_append`: Text was appended; carries the block
- `core.section_remove`: A section was removed
- `core.field_set`: A JSON field was set
- `core.field_unset`: A JSON field was removed
- `core.edge_add`: A typed directed edge was added
- `core.edge_remove`: A typed directed edge was removed
- `core.delete`: A mold was deleted, after removals of its outgoing edges
- `core.types`: A mold type was added, removed, renamed, or made the default, or its edge rules changed
- `core.states`: A type's vocabulary changed; `action` names the `states` subcommand
- `core.lease_claim`: Work ownership was claimed on a mold
- `core.lease_release`: A live lease was explicitly released
- `core.hook_failed`: A post-write hook failed after the write committed
- `core.profile_activated`: A project atomically changed its active profile; carries the `renames` it applied
- `core.project_archived`: The project was archived; no event follows until `core.project_unarchived`
- `core.project_unarchived`: The project was unarchived and takes writes again

`project.registered`, `core.types`, `core.states`, `core.hook_failed`,
`core.profile_activated`, `core.project_archived`, and
`core.project_unarchived` carry no mold association; the rest name a mold.
A lease that expires
or whose mold is deleted emits no `core.lease_release`, so a watcher tracking
ownership must judge deadlines and deletions. Section set/append events carry
`content_bytes`, the content (`null` with `truncated: true` past 8 KiB), and
`block`, which `api_v1.blocks` maps by `hash` to exactly the text written
(events from before the upgrade adding it lack it). A profile whose pre-write
hook validates section writes reads those records back by section name with
`molds events --section NAME --since CURSOR`; `ext.*` events cannot be
hook-validated.
A rename's `core.state` events follow its `core.states` or
`core.profile_activated` event in the same commit, so a watcher can tell them
from moves. `molds schema --json` gives the exact payload of each.

## Extension schema

Use an extension-owned PostgreSQL schema for durable projection or state.
Extensions read `api_v1` and emit namespaced events through `api_v1.emit()`.
Read your own `ext.*` records back by type with `molds events --type ext.NAME
--since CURSOR`, not SQL scans of section content.
Core tables are private and may change.

An extension schema with singleton state must bind to one selected molds
project and refuse commands from another project. Supporting multiple projects
requires project-keyed extension tables and lifecycle ownership.

Packages ship PostgreSQL bootstrap and migration SQL. Admin creates
the schema and grants; the extension migrates with its confined ext
credential.

## Package lifecycle

An extension package owns:

- `molds-package.json` compatibility metadata;
- its executable and docs;
- install, migration, upgrade, status, and uninstall behavior;
- an enumerable list of files, hooks, configuration, processes, and database
  objects it leaves behind.

There is no molds registry or in-process plugin ABI. Acquisition can use local,
Git, URL, or package-manager mechanisms while lifecycle remains package-owned.

## Profile

A profile is the durable policy identity of a project. Every project has exactly
one: new projects start with built-in `default`, while a custom profile pins an
installed package's name, version, tree digest, typed configuration, types
with their states and edge rules, hook declarations, and effective budgets.
Activation refuses a project whose molds are of an undeclared type or state,
or whose edges a restricted type's declared edge rules do not allow. A version
may declare `renames` from the version it replaces; activating it there moves
the molds first, in the same transaction, and `profile audit` lists them.

```sh
molds profile install ./package
molds profile install https://example.test/profile.git --ref COMMIT
molds profile inspect example@1
molds profile audit example@1 --project work
molds profile activate example@1 --project work
molds profile show --project work
```

A Git source must carry no credential; authenticate with a Git credential
helper or SSH key. Installation is local trust, not activation. App-authority
activation audits and commits under the project lock. Any app URL holder can
change the profile or select `default`, so policy is cooperative, not
enforcement against hostile app clients. For noncompliant data, use a fresh target and ordinary writes with new IDs.

The exact installed tree is verified and snapshotted before commands, docs,
audits, hooks, and writes. If it is absent or modified, reads, `events emit`, and
`api_v1.emit()` work; other writes fail `profile_unavailable`. Activate `default` to return to unrestricted molds;
current vocabulary is preserved and type and state administration become available.

Profiles may declare workflow commands and docs. Profile commands beat
extension commands but never built-ins. Active profile docs are selected with
`molds docs [topic] --project <project>`.

## Start building

The executable recipe, hook schema, watcher loop, SQL bootstrap,
manifest, and lifecycle rules are available offline:

```sh
molds docs extending
molds schema --json
```

Keep an extension small enough that its source, manifest, migrations, docs, and
tests can be understood together. Prefer stable JSON and `api_v1` surfaces over
parsing terminal output.
