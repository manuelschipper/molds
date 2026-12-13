# molds CLI conventions

This is the contributor contract for adding or changing molds commands. It
keeps the CLI predictable for coding agents without forcing unrelated commands
into cosmetic uniformity.

Executable help and `molds schema --json` describe the shipped contract.
Public behavior belongs in `docs/` and tests. If those surfaces disagree, fix
them together; this file does not override the executable.

## Design stance

Prefer a small explicit grammar over aliases, inference, or convenience modes.
Each argument should have one meaning, machine output should require no prose
parsing, and a command should reveal the authority or durable object it changes.

| Prefer | Avoid | Why |
|---|---|---|
| `molds projects create other` | `molds projects create --project other` | `other` is the object; `--project` selects execution context. |
| `molds list --limit 20` | `molds list -n 20` | molds uses descriptive long options and has no custom short-option vocabulary. |
| `molds section set work-1 Notes --stdin --base-revision 2` | A positional containing substantial text | Explicit input sources survive shell limits and quoting. |
| `molds set work-1 'owner="dana"' --base-revision 2` | Implicitly treating `owner=dana` as a string | Field values are JSON and retain their types. |
| `molds list --since 2026-08-01T10:00:00Z` | A timezone-less or natural-language time | Command meaning must not depend on PostgreSQL locale or timezone. |
| `molds create "Title" --json` | Parsing rendered columns | JSON envelopes and schemas are the automation contract. |

## Commands and subcommands

- Name commands with lowercase words rendered in kebab case.
- A top-level command should represent one recognizable user job. Add a noun
  group with subcommands when one resource has several peer operations, as in
  `projects create/list`, `section set/append`, and `edge add/remove`.
- Put the direct required objects in positional arguments. Put optional
  selection, filtering, assertions, and output modes in named options.
- Keep lifecycle actions explicit. Selection never creates, initializes, binds,
  or repairs a resource implicitly.
- Reuse the established word for the same concept. Do not introduce a synonym
  such as `max`, `count`, or `number` when the CLI already uses `limit`.
- A new top-level verb gets one command module and one matching process-level
  CLI test module, following `AGENTS.md`.

Preferred:

```console
molds projects create work
molds state work-1 closed --base-revision 4
molds edge add work-2 blocks work-1
```

Avoid moving required objects behind flags merely to make every command look
alike. Also avoid redesigning existing verb families for symmetry alone.

## Options and positional values

- Use descriptive long options such as `--base-revision` and
  `--idempotency-key`.
- Do not add custom short aliases. The only short flags are Clap's standard
  `-h` and `-V`.
- Use kebab case for multiword options.
- Use positive action names where possible.
- Express conflicts, requirements, and mutually exclusive sources in the Clap
  grammar so invalid combinations fail before configuration or database work.
- Give placeholders semantic names: `<ID>`, `<PROJECT>`, `<CURSOR>`, `<SECS>`,
  `<RFC3339>`, and `<KEY=JSON>` are preferred over `<VALUE>`.
- Use `--` when a positional value begins with a hyphen. Everything after it is
  data, including text that looks like a global flag.

Both global placements are supported for ordinary commands:

```console
molds --json list
molds list --json
molds title work-1 --base-revision 2 -- --json
```

The last command sets the title to `--json`; it does not enable JSON output.

## Project grammar

`--project <PROJECT>` selects the context for an ordinary project-scoped command. It
does not name a project being created.

Selection precedence is:

1. `--project <PROJECT>`
2. `MOLDS_PROJECT`
3. nearest parent `.molds-project`

The binding is exactly one valid project name followed by LF. An invalid nearest
binding is terminal; it is never skipped in favor of a parent. When no source
selects a project, the command fails.

Lifecycle commands take their project object positionally:

```console
molds projects create other
```

`init`, `local`, `projects`, `sql`, `read`, and `session` have no
selected-project context and reject an explicit `--project`.
Machine-local profile lifecycle commands
`profile install/inspect/remove` also reject it. Project profile commands
`profile show/audit/activate` accept it, as does `docs` when resolving active
profile documentation. Commands operating on existing molds retain the full
`<project>-<seq>` id and run in its project, ignoring `MOLDS_PROJECT` and the
binding; they reject only an explicit `--project` that conflicts with it.
Never accept a bare sequence number as a mold id.

## Text, files, JSON, and standard input

- Commands accepting substantial or exact content provide explicit `--stdin`
  and/or `--file <PATH>` sources.
- Use a required, mutually exclusive source group when a command cannot act
  without content.
- `--stdin` is the explicit standard-input spelling. Do not give `--file -` a
  second, magical standard-input meaning.
- Keep argv input for naturally small values. Do not rely on argv for a
  published payload limit that common shells cannot carry.
- Read within a documented byte bound and reject overflow before database work.
- Name the failing path in file errors without exposing file contents.
- Read `--stdin`/`--file` content through `read_input_bytes` or
  `read_input_text` in `crates/molds-cli/src/commands/input.rs`, which applies
  these rules. `session` reads framed lines and stays separate.
- Treat `KEY=JSON` and JSON payloads as JSON. Never guess that invalid JSON was
  intended to be a string.
- Preserve exact-content reads. For example, `show --section` must not append a
  newline that is absent from the stored section.

Shell quoting is part of the examples:

```console
molds set work-1 attempts=3 flaky=true --base-revision 2
molds set work-1 'owner="dana"' --base-revision 3
printf '%s' 'exact text' | molds section set work-1 Notes --stdin --base-revision 4
```

## Time and duration values

- Accept one documented, timezone-qualified timestamp syntax for wall-clock
  inputs. molds uses a full RFC 3339 date and time with uppercase `T`, seconds,
  optional fractional seconds, and uppercase `Z` or a numeric offset. Use a UTC
  example such as `2026-08-01T10:00:00Z`.
- Parse wall-clock values before SQL so server timezone and locale cannot change
  their meaning.
- A stream cursor is not a timestamp even when both command families use a
  local option named `--since`; its placeholder and help must say `<CURSOR>`.
- Express durations as integer seconds with a `<SECS>` placeholder unless the
  command's domain establishes another unit.
- Declare defaults in parser metadata so generated help renders
  `[default: ...]`; do not put the only statement of a default in prose.

## Limits and continuation

- Use `--limit <N>` for a caller-selected row, mold, or event cap.
- Do not add `-n`, `--count`, or `--max` aliases.
- State the default, maximum, ordering, and whether the boundary is inclusive.
- A bounded enumeration surface must expose a stable way to continue and must
  distinguish complete, truncated, empty, and reset-required results.
- Use the ordering model's own continuation value. Mold pagination and event
  cursors need not share one token shape.
- Keep bulk access outside the ordinary CLI when the documented direct
  read-only PostgreSQL surface is the appropriate tool.

`list` uses exclusive `--after <ID>` keyset pagination in numeric ID order. Its
JSON result always contains `molds`, `has_more`, and `next_after`; the last is
null exactly when the page is complete. The default is 100 molds and the
maximum is 1000. Callers repeat filters and projection flags unchanged on every
page.

Each `list` JSON success envelope is at most 256 KiB before its terminating LF.
A successful incomplete page is the longest complete nonempty mold prefix
that fits and resumes from its last returned ID; an oversized first projection
fails explicitly rather than skipping it. Its rendered mode is an explicitly
documented JSON Lines surface: one complete mold object per physical stdout
line, with a continuation notice only on stderr. Projection keys remain absent
unless requested.

Event reads use the existing exclusive cursor as their continuation. Their
default and maximum are both 100 events. `has_more` describes unread events
after a forward page; `has_earlier` describes events before the page, whether a
recent tail omitted them or a forward page's cursor already passed them. They
are not aliases.

## Write safety

Use the established write options without synonyms:

- `--idempotency-key <KEY>` identifies one exact retryable intent.
- `--base-revision <N>` rejects a stale document write.
- `--lease <TOKEN>` fences completion by a temporary owner.

The document-mutating verbs `title`, `state`, `set`, `unset`, `section set`,
`section remove`, and `delete` require `--base-revision`, and omitting it is a
parse error. Every read and every write
result already reports the current revision, so a caller always has one to pass;
requiring it makes stale-write clobbering impossible by construction. Only
`create` (no prior revision), `section append` (the designed lock-free path),
and `edge add`/`edge remove` (lock-free writes to `<from>`) omit the guard;
`apply` carries it in its document header. `--rebase` is the opt-in for a
guarded verb whose stale base changed only outside its targets; it never
weakens a guard whose target changed, and neither `apply` nor `delete`, whose
target is the whole mold, takes it. `batch`
applies the same rule per operation: a document operation on a mold that already existed must carry
`base_revision`, with the same pre-batch value on every operation touching that
mold, and the batch is rejected as `invalid` otherwise. Its `section_append`,
edge, and alias-created operations follow the exemptions above. A new
document-mutating verb or batch operation takes the guard as a requirement, not
an option.

Do not infer retries from equal content. Do not silently weaken compare-and-swap
or lease assertions when the requested end state already exists. Once its guards
pass, a write whose requested end state already holds exits 0 with
`changed: false` and `reused: false`; it is not an error. `lease release` is the
one exception: a token that holds no lease fails `lease_stale`, because molds
keeps no record of what ended a lease. Operation
results must state enough durable outcome information for the next safe action;
scripts must not scrape a message to discover a revision or replay.

## Rendered and JSON output

Rendered output is concise terminal output. Its shape may follow the operation:
a scalar, compact fields, a table, a document, or exact section bytes. There is
no requirement that every command use the same columns.

Automation uses `--json`:

- Every JSON value molds prints, rendered or enveloped, is compact: no
  whitespace between tokens, including rows PostgreSQL renders.
- Non-streaming success writes exactly one versioned result envelope to stdout.
- Non-streaming failure writes exactly one versioned error envelope to stderr
  and leaves stdout empty.
- An explicitly documented JSON Lines rendered surface such as `list`
  writes one complete JSON object per physical stdout line; this does not
  change its single-envelope `--json` contract.
- An explicitly documented stream such as `events --follow` writes one result
  envelope per nonempty page and may later fail after earlier successful pages.
- An explicitly documented diagnostic aggregate such as `status` may return
  zero while reporting unhealthy conditions as typed result data; consumers
  branch on its `issues` collection, where empty means healthy and any item
  means unhealthy, not message prose or the process code.
- Do not print notices, progress, warnings, cursor sentinels, or diagnostics on
  a primary result stream.
- Machine-relevant metadata belongs in typed result fields.
- Core CLI result, error, and warning envelopes carry `schema_version`. Other
  committed machine shapes use their defined discriminator, such as
  `envelope_version` for hooks or `version` plus compatibility for extensions.
- Result Rust types, committed JSON Schemas, `molds schema --json`, and tests
  change together.

Human-readable spacing and message prose are not stable interfaces. Tests may
pin rendering needed for comprehension, but consumers must branch on JSON
fields, error slugs, or exit codes.

## Errors and exits

- Use the committed error slug and exit code that match the condition.
  Caller input, including a usage error, malformed value, or broken rule,
  exits `invalid` (2); `environment` (1) is for the environment: database,
  connection, schema state, hook execution, or TLS.
- Keep CLI spellings out of store messages. The CLI adds recovery text that
  names the flag or batch field the command actually took.
- Keep validation ahead of credentials, configuration writes, or database
  mutation.
- Say what failed and, when safe, show the corrective invocation or accepted
  value shape.
- Preserve useful causal detail for I/O, TLS, authentication, and parsing
  failures without printing secrets.
- Never silently repair input, retry a write, switch projects, or escalate
  authority.
- Message prose may improve and is not a parsing contract.

Parser failures should still respect an already recognized `--json` request.
Application-level validation should not be moved into Clap merely for stylistic
uniformity when that would discard stable error information.

## Help and examples

Every public command should provide:

- a one-line job description;
- enough long help to state ordering, authority, mutation, and safety behavior;
- meaningful positional and option placeholders;
- mechanically rendered defaults and conflicts;
- at least one complete invocation for nontrivial commands;
- a pointer to a bounded docs topic when the full contract is too large.

Use real line breaks in long help, never visible escape sequences. Examples
must parse against the current executable, use the current JSON field names,
and show shell quoting where it affects meaning. Inapplicable global options
must not appear in subcommand help.

Public help, `docs/cli.md`, embedded docs, the changelog, typed results, and
`molds schema --json` must remain aligned with behavior.

## External commands

Unknown verbs resolve in this order: a command declared by the selected active
profile, then a `molds-<verb>` executable on PATH. Built-ins cannot be
shadowed. Preserve argv as an argument vector; never reinterpret it as a shell
string. Profile selectors use positional
`NAME@VERSION`; do not split name and version into flags.

Global molds flags are consumed before external dispatch unless protected by
`--`. External commands own their own remaining grammar and output, while molds owns
executable resolution, confined credentials, selected-project context, and exit
propagation.

## Compatibility and deprecation

molds 0.x is prerelease software. Remove an unreleased spelling rather than
adding aliases, hidden branches, or deprecation machinery. Once a spelling or
machine shape is part of a released compatibility promise, any removal needs an
explicit compatibility decision, changelog entry, documentation, and tests.

Never reuse an old flag for a different concept merely because its spelling is
available.

## Review checklist

Before merging a CLI change, verify:

- [ ] The command represents one user job and reuses existing vocabulary.
- [ ] Required objects are positional; optional behavior is named.
- [ ] No custom short alias or synonym was added.
- [ ] `--project` has only selection semantics and is absent where inapplicable.
- [ ] Conflicts and source requirements fail before side effects.
- [ ] Large or exact content has a bounded non-argv input path.
- [ ] Time, duration, JSON, id, and cursor placeholders reveal their types.
- [ ] Ordering, limits, defaults, truncation, and continuation are explicit.
- [ ] Writes preserve idempotency, compare-and-swap, lease, and revision rules.
- [ ] JSON success and failure each produce one valid envelope on the correct
      channel.
- [ ] Rendered output remains concise and exact-content output remains exact.
- [ ] Errors use stable codes, retain safe causal detail, and suggest recovery.
- [ ] Long help contains real paragraphs and at least one valid example.
- [ ] CLI process tests cover success, invalid grammar, JSON, and side effects.
- [ ] Public docs, embedded docs, schemas, and changelog are aligned when the
      public contract changes.
