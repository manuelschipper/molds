# Repository guidance

Public behavior is documented under `docs/` and exposed mechanically by
`molds schema --json`. Keep both aligned with the implementation and tests.
Internal planning notes are not part of the repository or product contract.

## Pre-release versioning

molds is pre-release. The database schema is one file,
`crates/molds-store/src/schema.sql`, which `init` installs on an empty database.
Each schema change ships SQL in `crates/molds-store/src/upgrades/`, registered
in `schema.rs` by source and target digest. `init` applies known upgrades under
the init lock and an exclusive lock on `public.molds_installation`, recording
each new digest in the same transaction. The digest is the only upgrade state;
ordinary operations still require an exact match. Each upgrade must pass the
Git-history catalog comparison and data-preservation check in
`conformance/database_runbooks.py`. Keep a complete upgrade chain to the
current schema from every digest shipped in a tagged release of this
repository, starting at `v0.4.2`. A release's digest is `sha256:` and the
SHA-256 of `schema.sql` at its `vX.Y.Z` tag.

Keep the public wire schema version at `1` unless the user explicitly asks to
begin versioned compatibility work. Breaking changes should update the schema
file, contract, documentation, and tests in place.

Do not add production-release machinery speculatively: no
compatibility shims, deprecation paths, rolling-upgrade
branches, or legacy-shape support merely because a released product would need
them. Prefer the smallest clean pre-release end state and verify it against a
disposable database.

Keep the workspace dependency direction one-way:

- `molds-contract` defines frozen wire types and has no database or CLI code.
- `molds-store` depends on `molds-contract` and owns persistence correctness.
- The root `molds` package depends on both and owns command-line behavior. Its
  source remains scoped under `crates/molds-cli/`; the root manifest lets its
  embedded public docs ship in the same Cargo package without duplication.

CLI growth should stay mechanical: one verb per command file and matching CLI
test file. Store modules are grouped by persistence function, not necessarily
one CLI verb. Keep one embedded docs topic per file.
Split a file or crate when an agent can no longer hold it whole in context; do
not create new crates speculatively.

Follow [CLI_CONVENTIONS.md](CLI_CONVENTIONS.md) when adding or changing command
grammar, input sources, output, errors, help, or compatibility behavior.

Debugging entry points:

CLI (`crates/molds-cli/`):

- CLI grammar, and per-command `--project` and session acceptance
  (`Command::accepts_project_option`, `Command::allowed_in_session`):
  `crates/molds-cli/src/args.rs`
- dispatch: `crates/molds-cli/src/app.rs`
- verb behavior: `crates/molds-cli/src/commands/<verb>.rs`
- CLI error type, error-to-exit mapping, and recovery text:
  `crates/molds-cli/src/cli_error.rs`
- project selection and the `.molds-project` directory binding:
  `crates/molds-cli/src/project_selection.rs`
- authority, managed roles, role URLs, and child runtime detection:
  `crates/molds-cli/src/config.rs`
- environment sealing (credential erasure before children spawn):
  `crates/molds-cli/src/sealed_environment.rs`
- `init` and credential reset: `crates/molds-cli/src/commands/init.rs`,
  `crates/molds-cli/src/config_init.rs`; local mode's PostgreSQL download,
  cluster creation, and on-demand start: `crates/molds-cli/src/local_postgres.rs`;
  the credential file read (`read_credential_file`): `config.rs`
- bounded `--stdin`/`--file` input: `crates/molds-cli/src/commands/input.rs`
- one-shot read retry after a transient connection failure
  (`retry_one_shot_read`): `crates/molds-cli/src/read_retry.rs`
- session framing: `crates/molds-cli/src/commands/session.rs`; its bounds and
  published command list: `crates/molds-contract/src/session.rs`
- external command dispatch (profile commands, `molds-<verb>` on PATH) and the
  child environment: `crates/molds-cli/src/commands/external.rs`; what every
  child environment has removed (`CHILD_ENVIRONMENT_REMOVED`,
  `CHILD_RUNTIME_MARKERS`): `crates/molds-contract/src/name.rs`
- `status` issue classification and recovery text (`status_issue_recovery`):
  `crates/molds-cli/src/commands/status.rs`
- built-in docs registry and per-topic byte ceilings (`max_bytes`):
  `crates/molds-cli/src/builtin_docs.rs`; topic files in `docs/` and
  `crates/molds-cli/src/docs/`; generated suffix of `extending`:
  `crates/molds-cli/src/extension_recipe.rs`
- profile package install, receipts, snapshots, and locks:
  `crates/molds-cli/src/profile_package.rs` + `profile_package/`
- active profile resolution for writes, commands, and docs:
  `crates/molds-cli/src/commands/profile/`
- terminal output sanitizing and process exit: `crates/molds-cli/src/terminal.rs`,
  `crates/molds-cli/src/main.rs`
- process-level tests: `crates/molds-cli/tests/cli/<verb>.rs`; not named for a
  verb: `journey.rs` (end-to-end agent journeys), `hooks.rs`,
  `project_selection.rs`, `process_output.rs`; fixture (`CliTest`):
  `crates/molds-cli/tests/cli/support.rs`, where every spawned process starts
  from `molds_command` or `command_without_molds_environment`, which drop the
  caller's `MOLDS_*` variables so tests never touch operator state

Store (`crates/molds-store/`):

- persistence facade: `crates/molds-store/src/store.rs`
- persistence behavior: `crates/molds-store/src/store/<domain>.rs`
- document write kernel (staging, CAS, pre-write hook call, snapshot, results):
  `crates/molds-store/src/store/write.rs` + `store/write/<step>.rs`
- tombstone `delete`: staged in `store/write/document_operations.rs`; later
  writes refused (`StoreError::mold_deleted`) in `store/write/persistence.rs`;
  leases ended by `end_leases` in `store/leases.rs`; reads skip
  `public.molds.deleted`
- administrative redaction (operator procedure: the `redaction` topic,
  `crates/molds-cli/src/docs/redaction.md`): its scripts move every block
  whose chain held the text to the hash of its new content, so stored blocks
  always hash to their address; sections are assembled through the
  `public.document_contents` view; the published scripts are run by
  `conformance/database_runbooks.py`, and reads after redaction are tested by
  `molds_with_redacted_content_stay_readable_and_writable` in
  `tests/store_pg/reads.rs`
- transaction openers, the project lock (`lock_project`), the write's change
  time (`ProjectCtx.changed_at`), and the list of write paths with their
  `Unsupported:` steps: `crates/molds-store/src/store/transaction.rs`
- idempotency key replay and stored receipts: `crates/molds-store/src/store/idempotency.rs`
- revision snapshots, the sections codec, and the section blocks a write
  stores, one per section set or append, whose hash that operation's event
  names (`SectionChains`): `crates/molds-store/src/store/snapshots.rs`; their
  assembly for reads: the `public.document_contents` view in `schema.sql`;
  one block by hash: `api_v1.blocks`
- stored JSON canonical form and statement sizing: `crates/molds-store/src/store/stored_json.rs`
- event append: `crates/molds-store/src/store/event_append.rs`; event reads,
  `events --follow`, and `events emit`: `crates/molds-store/src/store/events.rs`
- read surface (`ReadSurface`: private tables for app, `api_v1` for pre-write
  hooks and ro): `crates/molds-store/src/store.rs`; `list`, `show`, `schema`
  reads: `crates/molds-store/src/store/reads.rs`
- the `sql` and `read` verbs' bounded queries (`sql_query`, `read_queries`):
  `crates/molds-store/src/query.rs`
- leases: `crates/molds-store/src/store/leases.rs`
- type and state vocabulary (`types`, `types edges`, `states`):
  `crates/molds-store/src/store/state_admin.rs`; a mold's state move:
  `store/state_move.rs`; transition rules: `store/state_transition.rs`; edge
  rules checked on edge add (`validate_edge_rule`): `store/edges.rs`; moving
  molds to renamed types and states, shared by `states rename`, `types
  rename`, and profile activation (`rename_molds`): `store/mold_renames.rs`
- profile activation and the stored active profile:
  `crates/molds-store/src/store/profiles.rs`; a profile's declared renames
  (`ProfileRenames`: mapping, applicability, audit preimage):
  `crates/molds-contract/src/profiles.rs`
- schema install, schema gate (`enter_gate`, `assert_schema_current`), init
  lock, and project lock class: `crates/molds-store/src/schema.rs`
- hook runner (pre-write and post-write), phase budgets, hook deadline:
  `crates/molds-store/src/hooks.rs`; post-write hook orchestration:
  `crates/molds-store/src/store/post_write_hooks.rs`
- hook/auditor subprocess bounding: `crates/molds-store/src/profile_subprocess.rs`;
  finding a hook's descendants that left its process group (`setsid`):
  `crates/molds-store/src/process_tree.rs`;
  the run directory and isolated HOME:
  `crates/molds-store/src/subprocess_run_directory.rs`; credential scrubbing of
  subprocess output: `crates/molds-store/src/redact.rs`
- profile runtime and auditor: `crates/molds-store/src/profile_runtime.rs`,
  `crates/molds-store/src/profile_audit.rs`
- the schema file and `api_v1` SQL contract: `crates/molds-store/src/schema.sql`;
  its published mirror: `API_V1_VIEWS` / `API_V1_FUNCTIONS` in
  `crates/molds-contract/src/schema.rs`; role grants:
  `crates/molds-store/src/provision.rs`; extension schema recipes:
  `crates/molds-store/src/extension_provision.rs`
- `status` probes and `write_lock_held`: `crates/molds-store/src/status.rs`
- connections, TLS, session connection slots, and the canonical settings
  every transaction sets, also through a transaction pooler
  (`canonical_local_settings`): `crates/molds-store/src/connection.rs`
- store errors and their exit class, and which connection failures are
  transient (`is_transient_connection_failure`): `crates/molds-store/src/error.rs`
- PostgreSQL tests: `crates/molds-store/tests/store_pg/<domain>.rs`; not named
  for a domain: `write_path_parity.rs`, `connection_identity.rs`, `api_v1.rs`,
  `follow.rs` (`events --follow`); `write_lock_held` is tested in
  `transaction.rs`, the other status probes only by CLI `tests/cli/status.rs`

Contract (`crates/molds-contract/`):

- wire types and schemas: `crates/molds-contract/`; committed JSON Schemas:
  `crates/molds-contract/schemas/<shape>.json`
- `molds schema --json` content:
  `crates/molds-contract/src/schema.rs`; schema-versus-Rust drift tests:
  `crates/molds-contract/src/schema_tests/`, named after the schema file where
  a shape has its own (`result_schema.rs`, `error_schema.rs`); grammars shared
  by several schemas in `shared_grammars.rs`; `session_response` is checked in
  `crates/molds-cli/tests/cli/session.rs`
- result, error, and warning envelopes and `WIRE_SCHEMA_VERSION`:
  `crates/molds-contract/src/results.rs`
- exit codes and error slugs (`Exit::Environment` is `environment`, exit 1):
  `crates/molds-contract/src/exit.rs`
- `MOLDS_*` names, file names (`.molds-project`, `molds-package.json`), the
  `molds-` extension command prefix (`EXTENSION_COMMAND_PREFIX`), and role
  names: `crates/molds-contract/src/name.rs`
- event types and the event payload bound: `crates/molds-contract/src/events.rs`
- batch operations, operation names (`OpKind`), and `$alias` references:
  `crates/molds-contract/src/ops.rs`; batch aliases: `crates/molds-contract/src/batch_alias.rs`
- hook envelope, payload bound, and nesting bound: `crates/molds-contract/src/hooks.rs`
- profile pin, package manifest, hook budgets, the hook timeout key
  (`hook_timeout_key`), and the audit envelope: `crates/molds-contract/src/profiles.rs`
- the trimmed line rule shared by state names, edge types, lease purposes,
  lease notes, titles, section names, and actor labels (`validate_line`):
  `crates/molds-contract/src/doc/validate.rs`
- document grammar (parse, render, normalization, content hash) and the
  document size cap (`DOCUMENT_MAX_BYTES`):
  `crates/molds-contract/src/doc/`; its prose: `docs/grammar.md`; property tests:
  `crates/molds-contract/tests/grammar_roundtrip.rs`
- mold ids (`<project>-<seq>`): `crates/molds-contract/src/mold_id.rs`
- actor labels: `crates/molds-contract/src/actor.rs`
- stored JSON value rules: `crates/molds-contract/src/json_value.rs`
- SHA-256 digests: `crates/molds-contract/src/sha256.rs`
- `read` request bounds: `crates/molds-contract/src/read.rs`
- git commits: `crates/molds-contract/src/git_commit.rs`
- git refs: `crates/molds-contract/src/git_ref.rs`
- installation identity: `crates/molds-contract/src/installation_id.rs`
- project names: `crates/molds-contract/src/project_name.rs`
- mold revisions: `crates/molds-contract/src/revision.rs`
- lease TTLs: `crates/molds-contract/src/lease_ttl.rs`
- lease purposes: `crates/molds-contract/src/lease_purpose.rs`
- lease notes: `crates/molds-contract/src/lease_note.rs`
- idempotency keys: `crates/molds-contract/src/idempotency_key.rs`
- list/event page limits: `crates/molds-contract/src/page_limit.rs`
- list --since timestamps: `crates/molds-contract/src/list_since_timestamp.rs`
- state names: `crates/molds-contract/src/state_name.rs`
- type names: `crates/molds-contract/src/type_name.rs`
- transition modes: `crates/molds-contract/src/transition_mode.rs`
- edge types: `crates/molds-contract/src/edge_type.rs`
- mold titles (`MoldTitle`): `crates/molds-contract/src/doc/title.rs`
- section names: `crates/molds-contract/src/doc/section_name.rs`
- field keys: `crates/molds-contract/src/doc/field_key.rs`
- documentation topic names: `crates/molds-contract/src/docs_topic.rs`

Conformance (`conformance/`):

- gates: `run.py` (complete), `tls.py`, `runner_mirror.py`,
  `package_fixtures.py`, `database_runbooks.py`, `local_postgres.py` (local
  mode on the host platform; downloads PostgreSQL)
- helpers the gates import: `session.py`, `extension_status.py`,
  `runtime_credentials.py`; the disposable PostgreSQL server's image pin,
  startup argv, and readiness probe: `postgres_fixture.py`
- requirement-to-test map: `conformance/MATRIX.md`

## Releases

molds has no hosted CI on push or pull request; conformance runs locally before
tagging. Pushing a `v*` tag triggers `.github/workflows/release.yml`, which
validates the tag with `scripts/check_release.py`, builds `molds` for all four
release targets (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`,
`x86_64-apple-darwin`, `aarch64-apple-darwin`), packages each as
`molds-<target>.tar.gz`, generates `sha256sums.txt`, and publishes the GitHub
release marked Latest. Unsupported: built-in self-update (`molds update`);
install or update with `curl -fsSL https://molds.dev/install | sh` or from
source.

While molds is 0.x, bump the minor version when a release changes the database
schema or breaks a command, its output, or a wire shape; bump the patch
otherwise.

1. Rename the `Unreleased` heading in `CHANGELOG.md` to
   `## molds X.Y.Z — Mon D, YYYY` and start a new empty `## Unreleased` above
   it.
2. Set `version` under `[workspace.package]` in `Cargo.toml`, and the same
   version on the internal path dependencies (`molds-contract` and
   `molds-store` in the root `Cargo.toml`, `molds-contract` in
   `crates/molds-store/Cargo.toml`), then run `cargo update --workspace` so
   `Cargo.lock` follows. The pins are caret requirements, so a patch bump
   would still resolve, but a minor bump fails while a pin names the old
   minor version.
   Leave `PROFILE_COMPATIBILITY_CORE_VERSION` alone: it is the profile
   contract version, not the release version.
3. Run `python3 scripts/check_release.py --tag vX.Y.Z`, which checks that the
   tag names the workspace version and that the dated changelog section exists,
   then the complete local conformance gate, `python3 conformance/run.py`.
4. Commit the release changes on `main`, tag that commit `vX.Y.Z`, and push
   the commit and the tag. Wait for `.github/workflows/release.yml` to build
   and publish the GitHub release assets and `sha256sums.txt`.
5. Build the homepage (`python3 homepage/build.py`) and deploy `homepage/dist`
   to Cloudflare Pages project `molds` (custom domain `molds.dev`, production
   branch `main`) from the VPS with
   `npx wrangler pages deploy dist --project-name molds --branch main` using
   Cloudflare credentials through Relic, then verify `/` and `/install`.
6. Update local installations (`curl -fsSL https://molds.dev/install | sh`, or
   `cargo install --path . --locked` from that commit), then run `molds init`
   to upgrade the database when the schema changed.

## Keep the changelog curated

`CHANGELOG.md` is the public news feed and the release notes, not a
development log. Add an entry only when an existing user might change how they
use or upgrade molds, or a prospective user would care that the capability
exists.

- Keep one concise `Unreleased` bullet per user outcome, with a bold label and
  plain technical summary. Fold related follow-up work into that bullet.
- Say when an upgrade needs `molds init` or recreating the database.
- Omit docs and copy edits, site polish, internal work, tests, and minor edge
  case or message fixes.
- Keep newest releases first and never rewrite shipped entries.

## Vocabulary

Search under these words; each replaced a competing spelling.

- **mold**: the stored object (one titled document with its state, fields,
  sections, edges, and revisions), everywhere in Rust, on the wire, and in SQL
  (`public.molds`, `api_v1.molds`). `record` never names it; as a verb
  ("the database records the digest") the word is unaffected.
- **project**: the name everywhere in Rust, on the wire, and in SQL (the
  private `projects.name` column). `prefix` never names a project.
- **explicit project** (`explicit_project`): the `--project` argv value.
  **selected project** (`selected_project`): the result of selection: flag,
  then `MOLDS_PROJECT`, then the **directory binding** (nearest parent
  `.molds-project`); a command addressing existing molds uses their id's
  project instead (`assert_mold_project`). `resolve` is not used for project
  selection.
- **append** (`append_event`): the store writing any event row. **emit**
  (`events_emit`, `api_v1.emit`): extension (`ext.*`) events only.
- **hook runner**: runs a profile's pre-write and post-write hooks. **hook
  timeout**: one hook. **phase budget**: all hooks of one phase. **hook
  deadline** (`MOLDS_HOOK_DEADLINE`): when an enclosing hook is stopped. **run
  directory**: the private directory one hook or auditor run works in.
- **post-write hook** (`post_write_hook`): the term for the phase, as in the
  `post_write_hook_failed` warning slug. `post_hook` is not used.
- **authority** (`App`, `Ext`, `ReadOnly`): what a command requests. **managed
  role** (`app`, `ext`, `ro`): the database role it authenticates as, which
  differs inside a child runtime. **role URLs**: the ext and ro URLs derived
  from the app URL.
- **child runtime**: a molds process spawned by molds as a hook or auditor,
  extension command, or profile command. **session config**
  (`session_config`, a `RuntimeConfig`): the configuration and connections one
  `molds session` shares across requests.
  **profile runtime** (`ProfileRuntime`): the locally verified package a write
  runs under.
- **external command**: a **profile command** (declared by the active profile)
  or an **extension command** (a `molds-<verb>` executable on PATH).
- **built-in topic** vs **active profile topic**; an **entry topic** is a
  built-in listed by bare `molds docs`.
- **write path**: one route to a committed write. `store/transaction.rs` lists
  them all; a step a path deliberately skips is written `Unsupported: <step>`.
- **schema digest** (`schema_digest`): the sha256 of the schema file, recorded
  by the database it built. **schema gate**: the per-operation check that it
  matches this binary's. The database schema has no version number.
  **init lock**: the advisory lock only `init` takes, serializing schema
  installation, upgrades, and role provisioning. No other operation takes a
  database-wide lock.
- Versions, all independent: **wire schema version** (`WIRE_SCHEMA_VERSION`,
  `schema_version` in JSON), **contract schema version**
  (`contract_schema_version` of `molds schema --json`), **public API version**
  (`PUBLIC_API_VERSION`), hook envelope version, profile audit version, and the
  document grammar version (`v1` in the document header).

Conventions:

- Every `commands/<verb>.rs` exports `run`, except `profile`, which splits into
  `run_local` (install/inspect/remove) and `run_project` (show/audit/activate);
  `commands/input.rs` and `commands/write_result.rs` are shared helpers, not
  verbs.
- `Store` methods are noun first, like the batch operations and CLI verbs
  (`mold_create`, `states_add`, `title_set`).
- `molds-contract` re-exports only `LeaseTtl`, `EventsPageLimit`,
  `ListPageLimit`, and `Revision` at its root; import every other type through
  its module.

## Verification

Use the smallest test that exercises the changed behavior while developing.

For ordinary code changes, run the quick gate before handoff:

- `cargo fmt --all -- --check`
- `cargo test --workspace --lib --all-features --locked`
- `cargo test -p molds-contract --test grammar_roundtrip --all-features --locked`
- `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`

Build output stays under one profile. Never set `CARGO_PROFILE_*` or
`CARGO_INCREMENTAL` environment variables and do not pass `--release`: every
distinct profile value makes Cargo link a second full copy of every test
binary under `target/`, and each Git worktree carries its own `target/`.

Do not run `python3 conformance/run.py` by default. Run the relevant individual
conformance script when changing its database, transport, package, or lifecycle
boundary.

Run the complete conformance gate only for cross-cutting changes, schema changes,
public wire-contract changes, release preparation, or when explicitly
requested.

PostgreSQL integration tests must use a disposable database created by the
conformance tooling documented in `conformance/README.md`, never an existing
molds database.

To show a change working through the real CLI, use the `verify` skill
(`.claude/skills/verify/SKILL.md`): `python3 .claude/skills/verify/verify.py
FLOW.json` builds this worktree's molds, runs the flow's steps against its own
disposable PostgreSQL 16, and prints each step's command, exit code, output,
and PASS or FAIL as evidence. Its `--help` gives the flow format; sample flows
are in `.claude/skills/verify/flows/`.
