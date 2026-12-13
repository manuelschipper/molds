# Operational status

`molds status` reports observable molds facts without initializing, repairing,
or writing configuration:

```sh
molds status
molds status --project work --json
```

The JSON aggregate exits zero whenever it can be rendered, including when
`issues` is nonempty. Automation must branch on the typed `issues` collection:
empty means healthy and any item means unhealthy. Human output derives its
`health` line and issue-specific recovery guidance from that same collection.
An initialized database with no selected project is healthy; project readability
is checked only when a project is selected. `database_url_source` names where the
app URL came from: `environment` (`MOLDS_DATABASE_URL`, which wins even when
stale), `credential_file` (`~/.molds/database-url`), or null for neither. Status
never prints a URL or password.

Runtime checks verify installation identity, principal, and required grants
for each available authority. Ordinary calls check app, ext, and ro; child
runtimes check only their allowed roles. A selected project reports whether
it came from `--project`, `MOLDS_PROJECT`,
or `.molds-project`. The connection attempt and SQL statements are each
bounded at five seconds. PostgreSQL process, storage, and provider
health remain the operator's responsibility.

A login or privilege the server refuses is `authority_mismatch` and makes
`managed_roles_valid` false, even when another authority could not be
checked; with no refusal, an unchecked authority leaves it null. A connection
that fails any other way, for any authority, is `database_unreachable` and
makes `database_reachable` false, even when another authority was refused.

## Issue recovery

Human output prints one recovery line per issue:

- `configuration_invalid`: review `molds docs setup` and `molds docs credentials`
- `binding_invalid`: replace the reported `.molds-project` with exactly `<project>` followed by LF
- `database_unreachable`: check PostgreSQL and TLS with `molds docs troubleshooting`
- `database_unreadable`: verify schema and grants; see `molds docs troubleshooting`
- `schema_missing`: run `molds init` to initialize, with `MOLDS_ADMIN_URL` unless the database is the local one
- `schema_incompatible`: run `molds init` with administrator authority and the retained app URL (`MOLDS_DATABASE_URL` for operator-owned PostgreSQL; local init uses saved URLs) to upgrade a known older digest; an unknown digest requires recreating the database
- `authority_mismatch`: run `molds init` with the app URL in use, adding `MOLDS_ADMIN_URL` unless the database is the local one; if the app URL itself is refused, add `--reset-credentials` and replace it
- `write_lock_held`: a session has held a write lock for over 30 seconds and writers behind it fail with a retryable error; see `molds docs troubleshooting`
- `project_invalid`: select a project matching `[a-z][a-z0-9]{0,15}`
- `project_missing`: choose a project from `molds projects list` or create one with `molds projects create <project>`
- `project_archived`: the selected project refuses writes; select another project from `molds projects list`, or run `molds projects unarchive <project>`
- `profile_unavailable`: reinstall the exact active profile shown by `molds profile show`

molds has no extension registry. Core status reports
`extensions_enumerable: false`; each installed package owns its own status.
