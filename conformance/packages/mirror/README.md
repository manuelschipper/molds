# Mirror conformance package

This internal fixture is structurally different from the runner: it is a
rebuildable, cursor-backed projection with no work leases or core completion writes.
Watch mode propagates an unexpected `molds events --follow` failure and always
terminates the child when it stops. An epoch reset rebuilds the projection,
then exits nonzero so a `Restart=on-failure` supervisor starts a fresh event
process from the rebuilt cursor.

For the shared extension role, the DBA first applies the package bootstrap:

```sh
psql "$MOLDS_ADMIN_URL" -X -v ON_ERROR_STOP=1 \
  -f conformance/packages/mirror/bootstrap.sql
```

Then:

```sh
chmod 700 conformance/packages/mirror/molds-mirror
PATH="$PWD/conformance/packages/mirror:$PATH" molds mirror install
molds mirror upgrade
molds mirror sync
molds mirror watch
molds mirror status --json
molds mirror uninstall
```

This fixture supports the shared confined extension role used by
`molds mirror`. The generic isolated-role recipe is for custom executables
invoked directly and is not a Mirror lifecycle mode.

Install and upgrade allow the `open -> mirrored` route. Allow rules are
enforced only in a `restricted` project, so Mirror never restricts movement on
its own and never changes the transition mode. Rerunning install is the
partial-failure recovery path. Uninstall removes an owned transition and removes `mirrored`
only when it is unreferenced and has no operator-added transition policy;
otherwise it reports the retained state.
One Mirror installation is bound to one molds project per database. Install,
sync, watch, and uninstall refuse a different selected project; status reports
the mismatch as degraded. Package documentation remains with the package and
is not installed into molds' topic index.

## Primitive-use and convention audit

- `events --from-start`, bounded `--since` reads, and `events --follow`:
  authoritative input, complete paged bootstrap, and cursor recovery; local
  `event_type` filtering was sufficient, so molds adds no
  `events --type` core option.
- `api_v1.emit()`: atomically pairs projection state with public observability,
  called last with a cursor-derived idempotency key.
- `schema` and `states`: compatibility plus conservative shared-vocabulary
  lifecycle.
- Extension schema: installation marker, source-event projection, cursor, and
  seed manifest; sync drains every bounded page and epoch resets rebuild from
  the supplied start cursor.
- Lifecycle burden implemented here: management branches, status JSON, one SQL
  migration, residue inventory, supervisor-owned watcher, and conservative
  operator-modification handling.
