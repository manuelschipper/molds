# molds documentation

Every guide here is also built into the CLI: `molds docs tutorial` prints
`tutorial.md`, and bare `molds docs` lists the entry topics.

New to molds, read the tutorial, then the journey. For an agent, have it run
`molds docs agent` (the agent primer) or add that output to its instructions,
and point it at the CLI guide and `errors` for detail.

- [Tutorial](tutorial.md) — install, initialize, create and edit molds, and automate with JSON.
- [Journey](journey.md) — one mold across planning, building, review, conflict, retry, and resumption.
- [Agent primer](agent.md) — copy-ready CLI instructions for `AGENTS.md` or `CLAUDE.md`.
- [Concepts](concepts.md) — projects, molds, types, states, revisions, idempotency, leases, events, and profiles.
- [CLI guide](cli.md) — commands, project selection, output, safe writes, queries (with search and recency examples), events, and sessions.
- [Extensions and profiles](extensions.md) — commands, hooks, watchers, extension schemas, and packages.
- [Operations](operations.md) — credentials, storage, backup, redaction, watchers, uninstall, and health.
- [Troubleshooting](troubleshooting.md) — recovery for common configuration, concurrency, hook, and cursor failures.
- [Architecture](architecture.md) — components, data model, write path, and trust boundaries.
- [Design decisions](design-decisions.md) — why molds keeps these boundaries and what it leaves out.
- [Document grammar](grammar.md) — the round-trippable format used by `show` and `apply`.

Runbooks that ship only in the CLI, linked from the guides above:

- [`start`](../crates/molds-cli/src/docs/start.md) — shortest path from installation to the first mold.
- [`setup`](../crates/molds-cli/src/docs/setup.md) — the local PostgreSQL, providers, and the trust boundary.
- [`credentials`](../crates/molds-cli/src/docs/credentials.md) — the runtime credential, rotation, and recovery.
- [`errors`](../crates/molds-cli/src/docs/errors.md) — exit codes, error slugs, and recovery actions.
- [`status`](../crates/molds-cli/src/docs/status.md) — health checks and issue recovery.
- [`storage`](../crates/molds-cli/src/docs/storage.md) — permanent history, capacity, and retention.
- [`restore`](../crates/molds-cli/src/docs/restore.md) — backup, restore, and post-restore checks.
- [`redaction`](../crates/molds-cli/src/docs/redaction.md) — exceptional removal of content from history.
- [`watchers`](../crates/molds-cli/src/docs/watchers.md) — consuming events with cursors and resets.
- [`extending`](../crates/molds-cli/src/docs/extending.md) — end-to-end recipe for commands, hooks, watchers, and packages.
- [`philosophy`](../crates/molds-cli/src/docs/philosophy.md) — the durability and extension principles behind molds.
- [`uninstall`](../crates/molds-cli/src/docs/uninstall.md) — removing molds and what remains.

`molds schema --json` prints the machine-readable command and wire contract.
The [changelog](../CHANGELOG.md) lists notable changes.
