//! DBA-applied recipes for extension-owned schemas. Extensions use only
//! `api_v1` and their own schema at runtime; these renderers establish that
//! boundary without teaching the core CLI about individual extensions.

use crate::error::{Result, StoreError};
use crate::provision::EXTENSION_TIMEOUT;

/// Provision a schema owned by the shared extension role.
pub fn shared_extension_schema_sql(schema: &str) -> Result<String> {
    validate_schema(schema)?;
    Ok(schema_sql(schema))
}

/// Provision a schema and isolated LOGIN role for one extension.
///
/// Existing role passwords are deliberately left unchanged, matching core
/// role provisioning. Rotation remains an explicit operator action.
pub fn isolated_extension_schema_sql(schema: &str, role: &str, password: &str) -> Result<String> {
    validate_schema(schema)?;
    validate_isolated_role(schema, role)?;
    validate_password(password)?;

    let role_identifier = quoted_identifier(role);
    let role_literal = quoted_literal(role);
    let schema_literal = quoted_literal(schema);
    Ok(format!(
        r#"begin;
set local search_path = pg_catalog, public;
do $molds_extension_role$
begin
    if not exists (select from pg_catalog.pg_roles where rolname = {role_literal}) then
        execute pg_catalog.format(
            'create role %I login password %L',
            {role_literal},
            pg_catalog.convert_from(pg_catalog.decode('{password}', 'hex'), 'UTF8')
        );
    end if;
end
$molds_extension_role$;
alter role {role_identifier} login nosuperuser nocreatedb nocreaterole noinherit noreplication nobypassrls;
alter role {role_identifier} set search_path = pg_catalog, public;
alter role {role_identifier} set idle_in_transaction_session_timeout = '{EXTENSION_TIMEOUT}';
alter role {role_identifier} set statement_timeout = '{EXTENSION_TIMEOUT}';
revoke all on schema public from {role_identifier};
revoke all on all tables in schema public from {role_identifier};
revoke all on all sequences in schema public from {role_identifier};
grant usage on schema api_v1 to {role_identifier};
grant select on all tables in schema api_v1 to {role_identifier};
grant execute on function api_v1.emit(text, text, jsonb, text, text) to {role_identifier};
select molds_internal.provision_extension_schema({schema_literal}, {role_literal});
commit;
"#,
        password = hex(password),
    ))
}

/// Remove an extension schema. For an isolated installation, also remove its
/// API grants, default privileges, and LOGIN role.
pub fn extension_schema_uninstall_sql(schema: &str, isolated_role: Option<&str>) -> Result<String> {
    validate_schema(schema)?;
    let schema_identifier = quoted_identifier(schema);
    let mut sql = "begin;\nset local search_path = pg_catalog, public;\n".to_string();
    let expected_owner = if let Some(role) = isolated_role {
        validate_isolated_role(schema, role)?;
        let role_literal = quoted_literal(role);
        sql.push_str(&format!(
            "do $molds_extension_role_scope$
             declare
                 expected_prefix text :=
                     molds_internal.installation_role('ext') || '_';
             begin
                 if pg_catalog.left(
                        {role_literal},
                        pg_catalog.length(expected_prefix)
                    ) <> expected_prefix then
                     raise exception using
                         errcode = '22023',
                         message = 'isolated extension role is not scoped to this molds installation';
                 end if;
             end
             $molds_extension_role_scope$;\n"
        ));
        role_literal
    } else {
        "molds_internal.installation_role('ext')".to_string()
    };
    sql.push_str(&format!(
        "do $molds_extension_schema_owner$
         declare
             expected_owner text := {expected_owner};
         begin
             if exists (
                    select from pg_catalog.pg_namespace
                    where nspname = {schema_literal}
                )
                and not exists (
                    select 1
                      from pg_catalog.pg_namespace namespace
                      join pg_catalog.pg_roles owner
                        on owner.oid = namespace.nspowner
                     where namespace.nspname = {schema_literal}
                       and owner.rolname = expected_owner
                ) then
                 raise exception 'extension schema % has an unexpected owner',
                     {schema_literal};
             end if;
         end
         $molds_extension_schema_owner$;\n",
        schema_literal = quoted_literal(schema),
    ));
    if let Some(role) = isolated_role {
        let role_identifier = quoted_identifier(role);
        sql.push_str(&format!(
            "do $molds_extension_role_cleanup$
             begin
                 if exists (
                     select from pg_catalog.pg_roles
                     where rolname = {role_literal}
                 ) then
                     if pg_catalog.to_regnamespace({schema_literal}) is not null then
                         perform molds_internal.revoke_extension_defaults(
                             {schema_literal},
                             {role_literal}
                         );
                         execute pg_catalog.format(
                             'alter default privileges for role %I in schema %I \
                              grant execute on functions to public',
                             {role_literal},
                             {schema_literal}
                         );
                     end if;
                     execute pg_catalog.format(
                         'revoke all on schema api_v1 from %I',
                         {role_literal}
                     );
                     execute pg_catalog.format(
                         'revoke all on all tables in schema api_v1 from %I',
                         {role_literal}
                     );
                     execute pg_catalog.format(
                         'revoke all on function \
                          api_v1.emit(text, text, jsonb, text, text) from %I',
                         {role_literal}
                     );
                     execute pg_catalog.format(
                         'revoke connect on database %I from %I',
                         pg_catalog.current_database(),
                         {role_literal}
                     );
                 end if;
             end
             $molds_extension_role_cleanup$;\n\
             drop schema if exists {schema_identifier} cascade;\n\
             drop role if exists {role_identifier};\n",
            role_literal = quoted_literal(role),
            schema_literal = quoted_literal(schema),
        ));
    } else {
        sql.push_str(&format!(
            "drop schema if exists {schema_identifier} cascade;\n"
        ));
    }
    sql.push_str("commit;\n");
    Ok(sql)
}

fn schema_sql(schema: &str) -> String {
    let schema_literal = quoted_literal(schema);
    format!(
        "begin;\nset local search_path = pg_catalog, public;\n\
         select molds_internal.provision_extension_schema({schema_literal}, null);\n\
         commit;\n"
    )
}

fn validate_schema(schema: &str) -> Result<()> {
    validate_identifier("extension schema", schema)?;
    if !schema.starts_with("ext_") {
        return Err(StoreError::Invalid(
            "extension schema must start with ext_".to_string(),
        ));
    }
    Ok(())
}

fn validate_identifier(label: &str, value: &str) -> Result<()> {
    let mut characters = value.chars();
    let valid_first = characters
        .next()
        .is_some_and(|character| character.is_ascii_lowercase() || character == '_');
    if value.len() > 63
        || !valid_first
        || !characters.all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        })
    {
        return Err(StoreError::Invalid(format!(
            "{label} must be a lowercase PostgreSQL identifier of at most 63 bytes"
        )));
    }
    Ok(())
}

fn validate_isolated_role(schema: &str, role: &str) -> Result<()> {
    validate_identifier("extension role", role)?;
    let valid = role
        .strip_prefix("molds_")
        .and_then(|value| value.split_once('_'))
        .is_some_and(|(installation_id, suffix)| {
            installation_id.len() == 32
                && installation_id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                && suffix == schema
        });
    if !valid {
        return Err(StoreError::Invalid(
            "isolated extension role must use molds_<installation-id>_<extension-schema>"
                .to_string(),
        ));
    }
    Ok(())
}

fn validate_password(password: &str) -> Result<()> {
    if password.is_empty() || password.contains('\0') {
        return Err(StoreError::Invalid(
            "extension role password must be non-empty and contain no NUL byte".to_string(),
        ));
    }
    Ok(())
}

fn hex(value: &str) -> String {
    value
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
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
    fn recipes_reject_unsafe_names_and_passwords() {
        for schema in ["runner", "ext_bad-name", "EXT_runner", "ext_💥"] {
            assert!(shared_extension_schema_sql(schema).is_err());
        }
        assert!(isolated_extension_schema_sql("ext_ok", "bad-role", "secret").is_err());
        assert!(isolated_extension_schema_sql("ext_ok", "molds_ext_ok", "secret").is_err());
        assert!(extension_schema_uninstall_sql("ext_ok", Some("molds_ext_ok")).is_err());
        assert!(
            extension_schema_uninstall_sql(
                "ext_ok",
                Some("molds_019c017705e77cc29ab9bd39aad01cb4_ext_other"),
            )
            .is_err()
        );
        assert!(
            isolated_extension_schema_sql(
                "ext_ok",
                "molds_019c017705e77cc29ab9bd39aad01cb4_ext_ok",
                "",
            )
            .is_err()
        );
    }

    #[test]
    fn conformance_packages_ship_the_canonical_shared_role_bootstrap() {
        for (schema, bootstrap) in [
            (
                "ext_runner",
                include_str!("../../../conformance/packages/runner/bootstrap.sql"),
            ),
            (
                "ext_mirror",
                include_str!("../../../conformance/packages/mirror/bootstrap.sql"),
            ),
        ] {
            assert_eq!(bootstrap, shared_extension_schema_sql(schema).unwrap());
        }
    }
}
