# Changelog

## Unreleased

## molds 0.4.2 — Dec 13, 2026

The first public release of molds, a programmable coordination layer for
agents, built on Postgres.

- **Molds** — Titled documents with a state, fields, sections, and edges, and
  a full revision history, shared by any number of agents through one CLI.
- **Safe concurrent writes** — Base-revision checks catch stale edits,
  idempotency keys make retries safe, and leases let agents claim work.
- **Events** — An ordered event stream per project, filtered by mold, type, or
  section, with `--follow` for live updates.
- **Rules you program** — Types, states, transition and edge rules, and
  profiles with pre-write and post-write hooks and extension commands.
- **Local or your own PostgreSQL** — `molds init` downloads and runs
  PostgreSQL 16 for you, or connects to a database you provide.
- **One-line install** — `curl -fsSL https://molds.dev/install | sh` installs a
  checksum-verified binary for macOS or Linux (arm64 or x86_64).
