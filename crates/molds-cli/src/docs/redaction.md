# Redaction

`delete` and `projects archive` keep content. Redaction is the one way to
erase it: administrator SQL that replaces one text with `[redacted]` wherever a
project stores free text, then clears the copies PostgreSQL keeps of the old
rows. It needs `psql` and a superuser administrator URL.

It covers titles, field values, section content, event payloads, receipt
results, and lease notes, and replaces the block hashes, revision hashes, and
receipt fingerprints computed from them, so no stored hash confirms a guess at
the text. It cannot erase text in a name: a project, type, state, section,
field key, edge type, event type, lease purpose, idempotency key, actor label,
or an object key inside a JSON value. Other rows refer to names, so the script
refuses text any of them holds.

## Text in a name

No script or command removes a name from a project's history: a rename
(`types rename`, `states rename`) changes current molds, while earlier
revisions, events, and receipts keep the old name. If the text is in a name,
recreate the molds you need in a new project under names without it, set a
new `MOLDS_ACTOR` if it is in yours, archive the old project, and treat the
database and every copy of it as holding the text until you destroy them. To
erase its copies in free text anyway, redact a longer text around them that no
name contains.

## Before

Stop every molds caller, followers included. Unarchive an archived project
first, since `api_v1.emit()` refuses its audit event, and archive it again
afterwards. Write the text to `redact.txt` with an editor, not a shell
command, so it stays out of shell history; one trailing newline is dropped. A
backup taken now is one more copy of the text: take one only to undo a
mistaken redaction, and destroy it once the check passes.

## Erase

Save this as `redact.sql` beside `redact.txt`, set `admin_url` (locally,
`~/.molds/postgres/admin-url`; `molds status` starts the server), and run it
there:

```sh
psql "$admin_url" -X -v project=work -v operator=ops -v reason='leaked key' \
  -f redact.sql
```

```sql
\set ON_ERROR_STOP on
-- Keep the text out of the server log, before any statement carries it.
set log_statement = 'none';
set log_min_duration_statement = -1;
set log_min_duration_sample = -1;
set log_transaction_sample_rate = 0;
set log_min_error_statement = 'panic';
set log_parameter_max_length = 0;
set log_parameter_max_length_on_error = 0;
\set text `cat redact.txt`
begin;
-- Whether a JSON value holds the text in a string, and the value with it
-- replaced in every string. Numbers, keys, and syntax are never rewritten.
create function pg_temp.holds(value jsonb, secret text) returns boolean
language sql immutable as $$
select exists (
    select from jsonb_path_query(value, 'strict $.**') as item(v)
     where jsonb_typeof(v) = 'string' and strpos(v #>> '{}', secret) > 0)
$$;
-- Whether one of the names, or an object key in a JSON value, holds the text.
create function pg_temp.named(names text[], value jsonb, secret text)
returns boolean language sql immutable as $$
select exists (select from unnest(names) as name(n) where strpos(n, secret) > 0)
    or exists (
    select from jsonb_path_query(value, 'strict $.**') as item(v)
     where jsonb_typeof(v) = 'object' and exists (
               select from jsonb_object_keys(v) as key(k)
                where strpos(k, secret) > 0))
$$;
create function pg_temp.redact(value jsonb, secret text) returns jsonb
language plpgsql immutable as $$
begin
    return case jsonb_typeof(value)
        when 'string' then
            to_jsonb(replace(value #>> '{}', secret, '[redacted]'))
        when 'array' then (
            select coalesce(
                       jsonb_agg(pg_temp.redact(e, secret) order by i), '[]')
              from jsonb_array_elements(value) with ordinality as a(e, i))
        when 'object' then (
            select coalesce(
                       jsonb_object_agg(k, pg_temp.redact(v, secret)), '{}')
              from jsonb_each(value) as o(k, v))
        else value
    end;
end
$$;
select id as project_id from public.projects where name = :'project' \gset
select exists (
    select from public.projects
     where id = :project_id
       and pg_temp.named(array[name, profile_activated_by], null, :'text')
    union all
    select from public.types
     where project_id = :project_id and pg_temp.named(array[name], null, :'text')
    union all
    select from public.states
     where project_id = :project_id and pg_temp.named(array[name], null, :'text')
    union all
    select from public.edge_rules
     where project_id = :project_id
       and pg_temp.named(array[edge_type], null, :'text')
    union all
    select from public.molds
     where project_id = :project_id
       and pg_temp.named(array[created_by, updated_by], fields, :'text')
    union all
    select from public.documents
     where project_id = :project_id
       and pg_temp.named(array[state, actor, session_principal]
               || array(select p ->> 0 from jsonb_array_elements(section_blocks) p)
               || array(select e ->> 0 from jsonb_array_elements(edges) e),
               fields, :'text')
    union all
    select from public.events
     where project_id = :project_id
       and pg_temp.named(array[event_type, actor, session_principal], payload,
                         :'text')
    union all
    select from public.leases
     where project_id = :project_id
       and pg_temp.named(array[purpose, holder], null, :'text')
    union all
    select from public.lease_tokens
     where project_id = :project_id
       and pg_temp.named(array[purpose], null, :'text')
    union all
    select from public.idempotency_keys
     where project_id = :project_id and pg_temp.named(array[key], result, :'text')
) as named \gset
\if :named
do $$ begin raise exception 'a name holds the text; nothing changed'; end $$;
\endif
create temporary table redacted on commit drop as
select mold_seq, revision from public.document_contents
 where project_id = :project_id
   and pg_temp.holds(jsonb_build_array(title, fields, sections), :'text');
-- A block is stored under the sha256 of the hash before it and its content,
-- so every block whose chain holds the text moves to the hash of its new
-- content, merging into an equal block if one exists.
create temporary table chain on commit drop as
select hash, prev from public.blocks where project_id = :project_id;
create index on chain (prev);
create temporary table moved on commit drop as
with recursive held (hash) as (
    select hash from public.blocks
     where project_id = :project_id and strpos(content, :'text') > 0
    union
    select c.hash from held join chain c on c.prev = held.hash
), moved (old, new) as (
    select b.hash, molds_internal.sha256(coalesce(b.prev, '') || E'\n'
               || replace(b.content, :'text', '[redacted]'))
      from public.blocks b join held using (hash)
     where b.project_id = :project_id
       and (b.prev is null or b.prev not in (select hash from held))
    union all
    select b.hash, molds_internal.sha256(moved.new || E'\n'
               || replace(b.content, :'text', '[redacted]'))
      from moved join chain c on c.prev = moved.old
      join public.blocks b on b.project_id = :project_id and b.hash = c.hash
)
select * from moved;
insert into public.blocks (project_id, hash, prev, content)
select :project_id, m.new, coalesce(p.new, b.prev),
       replace(b.content, :'text', '[redacted]')
  from moved m
  join public.blocks b on b.project_id = :project_id and b.hash = m.old
  left join moved p on p.old = b.prev
on conflict do nothing;
update public.documents d
   set section_blocks = (
       select jsonb_agg(case when m.new is null then s.pair
                             else jsonb_build_array(s.pair -> 0, m.new) end
                        order by s.position)
         from jsonb_array_elements(d.section_blocks)
              with ordinality as s(pair, position)
         left join moved m on m.old = s.pair ->> 1)
 where d.project_id = :project_id
   and exists (select from jsonb_array_elements(d.section_blocks) as s(pair)
                 join moved m on m.old = s.pair ->> 1);
update public.events e
   set payload = jsonb_set(e.payload, '{block}', to_jsonb(m.new))
  from moved m
 where e.project_id = :project_id
   and e.event_type in ('core.section_set', 'core.section_append')
   and e.payload ->> 'block' = m.old;
delete from public.blocks b using moved m
 where b.project_id = :project_id and b.hash = m.old;
update public.molds
   set title = replace(title, :'text', '[redacted]'),
       fields = pg_temp.redact(fields, :'text')
 where project_id = :project_id
   and pg_temp.holds(jsonb_build_array(title, fields), :'text');
update public.documents
   set title = replace(title, :'text', '[redacted]'),
       fields = pg_temp.redact(fields, :'text')
 where project_id = :project_id
   and pg_temp.holds(jsonb_build_array(title, fields), :'text');
update public.events set payload = pg_temp.redact(payload, :'text')
 where project_id = :project_id and pg_temp.holds(payload, :'text');
update public.idempotency_keys set result = pg_temp.redact(result, :'text')
 where project_id = :project_id and pg_temp.holds(result, :'text');
update public.leases set note = replace(note, :'text', '[redacted]')
 where project_id = :project_id and strpos(note, :'text') > 0;
-- A fingerprint hashes a keyed request whole, which may have held the text.
update public.idempotency_keys set fingerprint = 'redacted'
 where project_id = :project_id;
update public.documents d set content_hash = 'redacted' from redacted r
 where d.project_id = :project_id
   and (d.mold_seq, d.revision) = (r.mold_seq, r.revision);
update public.molds m set content_hash = 'redacted' from redacted r
 where m.project_id = :project_id
   and (m.seq, m.revision) = (r.mold_seq, r.revision);
select exists (
    select from public.document_contents
     where project_id = :project_id
       and pg_temp.holds(jsonb_build_array(title, fields, sections), :'text')
    union all
    select from public.molds
     where project_id = :project_id
       and pg_temp.holds(jsonb_build_array(title, fields), :'text')
    union all
    select from public.events
     where project_id = :project_id and pg_temp.holds(payload, :'text')
    union all
    select from public.idempotency_keys
     where project_id = :project_id and pg_temp.holds(result, :'text')
    union all
    select from public.leases
     where project_id = :project_id and strpos(note, :'text') > 0
) as remains \gset
\if :remains
do $$ begin raise exception 'the text is still stored; nothing changed'; end $$;
\endif
select cursor from api_v1.emit(:'project', 'ext.redaction',
    jsonb_build_object('reason', :'reason',
                       'revisions', (select count(*) from redacted)),
    :'operator');
update public.projects
   set stream_epoch = replace(gen_random_uuid()::text, '-', '')
 where id = :project_id;
commit;
```

It first turns off statement logging for its own session, so the text it
sends reaches no server log, and refuses text in a name before changing
anything. The transaction replaces the text in titles, in section content, and
in every JSON string value, leaving numbers and keys as they are. Each section
block whose chain held the text moves to the hash of its new content, and
section events naming it name the new hash, so a later write of the text
stores it again as new. It sets the stored hash of
every affected mold and revision to `redacted`, which the result schema
reserves (later rendered headers hash the redacted document normally). It
replaces the fingerprint of every receipt in the project, since one may hash a
request that held the text: a retry of a key stored before the redaction fails
`key_mismatch` instead of replaying, so a caller must read the mold to learn
whether its write landed. It appends an `ext.redaction` event and rotates the
project's stream epoch. If the text is still stored anywhere, as when it spans
two appended blocks, it fails and changes nothing.

The new epoch makes every follower exit 24 (`reset_required`) and rebuild from
the redacted stream. Erase the text yourself from extension schemas, exports,
and caches that are not rebuilt from molds.

## Clear old rows and the write-ahead log

After the commit the text remains in dead row versions and in the write-ahead
log. Run `wal.sql` the same way, without the variables:

```sql
\set ON_ERROR_STOP on
vacuum full public.blocks, public.molds, public.documents, public.events,
    public.idempotency_keys, public.leases;
-- Planner statistics sample column values, and so do extended statistics an
-- administrator created on these tables. Drop the old samples, since ANALYZE
-- keeps them for a table it finds empty, take new ones, and rewrite the
-- catalogs so no dead copy remains.
create temporary table molds_tables as
select unnest('{public.blocks, public.molds, public.documents, public.events,
                public.idempotency_keys, public.leases}'::regclass[]) as oid;
delete from pg_statistic where starelid in (select oid from molds_tables);
delete from pg_statistic_ext_data
 where stxoid in (select oid from pg_statistic_ext
                   where stxrelid in (select oid from molds_tables));
analyze public.blocks, public.molds, public.documents, public.events,
    public.idempotency_keys, public.leases;
vacuum full pg_statistic, pg_statistic_ext_data;
checkpoint;
-- Every segment that exists now may hold the text; each must be deleted.
create temporary table old_wal as select name from pg_ls_waldir();
-- Keep no WAL beyond the last checkpoint, and delete old segments instead of
-- recycling them under future names with their old bytes. The settings
-- ALTER SYSTEM held before are restored afterwards.
create temporary table saved as
select name, (array_agg(setting order by seqno desc))[1] as setting
  from pg_file_settings
 where name in ('wal_keep_size', 'wal_recycle')
   and sourcefile like '%postgresql.auto.conf'
 group by name;
alter system set wal_keep_size = 0;
alter system set wal_recycle = off;
select pg_reload_conf();
select 'select pg_switch_wal()', 'checkpoint'
  from old_wal cross join (values (1), (2)) as twice(n) \gexec
select case when s.setting is null then format('alter system reset %I', name)
            else format('alter system set %I = %L', name, s.setting) end
  from (values ('wal_keep_size'), ('wal_recycle')) as v(name)
  left join saved s using (name) \gexec
select pg_reload_conf();
select exists (select from pg_ls_waldir() join old_wal using (name))
    as kept \gset
\if :kept
do $$ begin raise exception 'WAL from before the redaction is still kept: '
    'check wal_keep_size, pg_replication_slots, and pg_stat_archiver, then '
    'run this again'; end $$;
\endif
```

`VACUUM FULL` rewrites the tables, and new planner statistics replace the
samples of their values that `pg_statistic` and `pg_statistic_ext_data` kept.
Then, holding no extra WAL
and recycling none, it switches segments and checkpoints until PostgreSQL has
deleted every segment written before, restores the two settings, and fails if
any of those segments is still there. A replication slot, a WAL archive that
is behind, or a `wal_keep_size` set on the server command line keeps them:
resolve that and run `wal.sql` again.

## Check and copies

On a cluster whose files you can read, such as the local one,
`grep -rlF -f redact.txt ~/.molds/postgres` must print nothing; it searches
the data directory and the local server log, `postgres.log`. It cannot see
values over about 2 KB, which are stored compressed. Then delete `redact.txt`.

Every copy made before `wal.sql` passed still holds the text: `molds local
backup` files, the pre-upgrade backup files in `~/.molds/backups/`
(`molds local backups prune --keep 0` deletes them), logical
dumps, provider snapshots and point-in-time recovery, WAL archives, and
replicas. So do server logs, and log services they are shipped to, from any
time statements or their parameters were logged, including when the text was
first written. Destroy each, or keep it knowing it holds the text and rerun
this procedure after restoring it, before callers start. A logical dump taken
after the commit holds no WAL or dead rows; take a cold backup only after
`wal.sql` passes. A managed provider that refuses `ALTER SYSTEM`,
`CHECKPOINT`, or `pg_ls_waldir()` keeps its WAL until its own retention ends.
Files PostgreSQL deletes can stay on the storage device until overwritten;
erasing them means retiring that storage.
