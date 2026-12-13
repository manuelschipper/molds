# One mold across agents and sessions

This journey leaves one closed mold with seven immutable revisions as agents
plan, build, review, correct, and safely retry the work.

Use a fresh POSIX shell, an initialized disposable project, and `jq`; setup is in
`molds docs start`.

```sh
set -eu
PROJECT=work
```

## Create the durable mold

The rough request starts as the title. `create` returns its ID and revision 1:

```sh
CREATED=$(MOLDS_ACTOR=human molds --project "$PROJECT" \
  create "Make the importer retry-safe" --json)
ID=$(printf '%s\n' "$CREATED" | jq -er '.result.id')
printf '%s\n' "$CREATED" | jq -e '.result.revision == 1'
```

`MOLDS_ACTOR` is optional audit text and defaults to the OS username. Labels
such as `human`, `planner`, and `builder` aid logs; they do not authenticate
an agent, model, role, or session.

## Plan and build in focused sections

The planner adds the first named section with a compare-and-swap guard:

```sh
MOLDS_ACTOR=planner molds --project "$PROJECT" section set "$ID" Specification \
  --stdin --base-revision 1 --json <<'EOF'
The importer must preserve section order and retry safely.
EOF
```

At revision 2, a builder reads the revision before the focused section:

```sh
BASE=$(MOLDS_ACTOR=builder molds --project "$PROJECT" \
  show "$ID" --revisions --json | jq -er '.result[-1].revision')
test "$BASE" -eq 2
MOLDS_ACTOR=builder molds --project "$PROJECT" \
  show "$ID" --section Specification --json
```

A focused result contains only content. Read the revision first and retain it
as `--base-revision`; any intervening change then rejects the write. One full
`show --json` response can instead supply content and revision atomically.

The builder records its decisions and initial outcome as revisions 3 and 4:

```sh
MOLDS_ACTOR=builder molds --project "$PROJECT" section set "$ID" Decisions \
  --stdin --base-revision "$BASE" --json <<'EOF'
Use one guarded write per section and retain immutable revisions.
EOF

MOLDS_ACTOR=builder molds --project "$PROJECT" section set "$ID" Outcome \
  --stdin --base-revision 3 --json <<'EOF'
Importer complete, but duplicate input is not yet rejected.
EOF
```

These section names are team conventions, not built-in workflow vocabulary;
molds preserves them without assigning meaning.

## Review without overwriting the builder

The reviewer adds a fourth section at revision 5:

```sh
MOLDS_ACTOR=reviewer molds --project "$PROJECT" section set "$ID" Review \
  --stdin --base-revision 4 --json <<'EOF'
Reject duplicate input before reporting completion.
EOF
```

The old builder tries to replace `Outcome` from revision 4. JSON errors are
written to stderr, so capture both output and status:

```sh
STALE_STATUS=0
STALE=$(MOLDS_ACTOR=builder molds --project "$PROJECT" section set "$ID" Outcome \
  --stdin --base-revision 4 --json 2>&1 <<'EOF'
Importer complete without review changes.
EOF
) || STALE_STATUS=$?
test "$STALE_STATUS" -eq 20
printf '%s\n' "$STALE" | jq -e \
  '.exit_code == 20 and .error == "cas_conflict"'
molds --project "$PROJECT" show "$ID" --revisions --json | \
  jq -e '.result | length == 5'
```

No revision is created; the builder must reread before changing `Outcome`.

## Resume and retry an ambiguous result

Give a later session the project and ID. It reads the revision before the review:

```sh
BASE=$(MOLDS_ACTOR=resume-agent molds --project "$PROJECT" \
  show "$ID" --revisions --json | jq -er '.result[-1].revision')
test "$BASE" -eq 5
MOLDS_ACTOR=resume-agent molds --project "$PROJECT" \
  show "$ID" --section Review --json
```

Now simulate a lost response by discarding one successful write result. Keep
the corrected content in one variable so the retry sends identical bytes:

```sh
CORRECTED='Importer complete; duplicate input is rejected before any write.'
OUTCOME_KEY="journey-$ID-outcome-review-1"
printf %s "$CORRECTED" | MOLDS_ACTOR=resume-agent \
  molds --project "$PROJECT" section set "$ID" Outcome --stdin \
  --base-revision "$BASE" --idempotency-key "$OUTCOME_KEY" \
  --json >/dev/null

REPLAY=$(printf %s "$CORRECTED" | MOLDS_ACTOR=resume-agent \
  molds --project "$PROJECT" section set "$ID" Outcome --stdin \
  --base-revision "$BASE" --idempotency-key "$OUTCOME_KEY" --json)
printf '%s\n' "$REPLAY" | jq -e \
  '.result.revision == 6 and .result.changed == true and .result.reused == true'
molds --project "$PROJECT" show "$ID" --revisions --json | \
  jq -e '.result | length == 6'
```

For an unambiguous retry, resend the original command unchanged. Replay
matching checks the key and normalized operation inputs—mold, section,
content, base revision, and any lease—but not the actor label. Do not advance
the base revision before retrying. Changed intent needs a new key and fresh base.

## Close and reconstruct the outcome

The human closes the reviewed work at revision 7:

```sh
MOLDS_ACTOR=human molds --project "$PROJECT" \
  state "$ID" closed --base-revision 6 --json

molds --project "$PROJECT" show "$ID" --json | jq -e '
  .result.document.revision == 7 and
  .result.document.state == "closed" and
  [.result.document.sections[].name] ==
    ["Specification", "Decisions", "Outcome", "Review"]'

molds --project "$PROJECT" show "$ID" --revisions --json | jq -e '
  (.result | length == 7) and
  [.result[].actor] ==
    ["human", "planner", "builder", "builder", "reviewer",
     "resume-agent", "human"]'

molds --project "$PROJECT" show "$ID" --revision 4 --json | jq -e '
  .result.document.revision == 4 and
  [.result.document.sections[].name] ==
    ["Specification", "Decisions", "Outcome"]'
```

The revision list is audit metadata, not a semantic change log; pair it with
the current document and snapshots.

PostgreSQL makes state durable, compare-and-swap rejects stale intent, and
idempotency makes an ambiguous response safe to retry. Leases are optional
fencing for an active executor, not a requirement for this handoff. Markdown
and Git remain the home for narrative artifacts and source history.

`molds docs agent` is the copy-ready command primer. `molds docs concepts`
explains the model.
