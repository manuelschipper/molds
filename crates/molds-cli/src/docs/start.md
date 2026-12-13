# Start

molds is a programmable coordination layer for agents, built on Postgres. This
topic goes from a fresh install to a first mold; on an existing setup, use
`molds docs agent`.

## 1. Install the binary

Installs a verified release to `~/.local/bin` without sudo (macOS or Linux,
arm64 or x86_64). Set `MOLDS_VERSION=v0.4.2` to pin, or rerun to update:

```sh
curl -fsSL https://molds.dev/install | sh
molds --version
```

Or build from source (Rust 1.91+, native build tools, Cargo bin on `PATH`):
`cargo install --git https://github.com/manuelschipper/molds --tag v0.4.2 --locked`
(or `cargo install --path . --locked` from a checkout).

## 2. Initialize molds

Local mode needs a non-root user on macOS or Linux (glibc 2.25+, arm64 or
x86_64), `ps`, and first-run network access. To use your own PostgreSQL, set
`MOLDS_ADMIN_URL` as a superuser first (see `molds docs setup`).

```sh
molds init
```

With no database URL set, `init` downloads a pinned PostgreSQL 16 into
`~/.molds/postgres`, starts it on 127.0.0.1, and saves the app URL owner-only
to `~/.molds/database-url`. Later commands start it when stopped.

## 3. Create and select a project

Project names start with a lowercase ASCII letter plus up to 15 lowercase
letters or digits. Give each writer a distinct `MOLDS_ACTOR`:

```sh
export MOLDS_ACTOR=me
molds projects create work
export MOLDS_PROJECT=work
molds status --json
```

Check both `result.issues` (empty) and `result.project` (`"work"`). To bind a
directory across shells later, confirm `.molds-project` does not already exist
before writing `work` plus LF to it.

## 4. First mold

Capture the ID `create` returns (Bash) and stop if creation fails:

```bash
read -r id _ < <(molds create "First mold") &&
printf 'Created %s\n' "$id" &&
molds show "$id" &&
molds list
```

For automation, pass `--json` and read `.result.id` (`molds docs journey`).
Continue with `molds docs tutorial`, `molds docs credentials`, or
`molds docs extending`.
