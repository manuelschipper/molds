# Mirror conformance package

`molds mirror sync` copies core events into `ext_mirror.events` and persists
the last committed cursor in `ext_mirror.cursor`. `molds mirror watch` follows
the stream continuously. The projection is rebuildable: core events remain the
authority, so dropping the schema and replaying reconstructs it.

Each source event is inserted idempotently and publishes
`ext.mirror.applied` through `api_v1.emit()` in the same transaction. The emit
call is last. A retry after an ambiguous commit reuses both the cursor primary
key and the emit idempotency key. Mirror-generated events are recorded but do
not recursively emit another event.

Initial sync starts from the explicit stream start and drains bounded pages
until caught up. On exit 24 (`reset_required`), the watcher reads the supplied
start cursor from stderr, discards its projection, stores that cursor, and exits
nonzero for its supervisor to restart.

Use a direct PostgreSQL URL. Transaction-pooling breaks the watcher's LISTEN
session. Run `watch` under systemd, launchd, or the platform supervisor; the
extension itself installs no daemon. This document remains package-local;
molds documentation topics come only from built-ins and the selected project's
active profile.
