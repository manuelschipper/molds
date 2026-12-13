# Conformance packages

These executable packages are test fixtures, not molds products or supported
integrations. They exercise the public profile, command, event, lease, and
extension-schema contracts through the same process boundaries available to
independent programs.

- `gate` proves profile audit and pre-write veto behavior.
- `runner` proves leases, heartbeats, atomic completion, and retry fencing.
- `mirror` proves cursor-backed projections and reset recovery.
- `webhook` proves idempotent delivery and explicit reset acknowledgement.
- `relay` proves one-way replay, provenance, filtering, and loop avoidance.

The scripts in the parent directory own their lifecycle and disposable
PostgreSQL databases.
