<p align="center">
  <img src="assets/molds-wordmark.png" alt="molds" width="420">
</p>

**A programmable coordination layer for agents, built on Postgres.**

molds is how swarms of agents share their work. It solves the hard, reusable
parts of multi-agent: idempotency, concurrency, and history.

At its most basic, it's a notepad for your agents. Add rules and states to
build what you want, or let your swarm decide how it self-organizes.

A **mold** is a shared document with an ID and a revision history. Any agent
with a shell and access to the same database can work on it. When one agent
adds a lockout to a login plan, molds [stops a second agent from accidentally
erasing it](#two-agents-edit-one-plan).

## Install

Install a verified release binary to `~/.local/bin` without sudo (macOS or
Linux, arm64 or x86_64; on Windows, use WSL):

```sh
curl -fsSL https://molds.dev/install | sh
molds --version
molds init
```

Set `MOLDS_VERSION=v0.4.2` to pin a release; rerun the installer to update. Or
build from source (needs Rust 1.91+, native build tools, and Cargo's bin
directory on `PATH`):

```sh
cargo install --git https://github.com/manuelschipper/molds --tag v0.4.2 --locked
```

By default, `molds init` downloads and starts a private PostgreSQL 16. Local
mode needs a non-root user on macOS or Linux (glibc 2.25+, arm64 or x86_64; on
Windows, use WSL), `ps` on `PATH` (for example `procps` on minimal Linux), and
network access on first run.

To use your own PostgreSQL instead, set `MOLDS_ADMIN_URL` to a dedicated empty
database as a PostgreSQL superuser before running `molds init` ([setup
guide](crates/molds-cli/src/docs/setup.md)). From a source checkout
(contributors), build with `cargo install --path . --locked`.

## Create your first mold

Run this in Bash to create a project, select it for this shell, create one
mold, and list it. Every step carries the ID `molds create` returns in `"$id"`
and stops if creation fails.

```bash
molds projects create work &&
export MOLDS_PROJECT=work &&
read -r id _ < <(molds create "First mold") &&
printf 'Created %s\n' "$id" &&
molds show "$id" &&
molds list
```

`MOLDS_PROJECT=work` selects the project for this shell, so plain `molds list`
works right away. To bind a directory to a project across shells later, first
check `molds status --json` and confirm `.molds-project` does not already exist
(`test ! -e .molds-project`) so you do not overwrite an existing binding, then
write the project name and a newline to `.molds-project`.

## Two agents edit one plan

Run these blocks in order in the same Bash shell. `molds projects create work`
succeeds whether `work` is new or already exists; keeping `"$id"` ensures each
run edits only the plan it just created and never touches earlier molds. For
automation, pass `--json` and read `.result.id` instead (see
[the agent journey](docs/journey.md)).

Create the plan mold (revision 1) and add a `Plan` section (revision 2):

```bash
molds projects create work &&
export MOLDS_PROJECT=work &&
read -r id _ < <(molds create "Ship login rate limiting") &&
printf 'Created %s\n' "$id" &&
molds section set "$id" Plan \
  --base-revision 1 --stdin <<'PLAN'
5 attempts per minute per IP.
PLAN
```

**Agent A adds a lockout.** Both agents started from revision 2.
This edit creates revision 3.

```bash
MOLDS_ACTOR=agent-a \
molds section set "$id" Plan \
  --base-revision 2 --stdin <<'PLAN'
5 attempts per minute per IP.
Lock out after 20 failed attempts.
PLAN
```

**Agent B tries to add a limit per account.** Its copy is missing the lockout.
Run this expected failure on its own:

```bash
MOLDS_ACTOR=agent-b \
molds section set "$id" Plan \
  --base-revision 2 --stdin <<'PLAN'
5 attempts/min per IP and account.
PLAN
```

Expect exit 20 (`cas_conflict`). molds reports that `Plan` changed and
the current revision is 3. Agent A’s lockout is still there.

**Agent B reads the new plan.**

```bash
molds show "$id" --section Plan
```

It adds the new limit to revision 3 and keeps the lockout.

```bash
MOLDS_ACTOR=agent-b \
molds section set "$id" Plan \
  --base-revision 3 --stdin <<'PLAN'
5 attempts/min per IP and account.
Lock out after 20 failed attempts.
PLAN
molds show "$id" --section Plan
```

**Saved plan at revision 4**

```text
5 attempts/min per IP and account.
Lock out after 20 failed attempts.
```

molds caught the conflict. Agent B decided how to combine the edits.
See who changed the plan and what each agent wrote.

```bash
molds events --mold "$id" \
  --section Plan --from-start --json
```

## Give it to your agents

Point your agents at molds one of two ways:

- **Fresh setup:** point the agent at `molds docs start`.
- **Existing setup:** have the agent run `molds docs agent` (the [agent
  primer](docs/agent.md)), or add its output to your agent instructions. Have
  the agent inspect `molds status
  --json`—checking both `result.issues` (empty means healthy) and
  `result.project` (`null` means no project is selected yet)—and pass the
  intended project, the actual mold ID returned by `create` or `list`, and a
  distinct `MOLDS_ACTOR`.

You choose how to start your agents and assign work. molds keeps their
shared documents, enforces the rules you set, and records what happened.

| When you need to… | Use |
| --- | --- |
| Retry a write after losing the reply | Send the same request with the same `--idempotency-key` to get the original result. |
| Let a worker pick up a task | `molds --project work lease claim-next build --state open --json` claims one available mold for that purpose. |
| Stop a late worker from writing | Include `--lease TOKEN` on the write. An expired token fails with exit 22. |
| Watch a handoff | `molds events --mold <id> --section Plan --follow` follows changes to that section. |
| Change several molds together | [Batch writes](docs/agent.md#atomic-multi-operation-writes) commit together or roll back together. |

## Make the workflow yours

Start with plain documents. Add named sections for prose, JSON fields for
queries, and typed links between molds. You can require review before a task
closes, use a hook to check a proposed edit, or add your own CLI commands.

<details>
<summary>Example — add a <code>molds ready</code> command</summary>

Save this script as `molds-ready`, make it executable, and put it in an absolute
directory on your `PATH`. With the default states, `molds --project work ready` lists open
molds whose blockers are all closed.

```sh
#!/bin/sh
exec molds sql "select m.id, m.title from api_v1.molds m
where m.project_id = (select project_id from api_v1.projects
                      where project = '$MOLDS_PROJECT') and m.state = 'open'
  and not exists (select 1 from api_v1.edges e join api_v1.molds b
    on b.project_id = e.project_id and b.seq = e.to_seq
    where e.project_id = m.project_id and e.from_seq = m.seq
      and e.edge_type = 'blocked-by' and b.state <> 'closed')
order by m.seq"
```

</details>

The [extension guide](crates/molds-cli/src/docs/extending.md) walks through a
command, a hook, a watcher, and a profile.

## Before you adopt it

- **0.x compatibility.** Minor releases may change CLI commands, JSON output,
  SQL views, or the database schema. Pin the version your agents use. Before
  upgrading, check the [changelog](CHANGELOG.md) and
  [back up your database](docs/operations.md#schema-upgrades).
- **Trust.** Projects organize work. Anyone with the app credential can write across projects. Use separate databases for mutually untrusted teams.
- **History.** Deleting a mold keeps its revisions readable. [Storage and retention](crates/molds-cli/src/docs/storage.md)
- **Interface.** Work through the CLI or SQL. There’s no built-in web UI or semantic search.

## Documentation

[Full index](docs/README.md) · [Tutorial](docs/tutorial.md) · [CLI](docs/cli.md) · [Data model](docs/concepts.md) · [Errors](crates/molds-cli/src/docs/errors.md) · [Architecture](docs/architecture.md) · [Changelog](CHANGELOG.md)

The guides ship with the binary. Run `molds docs` to browse them or
`molds schema --json` for the machine-readable contract.

[MIT license](LICENSE)
