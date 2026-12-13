begin;
create table if not exists ext_mirror.installation (
    singleton boolean primary key default true check (singleton),
    installation_id uuid not null default gen_random_uuid(),
    version text not null,
    project text,
    installed_at timestamptz not null default clock_timestamp()
);

create table if not exists ext_mirror.events (
    cursor text primary key,
    source_type text not null,
    source_mold text,
    source_event jsonb not null,
    applied_at timestamptz not null default clock_timestamp()
);

create table if not exists ext_mirror.cursor (
    singleton boolean primary key default true check (singleton),
    cursor text not null,
    updated_at timestamptz not null default clock_timestamp()
);

create table if not exists ext_mirror.vocabulary (
    kind text not null,
    name text not null,
    definition jsonb not null,
    primary key (kind, name)
);

create table if not exists ext_mirror.seeded (
    kind text not null check (kind in ('state', 'transition')),
    name text not null,
    primary key (kind, name)
);

commit;
