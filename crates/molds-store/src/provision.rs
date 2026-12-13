//! PostgreSQL role provisioning for the four-authority model. The
//! admin connection owns the schema; this module creates
//! the app/ext/ro LOGIN roles and reconciles their exact grants.

use crate::error::{Result, StoreError};
use crate::schema::{assert_schema_current, installation_id, lock_init};
use hmac::{Hmac, Mac};
use molds_contract::installation_id::InstallationId;
use molds_contract::name;
use postgres::Client;
use sha2::Sha256;
use std::time::{Duration, SystemTime};

/// Default ceiling for extension statements and abandoned transactions.
/// `api_v1.emit()` reapplies it transaction-locally when callers relax it.
pub const EXTENSION_TIMEOUT: &str = "30s";

/// The passwords of the three managed roles (app, ext, ro) of one
/// installation.
#[derive(Clone)]
pub struct RolePasswords {
    pub app: String,
    pub ext: String,
    pub ro: String,
}

/// Derive the confined role passwords from the installation's app password.
/// The labels are frozen because changing them would invalidate live URLs.
pub fn derive_role_passwords(installation_id: &str, app_password: &str) -> Result<RolePasswords> {
    let installation_id = InstallationId::parse(installation_id)
        .map_err(|error| StoreError::Invalid(error.to_string()))?;
    validate_password("app", app_password)?;
    Ok(RolePasswords {
        app: app_password.to_string(),
        ext: derive_password(installation_id.as_str(), app_password, "ext"),
        ro: derive_password(installation_id.as_str(), app_password, "ro"),
    })
}

fn derive_password(installation_id: &str, app_password: &str, role: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(app_password.as_bytes())
        .expect("HMAC accepts keys of any size");
    mac.update(format!("molds/v1/role-password/{installation_id}/{role}").as_bytes());
    hex_bytes(&mac.finalize().into_bytes())
}

/// Render the role/grant statements used by provisioning. Passwords are
/// hex-encoded inside the DO block so arbitrary characters cannot change its
/// SQL structure.
fn role_provisioning_sql(installation_id: &str, passwords: &RolePasswords) -> Result<String> {
    role_sql(installation_id, passwords, false)
}

fn role_reset_sql(installation_id: &str, passwords: &RolePasswords) -> Result<String> {
    role_sql(installation_id, passwords, true)
}

fn role_sql(
    installation_id: &str,
    passwords: &RolePasswords,
    reset_existing: bool,
) -> Result<String> {
    let installation_id = InstallationId::parse(installation_id)
        .map_err(|error| StoreError::Invalid(error.to_string()))?;
    validate_password("app", &passwords.app)?;
    validate_password("ext", &passwords.ext)?;
    validate_password("ro", &passwords.ro)?;

    let app_name = name::role_name(installation_id.as_str(), "app");
    let ext_name = name::role_name(installation_id.as_str(), "ext");
    let ro_name = name::role_name(installation_id.as_str(), "ro");
    let app = quoted_identifier(&app_name);
    let ext = quoted_identifier(&ext_name);
    let ro = quoted_identifier(&ro_name);
    let app_literal = quoted_literal(&app_name);
    let ext_literal = quoted_literal(&ext_name);
    let ro_literal = quoted_literal(&ro_name);

    Ok(format!(
        r#"do $molds_roles$
declare
    app_password text := pg_catalog.convert_from(pg_catalog.decode('{app_password}', 'hex'), 'UTF8');
    ext_password text := pg_catalog.convert_from(pg_catalog.decode('{ext_password}', 'hex'), 'UTF8');
    ro_password text := pg_catalog.convert_from(pg_catalog.decode('{ro_password}', 'hex'), 'UTF8');
    membership record;
    role_setting record;
    extension_schema record;
    database_name text := pg_catalog.current_database();
    administrator text := current_user;
begin
    if {reset_existing} and exists (select from pg_catalog.pg_roles where rolname = {app_literal}) then
        execute pg_catalog.format('alter role %I password %L', {app_literal}, app_password);
    elsif not exists (select from pg_catalog.pg_roles where rolname = {app_literal}) then
        execute pg_catalog.format('create role %I login password %L', {app_literal}, app_password);
    end if;
    -- A role can always change its own password and the confined passwords
    -- are derived from the app password, so every run restores them.
    if exists (select from pg_catalog.pg_roles where rolname = {ext_literal}) then
        execute pg_catalog.format('alter role %I password %L', {ext_literal}, ext_password);
    else
        execute pg_catalog.format('create role %I login password %L', {ext_literal}, ext_password);
    end if;
    if exists (select from pg_catalog.pg_roles where rolname = {ro_literal}) then
        execute pg_catalog.format('alter role %I password %L', {ro_literal}, ro_password);
    else
        execute pg_catalog.format('create role %I login password %L', {ro_literal}, ro_password);
    end if;
    -- A role can also change its own session defaults, for every database or
    -- for one. Discard them all; the managed defaults are reapplied below.
    for role_setting in
        select role.rolname, database.datname
          from pg_catalog.pg_db_role_setting stored
          join pg_catalog.pg_roles role on role.oid = stored.setrole
          left join pg_catalog.pg_database database on database.oid = stored.setdatabase
         where role.rolname in ({app_literal}, {ext_literal}, {ro_literal})
    loop
        if role_setting.datname is null then
            execute pg_catalog.format('alter role %I reset all', role_setting.rolname);
        else
            execute pg_catalog.format(
                'alter role %I in database %I reset all',
                role_setting.rolname, role_setting.datname
            );
        end if;
    end loop;
    for extension_schema in
        select namespace.nspname
          from pg_catalog.pg_namespace namespace
          join pg_catalog.pg_roles owner on owner.oid = namespace.nspowner
         where owner.rolname = {ext_literal}
           and namespace.nspname like 'ext\_%' escape '\'
    loop
        perform molds_internal.provision_extension_schema(
            extension_schema.nspname,
            null
        );
    end loop;
    for membership in
        select granted.rolname as granted_role, member.rolname as member_role
          from pg_catalog.pg_auth_members auth
          join pg_catalog.pg_roles granted on granted.oid = auth.roleid
          join pg_catalog.pg_roles member on member.oid = auth.member
         where member.rolname in ({app_literal}, {ext_literal}, {ro_literal})
            or granted.rolname in ({app_literal}, {ext_literal}, {ro_literal})
    loop
        execute pg_catalog.format(
            'revoke %I from %I', membership.granted_role, membership.member_role
        );
    end loop;
    execute pg_catalog.format('revoke connect on database %I from public', database_name);
    execute pg_catalog.format(
        'grant connect on database %I to %I, %I, %I, %I',
        database_name, administrator, {app_literal}, {ext_literal}, {ro_literal}
    );
end
$molds_roles$;

alter role {app} login nosuperuser nocreatedb nocreaterole noinherit noreplication nobypassrls;
alter role {ext} login nosuperuser nocreatedb nocreaterole noinherit noreplication nobypassrls;
alter role {ro} login nosuperuser nocreatedb nocreaterole noinherit noreplication nobypassrls;
alter role {app} set search_path = pg_catalog, public;
alter role {ext} set search_path = pg_catalog, public;
alter role {ro} set search_path = pg_catalog, public;
alter role {ext} set idle_in_transaction_session_timeout = '{timeout}';
alter role {ext} set statement_timeout = '{timeout}';
alter role {ro} set default_transaction_read_only = on;

revoke all on schema public from public;
revoke all on schema public from {app}, {ext}, {ro};
revoke all on all tables in schema public from public;
revoke all on all sequences in schema public from public;
revoke all on all tables in schema public from {app}, {ext}, {ro};
revoke all on all sequences in schema public from {app}, {ext}, {ro};

grant usage on schema public to {app};
grant select, insert, update on public.projects to {app};
grant usage on sequence public.projects_id_seq to {app};
grant select, insert, update, delete on public.types, public.states, public.transitions,
    public.edge_rules to {app};
grant select, insert, update on public.molds to {app};
grant select, insert on public.documents, public.blocks, public.events,
    public.idempotency_keys, public.lease_tokens to {app};
grant select on public.document_contents to {app};
grant select, insert, delete on public.edges to {app};
grant select, insert, update, delete on public.leases to {app};

revoke all on schema api_v1 from {app}, {ext}, {ro};
revoke all on all tables in schema api_v1 from {app}, {ext}, {ro};
revoke all on function api_v1.emit(text, text, jsonb, text, text)
    from public, {app}, {ext}, {ro};
grant usage on schema api_v1 to {app};
grant select on api_v1.schema to {app};
grant usage on schema api_v1 to {ext}, {ro};
grant select on all tables in schema api_v1 to {ext}, {ro};
grant execute on function api_v1.emit(text, text, jsonb, text, text) to {ext};
grant {ro} to {app};

revoke all on schema molds_internal from public, {app}, {ext}, {ro};
revoke all on all functions in schema molds_internal from public, {app}, {ext}, {ro};
"#,
        app_password = hex(&passwords.app),
        ext_password = hex(&passwords.ext),
        ro_password = hex(&passwords.ro),
        reset_existing = reset_existing,
        timeout = EXTENSION_TIMEOUT,
    ))
}

/// Names of up to five relations in this database that no molds
/// installation creates. Role provisioning revokes PUBLIC privileges on the
/// database and on `public`, so anything found here would lose access.
/// Re-running `init` against a molds database returns nothing: every object
/// molds itself creates is excluded, including extension schemas.
pub fn foreign_relations(client: &mut Client) -> Result<Vec<String>> {
    const MOLDS_PUBLIC_RELATIONS: [&str; 15] = [
        "blocks",
        "document_contents",
        "documents",
        "edge_rules",
        "edges",
        "events",
        "idempotency_keys",
        "lease_tokens",
        "leases",
        "molds",
        "molds_installation",
        "projects",
        "states",
        "transitions",
        "types",
    ];
    let names = client
        .query(
            "select namespace.nspname || '.' || relation.relname
               from pg_catalog.pg_class relation
               join pg_catalog.pg_namespace namespace
                 on namespace.oid = relation.relnamespace
              where relation.relkind in ('r', 'p', 'v', 'm', 'f')
                and namespace.nspname not in (
                    'pg_catalog', 'information_schema', 'api_v1', 'molds_internal'
                )
                and namespace.nspname not like 'pg\\_toast%' escape '\\'
                and namespace.nspname not like 'pg\\_temp%' escape '\\'
                and namespace.nspname not like 'ext\\_%' escape '\\'
                and not (
                    namespace.nspname = 'public' and relation.relname = any($1)
                )
              order by 1
              limit 5",
            &[&MOLDS_PUBLIC_RELATIONS.as_slice()],
        )?
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect();
    Ok(names)
}

/// Create missing roles and reconcile grants, session defaults, and the
/// derived ext and read-only passwords under the init lock.
/// An existing app password is intentionally untouched.
pub fn provision_roles(client: &mut Client, passwords: &RolePasswords) -> Result<()> {
    provision_roles_with_mode(client, passwords, ProvisionMode::Reconcile)
}

/// Create roles only when none exist. Used by initialization that generated a
/// new app password, so a concurrent initializer can never disclose a losing
/// credential as though it were live.
pub fn provision_roles_once(client: &mut Client, passwords: &RolePasswords) -> Result<()> {
    provision_roles_with_mode(client, passwords, ProvisionMode::CreateOnly)
}

/// Create missing roles, replace all three passwords, and reconcile grants and
/// session defaults in one transaction under the init lock. Then end
/// the sessions the managed roles hold on this database: PostgreSQL checks a
/// password only at login, so a session opened with the old credential would
/// otherwise keep its authority for as long as it stays connected. This
/// takes the server's `authentication_timeout` plus 5 s.
///
/// It is not a fence. PostgreSQL offers none for a login that has passed
/// authentication and not yet appeared among the sessions, so one delayed
/// there past the wait keeps the old credential's authority. A caller that
/// believes the credential is compromised must block the network path until
/// this returns.
///
/// Connect with the new passwords only after this returns: a session that
/// began before the reset finished is ended whichever password it used.
pub fn reset_roles(client: &mut Client, passwords: &RolePasswords) -> Result<()> {
    provision_roles_with_mode(client, passwords, ProvisionMode::Reset)
}

#[derive(Clone, Copy)]
enum ProvisionMode {
    Reconcile,
    CreateOnly,
    Reset,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManagedRoleState {
    None,
    Partial,
    Complete,
}

fn provision_roles_with_mode(
    client: &mut Client,
    passwords: &RolePasswords,
    mode: ProvisionMode,
) -> Result<()> {
    let mut txn = client.transaction()?;
    txn.batch_execute("set local search_path = pg_catalog, public")?;
    // The role-state check below and the role creation after it must not
    // interleave with another `init`.
    lock_init(&mut txn)?;
    assert_schema_current(&mut txn)?;
    let installation_id = installation_id(&mut txn)?;
    match (
        mode,
        managed_role_state(&mut txn, installation_id.as_str())?,
    ) {
        (ProvisionMode::CreateOnly, ManagedRoleState::Complete) => {
            return Err(StoreError::RolesAlreadyProvisioned);
        }
        (ProvisionMode::CreateOnly | ProvisionMode::Reconcile, ManagedRoleState::Partial) => {
            return Err(StoreError::RolesPartiallyProvisioned);
        }
        _ => {}
    }
    let sql = match mode {
        ProvisionMode::Reset => role_reset_sql(installation_id.as_str(), passwords)?,
        ProvisionMode::CreateOnly | ProvisionMode::Reconcile => {
            role_provisioning_sql(installation_id.as_str(), passwords)?
        }
    };
    txn.batch_execute(&sql)?;
    txn.commit()?;
    if let ProvisionMode::Reset = mode {
        end_old_sessions(client, installation_id.as_str())?;
    }
    Ok(())
}

/// How long past the server's `authentication_timeout` a login may take to
/// appear among the sessions.
const LATE_LOGIN_MARGIN: Duration = Duration::from_secs(5);

/// End the sessions the managed roles opened on this database with the
/// passwords a reset just replaced, as far as PostgreSQL shows them. Called
/// after the reset commits, so a session that reconnects at once meets the
/// new password.
fn end_old_sessions(client: &mut Client, installation_id: &str) -> Result<()> {
    let roles = ["app", "ext", "ro"].map(|role| name::role_name(installation_id, role));
    // Each call waits for its backend to exit, so no statement of the old
    // credential is still running afterwards.
    const END: &str = "select pg_catalog.count(*) filter (
                               where not pg_catalog.pg_terminate_backend(pid, 5000))
                         from pg_catalog.pg_stat_activity
                        where datname = pg_catalog.current_database()
                          and usename = any($1)
                          and pid <> pg_catalog.pg_backend_pid()
                          and backend_start < $2";
    let window = client.query_one(
        "select pg_catalog.clock_timestamp(),
                setting::pg_catalog.int8
           from pg_catalog.pg_settings where name = 'authentication_timeout'",
        &[],
    )?;
    let replaced_at: SystemTime = window.get(0);
    let authentication_timeout = Duration::from_secs(window.get::<_, i64>(1) as u64);
    let mut surviving: i64 = client
        .query_one(END, &[&roles.as_slice(), &replaced_at])?
        .get(0);
    // A login that was already exchanging authentication messages when the
    // passwords changed is checked against the old one, and is not listed
    // among the sessions until its startup completes. The server gives the
    // exchange at most `authentication_timeout`, so wait that out and end
    // what has appeared. This catches a login in progress under normal
    // conditions only: the rest of its startup has no bound, and one still
    // not listed after the margin is missed.
    //
    // The cutoff is this connection's clock just after the commit, not a
    // record of which password a session used. It spares sessions started
    // after the reset's first pass and nothing else.
    std::thread::sleep(authentication_timeout + LATE_LOGIN_MARGIN);
    surviving += client
        .query_one(END, &[&roles.as_slice(), &replaced_at])?
        .get::<_, i64>(0);
    if surviving > 0 {
        return Err(StoreError::Environment(format!(
            "the passwords were replaced, but {surviving} session(s) of the old credential \
             have not ended; run the reset again"
        )));
    }
    Ok(())
}

fn managed_role_state(
    client: &mut impl postgres::GenericClient,
    installation_id: &str,
) -> Result<ManagedRoleState> {
    let roles = ["app", "ext", "ro"].map(|role| name::role_name(installation_id, role));
    let count: i64 = client
        .query_one(
            "select pg_catalog.count(*) from pg_catalog.pg_roles where rolname = any($1)",
            &[&roles.as_slice()],
        )?
        .get(0);
    Ok(match count {
        0 => ManagedRoleState::None,
        3 => ManagedRoleState::Complete,
        _ => ManagedRoleState::Partial,
    })
}

fn validate_password(role: &str, password: &str) -> Result<()> {
    if password.is_empty() || password.contains('\0') {
        return Err(StoreError::Invalid(format!(
            "{role} role password must be non-empty and contain no NUL byte"
        )));
    }
    Ok(())
}

fn hex(value: &str) -> String {
    hex_bytes(value.as_bytes())
}

fn hex_bytes(value: &[u8]) -> String {
    value.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn quoted_identifier(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

fn quoted_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_derives_names_and_hex_encodes_the_live_passwords() {
        let passwords = RolePasswords {
            app: "app'$$password".to_string(),
            ext: "ext password".to_string(),
            ro: "ro-password".to_string(),
        };
        let installation_id = "019c017705e77cc29ab9bd39aad01cb4";
        let sql = role_provisioning_sql(installation_id, &passwords).unwrap();
        assert!(sql.contains("\"molds_019c017705e77cc29ab9bd39aad01cb4_app\""));
        assert!(sql.contains("\"molds_019c017705e77cc29ab9bd39aad01cb4_ext\""));
        assert!(sql.contains("\"molds_019c017705e77cc29ab9bd39aad01cb4_ro\""));
        // Hex encoding keeps arbitrary characters from changing the SQL
        // structure. It is not redaction: the passwords are recoverable.
        assert!(!sql.contains(&passwords.app));
        assert!(!sql.contains(&passwords.ext));
        assert!(!sql.contains(&passwords.ro));
        assert!(sql.contains(&hex(&passwords.app)));
        assert!(sql.contains(&hex(&passwords.ext)));
        assert!(sql.contains(&hex(&passwords.ro)));
    }

    #[test]
    fn empty_or_nul_passwords_are_refused() {
        for invalid in ["", "bad\0password"] {
            let passwords = RolePasswords {
                app: invalid.to_string(),
                ext: "valid".to_string(),
                ro: "valid".to_string(),
            };
            assert!(matches!(
                role_provisioning_sql("019c017705e77cc29ab9bd39aad01cb4", &passwords),
                Err(StoreError::Invalid(_))
            ));
        }
    }

    #[test]
    fn derived_passwords_have_frozen_test_vectors() {
        let passwords = derive_role_passwords(
            "019c017705e77cc29ab9bd39aad01cb4",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        assert_eq!(
            passwords.app,
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
        assert_eq!(
            passwords.ext,
            "b32dfb28ce0643a38cf7b85df18bea722406be9bff16fd106bf487b82a2bb1fb"
        );
        assert_eq!(
            passwords.ro,
            "dc30ea5305dd90a2d06a2be7f4b96073fcf7ec30c251c60b28c1bc90e0c04d48"
        );
    }
}
