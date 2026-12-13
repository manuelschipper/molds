begin;
create table if not exists ext_runner.installation (
    singleton boolean primary key default true check (singleton),
    installation_id uuid not null default gen_random_uuid(),
    version text not null,
    project text,
    installed_at timestamptz not null default clock_timestamp()
);

create table if not exists ext_runner.vocabulary (
    kind text not null,
    name text not null,
    definition jsonb not null,
    primary key (kind, name)
);

create table if not exists ext_runner.seeded (
    kind text not null check (kind in ('state', 'transition')),
    name text not null,
    primary key (kind, name)
);

create table if not exists ext_runner.attempts (
    mold text not null,
    attempt_id text not null,
    command jsonb not null check (jsonb_typeof(command) = 'array'),
    ttl_seconds integer not null check (ttl_seconds >= 5),
    status text not null check (status in ('active', 'finishing', 'completed')),
    lease_try integer not null check (lease_try > 0),
    owner_id uuid not null,
    lease_token uuid,
    claimed_revision bigint,
    active_until timestamptz not null,
    outcome text check (outcome in ('review', 'failed')),
    exit_code integer,
    trace text,
    started_at timestamptz not null default clock_timestamp(),
    updated_at timestamptz not null default clock_timestamp(),
    completed_at timestamptz,
    primary key (mold, attempt_id),
    check (
        (status = 'active')
        or (
            lease_token is not null
            and claimed_revision is not null
            and outcome is not null
            and exit_code is not null
            and trace is not null
        )
    )
);

commit;
