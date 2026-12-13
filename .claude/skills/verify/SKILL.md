---
name: verify
description: Run this worktree's molds for real against a disposable PostgreSQL and capture per-step evidence. Use when verifying a molds change or a task's Flows, or when showing that a command behaves as claimed.
---

# Verify molds with a flow

A flow is a JSON file of steps; each step is one command and what it must
produce. `verify.py` builds this worktree's `molds`, starts a disposable
PostgreSQL 16 container, initializes it, runs the steps in order, and removes
the container and its temporary folders on exit, failure, or interrupt. It
never touches `~/.molds` or any other database. Runs at the same time do not
collide. It needs a `docker` command: Docker, or Podman behind a `docker`
script as `conformance/README.md` describes.

```sh
python3 .claude/skills/verify/verify.py FLOW.json
```

`--help` is the full reference: the flow format, the environment each step
runs in, and the exit status. A minimal flow:

```json
{
  "description": "A stale --base-revision fails cas_conflict.",
  "steps": [
    {"name": "create the project", "run": ["molds", "projects", "create", "demo", "--json"]},
    {
      "name": "create a mold",
      "run": ["molds", "--project", "demo", "create", "First", "--json"],
      "expect": {"json": {"/result/id": "demo-1"}}
    }
  ]
}
```

`expect` defaults to exit 0. JSON expectations are JSON Pointers into the
envelope: stdout on exit 0, stderr otherwise.

## Working with flows

- Write a task's flows to your scratch directory and run each one. Every run
  starts from an empty database, so a flow creates its own projects and molds;
  in a fresh project mold ids are `PROJECT-1`, `PROJECT-2`, and so on.
- Assert the behavior the task claims: exit codes, error slugs, and the
  result fields that prove it, not merely that a command succeeded.
- Paste the output as evidence. It prints the molds commit (marked when the
  worktree has uncommitted changes), then each step's command, exit code,
  output excerpt, and PASS or FAIL, then a summary line.
- Exit 1 means a step failed; exit 2 means the flow file or the harness
  failed (no container runtime, build error), not molds.
- `flows/` holds sample flows that pass on main: archive and unarchive, a
  retried keyed write, and a stale base revision.
