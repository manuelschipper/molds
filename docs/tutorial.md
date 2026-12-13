# Tutorial

molds is a programmable coordination layer for agents, built on Postgres: one
CLI backed by a local PostgreSQL it sets up, or one you operate.
`molds docs start` is the fastest path from nothing to a working
installation; this tutorial adds the detail and continues into daily use.

## Install

Install a verified release to `~/.local/bin` without sudo (macOS or Linux,
arm64 or x86_64; WSL on Windows):

```sh
curl -fsSL https://molds.dev/install | sh
molds --version
```

Set `MOLDS_VERSION=v0.4.2` to pin a release, or rerun to update. Or build from
source (Rust 1.91+, native build tools, Cargo bin on `PATH`):
`cargo install --git https://github.com/manuelschipper/molds --tag v0.4.2 --locked`
(or `cargo install --path . --locked` from a checkout). After updating, run
`molds init` when the schema changes. Local mode needs glibc 2.25+ on Linux.

## Initialize molds

Local mode needs a non-root user, `ps`, and first-run network access. For your
own PostgreSQL, set `MOLDS_ADMIN_URL` as a superuser first (`molds docs setup`).

```sh
molds init
```

With no database URL set, `init` downloads and starts a local PostgreSQL 16,
installs the schema, creates its immutable installation ID, generates one app
password, and provisions the installation-scoped app/ext/read-only roles. It
saves the app URL owner-only to `~/.molds/database-url`, which later commands
read when `MOLDS_DATABASE_URL` is unset.

## Create and select a project

A project groups molds and gives them an id prefix. Create one, then select it
for the current shell:

```sh
molds projects create work --json
export MOLDS_PROJECT=work
molds status --json
molds projects create other
molds --project other list
```

Check both `result.issues` (empty) and `result.project` (`"work"`; `null` when
unselected). To bind a directory later, inspect `molds status --json` and check
`.molds-project` does not already exist before writing one valid project name
plus LF to it. Descendants inherit the nearest file; `--project` and
`MOLDS_PROJECT` override it. Ordinary commands need only the app URL;
`MOLDS_ADMIN_URL` is for initializing, restoring, and resetting your own
PostgreSQL.

## Create and inspect work

Run these blocks in the same Bash shell so `"$id"` carries the ID `create`
returns through every later step and stops if creation fails:

```bash
read -r id _ < <(molds create "Investigate flaky test") &&
printf 'Created %s\n' "$id" &&
molds list &&
molds show "$id"
```

New molds begin in the default state of the project's default type, `mold`,
whose starting vocabulary is `open` and `closed`. New projects use the
built-in unrestricted `default` profile, so they may define their own
vocabulary:

```bash
molds states add review
molds states allow open review
molds states mode restricted
molds states list
molds state "$id" review --base-revision 1
```

A type starts in `open` transition mode, which allows every move and keeps
allow rules without enforcing them. `restricted` mode allows only listed moves
and creates molds only in initial states: the default, plus any marked with
`molds states initial <state> on`.

To keep molds with other lifecycles in the same project, add a type. It
starts with its own `open` and `closed`, and `--type` scopes `states` to it:

```sh
molds types add note
molds states add archived --type note
molds create "Meeting notes" --type note
```

A custom profile instead owns the project vocabulary and policy:

```sh
molds profile install ./path/to/profile
molds profile activate example@1 --project work
molds profile show --project work
```

Activation first audits the whole project (every mold must be of a declared
type and in one of its states, every edge a restricted type's mold starts
must match one of that type's edge rules, and the profile's audit command
runs if it declares one) and commits the
profile and vocabulary atomically. If existing molds are not compliant, use a fresh target project
rather than forcing or rewriting them in place.

## Edit a mold

Write one section from standard input. Document-changing commands require
`--base-revision`: pass the revision the last read or write reported, and a
competing change makes the write fail instead of overwriting it.

```bash
molds section set "$id" Notes --stdin --base-revision 2 <<'EOF'
The failure appears only under concurrent writes.
EOF
```

For a complete edit, save the exact document printed by `show`, edit it, then
apply it:

```bash
molds show "$id" >"$id.md"
$EDITOR "$id.md"
molds apply "$id" --file "$id.md"
```

The document carries its revision. If another writer changed the mold,
`apply` exits `cas_conflict` instead of overwriting newer work.

## Use molds from automation

Add `--json` for versioned success and error envelopes. Read `.result.id` from
`create --json` and pass that ID to later commands (see `molds docs journey`):

```sh
molds create "Retry-safe work" \
  --idempotency-key job-7-create --json
molds list --json
molds schema --json
```

The list result contains `molds`, `has_more`, and `next_after`. When
`has_more` is true, continue with the returned exclusive boundary and repeat
all filters and projection flags:

```sh
molds list --state open --limit 20 --json
molds list --state open --limit 20 --after work-20 --json
```

Stop when `has_more` is false and `next_after` is null.

Generate one idempotency key per logical write and reuse it for every retry of
that write. Successful document-write results include the resulting `revision`,
the durable `changed` outcome, and whether the original result was `reused`.
Use the returned revision for the next guarded write. Branch on stable exit
codes or error slugs, never message prose:

```sh
molds docs errors
```

## Next

- `molds docs journey` follows one mold across agents, review, and retry.
- `molds docs concepts` explains the data model.
- `molds docs cli` tours every command family.
- `molds docs operations` covers credentials, backup, storage, and PostgreSQL operations.
- `molds docs extensions` explains hooks, commands, watchers, and profiles.
