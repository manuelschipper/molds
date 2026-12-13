//! Validation and construction of initialization credentials.

use crate::config::{
    ConfigError, ConfigPaths, ManagedRole, RuntimeConfig, database_password, role_url,
};
use crate::local_postgres::LocalPostgres;
use crate::sealed_environment::molds_environment;
use molds_contract::name;
use molds_store::RolePasswords;
use std::collections::BTreeMap;

pub struct PreparedInit {
    pub paths: ConfigPaths,
    pub admin_url: String,
    pub database_url: Option<String>,
    /// Local mode: the administrator is the local PostgreSQL's superuser, and
    /// a generated app URL is saved to the credential file instead of printed.
    pub local: bool,
    environment: BTreeMap<String, String>,
}

/// With MOLDS_ADMIN_URL, initialize the database it names, adopting only an
/// injected app URL: the credential file may name another database. Without
/// it or MOLDS_DATABASE_URL, initialize the local PostgreSQL, creating it
/// first, and adopt the credential file only when it names that cluster. An
/// app URL alone is refused rather than read as a request for local mode.
pub fn prepare(
    paths: ConfigPaths,
    reset_credentials: bool,
    on_progress: &mut dyn FnMut(&str),
) -> Result<PreparedInit, ConfigError> {
    let mut environment = molds_environment();
    let explicit_admin_url = value(&environment, name::MOLDS_ADMIN_URL);
    let local = explicit_admin_url.is_none();
    let admin_url = match explicit_admin_url {
        Some(admin_url) => admin_url,
        None => {
            if value(&environment, name::MOLDS_DATABASE_URL).is_some() {
                return Err(ConfigError::MissingAdminUrl);
            }
            let cluster = LocalPostgres::new(&paths.config_dir);
            if crate::config::read_credential_file(&paths, &mut environment)?
                && !cluster.owns(&environment[name::MOLDS_DATABASE_URL])?
            {
                return Err(ConfigError::LocalPostgres(format!(
                    "{} names a database other than the local PostgreSQL; set \
                     MOLDS_ADMIN_URL to initialize that database, or remove the file",
                    paths.config_dir.join(name::DATABASE_URL_FILE).display()
                )));
            }
            let admin_url = cluster.prepare(on_progress)?;
            // `prepare` moves the cluster when another process took its port;
            // the saved app URL follows it, saved now so that a later failure
            // leaves the file naming this cluster.
            if let Some(app_url) = environment.get_mut(name::MOLDS_DATABASE_URL) {
                let mut moved =
                    url::Url::parse(app_url).map_err(|error| ConfigError::InvalidDatabaseUrl {
                        key: name::MOLDS_DATABASE_URL.to_string(),
                        message: error.to_string(),
                    })?;
                let port = admin_url.parse::<postgres::Config>()?.get_ports()[0];
                moved
                    .set_port(Some(port))
                    .expect("a hosted URL takes a port");
                if moved.as_str() != app_url {
                    crate::config::write_credential_file(&paths, moved.as_str())?;
                    *app_url = moved.to_string();
                }
            }
            admin_url
        }
    };
    validate_url(name::MOLDS_ADMIN_URL, &admin_url)?;
    let database_url = (!reset_credentials)
        .then(|| value(&environment, name::MOLDS_DATABASE_URL))
        .flatten();
    if let Some(database_url) = &database_url {
        validate_url(name::MOLDS_DATABASE_URL, database_url)?;
        database_password(name::MOLDS_DATABASE_URL, database_url)?;
    }
    crate::config::validate_declared_actor(&environment)?;
    Ok(PreparedInit {
        paths,
        admin_url,
        database_url,
        local,
        environment,
    })
}

impl PreparedInit {
    pub fn generated_credentials(
        &self,
        installation_id: &str,
        app_password: &str,
    ) -> Result<(String, RolePasswords), ConfigError> {
        let database_url = role_url(
            name::MOLDS_ADMIN_URL,
            &self.admin_url,
            installation_id,
            ManagedRole::App,
            app_password,
        )?;
        let passwords = molds_store::derive_role_passwords(installation_id, app_password)?;
        Ok((database_url, passwords))
    }

    pub fn adopted_credentials(
        &self,
        installation_id: &str,
    ) -> Result<Option<(String, RolePasswords)>, ConfigError> {
        let Some(database_url) = &self.database_url else {
            return Ok(None);
        };
        let parsed =
            url::Url::parse(database_url).map_err(|error| ConfigError::InvalidDatabaseUrl {
                key: name::MOLDS_DATABASE_URL.to_string(),
                message: error.to_string(),
            })?;
        let expected = name::role_name(installation_id, ManagedRole::App.key());
        if parsed.username() != expected {
            return Err(ConfigError::AuthorityPrincipalMismatch {
                authority: "app",
                expected,
                actual: parsed.username().to_string(),
            });
        }
        let app_password = database_password(name::MOLDS_DATABASE_URL, database_url)?;
        let passwords = molds_store::derive_role_passwords(installation_id, &app_password)?;
        Ok(Some((database_url.clone(), passwords)))
    }

    pub fn runtime_config(
        &self,
        database_url: &str,
        installation_id: &str,
    ) -> Result<RuntimeConfig, ConfigError> {
        let mut environment = self.environment.clone();
        environment.insert(
            name::MOLDS_DATABASE_URL.to_string(),
            database_url.to_string(),
        );
        for variable in [
            name::MOLDS_EXT_URL,
            name::MOLDS_RO_URL,
            name::MOLDS_INSTALLATION_ID,
        ]
        .into_iter()
        .chain(name::CHILD_RUNTIME_MARKERS)
        {
            environment.remove(variable);
        }
        let config = RuntimeConfig::load_with_environment(self.paths.clone(), environment)?;
        config.derive_role_urls(installation_id)?;
        Ok(config)
    }
}

fn value(environment: &BTreeMap<String, String>, variable: &str) -> Option<String> {
    environment
        .get(variable)
        .cloned()
        .filter(|value| !value.is_empty())
}

fn validate_url(key: &str, value: &str) -> Result<(), ConfigError> {
    value
        .parse::<postgres::Config>()
        .map(|_| ())
        .map_err(|error| ConfigError::InvalidDatabaseUrl {
            key: key.to_string(),
            message: error.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_url_preserves_the_database_target() {
        let temp = tempfile::tempdir().unwrap();
        let prepared = PreparedInit {
            paths: ConfigPaths {
                config_dir: temp.path().join("config"),
                binding_file: None,
                binding_discovery_error: None,
                profiles_dir: temp.path().join("profiles"),
            },
            admin_url: "postgres://admin:secret@db.example/molds?sslmode=verify-full".to_string(),
            database_url: None,
            local: false,
            environment: BTreeMap::new(),
        };
        let (database_url, passwords) = prepared
            .generated_credentials("019c017705e77cc29ab9bd39aad01cb4", "app-password")
            .unwrap();
        let url = url::Url::parse(&database_url).unwrap();
        assert_eq!(url.username(), "molds_019c017705e77cc29ab9bd39aad01cb4_app");
        assert_eq!(url.password(), Some("app-password"));
        assert_eq!(url.host_str(), Some("db.example"));
        assert_eq!(url.path(), "/molds");
        assert_eq!(url.query(), Some("sslmode=verify-full"));
        assert_eq!(passwords.app, "app-password");
    }
}
