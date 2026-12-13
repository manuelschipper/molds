begin;
create table if not exists ext_relay.installation (
    singleton boolean primary key default true check (singleton),
    installation_id uuid not null default gen_random_uuid(),
    version text not null,
    project text,
    installed_at timestamptz not null default clock_timestamp()
);

create table if not exists ext_relay.cursor (
    singleton boolean primary key default true check (singleton),
    cursor text not null,
    updated_at timestamptz not null default clock_timestamp()
);

create table if not exists ext_relay.mappings (
    source_project text not null,
    source_mold text not null,
    destination_project text not null,
    destination_mold text not null,
    source_epoch text not null,
    source_revision bigint not null check (source_revision > 0),
    updated_at timestamptz not null default clock_timestamp(),
    primary key (source_project, source_mold),
    unique (destination_project, destination_mold)
);

commit;
