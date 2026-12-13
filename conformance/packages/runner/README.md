# Runner conformance package

This internal fixture executes one command under a `runner.build` lease. It
beats the lease while the child runs, then commits the bounded trace section, outcome
state, and `ext.runner.*` event in one lease-asserted batch using the claimed
revision as the CAS base. A nonzero child routes the mold to `failed`; a
successful child routes it to `review`. A stale worker cannot publish either
result.

Child output is spooled to temporary files and only the final 32 KiB of each
stream enters the trace, so a noisy command cannot block on a full pipe or grow
the runner's memory without bound. If heartbeat or completion fails, the runner
terminates the command process group.
The child receives the ordinary process environment with all inherited
`MOLDS_*` variables removed. Runner then sets only `MOLDS_ATTEMPT_ID`, so the
workload can use its durable execution identity without inheriting a database
credential.

For the shared extension role, the DBA first applies the package bootstrap:

```sh
psql "$MOLDS_ADMIN_URL" -X -v ON_ERROR_STOP=1 \
  -f conformance/packages/runner/bootstrap.sql
```

Then:

```sh
chmod 700 conformance/packages/runner/molds-runner
PATH="$PWD/conformance/packages/runner:$PATH" molds runner install
molds runner upgrade
molds runner run work-1 --attempt build-42 -- make test
molds runner status --json
molds runner uninstall
```

This fixture supports the shared confined extension role used by
`molds runner`. The generic isolated-role recipe is for custom executables
invoked directly and is not a Runner lifecycle mode.

`--attempt` is required, unique for each intentional execution, and reused
unchanged when retrying that execution. Runner records the command, TTL, lease
try, and outcome in `ext_runner.attempts`. A completed retry returns the stored
outcome without running the command again, and a retry while the original lease
is active is refused. Once an abandoned attempt and its lease have expired, a
retry advances to a fresh lease try and runs the command again. This is explicit
at-least-once execution: a worker lost after producing an external effect but
before durably recording its result can be rerun. The runner heartbeats at one
third of the requested TTL. TTLs below five seconds are refused because they do
not leave enough time for the separate CLI processes used to claim, beat, and
commit the lease.

Installation scope is user/PATH. Migration `001.sql`, state seeds, and
transition seeds are idempotent. Install and upgrade allow Runner's two routes,
`open -> review` and `open -> failed`. Allow rules are enforced only in a
`restricted` project, so Runner never restricts movement on its own and never
changes the transition mode.

One Runner installation is bound to one molds project per database. Install,
runtime, and uninstall commands refuse a different selected project.

Uninstall removes only seeded transitions and unreferenced states. States with
molds or operator-added transition policy are retained and reported. Database
residue is the `ext_runner` schema; process residue is only the currently
invoked child—there is no daemon.

## Primitive-use and convention audit

- `schema`: compatibility gate and vocabulary inspection.
- `states`: install/remove the runner's outcome policy.
- `lease claim/beat/release`: exclusive work and liveness.
- `batch`: one CAS + lease-asserted completion revision and event.
- sections and `ext.runner.*` events: durable execution trace.
- `api_v1` through `MOLDS_EXT_URL`: installation manifest and safe uninstall
  reference checks.
- Lifecycle burden implemented here: four management branches, status JSON,
  migration ordering, residue inventory, conservative vocabulary cleanup, and
  partial-failure recovery by rerunning idempotent install/uninstall.
