# Watchers

A watcher is an external process that tails `events --follow`, persists
the last successfully processed cursor, and rebuilds from core events.
LISTEN/NOTIFY is only a wake-up hint; bounded polling guarantees progress
when a notification is lost. Event-replay projections bootstrap explicitly
with `events --from-start`; bare `events` is only a recent tail. Exit 24 writes
`reset_required` and `start_cursor` to stderr; rebuild from that cursor. It is
not an empty page.

Every page includes `resume_cursor`, `has_earlier`, and `has_more`. Finite
consumers save the cursor after successful effects and request another page
only while `has_more` is true. `has_earlier` means events exist before the
page, omitted by a recent tail or already passed by the `--since` cursor; it
does not mean a forward page has more work. A commit after a
caught-up page can appear on the next cursor read. `--limit` defaults and caps
at 100 events per page or follow cycle.

Use ordinary supervision: systemd, launchd, a container restart policy,
or the platform equivalent. Transaction
pooling breaks LISTEN session state, so follow requires a direct database
connection. Watchers own retry, backoff, logs, and cleanup; core has no daemon.
Drain stdout and stderr concurrently. `molds docs extensions` lists the core event types;
`molds schema --json` gives their payloads.
