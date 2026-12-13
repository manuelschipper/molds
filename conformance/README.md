# Conformance

The conformance suite treats the packaged `molds` process and `api_v1` as the
system under test. `bin/psql` is a test-only adapter for hosts that have a
container runtime but no PostgreSQL client; it runs the same SQL through `psql`
inside the named disposable container. It is never installed outside conformance.

Every gate starts its disposable PostgreSQL through a `docker` command. Docker
works, and so does Podman: put an executable `docker` script ahead of the real
one on `PATH` that runs `podman` on a named connection:

```sh
#!/bin/sh
HOME=/Users/you XDG_CONFIG_HOME=/Users/you/.config exec podman --connection NAME "$@"
```

Pin `HOME` and `XDG_CONFIG_HOME` because the gates give molds processes an
isolated home and Podman reads its machine connections from the real one. Set
NAME to the machine that is running, the one `podman machine list` shows as
`Currently running`; its connection has the same name. Podman on macOS runs one
machine at a time, and its default connection (the machine marked `*`) can name
a stopped one, so a shim without `--connection` can fail with "unable to
connect to Podman socket".

The complete local gate is:

```sh
python3 conformance/run.py
```

The gate requires `jq` because it executes the public multi-agent journey
exactly as published.

molds has no hosted CI on commits or pull requests (GitHub Actions only builds
and publishes tagged releases). Run the gate locally before pushing a
cross-cutting change and before tagging a release.

The disposable local PostgreSQL fixtures opt into plaintext with
`sslmode=disable`. Production/default connections require trusted,
hostname-matching TLS. Every molds subprocess also receives an isolated `HOME`
and `XDG_CONFIG_HOME`, so tests cannot inspect or modify operator state.

To run one Cargo PostgreSQL suite by hand, start the same kind of server and
give the suite a fresh database on it:

```sh
docker run -d --name molds-test-pg -p 127.0.0.1:55432:5432 \
  -e POSTGRES_PASSWORD=pw postgres:16-alpine -c authentication_timeout=5s
export MOLDS_TEST_DATABASE_URL='postgres://postgres:pw@127.0.0.1:55432/postgres?sslmode=disable'
```

Every disposable server here runs with `authentication_timeout=5s`. A
credential reset waits out that timeout plus 5 s, so each reset in a suite
takes about 10 s instead of the 65 s of PostgreSQL's default. Do not lower it
below a few seconds: one store test holds a login mid-authentication until a
reset's first pass has finished, and the server drops that login if the
timeout expires first.

See `MATRIX.md` for the requirement-to-test map and the explicitly outstanding
cross-platform coverage.

`session.py`, `extension_status.py`, and `runtime_credentials.py` are helpers
the gates import, not gates to run.

Run the Runner and Mirror package-fixture lifecycles with:

```sh
python3 conformance/runner_mirror.py
```

The executable owns and removes a uniquely named container and temporary home.
It covers role-separated install/status, runner success
and failure routing, mirror tail/cursor behavior, recursion filtering, an
ambiguous-commit replay, pre-existing vocabulary preservation,
schema-mismatch status, and enumerable
schema removal. Mirror package docs remain package-local and are not installed
as molds topics.

Run the PostgreSQL transport checks with:

```sh
python3 conformance/tls.py
```

The test owns and removes one uniquely named PostgreSQL 16 container. It proves
trusted certificate and hostname verification, rejects an untrusted CA and a
hostname mismatch, then restarts the same server without TLS to prove that only
explicit `sslmode=disable` permits plaintext. It also runs the actual-process
client in `session.py`, checks session connection reuse, and reports one-shot
versus session connection counts and timings with a delayed TCP proxy. Timings
are observations, not acceptance thresholds. The default and
`sslmode=prefer` are both treated as verified-TLS requirements.

Run the three smaller package fixtures with:

```sh
python3 conformance/package_fixtures.py
```

This covers a project-owned Result-gate profile, idempotent webhook delivery and
reset acknowledgement, and one-way relay replay, provenance, filtering, and
loop avoidance.

Check local mode on the host platform (macOS or Linux) with:

```sh
python3 conformance/local_postgres.py
```

It downloads the pinned PostgreSQL into a temporary home, runs `init` with no
URLs, restarts a stopped server through an ordinary command, reruns `init`,
resets credentials, checks cold backup/stop, exclusion of concurrent starts and
copy-error recovery, moves the cluster off a taken port, and runs the published
cold and logical backup/restore runbooks, then stops the server and removes the home.
It needs PostgreSQL 16 client tools (`pg_dump`, `pg_restore`, `psql`) and `jq`
on `PATH`.

Execute the published atomic backup, operator-owned empty-database restore, and
redaction runbooks, plus every schema upgrade against its source schema from
Git history, with disposable PostgreSQL instances:

```sh
python3 conformance/database_runbooks.py
```

The upgrade checks require the source commits in local Git history.
Each upgrade's `-- Source: COMMIT:PATH` names its historical checkout and schema
file. The gate builds that CLI and uses it to initialize and populate the old
database before upgrading, including checking that rejected credentials leave
the old binary usable. Catalog comparison normalizes installation-scoped role
names and retains ownership and grants.
