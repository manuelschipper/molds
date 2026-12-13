# The round-trippable document grammar (v1)

A **mold** is one titled document with an id such as `work-1`, a type, a state, JSON
fields, ordered sections, typed edges, and immutable revisions. This is the
committed materialized form of its current document: what `show` prints and
`apply` parses.

## Shape

A materialized document is, in order:

1. **Header** — an HTML comment block opened by the exact line
   `<!-- molds:doc v1` and closed by a line containing exactly `-->`.
2. **Title** — the first non-blank line after the header, as a
   Markdown H1: `# <title>`. The title is body, not metadata.
3. **Sections** — zero or more, each a marker line followed by content.
4. **Terminator** — the exact line `<!-- molds:end -->`.

Example:

```text
<!-- molds:doc v1
revision: 7
state: "open"
field "priority": "high"
# informational (apply checks id and type, ignores the rest):
id: "work-12"
type: "task"
hash: "sha256:…"
actor: "builder"
created: "2026-01-01T00:00:00.000000Z"
updated: "2026-01-02T00:00:00.000000Z"
edge: {"dir":"out","other":"work-4","type":"parent"}
-->

# Fix the flaky lease test

<!-- molds:section "Problem" -->
The test races.

<!-- molds:section "Notes" -->

<!-- molds:end -->
```

## Tokens

- Marker introducer: `<!-- molds:` at column 0
- Header open: `<!-- molds:doc v1`
- Header close: `-->`
- Informational divider: `# informational (apply checks id and type, ignores the rest):`
- Section marker: `<!-- molds:section <json-string> -->`
- Terminator: `<!-- molds:end -->`

Markers are recognized **only at column 0**. Tokens are frozen wire:
they deliberately do **not** derive from the product-name constant — a
product rename must never change how documents materialize or parse.
The `v1` in the header line is the grammar version; parsers refuse
unknown versions.

## Header

One entry per line. Above the informational divider, the **writable
set**: `revision: <positive i64>`, `state: <json-string>`, and zero or
more `field <json-string-key>: <json-value>` entries. Unknown or
malformed entries above the divider are parse errors; duplicates are
parse errors; `revision` and `state` are required. Every value is
JSON-encoded, so header entries are single-line by construction. A field
value follows the stored JSON value rules (`molds docs concepts`), and a
document containing NUL is refused.
`revision` is strict decimal digits — no sign, no leading zeros.
A writable entry with trailing whitespace is a parse error.

Below the divider, entries are informational: `id`, `type`, `hash`, `actor`,
`created`, `updated`, and one `edge: <json-object>` line per edge
(`dir`/`type`/`other`); `show --revision` lists that revision's outgoing
edges only. `apply` **ignores them, except `id` and `type`**. A
mold's type never changes: a header `type` must be one JSON string naming
it, and any other is refused as `invalid`. When the
header carries an `id`, it must be one JSON string naming the mold
`apply` targets; a document that names another mold is refused as
`invalid`, because small revision numbers collide and the revision
guard alone would let one mold's document overwrite another. A
document without an `id` entry applies to the mold named on the
command line. Edges change only through `edge`; `apply` keeps them. One more guard
on the ignore rule: a writable-shaped line (`revision: `, `state: `,
`field `) below the divider is a **parse error** — silently ignoring it
would, under `apply`'s deletion semantics, unset real data. This is a
hand-edit hazard; rendering never produces it.

The content hash is `sha256:<hex>` over the canonical JSON projection
`{title, state, fields (sorted keys), sections ([name, content] in
stored order), edges (outgoing [type, to] pairs, sorted)}`. The
revision is excluded — bookkeeping, not content.
The hash is deliberately **stored-order-sensitive**: it is snapshot
identity, distinct from `apply`'s order-insignificant diff — two
section orderings are two different materializations of
apply-equivalent content.

Exceptional administrative redaction may expose the literal `redacted` in a
stored/API `content_hash`. A rendered document header still carries the SHA-256
of its redacted materialization; see `molds docs redaction`.

## Title, section names, field keys

Grammar-structural strings are validated **at write time and at parse
time**: non-empty, single line, no control characters, no invisible or
bidi format characters (a pinned list — soft hyphen, ALM, zero-widths
U+200B–200F, line/paragraph separators, bidi embeds/overrides/
isolates, invisible operators, word joiner/BOM, interlinear
annotation), no `<!--` or
`-->`, no leading/trailing whitespace. Byte caps: title 500, section
name 200, field key 200. A written field key also has no `=`, which
`set KEY=JSON` splits on. State names, edge types, lease purposes, and the
`MOLDS_ACTOR` label follow the same rule with a 200-byte cap.

Section-name identity is the validated byte string compared exactly:
**case-sensitive, no canonicalization, no alias table**. Duplicate section names in one document are a
parse error.

## Sections and content

A section's content is every line after its marker up to the next
column-0 marker line, with leading and trailing blank lines stripped.
Content before the first section marker (the preamble) must be blank —
anything else is a parse error.

**Ordering:** `show` renders sections in stored order. Order is *not*
diffable state — the operation vocabulary has no reorder op, so
`apply` treats input order as insignificant.

**Normalization (at every write):** CRLF/CR → LF; leading and trailing
blank lines stripped; nothing else changes. Parse output is
normalized by construction, so `show → apply` round-trips are
byte-stable. Parsing accepts CRLF/CR unification, an optional final newline,
and blank separator lines around the title, sections, and terminator. Other
deviations from the grammar are rejected.

**Append:** `section append` normalizes its input, then joins non-empty existing
and new content with exactly `\n\n` (one blank line); onto an empty section it
adds no separator, and blank input changes nothing. This is Markdown-block
append, not byte concatenation.

**Marker escaping (rendered form only):** a content line of
`<!-- molds`, zero or more backslashes, then `:` renders with one more
backslash before the colon; parsing removes one. Stored
`<!-- molds:end -->` renders as `<!-- molds\:end -->`, and
`<!-- molds\:end -->` as `<!-- molds\\:end -->`, so content round-trips
exactly. JSON reads, `--section` reads, hooks, and `api_v1` see stored
content. A rendered document never carries a column-0 marker line as
content, so at parse time any `<!-- molds:` line is structural, and a
malformed one is a parse error.

## Rendering is total and defensive

Rendering validates titles, section names, and field keys. It rejects
duplicate section names, applies write-time normalization, and escapes
marker-like content lines. A materialized document always parses with
the same section boundaries, even if its content bypassed write-time
normalization. Already normalized content stays the same.

## Terminator

`show` always emits the terminator; `apply` refuses any input lacking
it — a truncated document fails loudly at parse time instead of
silently deleting its tail. After the terminator, only blank lines are
permitted.
