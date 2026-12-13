# Storage

No ordinary write and no timer removes document snapshots, events, or
idempotency keys, so they grow without bound. This preserves revision history,
event replay, and the guarantee that retrying the same key always returns its
original result. molds has no retention interval or automatic pruning. Revisions share section content: an append stores only its
own text, and an unchanged section adds nothing.

Idempotency keys never expire. Generate one compact key per logical write and
reuse it for every retry of that write. Do not generate a new key for each
retry, and never reuse a key for different input. Keys are optional; omit one
when the caller will not retry an ambiguous result.

The `(project_id, emit, key)` primary-key index is probed under the project write lock.
The probe remains indexed as the table grows, but a larger table and index use
more disk and cache. Fingerprints are fixed-size hashes, but stored results have
no independent byte cap: batch result size follows the submitted operation
array. Callers control key length, key count, and practical result size.

Run these queries with the admin credential:

```sql
select s.name, count(i.project_id) as keys, min(i.created_at) as oldest_key
from public.projects s
left join public.idempotency_keys i on i.project_id = s.id
group by s.id, s.name
order by keys desc;
```

```sql
select
  pg_size_pretty(pg_relation_size('public.idempotency_keys')) as table_size,
  pg_size_pretty(pg_indexes_size('public.idempotency_keys')) as index_size,
  pg_size_pretty(pg_total_relation_size('public.idempotency_keys')) as total_size;
```

Monitor row counts, total size, available storage, and write latency.
Capacity planning is the operator's responsibility, as it is for snapshots
and events. Do not prune idempotency rows: deletion permits a late retry to
execute the write again. If retention becomes unacceptable, treat a different
expiry policy as a future wire-contract change, not local maintenance.
