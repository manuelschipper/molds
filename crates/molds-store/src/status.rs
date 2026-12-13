//! Read-only operational facts used by `molds status`.

use crate::connection::canonical_local_settings;
use crate::error::Result;
use crate::schema::{
    LOCK_WAIT_TIMEOUT_MS, PROJECT_LOCK_CLASS, check_recorded_digest, recorded_schema,
};
use crate::store::profiles::{PROFILE_COLUMNS, profile_from_row};
use molds_contract::name;
use molds_contract::results::{ProjectProfile, StatusCompatibility};
use postgres::Client;
use postgres::types::Type;
use std::time::Duration;

const STATUS_TIMEOUT_MS: u64 = 5_000;

/// What one `status` probe read over the default connection: schema
/// compatibility, installation, login, and the selected project's profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusProbe {
    pub compatibility: StatusCompatibility,
    pub installation_id: Option<String>,
    pub session_principal: String,
    pub project_exists: Option<bool>,
    /// Whether the selected project exists and is archived.
    pub project_archived: bool,
    pub profile: Option<ProjectProfile>,
}

/// A managed role whose grants `status` probes on its own connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusManagedRole {
    App,
    Ext,
    ReadOnly,
}

/// What one managed role's `status` probe read: the installation and login it
/// reached, and whether its grants are the ones provisioning gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedRoleStatusProbe {
    pub installation_id: String,
    pub session_principal: String,
    pub grants_valid: bool,
}

/// Connect for a `status` probe, giving up after the status timeout.
pub fn connect_status(url: &str) -> Result<Client> {
    crate::connection::connect_within(&url.parse()?, Duration::from_millis(STATUS_TIMEOUT_MS))
}

/// Read the `status` facts over `client` in one read-only transaction
/// bounded by the status timeout; `project` adds that project's facts.
pub fn probe_status(client: &mut Client, project: Option<&str>) -> Result<StatusProbe> {
    let mut txn = client.transaction()?;
    txn.batch_execute(&format!(
        "set transaction isolation level read committed, read only;
         {};
         set local statement_timeout = '{STATUS_TIMEOUT_MS}ms'",
        canonical_local_settings()
    ))?;
    let session_principal: String = txn.query_typed_one("select session_user", &[])?.get(0);
    let Some(schema) = recorded_schema(&mut txn)? else {
        txn.commit()?;
        return Ok(StatusProbe {
            compatibility: StatusCompatibility::Missing,
            installation_id: None,
            session_principal,
            project_exists: None,
            project_archived: false,
            profile: None,
        });
    };
    let compatibility = match check_recorded_digest(schema.digest.as_deref()) {
        Ok(()) => StatusCompatibility::Compatible,
        Err(_) => StatusCompatibility::Incompatible,
    };
    let (project_exists, project_archived, profile) = match project {
        // The digest matched, so api_v1.projects has exactly this shape.
        Some(project) if compatibility == StatusCompatibility::Compatible => {
            let row = txn.query_typed_opt(
                &format!(
                    "select archived_at is not null, {PROFILE_COLUMNS}
                     from api_v1.projects where project = $1"
                ),
                &[(&project, Type::TEXT)],
            )?;
            let profile = row
                .as_ref()
                .map(|row| profile_from_row(row, 1))
                .transpose()?;
            (
                Some(row.is_some()),
                row.as_ref().is_some_and(|row| row.get(0)),
                profile,
            )
        }
        _ => (None, false, None),
    };
    txn.commit()?;
    Ok(StatusProbe {
        compatibility,
        installation_id: schema.installation_id,
        session_principal,
        project_exists,
        project_archived,
        profile,
    })
}

/// Probe grants on the caller's existing authenticated connection.
pub fn probe_connected_managed_role(
    client: &mut Client,
    role: StatusManagedRole,
) -> Result<ManagedRoleStatusProbe> {
    let mut txn = client.transaction()?;
    txn.batch_execute(&format!(
        "set transaction isolation level read committed, read only;
         {};
         set local statement_timeout = '{STATUS_TIMEOUT_MS}ms'",
        canonical_local_settings()
    ))?;
    let installation_id = crate::schema::installation_id(&mut txn)?;
    let session_principal: String = txn.query_typed_one("select session_user", &[])?.get(0);
    let attributes_valid: bool = txn
        .query_typed_one(
            "select rolcanlogin
                    and not rolsuper
                    and not rolcreatedb
                    and not rolcreaterole
                    and not rolinherit
                    and not rolreplication
                    and not rolbypassrls
               from pg_catalog.pg_roles
              where rolname = session_user",
            &[],
        )?
        .get(0);
    let grants_valid = attributes_valid
        && match role {
            StatusManagedRole::App => app_grants_valid(&mut txn, installation_id.as_str())?,
            StatusManagedRole::Ext => ext_grants_valid(&mut txn)?,
            StatusManagedRole::ReadOnly => read_only_grants_valid(&mut txn)?,
        };
    txn.commit()?;
    Ok(ManagedRoleStatusProbe {
        installation_id: installation_id.to_string(),
        session_principal,
        grants_valid,
    })
}

/// Whether another session of this connection's role has held a project
/// write lock, shared or exclusive, for longer than operations wait for it.
/// Either mode blocks writes: a shared holder blocks exclusive writers, and
/// later shared writers queue behind a waiting exclusive one. PostgreSQL
/// shows a session's timing only to its own role, so each managed role asks
/// for itself. This reads catalogs only and takes no lock.
///
/// The late commit latch (`EVENT_LOCK_CLASS`) is not checked: every write
/// path takes it after the project lock, so a session stuck on the latch
/// also holds the project lock, while a writer whose transaction is old only
/// because its hooks ran holds the latch for an instant before commit.
pub fn write_lock_held(client: &mut Client) -> Result<bool> {
    let mut txn = client.transaction()?;
    txn.batch_execute(&format!(
        "set transaction isolation level read committed, read only;
         {};
         set local statement_timeout = '{STATUS_TIMEOUT_MS}ms'",
        canonical_local_settings()
    ))?;
    // molds takes the project lock at the start of its write transaction, so
    // the transaction's start time stands for when the lock was granted. A
    // session-level lock outlives its transaction; the time the session last
    // went idle then bounds how long it has held the lock.
    let held: bool = txn
        .query_typed_one(
            "select exists (
                 select 1
                   from pg_catalog.pg_locks held
                   join pg_catalog.pg_stat_activity holder on holder.pid = held.pid
                  where held.locktype = 'advisory'
                    and held.granted
                    and held.database = (
                        select oid from pg_catalog.pg_database
                         where datname = pg_catalog.current_database()
                    )
                    and held.objsubid = 2
                    and held.classid = $1
                    and coalesce(holder.xact_start, holder.state_change)
                        < pg_catalog.clock_timestamp() - pg_catalog.make_interval(secs => $2)
             )",
            &[
                (&(PROJECT_LOCK_CLASS as u32), Type::OID),
                (&(LOCK_WAIT_TIMEOUT_MS as f64 / 1000.0), Type::FLOAT8),
            ],
        )?
        .get(0);
    txn.commit()?;
    Ok(held)
}

fn app_grants_valid(
    client: &mut impl postgres::GenericClient,
    installation_id: &str,
) -> Result<bool> {
    let ro = name::role_name(installation_id, "ro");
    Ok(client
        .query_one(
            "select
                 pg_catalog.has_database_privilege(current_user, current_database(), 'CONNECT')
             and pg_catalog.has_schema_privilege(current_user, 'public', 'USAGE')
             and not pg_catalog.has_schema_privilege(current_user, 'public', 'CREATE')
             and pg_catalog.has_table_privilege(current_user, 'public.projects', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.projects', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.projects', 'UPDATE')
             and pg_catalog.has_sequence_privilege(current_user, 'public.projects_id_seq', 'USAGE')
             and pg_catalog.has_table_privilege(current_user, 'public.types', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.types', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.types', 'UPDATE')
             and pg_catalog.has_table_privilege(current_user, 'public.types', 'DELETE')
             and pg_catalog.has_table_privilege(current_user, 'public.states', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.states', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.states', 'UPDATE')
             and pg_catalog.has_table_privilege(current_user, 'public.states', 'DELETE')
             and pg_catalog.has_table_privilege(current_user, 'public.transitions', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.transitions', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.transitions', 'UPDATE')
             and pg_catalog.has_table_privilege(current_user, 'public.transitions', 'DELETE')
             and pg_catalog.has_table_privilege(current_user, 'public.edge_rules', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.edge_rules', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.edge_rules', 'UPDATE')
             and pg_catalog.has_table_privilege(current_user, 'public.edge_rules', 'DELETE')
             and pg_catalog.has_table_privilege(current_user, 'public.molds', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.molds', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.molds', 'UPDATE')
             and pg_catalog.has_table_privilege(current_user, 'public.documents', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.documents', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.blocks', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.blocks', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.document_contents', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.events', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.events', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.idempotency_keys', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.idempotency_keys', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.lease_tokens', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.lease_tokens', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.edges', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.edges', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.edges', 'DELETE')
             and pg_catalog.has_table_privilege(current_user, 'public.leases', 'SELECT')
             and pg_catalog.has_table_privilege(current_user, 'public.leases', 'INSERT')
             and pg_catalog.has_table_privilege(current_user, 'public.leases', 'UPDATE')
             and pg_catalog.has_table_privilege(current_user, 'public.leases', 'DELETE')
             and pg_catalog.has_schema_privilege(current_user, 'api_v1', 'USAGE')
             and pg_catalog.has_table_privilege(current_user, 'api_v1.schema', 'SELECT')
             and not pg_catalog.has_function_privilege(
                 current_user, 'api_v1.emit(text,text,jsonb,text,text)', 'EXECUTE'
             )
             and pg_catalog.pg_has_role(current_user, $1, 'MEMBER')",
            &[&ro],
        )?
        .get(0))
}

fn ext_grants_valid(client: &mut impl postgres::GenericClient) -> Result<bool> {
    api_grants_valid(client, true)
}

fn read_only_grants_valid(client: &mut impl postgres::GenericClient) -> Result<bool> {
    api_grants_valid(client, false)
}

fn api_grants_valid(client: &mut impl postgres::GenericClient, emit: bool) -> Result<bool> {
    Ok(client
        .query_one(
            "select
                 pg_catalog.has_database_privilege(current_user, current_database(), 'CONNECT')
             and pg_catalog.has_schema_privilege(current_user, 'api_v1', 'USAGE')
             and not pg_catalog.has_schema_privilege(current_user, 'public', 'USAGE')
             and not exists (
                 select 1
                   from pg_catalog.pg_class relation
                   join pg_catalog.pg_namespace namespace
                     on namespace.oid = relation.relnamespace
                  where namespace.nspname = 'api_v1'
                    and relation.relkind in ('r', 'p', 'v', 'm', 'f')
                    and not pg_catalog.has_table_privilege(
                        current_user, relation.oid, 'SELECT'
                    )
             )
             and pg_catalog.has_function_privilege(
                 current_user, 'api_v1.emit(text,text,jsonb,text,text)', 'EXECUTE'
             ) = $1",
            &[&emit],
        )?
        .get(0))
}
