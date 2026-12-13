# Philosophy

molds is a programmable coordination layer for agents, built on Postgres. Each
object it stores is a generic **mold**: a titled, stateful document with an id like
`work-1`, JSON fields, ordered sections, typed edges, leases, immutable
revisions, and a commit-ordered event stream. Core defines how state is
identified, changed, coordinated, and observed without deciding what it means;
profiles, states, hooks, and extension commands cast molds to a workflow.

Data lives in PostgreSQL; behavior and conventions live in auditable files and
external extensions. Agents retry, race, crash, and resume; molds makes those
ordinary conditions explicit through idempotency, compare-and-swap, leases,
revisions, and events.
