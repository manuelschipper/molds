use crate::app::{Execution, render_result};
use crate::args::InitArgs;
use crate::cli_error::CliError;
use crate::config::{Authority, ConfigError, ConfigPaths, ManagedRole, RuntimeConfig};
use crate::local_postgres::LocalPostgres;
use crate::owner_only_permissions::set_owner_only_dir;
use molds_contract::exit::Exit;
use molds_contract::name;
use molds_contract::results::InitResult;
use molds_contract::sha256::Sha256Digest;
use molds_store::{
    Store, connect_postgres, foreign_relations, provision_roles, provision_roles_once, reset_roles,
};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

/// Best-effort interactive progress lines written directly to stderr during
/// `molds init`. Suppressed when `--json` is set or stderr is not a terminal.
struct InitProgress<W> {
    writer: Option<W>,
}

impl InitProgress<io::Stderr> {
    fn for_stderr(json: bool) -> Self {
        Self::new(json, io::stderr().is_terminal(), io::stderr())
    }
}

impl<W: Write> InitProgress<W> {
    fn new(json: bool, stderr_is_terminal: bool, writer: W) -> Self {
        Self {
            writer: (!json && stderr_is_terminal).then_some(writer),
        }
    }

    fn report(&mut self, line: &str) {
        if let Some(writer) = &mut self.writer {
            let _ = writeln!(writer, "{line}");
            let _ = writer.flush();
        }
    }
}

enum SchemaAction {
    AlreadyCurrent,
    Install,
    Upgrade,
}

pub fn run(args: InitArgs, paths: ConfigPaths, json: bool) -> Result<Execution, CliError> {
    let mut progress = InitProgress::for_stderr(json);
    // Local preparation reports its own failures; only a Db error from an
    // explicit MOLDS_ADMIN_URL reaches the onboarding hint here.
    let prepared = RuntimeConfig::prepare_init(paths, args.reset_credentials, &mut |line| {
        progress.report(line);
    })
    .map_err(|error| init_config_error(error, false))?;
    let local = prepared.local;

    let mut admin =
        connect_postgres(&prepared.admin_url).map_err(|error| init_store_error(error, local))?;
    let hosted_principal = if !local {
        let principal = admin.query_one(
            "select current_setting('is_superuser') = 'on', session_user",
            &[],
        )?;
        if !principal.get::<_, bool>(0) {
            return Err(CliError::environment(
                "MOLDS_ADMIN_URL must connect as a PostgreSQL superuser because `molds init` \
                 uses ALTER ROLE ... NOSUPERUSER to enforce the managed roles' privileges. \
                 See `molds docs setup`.",
            ));
        }
        Some(principal.get(1))
    } else {
        None
    };
    let mut upgrade_backup = None;
    let schema_action = match molds_store::schema::assert_schema_current(&mut admin) {
        Ok(()) => SchemaAction::AlreadyCurrent,
        Err(molds_store::error::StoreError::SchemaMissing) => SchemaAction::Install,
        Err(molds_store::error::StoreError::SchemaUpgradeRequired { digest }) => {
            let installation_id = molds_store::schema::installation_id(&mut admin)?;
            assert_admin_principal(&mut admin, installation_id.as_str(), hosted_principal)
                .map_err(|error| init_config_error(error, local))?;
            // Validate the credentials needed for grant reconciliation before
            // committing an upgrade that makes the old binary unusable.
            if !args.reset_credentials {
                let app_role = name::role_name(installation_id.as_str(), ManagedRole::App.key());
                if let Some((app_url, _)) = prepared
                    .adopted_credentials(installation_id.as_str())
                    .map_err(|error| init_config_error(error, local))?
                {
                    let app_role_exists: bool = admin
                        .query_one(
                            "select exists (select from pg_catalog.pg_roles where rolname = $1)",
                            &[&app_role],
                        )?
                        .get(0);
                    // A restore can retain the app URL without its roles.
                    if app_role_exists {
                        app_url_reaches(&app_url, &mut admin, &app_role).map_err(|error| {
                            CliError::environment(format!(
                                "schema upgrade requires this installation's live MOLDS_DATABASE_URL: \
                                 {error}; supply the retained app URL, or run \
                                 `molds init --reset-credentials` to replace it"
                            ))
                        })?;
                    }
                } else {
                    let roles = [ManagedRole::App, ManagedRole::Ext, ManagedRole::ReadOnly]
                        .map(|role| name::role_name(installation_id.as_str(), role.key()));
                    let roles_exist: bool = admin
                        .query_one(
                            "select exists (select from pg_catalog.pg_roles where rolname = any($1))",
                            &[&roles.as_slice()],
                        )?
                        .get(0);
                    if roles_exist {
                        return Err(molds_store::error::StoreError::RolesAlreadyProvisioned.into());
                    }
                }
            }
            if local {
                upgrade_backup = Some(plan_upgrade_backup(&mut admin, &prepared.paths, &digest)?);
            }
            SchemaAction::Upgrade
        }
        // An unknown schema may hold objects this binary does not know.
        // Diagnose incompatibility before checking for a shared database.
        Err(error) => return Err(init_schema_error(error)),
    };

    // Provisioning revokes PUBLIC privileges on the whole database, so an
    // unrelated application sharing it would lose access without warning.
    if !args.allow_shared_database {
        let foreign = foreign_relations(&mut admin)?;
        if !foreign.is_empty() {
            return Err(CliError::invalid(format!(
                "database already holds objects molds does not own, such as {}; role \
                 provisioning revokes PUBLIC connect and schema privileges database-wide and \
                 would break them; use a dedicated database, or pass --allow-shared-database \
                 to accept that",
                foreign.join(", ")
            )));
        }
    }
    drop(admin);

    // The old binary can open this copy; the upgraded database it cannot.
    // The copy stops the server, so it runs with no connection open.
    if let Some(backup) = &upgrade_backup {
        progress.report("Backing up local database before schema upgrade...");
        backup_before_upgrade(&prepared.paths, backup)?;
    }

    // Installing the schema and roles records no revision or event, so init
    // needs no actor.
    let mut store =
        Store::connect(&prepared.admin_url, "").map_err(|error| init_store_error(error, local))?;
    if let Err(error) = store.schema_install() {
        return Err(init_schema_error(error));
    }
    match schema_action {
        SchemaAction::Install => progress.report("Schema installed"),
        SchemaAction::Upgrade => progress.report("Schema upgraded"),
        SchemaAction::AlreadyCurrent => {}
    }
    let installation_id = store.installation_id()?;

    let generated = args.reset_credentials || prepared.database_url.is_none();
    let (database_url, passwords) = if generated {
        let app_password = random_password()?;
        prepared
            .generated_credentials(installation_id.as_str(), &app_password)
            .map_err(|error| init_config_error(error, local))?
    } else {
        prepared
            .adopted_credentials(installation_id.as_str())
            .map_err(|error| match error {
                // After a restore the local database can belong to another
                // installation than the one the saved URL was made for.
                crate::config::ConfigError::AuthorityPrincipalMismatch { .. } if local => {
                    CliError::environment(format!(
                        "{error}; {} holds the app URL of another installation, as after \
                         restoring a different installation's backup; remove it and rerun \
                         `molds init`",
                        prepared
                            .paths
                            .config_dir
                            .join(name::DATABASE_URL_FILE)
                            .display()
                    ))
                }
                error => init_config_error(error, local),
            })?
            .expect("database URL checked above")
    };
    let config = prepared
        .runtime_config(&database_url, installation_id.as_str())
        .map_err(|error| init_config_error(error, local))?;
    let mut admin =
        connect_postgres(&prepared.admin_url).map_err(|error| init_store_error(error, local))?;
    assert_admin_principal(&mut admin, installation_id.as_str(), None)
        .map_err(|error| init_config_error(error, local))?;
    let provisioned = if args.reset_credentials {
        reset_roles(&mut admin, &passwords)
    } else if generated {
        provision_roles_once(&mut admin, &passwords)
    } else {
        // Reconciling rewrites the ext and read-only passwords derived from
        // the supplied URL, so a URL that is not the live app credential
        // must be refused before it locks out holders of the real one.
        let app_role = name::role_name(installation_id.as_str(), ManagedRole::App.key());
        let app_role_exists: bool = admin
            .query_one(
                "select exists (select from pg_catalog.pg_roles where rolname = $1)",
                &[&app_role],
            )?
            .get(0);
        if app_role_exists {
            app_url_reaches(&database_url, &mut admin, &app_role).map_err(|error| {
                CliError::environment(format!(
                    "MOLDS_DATABASE_URL is not this installation's live app credential: \
                     {error}; supply the retained app URL, or run \
                     `molds init --reset-credentials` to replace it"
                ))
            })?;
        }
        provision_roles(&mut admin, &passwords)
    };
    if let Err(error) = provisioned {
        let uncertain = store_outcome_uncertain(&error);
        let credentials_work = assert_role_authorities(&config, installation_id.as_str()).is_ok();
        if !(credentials_work && uncertain) {
            if prepared.local
                && matches!(
                    error,
                    molds_store::error::StoreError::RolesAlreadyProvisioned
                )
            {
                return Err(CliError::environment(format!(
                    "the local PostgreSQL already has managed roles, but {} is missing; \
                     restore that file, or run `molds init --reset-credentials` to replace \
                     their credentials",
                    prepared
                        .paths
                        .config_dir
                        .join(name::DATABASE_URL_FILE)
                        .display()
                )));
            }
            return Err(init_provision_error(error));
        }
    }
    assert_role_authorities(&config, installation_id.as_str())
        .map_err(|error| init_config_error(error, local))?;

    // Local init always rewrites the file: a reconcile may have moved the
    // cluster to a free port, and the saved URL follows it.
    if local {
        crate::config::write_credential_file(&prepared.paths, &database_url)?;
        if generated {
            progress.report("Credentials saved");
        }
    }
    let result = InitResult {
        database_url: (generated && !local).then_some(database_url.clone()),
        backup: upgrade_backup
            .as_ref()
            .map(|backup| backup.archive.display().to_string()),
    };
    let human = if generated && local {
        format!(
            "Local PostgreSQL is ready; molds saved its MOLDS_DATABASE_URL to {}.\n\nNext: molds projects create work\n",
            prepared
                .paths
                .config_dir
                .join(name::DATABASE_URL_FILE)
                .display()
        )
    } else if generated {
        format!(
            "export MOLDS_DATABASE_URL='{}'\n\nNext: molds projects create work\n",
            shell_single_quote(&database_url)
        )
    } else {
        "ready\n".to_string()
    };
    let human = match &upgrade_backup {
        Some(backup) => format!(
            "Backed up the local PostgreSQL to {} before upgrading its schema.\n{human}",
            backup.archive.display()
        ),
        None => human,
    };
    let stdout = render_result(json, &result, human)?;
    Ok(Execution {
        stdout,
        stderr: String::new(),
        exit_code: Exit::Ok.code(),
    })
}

/// The backup local `init` writes before upgrading the schema from
/// `source_digest`.
struct UpgradeBackup {
    archive: PathBuf,
    created_at: String,
    source_digest: Sha256Digest,
}

/// `~/.molds/backups/<UTC time>-<source digest hex>.tar`, timed by the
/// database clock.
fn plan_upgrade_backup(
    admin: &mut postgres::Client,
    paths: &ConfigPaths,
    digest: &str,
) -> Result<UpgradeBackup, CliError> {
    let row = admin.query_one(
        "select pg_catalog.to_char(utc, 'YYYYMMDD\"T\"HH24MISS\"Z\"'),
                pg_catalog.to_char(utc, 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         from (select pg_catalog.now() at time zone 'UTC' as utc) as now",
        &[],
    )?;
    let time: String = row.get(0);
    let source_digest = Sha256Digest::parse(digest).map_err(CliError::environment)?;
    Ok(UpgradeBackup {
        archive: super::local::upgrade_backups_dir(paths)
            .join(format!("{time}-{}.tar", source_digest.hex())),
        created_at: row.get(1),
        source_digest,
    })
}

/// The cold copy `molds local backup` writes, into an owner-only directory,
/// then the receipt that lets `local backups prune` delete it.
fn backup_before_upgrade(paths: &ConfigPaths, backup: &UpgradeBackup) -> Result<(), CliError> {
    let archive = &backup.archive;
    let directory = archive.parent().expect("backup archives have a directory");
    fs::create_dir_all(directory)
        .and_then(|()| set_owner_only_dir(directory))
        .map_err(ConfigError::from)
        .and_then(|()| LocalPostgres::new(&paths.config_dir).backup(archive))
        .and_then(|_| {
            super::local::write_upgrade_backup_receipt(
                archive,
                backup.created_at.clone(),
                backup.source_digest.clone(),
            )
            .map_err(ConfigError::from)
        })
        .map_err(|error| {
            let error = CliError::from(error);
            error.with_message(format!(
                "backing up the local PostgreSQL to {} before upgrading its schema failed: \
                 {error}; nothing was upgraded",
                archive.display()
            ))
        })?;
    Ok(())
}

fn assert_admin_principal(
    client: &mut postgres::Client,
    installation_id: &str,
    principal: Option<String>,
) -> Result<(), crate::config::ConfigError> {
    let actual: String = match principal {
        Some(principal) => principal,
        None => client.query_one("select session_user", &[])?.get(0),
    };
    let managed = [ManagedRole::App, ManagedRole::Ext, ManagedRole::ReadOnly]
        .map(|role| name::role_name(installation_id, role.key()));
    if managed.contains(&actual) {
        return Err(crate::config::ConfigError::AuthorityPrincipalMismatch {
            authority: "admin",
            expected: "an administrator outside the managed app/ext/ro roles".to_string(),
            actual,
        });
    }
    Ok(())
}

/// Prove the app URL logs in as the app role on the administrator's database.
/// Nothing is read through the app role's grants, which reconciliation may be
/// about to restore.
fn app_url_reaches(
    app_url: &str,
    admin: &mut postgres::Client,
    app_role: &str,
) -> Result<(), String> {
    const TARGET: &str = "select session_user::pg_catalog.text,
                                 pg_catalog.current_database()::pg_catalog.text,
                                 pg_catalog.pg_postmaster_start_time()::pg_catalog.text";
    let mut app = connect_postgres(app_url)
        .map_err(|error| CliError::from(error).diagnostic_message().to_string())?;
    let reached = app
        .query_typed_one(TARGET, &[])
        .map_err(|error| error.to_string())?;
    let expected = admin
        .query_typed_one(TARGET, &[])
        .map_err(|error| error.to_string())?;
    let principal: String = reached.get(0);
    if principal != app_role {
        return Err(format!("it authenticates as {principal:?}"));
    }
    if (reached.get::<_, String>(1), reached.get::<_, String>(2))
        != (expected.get::<_, String>(1), expected.get::<_, String>(2))
    {
        return Err("it reaches a different database than MOLDS_ADMIN_URL".to_string());
    }
    Ok(())
}

fn random_password() -> Result<String, CliError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| {
        CliError::environment(format!("could not generate credentials: {error}"))
    })?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn shell_single_quote(value: &str) -> String {
    value.replace('\'', "'\"'\"'")
}

fn assert_role_authorities(
    config: &RuntimeConfig,
    installation_id: &str,
) -> Result<(), crate::config::ConfigError> {
    for authority in [Authority::App, Authority::Ext, Authority::ReadOnly] {
        config.assert_authority(authority, installation_id)?;
    }
    Ok(())
}

fn init_config_error(error: crate::config::ConfigError, local: bool) -> CliError {
    match error {
        crate::config::ConfigError::MissingAppUrl
        | crate::config::ConfigError::Db(_)
        | crate::config::ConfigError::Store(molds_store::error::StoreError::Db(_))
        | crate::config::ConfigError::Connect(molds_store::error::StoreError::Db(_)) => {
            CliError::environment(format!("{error}; {}", database_onboarding(local)))
        }
        error => error.into(),
    }
}

fn store_outcome_uncertain(error: &molds_store::error::StoreError) -> bool {
    matches!(
        error,
        molds_store::error::StoreError::Db(error) if postgres_outcome_uncertain(error)
    )
}

fn postgres_outcome_uncertain(error: &postgres::Error) -> bool {
    error.is_closed() || error.code().is_none()
}

fn init_store_error(error: molds_store::error::StoreError, local: bool) -> CliError {
    match error {
        molds_store::error::StoreError::Db(_) => {
            CliError::environment(format!("{error}; {}", database_onboarding(local)))
        }
        error => error.into(),
    }
}

fn init_provision_error(error: molds_store::error::StoreError) -> CliError {
    match error {
        molds_store::error::StoreError::RolesAlreadyProvisioned
        | molds_store::error::StoreError::RolesPartiallyProvisioned
        | molds_store::error::StoreError::InitLockBusy => error.into(),
        error => CliError::environment(format!(
            "{error}; verify the administrator can create roles and grant privileges, then retry `molds init`"
        )),
    }
}

fn init_schema_error(error: molds_store::error::StoreError) -> CliError {
    match error {
        molds_store::error::StoreError::SchemaIncompatible { .. }
        | molds_store::error::StoreError::SchemaUpgradeBusy
        | molds_store::error::StoreError::InitLockBusy => error.into(),
        error => CliError::environment(format!(
            "{error}; verify the administrator URL and retry `molds init`"
        )),
    }
}

fn database_onboarding(local: bool) -> &'static str {
    if local {
        "read ~/.molds/postgres/postgres.log for the local PostgreSQL; see `molds docs troubleshooting`"
    } else {
        "provide command-scoped MOLDS_ADMIN_URL for operator-owned PostgreSQL; see `molds docs setup`"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_output_quotes_embedded_single_quotes() {
        assert_eq!(shell_single_quote("a'b"), "a'\"'\"'b");
    }

    #[test]
    fn init_progress_writes_only_to_interactive_non_json_stderr() {
        for (json, tty, expected) in [
            (false, true, "Schema installed\nCredentials saved\n"),
            (true, true, ""),
            (false, false, ""),
            (true, false, ""),
        ] {
            let mut output = Vec::new();
            let mut progress = InitProgress::new(json, tty, &mut output);
            progress.report("Schema installed");
            progress.report("Credentials saved");
            assert_eq!(
                String::from_utf8(output).unwrap(),
                expected,
                "json={json}, tty={tty}"
            );
        }
    }
}
