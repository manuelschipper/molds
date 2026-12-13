-- The molds database schema, installed once by `init` on an empty database.
-- Base tables are PRIVATE implementation:
-- the frozen read contract is the api_v1 schema (later piece), never
-- these tables. Naming here (molds, projects) follows the no-workflow-nouns
-- rule.

-- A database is one molds installation. Its immutable identity scopes
-- managed PostgreSQL roles and lets clients reject split authority URLs.
-- schema_digest is the sha256 of this file as the installing binary embeds
-- it. That binary inserts the one row after running this file, which cannot
-- contain its own digest.
create table public.molds_installation (
    singleton         boolean primary key default true check (singleton),
    installation_id   text not null unique
        check (installation_id ~ '^[0-9a-f]{32}$'),
    schema_digest     text not null
        check (schema_digest ~ '^sha256:[0-9a-f]{64}$'),
    created_at        timestamptz not null default pg_catalog.now()
);

revoke all on public.molds_installation from public;

create table public.projects (
    id                    integer generated always as identity primary key,
    name                  text not null unique,
    stream_epoch          text not null default replace(gen_random_uuid()::text, '-', ''),
    next_mold_seq         bigint not null default 1,
    next_event_seq        bigint not null default 1,
    -- The change time of the project's newest event. A write stamps the
    -- later of this and the database clock, so change times never decrease
    -- in commit order even when that clock steps back.
    last_change_at        timestamptz not null default '-infinity',
    profile_name          text not null,
    profile_version       text not null,
    profile_digest        text not null,
    profile_config        jsonb not null,
    profile_hook_budgets  jsonb not null,
    profile_activated_at  timestamptz not null,
    profile_activated_by  text not null,
    created_at            timestamptz not null default now(),
    -- Set by `projects archive`, cleared by `projects unarchive`. While set,
    -- every read works and every write is refused `project_archived`.
    archived_at           timestamptz,
    check (profile_config = '{}'::jsonb or jsonb_typeof(profile_config) = 'object'),
    check (profile_digest ~ '^sha256:[0-9a-f]{64}$')
);

-- Per-project mold types: rows, not code. Each type owns its state
-- vocabulary, transition rules, and transition mode, so one project can hold
-- kinds of molds with different lifecycles.
create table public.types (
    project_id      integer not null references public.projects(id),
    name            text not null,
    -- `create` without a type uses the default type.
    is_default      boolean not null default false,
    -- 'open' allows every move and any create state; 'restricted' enforces
    -- the type's transitions allowlist and initial-state markers.
    transition_mode text not null default 'open'
        check (transition_mode in ('open', 'restricted')),
    primary key (project_id, name)
);

-- At most one default type per project; type administration keeps exactly
-- one.
create unique index types_one_default on public.types (project_id) where is_default;

-- Per-type state vocabulary. The same state name may exist in several types.
create table public.states (
    project_id   integer not null,
    type         text not null,
    name         text not null,
    is_default   boolean not null default false,
    -- A restricted type creates molds only in initial states.
    is_initial   boolean not null default false,
    primary key (project_id, type, name),
    foreign key (project_id, type) references public.types (project_id, name),
    check (is_initial or not is_default)
);

-- At most one default state per type; state administration keeps exactly
-- one.
create unique index states_one_default on public.states (project_id, type) where is_default;

-- Transition rules: only ALLOW rows are stored. They are enforced only
-- while the type's transition_mode is 'restricted', where an empty set
-- permits no state change.
create table public.transitions (
    project_id   integer not null,
    type         text not null,
    from_state   text not null,
    to_state     text not null,
    primary key (project_id, type, from_state, to_state),
    foreign key (project_id, type, from_state)
        references public.states (project_id, type, name),
    foreign key (project_id, type, to_state)
        references public.states (project_id, type, name)
);

-- Edge rules: only ALLOW rows are stored, each letting a type's molds start
-- an edge of edge_type to a mold of target_type. Like transitions, they are
-- enforced only while the type's transition_mode is 'restricted', where an
-- empty set permits no new edge. They are checked when an edge is added, so
-- changing them never removes an edge.
create table public.edge_rules (
    project_id   integer not null,
    type         text not null,
    edge_type    text not null,
    target_type  text not null,
    primary key (project_id, type, edge_type, target_type),
    foreign key (project_id, type) references public.types (project_id, name),
    foreign key (project_id, target_type) references public.types (project_id, name)
);

create table public.molds (
    project_id   integer not null references public.projects(id),
    seq          bigint not null,
    title        text not null,
    -- Chosen at create and never changed.
    type         text not null,
    state        text not null,
    revision     bigint not null,
    content_hash text not null,
    fields       jsonb not null default '{}'::jsonb,
    -- Mold, snapshot, edge, and event times have no default: every write
    -- stamps them with the database clock read under the project lock, held
    -- to projects.last_change_at, so within a project they never decrease in
    -- commit order. A transaction-start default would predate the lock wait
    -- and hide the change from `list --since`.
    created_at   timestamptz not null,
    updated_at   timestamptz not null,
    created_by   text not null,
    updated_by   text not null,
    -- A deleted mold keeps its row, so its id is never reused, and its
    -- revision is the tombstone: the snapshot `delete` wrote. Every read but
    -- history skips it, and every write to it fails.
    deleted      boolean not null,
    primary key (project_id, seq),
    -- Mechanical backup for "types remove" and "states remove" refusing
    -- while referenced. A deleted mold keeps its type and last state, so it
    -- still references both.
    foreign key (project_id, type, state) references public.states (project_id, type, name)
);

-- `list --state` and `list --type` page one state or one type in id order.
-- Without these the page walks every mold of the project to find the few
-- (or no) matches.
create index molds_by_state on public.molds (project_id, state, seq);
create index molds_by_type on public.molds (project_id, type, seq);

-- `lease claim-next` and `list --type --state` walk live molds of one type
-- and state in id order without scanning deleted tombstones.
create index molds_live_by_type_state on public.molds (project_id, type, state, seq)
    where not deleted;

-- Structured field containment queries (`fields @> ...`) on live molds.
create index molds_live_fields on public.molds using gin (fields jsonb_path_ops)
    where not deleted;

-- Section content, stored once per project however many revisions and
-- molds share it. A section is a chain of blocks: its content is every
-- block's content from the chain's first block to its last, joined by a
-- blank line ("\n\n"), exactly what appending each block in turn produces.
-- Each append adds one block after the section's last; any other write
-- starts a new chain of one block. A block a write stored for one operation
-- stays stored when a later operation of the same write replaces it, because
-- that operation's event names it. Blocks are never empty: an empty section has no
-- chain. hash is the sha256 of prev and content (molds-store
-- store/snapshots.rs), so a block stands for its whole chain and writing
-- the same chain again stores nothing. prev is checked at commit: writes
-- insert blocks in hash order so concurrent writers sharing blocks cannot
-- deadlock (flush_blocks in molds-store store/write/persistence.rs), which
-- may put a block before the block it follows.
create table public.blocks (
    project_id integer not null references public.projects(id),
    hash       text not null,
    prev       text,
    content    text not null check (content <> ''),
    primary key (project_id, hash),
    foreign key (project_id, prev) references public.blocks (project_id, hash)
        deferrable initially deferred
);

-- Document snapshots, one per revision, never pruned: the complete
-- materialized document — title, state, fields, sections — and the mold's
-- outgoing edges. section_blocks is an ordered array of [name, last block
-- hash] pairs, the hash null for an empty section; document_contents
-- assembles their content. edges is an array of [edge_type, to mold id]
-- pairs ordered by edge type, then target sequence. An edge belongs to its
-- from mold: adding or removing one gives that mold a new revision. deleted
-- marks the tombstone, the last snapshot of a deleted mold: its document as
-- it was, without outgoing edges.
create table public.documents (
    project_id        integer not null,
    mold_seq          bigint not null,
    revision          bigint not null,
    title             text not null,
    state             text not null,
    fields            jsonb not null,
    section_blocks    jsonb not null,
    edges             jsonb not null,
    content_hash      text not null,
    actor             text not null,
    session_principal text not null,
    created_at        timestamptz not null,
    deleted           boolean not null,
    primary key (project_id, mold_seq, revision),
    foreign key (project_id, mold_seq) references public.molds (project_id, seq)
);

-- Every snapshot with its sections assembled from their blocks as an
-- ordered array of [name, content] pairs: what every read of section content
-- goes through, private reads and the api_v1 views alike.
create view public.document_contents as
select d.*,
       coalesce((
           select pg_catalog.jsonb_agg(
                      pg_catalog.jsonb_build_array(section.pair ->> 0, (
                          with recursive chain (prev, content, depth) as (
                              select b.prev, b.content, 0
                                from public.blocks b
                               where b.project_id = d.project_id
                                 and b.hash = section.pair ->> 1
                              union all
                              select b.prev, b.content, chain.depth + 1
                                from chain
                                join public.blocks b
                                  on b.project_id = d.project_id and b.hash = chain.prev
                          )
                          select coalesce(
                                     pg_catalog.string_agg(
                                         chain.content, E'\n\n' order by chain.depth desc),
                                     '')
                            from chain))
                      order by section.position)
             from pg_catalog.jsonb_array_elements(d.section_blocks)
                  with ordinality as section(pair, position)
       ), '[]'::jsonb) as sections
from public.documents d;

-- Directed, typed, same-project in v1. The current outgoing edges of each
-- mold, always equal to its current snapshot's documents.edges, indexed for
-- reading both directions.
create table public.edges (
    project_id integer not null,
    from_seq   bigint not null,
    edge_type  text not null,
    to_seq     bigint not null,
    created_at timestamptz not null,
    primary key (project_id, from_seq, edge_type, to_seq),
    foreign key (project_id, from_seq) references public.molds (project_id, seq),
    foreign key (project_id, to_seq)   references public.molds (project_id, seq),
    check (from_seq <> to_seq)
);

-- The primary key leads with from_seq, so it answers "edges out of this
-- mold" but leaves "edges into this mold" scanning every edge in the
-- project. Both questions are asked together whenever a write materializes hook
-- proposed state and whenever `show` renders a mold. The trailing edge_type
-- and from_seq columns let that second lookup be answered from the index
-- alone.
create index edges_incoming on public.edges (project_id, to_seq, edge_type, from_seq);

-- One append-only, per-project, commit-ordered stream.
-- seq is assigned under the per-project advisory lock, so visibility
-- order equals sequence order by construction. actor is declared
-- attribution; session_principal is the authenticated principal — the
-- two-fact attribution rule.
create table public.events (
    project_id        integer not null references public.projects(id),
    seq               bigint not null,
    event_type        text not null,
    mold_seq          bigint,
    payload           jsonb not null,
    actor             text not null,
    session_principal text not null,
    created_at        timestamptz not null,
    primary key (project_id, seq)
);

-- The history of one mold, in stream order: the primary key alone leaves
-- "events for this mold" scanning the whole project stream.
create index events_by_mold on public.events (project_id, mold_seq, seq);

-- One event type's history in stream order, such as every state move.
create index events_by_type on public.events (project_id, event_type, seq);

-- One section's write history in stream order. The `section` payload key is
-- written by molds into its core section events (SECTION_SET_EVENT,
-- SECTION_APPEND_EVENT, SECTION_REMOVE_EVENT in molds-contract events.rs).
create index events_by_section on public.events (project_id, (payload ->> 'section'), seq)
    where event_type in ('core.section_set', 'core.section_append', 'core.section_remove');

-- Ship with events_by_section: without statistics on the section expression
-- the planner misjudges how many events one section name matches and can
-- choose events_by_section for a read of one mold's history, hundreds of
-- times slower than events_by_mold.
create statistics public.events_section_stats on ((payload ->> 'section')) from public.events;

-- Leases: key (mold, purpose); expiry judged solely by
-- the database clock (clock_timestamp()), enforced in the store layer.
create table public.leases (
    project_id       integer not null,
    mold_seq         bigint not null,
    purpose          text not null,
    token            uuid not null unique default gen_random_uuid(),
    holder           text not null,
    claimed_revision bigint not null,
    -- LeaseTtl::MAX (molds-contract lease_ttl.rs): 24 hours.
    ttl_seconds      integer not null check (ttl_seconds between 1 and 86400),
    deadline         timestamptz not null,
    claimed_at       timestamptz not null default clock_timestamp(),
    -- The holder's free-form `--note` (LeaseNote, molds-contract
    -- lease_note.rs); null when it gave none.
    note             text,
    primary key (project_id, mold_seq, purpose),
    foreign key (project_id, mold_seq) references public.molds (project_id, seq)
);

-- Durable token-to-project resolution lets an idempotent release replay
-- after the live lease row has been removed or reclaimed.
create table public.lease_tokens (
    token      uuid primary key,
    project_id integer not null references public.projects(id),
    mold_seq   bigint not null,
    purpose    text not null,
    created_at timestamptz not null default now(),
    foreign key (project_id, mold_seq) references public.molds (project_id, seq)
);

-- Idempotency keys: (project, emit, key) unique by primary key —
-- the mandated constraint behind in-transaction replay detection.
-- Fingerprints are content hashes; results are bounded to identifiers.
-- emit separates the keys of api_v1.emit() from those of every other write:
-- the ext role calls emit(), and a key it stores must never be one an app
-- writer then finds taken.
create table public.idempotency_keys (
    project_id  integer not null references public.projects(id),
    emit        boolean not null default false,
    key         text not null,
    fingerprint text not null,
    result      jsonb not null,
    created_at  timestamptz not null default now(),
    primary key (project_id, emit, key)
);

-- Versioned extension API. Base tables remain private; these
-- views and functions are the stable PostgreSQL contract.
create schema api_v1;
revoke all on schema api_v1 from public;

-- Every project-scoped view carries project_id beside the project name. The
-- name reaches a base table only through the join to projects, which the
-- planner cannot turn into an index bound; project_id is the leading column of
-- every base-table key, so a page, range, or newest-row read filters on it:
--   where project_id = (select project_id from api_v1.projects where project = 'work')
create view api_v1.projects as
select s.name as project,
       s.id as project_id,
       s.stream_epoch as epoch,
       s.profile_name,
       s.profile_version,
       s.profile_digest,
       s.profile_config,
       s.profile_hook_budgets,
       s.profile_activated_at,
       s.profile_activated_by,
       s.created_at,
       s.archived_at
from public.projects s;

create view api_v1.types as
select s.name as project,
       t.project_id,
       t.name,
       t.is_default,
       t.transition_mode
from public.types t
join public.projects s on s.id = t.project_id;

create view api_v1.molds as
select s.name as project,
       r.project_id,
       s.name || '-' || r.seq as id,
       r.seq,
       r.title,
       r.type,
       r.state,
       r.revision,
       r.content_hash,
       r.fields,
       d.sections,
       r.created_at,
       r.updated_at,
       r.created_by,
       r.updated_by
from public.molds r
join public.projects s on s.id = r.project_id
join public.document_contents d
  on d.project_id = r.project_id
 and d.mold_seq = r.seq
 and d.revision = r.revision
where not r.deleted;

-- Live mold metadata without section block assembly: use this instead of
-- api_v1.molds whenever a query does not read sections.
create view api_v1.molds_meta as
select s.name as project,
       r.project_id,
       s.name || '-' || r.seq as id,
       r.seq,
       r.title,
       r.type,
       r.state,
       r.revision,
       r.content_hash,
       r.fields,
       r.created_at,
       r.updated_at,
       r.created_by,
       r.updated_by
from public.molds r
join public.projects s on s.id = r.project_id
where not r.deleted;

-- A mold's type never changes, so every revision has the type of its mold.
create view api_v1.documents as
select s.name as project,
       d.project_id,
       s.name || '-' || d.mold_seq as id,
       d.mold_seq,
       d.revision,
       d.title,
       r.type,
       d.state,
       d.fields,
       d.sections,
       d.edges,
       d.content_hash,
       d.actor,
       d.session_principal,
       d.created_at,
       d.deleted
from public.document_contents d
join public.molds r on r.project_id = d.project_id and r.seq = d.mold_seq
join public.projects s on s.id = d.project_id;

-- Section blocks by hash. A core.section_set or core.section_append event's
-- payload names in block the block holding exactly the text it wrote, which
-- this view returns by primary key without walking the section's chain.
create view api_v1.blocks as
select s.name as project,
       b.project_id,
       b.hash,
       b.content
from public.blocks b
join public.projects s on s.id = b.project_id;

create view api_v1.states as
select s.name as project,
       st.project_id,
       st.type,
       st.name,
       st.is_default,
       st.is_initial
from public.states st
join public.projects s on s.id = st.project_id;

create view api_v1.transitions as
select s.name as project,
       t.project_id,
       t.type,
       t.from_state,
       t.to_state
from public.transitions t
join public.projects s on s.id = t.project_id;

create view api_v1.edge_rules as
select s.name as project,
       r.project_id,
       r.type,
       r.edge_type,
       r.target_type
from public.edge_rules r
join public.projects s on s.id = r.project_id;

create view api_v1.edges as
select s.name as project,
       e.project_id,
       s.name || '-' || e.from_seq as from_id,
       e.from_seq,
       e.edge_type,
       s.name || '-' || e.to_seq as to_id,
       e.to_seq,
       e.created_at
from public.edges e
join public.projects s on s.id = e.project_id;

create view api_v1.events as
select s.name as project,
       e.project_id,
       s.stream_epoch || ':' || s.name || ':' || e.seq as cursor,
       e.seq,
       e.event_type,
       case when e.mold_seq is null then null
            else s.name || '-' || e.mold_seq end as mold,
       e.mold_seq,
       e.payload,
       e.actor,
       e.session_principal,
       e.created_at
from public.events e
join public.projects s on s.id = e.project_id;

-- Lease tokens are bearer assertions and are deliberately absent from
-- the read API. Claim/beat/release return or accept them explicitly.
create view api_v1.leases as
select s.name as project,
       l.project_id,
       s.name || '-' || l.mold_seq as mold,
       l.mold_seq,
       l.purpose,
       l.holder,
       l.claimed_revision,
       l.ttl_seconds,
       l.deadline,
       l.claimed_at,
       l.note
from public.leases l
join public.projects s on s.id = l.project_id;

-- Every role runs the schema gate here, and read-only clients read the
-- installation identity, without access to the private installation table.
-- schema_digest is the sha256 of the schema SQL that built this database.
create view api_v1.schema as
select installation.schema_digest,
       installation.installation_id
from public.molds_installation installation
where installation.singleton;

revoke all on all tables in schema api_v1 from public;

-- Keep fingerprints on vanilla PostgreSQL: sha256(bytea) is built in.
create schema molds_internal;
revoke all on schema molds_internal from public;

create function molds_internal.sha256(input text) returns text
language sql immutable strict
set search_path = pg_catalog
as $function$
    select 'sha256:' || pg_catalog.encode(
        pg_catalog.sha256(pg_catalog.convert_to(input, 'UTF8')),
        'hex'
    )
$function$;

revoke all on function molds_internal.sha256(text) from public;

-- Managed role names are derived from the installation identity, so two
-- molds databases in one cluster never share a role.
create function molds_internal.installation_role(role_key text)
returns text
language plpgsql
stable
strict
set search_path = pg_catalog
as $function$
declare
    installation_id text;
begin
    if role_key not in ('app', 'ext', 'ro') then
        raise exception using errcode = '22023', message = 'invalid managed role key';
    end if;
    select installation.installation_id into installation_id
      from public.molds_installation installation
     where installation.singleton;
    return 'molds_' || installation_id || '_' || role_key;
end
$function$;

revoke all on function molds_internal.installation_role(text) from public;

-- An isolated extension role owns exactly one extension schema and must
-- not inherit the shared ext role's reach.
create function molds_internal.prepare_isolated_extension_role(role_name text)
returns void
language plpgsql
strict
set search_path = pg_catalog
as $function$
declare
    expected_prefix text := molds_internal.installation_role('ext') || '_';
begin
    if pg_catalog.octet_length(role_name) > 63
       or role_name !~ '^[a-z_][a-z0-9_]*$'
       or pg_catalog.left(role_name, pg_catalog.length(expected_prefix))
          <> expected_prefix then
        raise exception using
            errcode = '22023',
            message = 'isolated extension role must be scoped to this molds installation';
    end if;
    execute pg_catalog.format(
        'revoke %I from %I',
        molds_internal.installation_role('ext'),
        role_name
    );
    execute pg_catalog.format(
        'grant connect on database %I to %I',
        pg_catalog.current_database(),
        role_name
    );
end
$function$;

revoke all on function molds_internal.prepare_isolated_extension_role(text) from public;

-- Create an extension schema with its exact grants: the owner writes,
-- the read-only role reads, and nobody else sees it.
create function molds_internal.provision_extension_schema(
    schema_name text,
    isolated_owner text default null
)
returns void
language plpgsql
set search_path = pg_catalog
as $function$
declare
    app_role text := molds_internal.installation_role('app');
    owner_role text := coalesce(
        isolated_owner,
        molds_internal.installation_role('ext')
    );
    ro_role text := molds_internal.installation_role('ro');
begin
    if schema_name !~ '^ext_[a-z0-9_]{1,59}$' then
        raise exception using
            errcode = '22023',
            message = 'invalid extension schema name';
    end if;
    if isolated_owner is not null then
        if isolated_owner <> (
            molds_internal.installation_role('ext')
            || pg_catalog.substr(schema_name, 4)
        ) then
            raise exception using
                errcode = '22023',
                message = 'isolated extension role must match its extension schema';
        end if;
        perform molds_internal.prepare_isolated_extension_role(isolated_owner);
    end if;
    if pg_catalog.to_regnamespace(schema_name) is null then
        execute pg_catalog.format(
            'create schema %I authorization %I',
            schema_name,
            owner_role
        );
    end if;
    if not exists (
        select 1
          from pg_catalog.pg_namespace namespace
          join pg_catalog.pg_roles owner on owner.oid = namespace.nspowner
         where namespace.nspname = schema_name
           and owner.rolname = owner_role
    ) then
        raise exception 'extension schema % has an unexpected owner', schema_name;
    end if;
    execute pg_catalog.format(
        'revoke all on schema %I from public, %I, %I',
        schema_name, app_role, ro_role
    );
    execute pg_catalog.format('grant usage on schema %I to %I', schema_name, ro_role);
    execute pg_catalog.format(
        'grant select on all tables in schema %I to %I',
        schema_name, ro_role
    );
    execute pg_catalog.format(
        'grant usage, select on all sequences in schema %I to %I',
        schema_name, ro_role
    );
    execute pg_catalog.format(
        'alter default privileges for role %I in schema %I grant select on tables to %I',
        owner_role, schema_name, ro_role
    );
    execute pg_catalog.format(
        'alter default privileges for role %I in schema %I grant usage, select on sequences to %I',
        owner_role, schema_name, ro_role
    );
    execute pg_catalog.format(
        'alter default privileges for role %I in schema %I revoke execute on functions from public',
        owner_role, schema_name
    );
end
$function$;

revoke all on function molds_internal.provision_extension_schema(text, text) from public;

-- Removing an extension must also retract the default privileges it
-- installed; they outlive the schema otherwise.
create function molds_internal.revoke_extension_defaults(
    schema_name text,
    owner_role text
)
returns void
language plpgsql
strict
set search_path = pg_catalog
as $function$
declare
    ro_role text := molds_internal.installation_role('ro');
begin
    execute pg_catalog.format(
        'alter default privileges for role %I in schema %I revoke select on tables from %I',
        owner_role, schema_name, ro_role
    );
    execute pg_catalog.format(
        'alter default privileges for role %I in schema %I revoke usage, select on sequences from %I',
        owner_role, schema_name, ro_role
    );
end
$function$;

revoke all on function molds_internal.revoke_extension_defaults(text, text) from public;

-- Reapply extension transaction ceilings inside emit(). Role defaults
-- remain the first guardrail, but callers can override USERSET values
-- before the call. Transaction-local settings persist through COMMIT.
create function api_v1.emit(
    project text,
    type text,
    payload jsonb,
    actor text,
    idempotency_key text default null
)
returns table(cursor text, seq bigint, reused boolean)
language plpgsql
security definer
set search_path = pg_catalog
-- The number check prints floats; this keeps that form shortest-exact
-- whatever the calling session set.
set extra_float_digits = 1
as $function$
declare
    selected_project_id integer;
    stream_epoch text;
    request_fingerprint text;
    stored_fingerprint text;
    stored_result jsonb;
    event_seq bigint;
    event_cursor text;
    event_time timestamptz;
    project_archived boolean;
    configured_timeout_ms bigint;
begin
    select setting::bigint into configured_timeout_ms
      from pg_catalog.pg_settings
     where name = 'statement_timeout';
    if configured_timeout_ms = 0 or configured_timeout_ms > 30000 then
        perform pg_catalog.set_config('statement_timeout', '30s', true);
    end if;

    select setting::bigint into configured_timeout_ms
      from pg_catalog.pg_settings
     where name = 'lock_timeout';
    if configured_timeout_ms = 0 or configured_timeout_ms > 30000 then
        perform pg_catalog.set_config('lock_timeout', '30s', true);
    end if;

    select setting::bigint into configured_timeout_ms
      from pg_catalog.pg_settings
     where name = 'idle_in_transaction_session_timeout';
    if configured_timeout_ms = 0 or configured_timeout_ms > 30000 then
        perform pg_catalog.set_config('idle_in_transaction_session_timeout', '30s', true);
    end if;

    if type is null or pg_catalog.octet_length(type) <= 4
       or pg_catalog.octet_length(type) > 200
       or type !~ '^ext\.[A-Za-z0-9._-]+$' then
        raise exception using
            errcode = '22023',
            message = 'extension event type must match ext.[A-Za-z0-9._-]+ (max 200 bytes)';
    end if;
    -- EXTENSION_EVENT_PAYLOAD_MAX_BYTES (molds-contract events.rs).
    if payload is null or pg_catalog.octet_length(payload::text) > 262144 then
        raise exception using
            errcode = '22023',
            message = 'extension event payload exceeds 256 KiB';
    end if;
    -- JSON_VALUE_MAX_DEPTH (molds-contract json_value.rs): a deeper payload
    -- could not be decoded by readers of the project's event stream.
    if pg_catalog.jsonb_path_exists(
           payload,
           'strict $.**{64 to last} ? (@.type() == "array" || @.type() == "object")') then
        raise exception using
            errcode = '22023',
            message = 'JSON value nests deeper than 64 levels';
    end if;
    -- The stored-number rule (molds-contract json_value.rs). PostgreSQL keeps
    -- any number exactly, but readers decode an integer token as a 64-bit
    -- integer and every other number as a 64-bit float, so a number is
    -- accepted only when that reading returns its value. The CASE orders the
    -- checks: converting a number outside the float range would raise.
    if exists (
        select 1
          from pg_catalog.jsonb_path_query(
                   payload, 'strict $.** ? (@.type() == "number")') as item(value)
         cross join lateral (select (item.value #>> '{}')::numeric as n) as number
         where case
                   when pg_catalog.scale(n) = 0
                    and n between -9223372036854775808 and 18446744073709551615
                   then false
                   when pg_catalog.abs(n) > 1.7976931348623157e308 then true
                   when n <> 0 and pg_catalog.abs(n) < 2.5e-324 then true
                   else n::double precision::text::numeric <> n
               end) then
        raise exception using
            errcode = '22023',
            message = 'JSON number would change value when read; send it as a string';
    end if;
    if actor is null or actor = '' then
        raise exception using errcode = '22023', message = 'event actor must not be empty';
    end if;
    if idempotency_key = '' then
        raise exception using errcode = '22023', message = 'idempotency key must not be empty';
    end if;

    select s.id into selected_project_id
      from public.projects s
     where s.name = project;
    if selected_project_id is null then
        raise exception using errcode = 'P0002', message = 'project not found';
    end if;

    -- PROJECT_LOCK_CLASS (molds-store schema.rs): shared lock so concurrent
    -- emits and mold-scoped writes run in parallel while still draining cleanly
    -- behind exclusive project-wide operations (`projects archive`, renames).
    perform pg_catalog.pg_advisory_xact_lock_shared(1836018788, selected_project_id);

    -- IDEMPOTENCY_LOCK_CLASS (molds-store schema.rs): serialize concurrent
    -- retries of the same emit key without blocking unrelated keys.
    if idempotency_key is not null then
        perform pg_catalog.pg_advisory_xact_lock(
            1836018789,
            pg_catalog.hashtext(selected_project_id::text || E'\nemit\n' || idempotency_key)
        );
    end if;

    -- Keys are project-scoped and belong to emit() alone: a key an earlier
    -- emit() stored replays only for this exact event, and no other write
    -- reads or takes it. The fingerprint leaves out the actor, which labels
    -- a request without being part of it.
    request_fingerprint := molds_internal.sha256(
        pg_catalog.jsonb_build_object(
            'emit', type,
            'payload', payload
        )::text
    );

    if idempotency_key is not null then
        select i.fingerprint, i.result
          into stored_fingerprint, stored_result
          from public.idempotency_keys i
         where i.project_id = selected_project_id and i.emit
           and i.key = idempotency_key;
        if found then
            if stored_fingerprint <> request_fingerprint then
                raise exception using
                    errcode = '23505',
                    message = 'idempotency key was already used for a materially different request';
            end if;
            return query
            select stored_result ->> 'cursor',
                   (stored_result ->> 'seq')::bigint,
                   true;
            return;
        end if;
    end if;

    -- After the replay, as in every write path: a key stored before the
    -- archive still returns its event.
    select s.archived_at is not null
      into project_archived
      from public.projects s
     where s.id = selected_project_id;
    if project_archived then
        raise exception using
            errcode = '55000',
            message = 'project ' || project || ' is archived and refuses writes; '
                      || 'run `molds projects unarchive ' || project || '` to write to it again';
    end if;

    -- EVENT_LOCK_CLASS (molds-store schema.rs): late commit latch held only
    -- while stamping monotonic change time, allocating next_event_seq, and
    -- inserting the event row.
    perform pg_catalog.pg_advisory_xact_lock(1836018790, selected_project_id);

    -- The clock is read under the event latch and held to the project's last
    -- change time, so event times never decrease in commit order even when the
    -- clock steps back.
    select s.stream_epoch, greatest(pg_catalog.clock_timestamp(), s.last_change_at)
      into stream_epoch, event_time
      from public.projects s
     where s.id = selected_project_id;

    update public.projects s
       set next_event_seq = s.next_event_seq + 1,
           last_change_at = event_time
     where s.id = selected_project_id
     returning s.next_event_seq - 1 into event_seq;

    insert into public.events
        (project_id, seq, event_type, mold_seq, payload, actor, session_principal,
         created_at)
    values
        (selected_project_id, event_seq, type, null, payload, actor, session_user,
         event_time);

    event_cursor := stream_epoch || ':' || project || ':' || event_seq;
    stored_result := pg_catalog.jsonb_build_object('cursor', event_cursor, 'seq', event_seq);

    if idempotency_key is not null then
        insert into public.idempotency_keys (project_id, emit, key, fingerprint, result)
        values (selected_project_id, true, idempotency_key, request_fingerprint, stored_result);
    end if;

    -- EVENTS_CHANNEL (molds-contract name.rs): the event-follow wake-up hint.
    perform pg_catalog.pg_notify('molds_events', project);
    return query select event_cursor, event_seq, false;
end
$function$;

revoke all on function api_v1.emit(text, text, jsonb, text, text) from public;
