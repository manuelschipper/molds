begin;
create table if not exists ext_webhook.installation (
    singleton boolean primary key default true check (singleton),
    version text not null,
    project text,
    installed_at timestamptz not null default clock_timestamp()
);

create table if not exists ext_webhook.cursor (
    singleton boolean primary key default true check (singleton),
    cursor text not null,
    updated_at timestamptz not null default clock_timestamp()
);

create table if not exists ext_webhook.deliveries (
    cursor text primary key,
    source_event jsonb not null,
    response_code integer not null,
    delivered_at timestamptz not null default clock_timestamp()
);

create table if not exists ext_webhook.pending_reset (
    singleton boolean primary key default true check (singleton),
    start_cursor text not null,
    resume_cursor text not null,
    detected_at timestamptz not null default clock_timestamp()
);

commit;
