use crate::local_postgres::LocalPostgres;
use crate::project_selection::{find_binding, select_project};
use crate::sealed_environment::molds_environment;
use directories::BaseDirs;
use molds_contract::installation_id::InstallationId;
use molds_contract::name;
use molds_contract::results::{DatabaseUrlSource, ProjectSource};
use molds_store::ReadSurface;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authority {
    App,
    Ext,
    ReadOnly,
}

/// Managed role: the database role a connection authenticates as. An
/// [`Authority`] is what a command requests; inside a child runtime the role
/// that serves it can differ (see `RuntimeConfig::effective_authority`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ManagedRole {
    App,
    Ext,
    ReadOnly,
}

impl ManagedRole {
    /// Managed database role key: `app`, `ext`, or `ro`, the suffix of the
    /// role name `molds_<installation_id>_<key>`.
    pub(crate) fn key(self) -> &'static str {
        match self {
            ManagedRole::App => "app",
            ManagedRole::Ext => "ext",
            ManagedRole::ReadOnly => "ro",
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("could not determine the platform configuration directory")]
    MissingConfigDirectory,
    #[error("MOLDS_DATABASE_URL is required; run `molds init` for a local PostgreSQL")]
    MissingAppUrl,
    #[error(
        "MOLDS_DATABASE_URL is set, so init needs MOLDS_ADMIN_URL for the database it names; \
         unset MOLDS_DATABASE_URL to use a local PostgreSQL instead"
    )]
    MissingAdminUrl,
    #[error("{0} must be readable only by its owner; run `chmod 600` on it")]
    CredentialFilePermissions(String),
    #[error("{0} must be a regular, non-symlink file")]
    CredentialFileNotRegular(String),
    #[error("local PostgreSQL: {0}")]
    LocalPostgres(String),
    #[error("{0}")]
    InvalidLocalBackupDestination(String),
    #[error("incomplete internal runtime configuration injected into a molds subprocess")]
    PartialRoleConfiguration,
    #[error("invalid database URL in {key}: {message}")]
    InvalidDatabaseUrl { key: String, message: String },
    #[error("database URL in {0} must contain a UTF-8 password")]
    MissingDatabasePassword(String),
    #[error("invalid installation id: {0}")]
    InvalidInstallationId(String),
    #[error(
        "{authority} database URL authenticated as {actual:?}; expected managed role {expected:?}"
    )]
    AuthorityPrincipalMismatch {
        authority: &'static str,
        expected: String,
        actual: String,
    },
    #[error("no project selected; pass --project, set MOLDS_PROJECT, or create .molds-project")]
    MissingProject,
    #[error("invalid directory binding {path}: {message}")]
    BindingInvalid { path: String, message: String },
    #[error("invalid MOLDS_ACTOR: {0}")]
    InvalidActor(String),
    #[error("project name must not be empty")]
    EmptyProject,
    #[error("project name must match [a-z][a-z0-9]{{0,15}}")]
    InvalidProject,
    #[error(
        "mold project {mold:?} does not match --project {explicit:?}; a mold id selects its own project, so omit --project"
    )]
    ProjectMismatch { mold: String, explicit: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Db(#[from] postgres::Error),
    #[error(transparent)]
    Store(#[from] molds_store::error::StoreError),
    /// Establishing a connection with the configured URL failed: refused,
    /// unanswered, rejected login, or TLS. A wrong URL is a likely cause.
    #[error(transparent)]
    Connect(molds_store::error::StoreError),
}

#[derive(Debug, Clone)]
pub struct ConfigPaths {
    pub config_dir: PathBuf,
    pub binding_file: Option<PathBuf>,
    pub(crate) binding_discovery_error: Option<String>,
    pub profiles_dir: PathBuf,
}

impl ConfigPaths {
    pub fn discover(cwd: &Path) -> Result<ConfigPaths, ConfigError> {
        let base = BaseDirs::new().ok_or(ConfigError::MissingConfigDirectory)?;
        let config_dir = base.home_dir().join(name::CONFIG_DOT_DIR);
        let profiles_dir = std::env::var_os(name::MOLDS_PROFILES_DIR)
            .map(PathBuf::from)
            .unwrap_or_else(|| config_dir.join("profiles"));
        let (binding_file, binding_discovery_error) = find_binding(cwd);
        Ok(ConfigPaths {
            binding_file,
            binding_discovery_error,
            profiles_dir,
            config_dir,
        })
    }
}

pub struct RuntimeConfig {
    pub paths: ConfigPaths,
    pub(crate) db: DbSettings,
    database_url_source: DatabaseUrlSource,
    environment: BTreeMap<String, String>,
    child_runtime: Option<ChildRuntime>,
    role_urls: OnceLock<InstallationRoleUrls>,
    discovery_connection: RefCell<Option<molds_store::OperationConnection>>,
    session_connections: Option<[std::sync::Arc<molds_store::SessionConnection>; 3]>,
}

impl RuntimeConfig {
    pub fn load(paths: ConfigPaths) -> Result<RuntimeConfig, ConfigError> {
        let mut environment = molds_environment();
        let from_credential_file = read_credential_file(&paths, &mut environment)?;
        if from_credential_file {
            let local = LocalPostgres::new(&paths.config_dir);
            if local.owns(&environment[name::MOLDS_DATABASE_URL])? {
                local.ensure_running().map_err(|error| match error {
                    ConfigError::LocalPostgres(message) => ConfigError::LocalPostgres(format!(
                        "{message} (database URL: {})",
                        describe_database_url_source(DatabaseUrlSource::CredentialFile)
                    )),
                    error => error,
                })?;
            }
        }
        let mut config = Self::load_with_environment(paths, environment)?;
        if from_credential_file {
            config.database_url_source = DatabaseUrlSource::CredentialFile;
        }
        Ok(config)
    }

    /// Where the app URL came from, as error messages name it.
    pub(crate) fn database_url_source(&self) -> DatabaseUrlSource {
        self.database_url_source
    }

    /// The read surface for `list`, `show`, and `states`: `api_v1` under a
    /// pre-write hook or auditor, whose ro role cannot read private tables.
    /// Descendants such as an extension the hook runs inherit `MOLDS_IN_HOOK`
    /// and take the same surface, so this is not derived from [`ChildRuntime`].
    pub(crate) fn read_surface(&self) -> ReadSurface {
        if self.environment.contains_key(name::MOLDS_IN_HOOK) {
            ReadSurface::ApiV1
        } else {
            ReadSurface::PrivateTables
        }
    }

    /// Initialization requires command-scoped administrator authority and can
    /// optionally adopt the ordinary app URL.
    pub(crate) fn prepare_init(
        paths: ConfigPaths,
        reset_credentials: bool,
        on_progress: &mut dyn FnMut(&str),
    ) -> Result<crate::config_init::PreparedInit, ConfigError> {
        crate::config_init::prepare(paths, reset_credentials, on_progress)
    }

    pub(crate) fn load_with_environment(
        paths: ConfigPaths,
        environment: BTreeMap<String, String>,
    ) -> Result<RuntimeConfig, ConfigError> {
        let choose = |variable: &str| {
            environment
                .get(variable)
                .cloned()
                .filter(|value| !value.is_empty())
        };
        let db = DbSettings {
            app_url: choose(name::MOLDS_DATABASE_URL),
        };
        if db.app_url.is_none() {
            return Err(ConfigError::MissingAppUrl);
        }
        let app_url = db.app_url.as_deref().expect("checked app URL");
        let app_password = database_password(name::MOLDS_DATABASE_URL, app_url)?;
        validate_declared_actor(&environment)?;
        let child_runtime = ChildRuntime::from_environment(&environment);
        let role_urls = OnceLock::new();
        if let Some(child_runtime) = child_runtime {
            let installation_id =
                choose(name::MOLDS_INSTALLATION_ID).ok_or(ConfigError::PartialRoleConfiguration)?;
            let installation_id = InstallationId::parse(&installation_id)
                .map_err(|error| ConfigError::InvalidInstallationId(error.to_string()))?;
            let ext_url = if child_runtime == ChildRuntime::Extension {
                Some(choose(name::MOLDS_EXT_URL).ok_or(ConfigError::PartialRoleConfiguration)?)
            } else {
                None
            };
            let ro_url = match child_runtime {
                // Pre-write hooks and auditors receive only the ro URL, in
                // MOLDS_DATABASE_URL.
                ChildRuntime::Hook { pre_write: true } => Some(app_url.to_string()),
                // Post-write hooks and profile commands receive their ro URL in
                // MOLDS_RO_URL.
                ChildRuntime::ProfileCommand | ChildRuntime::Hook { pre_write: false } => {
                    Some(choose(name::MOLDS_RO_URL).ok_or(ConfigError::PartialRoleConfiguration)?)
                }
                // Extensions receive app and ext, not MOLDS_RO_URL; derive the
                // real ro URL from the app URL so hooks, auditors, and profile
                // commands started by an extension receive ro, never ext.
                ChildRuntime::Extension => {
                    let passwords = molds_store::derive_role_passwords(
                        installation_id.as_str(),
                        &app_password,
                    )?;
                    Some(role_url(
                        name::MOLDS_DATABASE_URL,
                        app_url,
                        installation_id.as_str(),
                        ManagedRole::ReadOnly,
                        &passwords.ro,
                    )?)
                }
            };
            role_urls
                .set(InstallationRoleUrls {
                    installation_id,
                    ext_url,
                    ro_url,
                })
                .expect("new role URL cell");
        }
        Ok(RuntimeConfig {
            paths,
            db,
            database_url_source: DatabaseUrlSource::Environment,
            environment,
            child_runtime,
            role_urls,
            discovery_connection: RefCell::new(None),
            session_connections: None,
        })
    }

    /// Whether this invocation is running inside a profile hook or auditor.
    pub(crate) fn is_hook_runtime(&self) -> bool {
        matches!(self.child_runtime, Some(ChildRuntime::Hook { .. }))
    }

    /// Connection URL for the exact managed role `role`, to pass to a child
    /// runtime this process starts (a hook, auditor, profile command, or
    /// extension). Unlike [`Self::connection_url`], never substitutes `ext` for
    /// `ro` or `app` for `ext`.
    pub(crate) fn child_role_url(&self, role: ManagedRole) -> &str {
        match role {
            ManagedRole::App => {
                assert!(
                    !matches!(
                        self.child_runtime,
                        Some(ChildRuntime::Hook { pre_write: true })
                    ),
                    "pre-write hooks and auditors do not hold the app role"
                );
                self.db.app_url.as_deref().expect("validated app URL")
            }
            ManagedRole::Ext => {
                assert!(
                    self.allows_authority(Authority::Ext),
                    "child runtime does not hold extension authority"
                );
                self.role_urls
                    .get()
                    .and_then(|role_urls| role_urls.ext_url.as_deref())
                    .expect("role URLs derived before using ext role")
            }
            ManagedRole::ReadOnly => self
                .role_urls
                .get()
                .and_then(|role_urls| role_urls.ro_url.as_deref())
                .expect("role URLs derived before using read-only role"),
        }
    }

    /// Connection URL this process uses for its own `authority` request, after
    /// child-runtime remapping (`effective_authority`). Callers passing
    /// credentials to a child runtime must use [`Self::child_role_url`] instead.
    pub fn connection_url(&self, authority: Authority) -> &str {
        let role = self.effective_authority(authority);
        self.child_role_url(role)
    }

    /// Requested authority vs. the managed role this process authenticates as
    /// for its own database operations. Connections refuse `Ext` requests from
    /// hooks, auditors, and profile commands before reaching this method.
    /// Pre-write hooks and auditors use their injected `ro` URL for App and
    /// ReadOnly requests; the store refuses their writes. Post-write hooks and
    /// profile commands use `MOLDS_DATABASE_URL` (`app`) for App and
    /// `MOLDS_RO_URL` (`ro`) for ReadOnly. Extensions serve their own read-only
    /// queries (`sql`/`read`) with `ext`, while children they start receive the
    /// real `ro` role via [`Self::child_role_url`].
    fn effective_authority(&self, requested: Authority) -> ManagedRole {
        match (self.child_runtime, requested) {
            (
                Some(ChildRuntime::Hook { pre_write: true }),
                Authority::App | Authority::ReadOnly,
            ) => ManagedRole::ReadOnly,
            (Some(ChildRuntime::Extension), Authority::ReadOnly) => ManagedRole::Ext,
            (_, Authority::App) => ManagedRole::App,
            (_, Authority::Ext) => {
                assert!(
                    self.allows_authority(Authority::Ext),
                    "disallowed Ext authority reached effective_authority"
                );
                ManagedRole::Ext
            }
            (_, Authority::ReadOnly) => ManagedRole::ReadOnly,
        }
    }

    fn allows_authority(&self, authority: Authority) -> bool {
        !matches!(
            (self.child_runtime, authority),
            (
                Some(ChildRuntime::Hook { .. } | ChildRuntime::ProfileCommand),
                Authority::Ext,
            )
        )
    }

    fn ensure_authority_allowed(&self, authority: Authority) -> Result<(), ConfigError> {
        if self.allows_authority(authority) {
            return Ok(());
        }
        let message = match self.child_runtime {
            Some(ChildRuntime::ProfileCommand) => {
                "profile commands cannot request extension authority"
            }
            _ => "hooks and auditors cannot request extension authority",
        };
        Err(ConfigError::Store(molds_store::error::StoreError::Invalid(
            message.to_string(),
        )))
    }

    /// Status checks only available authorities, using the grants of the role
    /// each request actually authenticates as.
    pub(crate) fn authority_probes(
        &self,
    ) -> impl Iterator<Item = (Authority, molds_store::StatusManagedRole)> + '_ {
        [Authority::App, Authority::Ext, Authority::ReadOnly]
            .into_iter()
            .filter(|authority| self.allows_authority(*authority))
            .map(|authority| {
                let probe = match self.effective_authority(authority) {
                    ManagedRole::App => molds_store::StatusManagedRole::App,
                    ManagedRole::Ext => molds_store::StatusManagedRole::Ext,
                    ManagedRole::ReadOnly => molds_store::StatusManagedRole::ReadOnly,
                };
                (authority, probe)
            })
    }

    pub(crate) fn database_urls_valid(&self) -> bool {
        self.db
            .app_url
            .iter()
            .all(|url| url.parse::<postgres::Config>().is_ok())
    }

    pub fn installation_id(&self) -> Option<&str> {
        self.role_urls
            .get()
            .map(|role_urls| role_urls.installation_id.as_str())
    }

    /// Resolve the installation identity without validating every configured URL.
    /// Callers must separately validate each authority they use.
    pub(crate) fn resolve_installation_id(&self) -> Result<InstallationId, ConfigError> {
        if let Some(role_urls) = self.role_urls.get() {
            return Ok(role_urls.installation_id.clone());
        }
        if self.session_connections.is_some() {
            let mut app = self.operation_connection(Authority::App)?;
            return self.discover_installation_id(&mut app);
        }
        let mut app = molds_store::connect_postgres(self.connection_url(Authority::App))
            .map_err(ConfigError::Connect)?
            .into();
        let actual = self.discover_installation_id(&mut app)?;
        *self.discovery_connection.borrow_mut() = Some(app);
        Ok(actual)
    }

    fn discover_installation_id(
        &self,
        app: &mut molds_store::OperationConnection,
    ) -> Result<InstallationId, ConfigError> {
        let (actual, principal) = app.identity()?.clone();
        self.assert_authority_principal(principal, Authority::App, actual.as_str())?;
        self.derive_role_urls(actual.as_str())?;
        Ok(actual)
    }

    /// Retain connections only for this caller-owned sequential session.
    pub(crate) fn enable_session(&mut self) {
        self.session_connections = Some(std::array::from_fn(|_| Default::default()));
    }

    /// Whether this configuration serves a `molds session`, whose caller owns
    /// retry.
    pub(crate) fn in_session(&self) -> bool {
        self.session_connections.is_some()
    }

    pub(crate) fn session_failed(&self) -> bool {
        self.session_connections
            .as_ref()
            .is_some_and(|slots| slots.iter().any(|slot| slot.failed()))
    }

    /// Reuse only the same authenticated authority, including discovery's app connection.
    pub(crate) fn operation_connection(
        &self,
        authority: Authority,
    ) -> Result<molds_store::OperationConnection, ConfigError> {
        self.connection_for_authority(authority, false)
    }

    pub(crate) fn status_connection(
        &self,
        authority: Authority,
    ) -> Result<molds_store::OperationConnection, ConfigError> {
        self.connection_for_authority(authority, true)
    }

    fn connection_for_authority(
        &self,
        authority: Authority,
        status: bool,
    ) -> Result<molds_store::OperationConnection, ConfigError> {
        self.ensure_authority_allowed(authority)?;
        if self.session_failed() {
            return Err(ConfigError::Store(
                molds_store::error::StoreError::Environment(
                    "session connection lost; no further operation is allowed".into(),
                ),
            ));
        }
        // Set when establishing failed, as opposed to the session slot
        // refusing a checkout.
        let connect_failed = std::cell::Cell::new(false);
        let connect = || {
            if status {
                molds_store::connect_status(self.connection_url(authority))
            } else {
                molds_store::connect_postgres(self.connection_url(authority))
            }
            .inspect_err(|_| connect_failed.set(true))
        };
        if let Some(slots) = &self.session_connections {
            let index = match self.effective_authority(authority) {
                ManagedRole::App => 0,
                ManagedRole::ReadOnly => 1,
                ManagedRole::Ext => 2,
            };
            slots[index].checkout(connect).map_err(|error| {
                if connect_failed.get() {
                    ConfigError::Connect(error)
                } else {
                    ConfigError::Store(error)
                }
            })
        } else if authority == Authority::App
            && let Some(connection) = self.discovery_connection.borrow_mut().take()
        {
            // Discovery read this connection's identity; the store that takes
            // it over compares against that reading.
            Ok(connection)
        } else {
            Ok(connect().map_err(ConfigError::Connect)?.into())
        }
    }

    pub(crate) fn derive_role_urls(&self, installation_id: &str) -> Result<(), ConfigError> {
        let installation_id = InstallationId::parse(installation_id)
            .map_err(|error| ConfigError::InvalidInstallationId(error.to_string()))?;
        if let Some(role_urls) = self.role_urls.get() {
            if role_urls.installation_id != installation_id {
                return Err(ConfigError::Store(
                    molds_store::error::StoreError::InstallationMismatch {
                        expected: role_urls.installation_id.to_string(),
                        actual: installation_id.to_string(),
                    },
                ));
            }
            return Ok(());
        }
        let app_url = self.db.app_url.as_deref().expect("validated app URL");
        let app_password = database_password(name::MOLDS_DATABASE_URL, app_url)?;
        let passwords =
            molds_store::derive_role_passwords(installation_id.as_str(), &app_password)?;
        let role_urls = InstallationRoleUrls {
            installation_id: installation_id.clone(),
            ext_url: Some(role_url(
                name::MOLDS_DATABASE_URL,
                app_url,
                installation_id.as_str(),
                ManagedRole::Ext,
                &passwords.ext,
            )?),
            ro_url: Some(role_url(
                name::MOLDS_DATABASE_URL,
                app_url,
                installation_id.as_str(),
                ManagedRole::ReadOnly,
                &passwords.ro,
            )?),
        };
        let _ = self.role_urls.set(role_urls);
        Ok(())
    }

    pub fn assert_authority(
        &self,
        authority: Authority,
        installation_id: &str,
    ) -> Result<(), ConfigError> {
        let mut client = self.operation_connection(authority)?;
        self.assert_connected_authority(&mut client, authority, installation_id)
    }

    /// Verify the exact managed role `role` authenticates for `installation_id`
    /// before passing its URL to a child runtime. Reuses [`Self::assert_authority`]
    /// when this process's own mapping for `role` is unremapped.
    pub(crate) fn assert_child_role(
        &self,
        role: ManagedRole,
        installation_id: &str,
    ) -> Result<(), ConfigError> {
        let authority = match role {
            ManagedRole::App => Authority::App,
            ManagedRole::Ext => Authority::Ext,
            ManagedRole::ReadOnly => Authority::ReadOnly,
        };
        self.ensure_authority_allowed(authority)?;
        if self.effective_authority(authority) == role {
            return self.assert_authority(authority, installation_id);
        }
        let mut client = molds_store::connect_postgres(self.child_role_url(role))
            .map_err(ConfigError::Connect)?;
        let (actual, principal) = molds_store::schema::connection_identity(&mut client)?;
        if actual.as_str() != installation_id {
            return Err(ConfigError::Store(
                molds_store::error::StoreError::InstallationMismatch {
                    expected: installation_id.to_string(),
                    actual: actual.to_string(),
                },
            ));
        }
        let expected = name::role_name(installation_id, role.key());
        if principal != expected {
            return Err(ConfigError::AuthorityPrincipalMismatch {
                authority: role.key(),
                expected,
                actual: principal,
            });
        }
        Ok(())
    }

    pub(crate) fn assert_connected_authority(
        &self,
        client: &mut postgres::Client,
        authority: Authority,
        installation_id: &str,
    ) -> Result<(), ConfigError> {
        let (actual, principal) = molds_store::schema::connection_identity(client)?;
        if actual.as_str() != installation_id {
            return Err(ConfigError::Store(
                molds_store::error::StoreError::InstallationMismatch {
                    expected: installation_id.to_string(),
                    actual: actual.to_string(),
                },
            ));
        }
        self.assert_authority_principal(principal, authority, installation_id)?;
        Ok(())
    }

    fn assert_authority_principal(
        &self,
        actual: String,
        authority: Authority,
        installation_id: &str,
    ) -> Result<(), ConfigError> {
        let expected = self.expected_session_principal(authority, installation_id);
        if actual != expected {
            return Err(ConfigError::AuthorityPrincipalMismatch {
                authority: match authority {
                    Authority::App => "app",
                    Authority::Ext => "ext",
                    Authority::ReadOnly => "ro",
                },
                expected,
                actual,
            });
        }
        Ok(())
    }

    /// The session principal a connection for `authority` must authenticate
    /// as: this installation's managed role for it, after a child runtime's
    /// remapping (`effective_authority`). Every authority maps to one, so no
    /// connection skips principal verification.
    pub(crate) fn expected_session_principal(
        &self,
        authority: Authority,
        installation_id: &str,
    ) -> String {
        let role = self.effective_authority(authority);
        name::role_name(installation_id, role.key())
    }

    /// The declared `MOLDS_ACTOR`, or the operating-system username when it
    /// is unset or empty.
    pub fn actor(&self) -> String {
        self.environment
            .get(name::MOLDS_ACTOR)
            .cloned()
            .filter(|actor| !actor.is_empty())
            .unwrap_or_else(|| whoami::username().unwrap_or_else(|_| "unknown".to_owned()))
    }

    /// The selected project, or `MissingProject` when no source names one.
    pub fn require_selected_project(
        &self,
        explicit_project: Option<&str>,
    ) -> Result<String, ConfigError> {
        self.selected_project_with_source(explicit_project)?
            .map(|(project, _source)| project)
            .ok_or(ConfigError::MissingProject)
    }

    /// The selected project and which source selected it; see [`select_project`].
    pub fn selected_project_with_source(
        &self,
        explicit_project: Option<&str>,
    ) -> Result<Option<(String, ProjectSource)>, ConfigError> {
        select_project(&self.paths, &self.environment, explicit_project, true)
    }

    /// A command that addresses existing molds runs in their own project,
    /// named by the id (or lease token): it refuses only an explicit
    /// `--project` naming another one, and `MOLDS_PROJECT` and the directory
    /// binding are not consulted.
    pub fn assert_mold_project(
        &self,
        mold_project: &str,
        explicit_project: Option<&str>,
    ) -> Result<(), ConfigError> {
        let Some(explicit) = explicit_project else {
            return Ok(());
        };
        // An explicit project is validated like any selected one.
        select_project(&self.paths, &self.environment, Some(explicit), true)?;
        if explicit != mold_project {
            return Err(ConfigError::ProjectMismatch {
                mold: mold_project.to_string(),
                explicit: explicit.to_string(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DbSettings {
    pub(crate) app_url: Option<String>,
}

/// The molds-spawned child process this invocation runs inside, parsed once
/// from the internal marker molds sets when spawning it. molds sets exactly one
/// marker per child and removes the others (`name::CHILD_RUNTIME_MARKERS`,
/// `name::CHILD_ENVIRONMENT_REMOVED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildRuntime {
    /// A profile hook or auditor (`MOLDS_INTERNAL_HOOK`); `pre_write` when
    /// `MOLDS_IN_HOOK` is also set.
    Hook { pre_write: bool },
    /// An extension command (`MOLDS_INTERNAL_EXTENSION`).
    Extension,
    /// A profile-owned command (`MOLDS_INTERNAL_PROFILE_COMMAND`).
    ProfileCommand,
}

impl ChildRuntime {
    fn from_environment(environment: &BTreeMap<String, String>) -> Option<ChildRuntime> {
        let marked = |variable: &str| environment.get(variable).is_some_and(|value| value == "1");
        if marked(name::MOLDS_INTERNAL_HOOK) {
            Some(ChildRuntime::Hook {
                pre_write: environment.contains_key(name::MOLDS_IN_HOOK),
            })
        } else if marked(name::MOLDS_INTERNAL_EXTENSION) {
            Some(ChildRuntime::Extension)
        } else if marked(name::MOLDS_INTERNAL_PROFILE_COMMAND) {
            Some(ChildRuntime::ProfileCommand)
        } else {
            None
        }
    }
}

/// The installation id and the ext and ro role URLs derived from the app URL
/// (or injected into a child runtime, which gets only the URLs it may use).
#[derive(Debug, Clone)]
struct InstallationRoleUrls {
    installation_id: InstallationId,
    ext_url: Option<String>,
    ro_url: Option<String>,
}

/// Which source supplies the app URL: a nonempty MOLDS_DATABASE_URL wins;
/// without it, a top-level process reads the credential file when one exists.
/// A child runtime never reads the file (see [`read_credential_file`]).
pub(crate) fn database_url_source(
    paths: &ConfigPaths,
    environment: &BTreeMap<String, String>,
) -> Option<DatabaseUrlSource> {
    if environment
        .get(name::MOLDS_DATABASE_URL)
        .is_some_and(|value| !value.is_empty())
    {
        Some(DatabaseUrlSource::Environment)
    } else if ChildRuntime::from_environment(environment).is_none()
        // Use `symlink_metadata` rather than `try_exists` so even a dangling
        // symlink is recognized as present and rejected by
        // `read_owner_only_credential_file`.
        && !matches!(
            std::fs::symlink_metadata(paths.config_dir.join(name::DATABASE_URL_FILE)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
    {
        Some(DatabaseUrlSource::CredentialFile)
    } else {
        None
    }
}

/// How messages name a database URL source, so the reader knows what to
/// unset or fix. Never the URL itself.
pub(crate) fn describe_database_url_source(source: DatabaseUrlSource) -> String {
    match source {
        DatabaseUrlSource::Environment => {
            format!("{} from the environment", name::MOLDS_DATABASE_URL)
        }
        DatabaseUrlSource::CredentialFile => format!(
            "the credential file ~/{}/{}",
            name::CONFIG_DOT_DIR,
            name::DATABASE_URL_FILE
        ),
    }
}

/// Read an owner-only regular credential file without following symlinks,
/// verifying file type and mode on the open descriptor before reading bytes.
pub(crate) fn read_owner_only_credential_file(path: &Path) -> Result<String, ConfigError> {
    use std::io::Read;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(ConfigError::CredentialFileNotRegular(
                path.display().to_string(),
            ));
        }
        Err(error) => return Err(ConfigError::Io(error)),
    };
    let metadata = file.metadata()?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(ConfigError::CredentialFileNotRegular(
            path.display().to_string(),
        ));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(ConfigError::CredentialFilePermissions(
            path.display().to_string(),
        ));
    }
    const MAX_CREDENTIAL_FILE_BYTES: u64 = 16 * 1024;
    let mut contents = String::new();
    file.take(MAX_CREDENTIAL_FILE_BYTES + 1)
        .read_to_string(&mut contents)?;
    if contents.len() as u64 > MAX_CREDENTIAL_FILE_BYTES {
        return Err(ConfigError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{} exceeds the {MAX_CREDENTIAL_FILE_BYTES}-byte credential file limit",
                path.display()
            ),
        )));
    }
    Ok(contents)
}

/// Without MOLDS_DATABASE_URL, a top-level process takes the app URL from the
/// owner-only credential file local `init` writes. A child runtime never reads
/// it: molds injects exactly the URLs a child may use, and the file holds the
/// app URL. Returns whether the URL came from the file.
pub(crate) fn read_credential_file(
    paths: &ConfigPaths,
    environment: &mut BTreeMap<String, String>,
) -> Result<bool, ConfigError> {
    if database_url_source(paths, environment) != Some(DatabaseUrlSource::CredentialFile) {
        return Ok(false);
    }
    let path = paths.config_dir.join(name::DATABASE_URL_FILE);
    let contents = match read_owner_only_credential_file(&path) {
        Err(ConfigError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(false);
        }
        contents => contents?,
    };
    environment.insert(
        name::MOLDS_DATABASE_URL.to_string(),
        contents.trim_end().to_string(),
    );
    Ok(true)
}

/// Replace the credential file atomically, owner-only from creation.
pub(crate) fn write_credential_file(
    paths: &ConfigPaths,
    database_url: &str,
) -> Result<(), ConfigError> {
    use std::io::Write;
    std::fs::create_dir_all(&paths.config_dir)?;
    let mut file = tempfile::NamedTempFile::new_in(&paths.config_dir)?;
    crate::owner_only_permissions::set_owner_only_file(file.path())?;
    writeln!(file, "{database_url}")?;
    file.persist(paths.config_dir.join(name::DATABASE_URL_FILE))
        .map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn database_password(key: &str, value: &str) -> Result<String, ConfigError> {
    let parsed: postgres::Config =
        value
            .parse()
            .map_err(|error: postgres::Error| ConfigError::InvalidDatabaseUrl {
                key: key.to_string(),
                message: error.to_string(),
            })?;
    parsed
        .get_password()
        .and_then(|password| std::str::from_utf8(password).ok())
        .map(str::to_string)
        .ok_or_else(|| ConfigError::MissingDatabasePassword(key.to_string()))
}

pub(crate) fn role_url(
    key: &str,
    base: &str,
    installation_id: &str,
    role: ManagedRole,
    password: &str,
) -> Result<String, ConfigError> {
    let mut url = url::Url::parse(base).map_err(|error| ConfigError::InvalidDatabaseUrl {
        key: key.to_string(),
        message: error.to_string(),
    })?;
    url.set_username(&name::role_name(installation_id, role.key()))
        .map_err(|_| ConfigError::InvalidDatabaseUrl {
            key: key.to_string(),
            message: "URL cannot contain database credentials".to_string(),
        })?;
    url.set_password(Some(password))
        .map_err(|_| ConfigError::InvalidDatabaseUrl {
            key: key.to_string(),
            message: "URL cannot contain database credentials".to_string(),
        })?;
    Ok(url.into())
}

/// The actor label is stored on every revision and event and printed raw in
/// rendered output, so a declared one must be a plain single line.
pub(crate) fn validate_declared_actor(
    environment: &BTreeMap<String, String>,
) -> Result<(), ConfigError> {
    match environment.get(name::MOLDS_ACTOR) {
        Some(actor) if !actor.is_empty() => molds_contract::actor::validate_actor(actor)
            .map_err(|error| ConfigError::InvalidActor(error.to_string())),
        _ => Ok(()),
    }
}

/// Unit-test fixtures shared with `project_selection.rs`.
#[cfg(test)]
pub(crate) mod test_fixtures {
    use super::ConfigPaths;
    use molds_contract::name;
    use std::collections::BTreeMap;

    pub(crate) fn paths(temp: &tempfile::TempDir) -> ConfigPaths {
        ConfigPaths {
            config_dir: temp.path().join("config"),
            binding_file: Some(temp.path().join("repo/.molds-project")),
            binding_discovery_error: None,
            profiles_dir: temp.path().join("home/.molds/profiles"),
        }
    }

    pub(crate) fn runtime_environment(app_url: &str) -> BTreeMap<String, String> {
        BTreeMap::from([(name::MOLDS_DATABASE_URL.to_string(), app_url.to_string())])
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixtures::{paths, runtime_environment};
    use super::*;
    use std::fs;

    #[test]
    fn obsolete_public_specialized_credentials_are_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let environment = BTreeMap::from([
            (
                name::MOLDS_DATABASE_URL.to_string(),
                "postgres://app:secret@example.invalid/molds".to_string(),
            ),
            (name::MOLDS_RO_URL.to_string(), "postgres://ro".to_string()),
        ]);
        assert!(RuntimeConfig::load_with_environment(paths, environment).is_ok());
    }

    #[test]
    fn extension_child_rejects_a_malformed_installation_id() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let environment = BTreeMap::from([
            (
                name::MOLDS_DATABASE_URL.to_string(),
                "postgres://app:secret@example.invalid/molds".to_string(),
            ),
            (name::MOLDS_INTERNAL_EXTENSION.to_string(), "1".to_string()),
            (
                name::MOLDS_EXT_URL.to_string(),
                "postgres://ext:secret@example.invalid/molds".to_string(),
            ),
            (name::MOLDS_INSTALLATION_ID.to_string(), "bad".to_string()),
        ]);
        assert!(matches!(
            RuntimeConfig::load_with_environment(paths, environment),
            Err(ConfigError::InvalidInstallationId(_))
        ));
    }

    #[test]
    fn child_runtimes_separate_own_authority_from_child_role_credentials() {
        let temp = tempfile::tempdir().unwrap();
        let installation_id = "019c017705e77cc29ab9bd39aad01cb4";
        let app_url =
            format!("postgres://molds_{installation_id}_app:appsecret@example.invalid/molds");
        let passwords = molds_store::derive_role_passwords(installation_id, "appsecret").unwrap();
        let ext_url = role_url(
            name::MOLDS_DATABASE_URL,
            &app_url,
            installation_id,
            ManagedRole::Ext,
            &passwords.ext,
        )
        .unwrap();
        let ro_url = role_url(
            name::MOLDS_DATABASE_URL,
            &app_url,
            installation_id,
            ManagedRole::ReadOnly,
            &passwords.ro,
        )
        .unwrap();

        // Extension: own ReadOnly queries use ext, while child handoff gets the
        // real derived ro URL (never ext).
        let ext_config = RuntimeConfig::load_with_environment(
            paths(&temp),
            BTreeMap::from([
                (name::MOLDS_DATABASE_URL.to_string(), app_url.clone()),
                (name::MOLDS_EXT_URL.to_string(), ext_url.clone()),
                (
                    name::MOLDS_INSTALLATION_ID.to_string(),
                    installation_id.to_string(),
                ),
                (name::MOLDS_INTERNAL_EXTENSION.to_string(), "1".to_string()),
            ]),
        )
        .unwrap();
        assert!(ext_config.allows_authority(Authority::Ext));
        assert_eq!(ext_config.connection_url(Authority::App), app_url);
        assert_eq!(ext_config.connection_url(Authority::Ext), ext_url);
        assert_eq!(ext_config.connection_url(Authority::ReadOnly), ext_url);
        assert_eq!(
            ext_config.expected_session_principal(Authority::ReadOnly, installation_id),
            name::role_name(installation_id, "ext")
        );
        assert_eq!(ext_config.child_role_url(ManagedRole::App), app_url);
        assert_eq!(ext_config.child_role_url(ManagedRole::Ext), ext_url);
        assert_eq!(ext_config.child_role_url(ManagedRole::ReadOnly), ro_url);
        assert_ne!(ext_config.child_role_url(ManagedRole::ReadOnly), ext_url);

        // Profile command: refuses Ext as invalid instead of substituting app,
        // and hands real app/ro to its own children.
        let profile_config = RuntimeConfig::load_with_environment(
            paths(&temp),
            BTreeMap::from([
                (name::MOLDS_DATABASE_URL.to_string(), app_url.clone()),
                (name::MOLDS_RO_URL.to_string(), ro_url.clone()),
                (
                    name::MOLDS_INSTALLATION_ID.to_string(),
                    installation_id.to_string(),
                ),
                (
                    name::MOLDS_INTERNAL_PROFILE_COMMAND.to_string(),
                    "1".to_string(),
                ),
            ]),
        )
        .unwrap();
        assert!(!profile_config.allows_authority(Authority::Ext));
        let Err(err) = profile_config.operation_connection(Authority::Ext) else {
            panic!("profile command must refuse Ext authority");
        };
        assert!(matches!(
            err,
            ConfigError::Store(molds_store::error::StoreError::Invalid(ref msg))
                if msg.contains("profile commands") && msg.contains("extension authority")
        ));
        let probes: Vec<_> = profile_config.authority_probes().collect();
        assert_eq!(
            probes,
            vec![
                (Authority::App, molds_store::StatusManagedRole::App),
                (
                    Authority::ReadOnly,
                    molds_store::StatusManagedRole::ReadOnly
                ),
            ]
        );
        assert_eq!(profile_config.child_role_url(ManagedRole::App), app_url);
        assert_eq!(profile_config.child_role_url(ManagedRole::ReadOnly), ro_url);

        // Pre-write hook: refuses Ext, serves App/ReadOnly and child ro with its
        // injected ro URL.
        let pre_hook = RuntimeConfig::load_with_environment(
            paths(&temp),
            BTreeMap::from([
                (name::MOLDS_DATABASE_URL.to_string(), ro_url.clone()),
                (
                    name::MOLDS_INSTALLATION_ID.to_string(),
                    installation_id.to_string(),
                ),
                (name::MOLDS_INTERNAL_HOOK.to_string(), "1".to_string()),
                (name::MOLDS_IN_HOOK.to_string(), "1".to_string()),
            ]),
        )
        .unwrap();
        assert!(!pre_hook.allows_authority(Authority::Ext));
        assert!(matches!(
            pre_hook.operation_connection(Authority::Ext),
            Err(ConfigError::Store(molds_store::error::StoreError::Invalid(
                _
            )))
        ));
        assert_eq!(pre_hook.connection_url(Authority::App), ro_url);
        assert_eq!(pre_hook.connection_url(Authority::ReadOnly), ro_url);
        assert_eq!(pre_hook.child_role_url(ManagedRole::ReadOnly), ro_url);

        // Post-write hook: refuses Ext, hands real app and ro to nested children.
        let post_hook = RuntimeConfig::load_with_environment(
            paths(&temp),
            BTreeMap::from([
                (name::MOLDS_DATABASE_URL.to_string(), app_url.clone()),
                (name::MOLDS_RO_URL.to_string(), ro_url.clone()),
                (
                    name::MOLDS_INSTALLATION_ID.to_string(),
                    installation_id.to_string(),
                ),
                (name::MOLDS_INTERNAL_HOOK.to_string(), "1".to_string()),
            ]),
        )
        .unwrap();
        assert!(!post_hook.allows_authority(Authority::Ext));
        assert!(matches!(
            post_hook.operation_connection(Authority::Ext),
            Err(ConfigError::Store(molds_store::error::StoreError::Invalid(
                _
            )))
        ));
        assert_eq!(post_hook.child_role_url(ManagedRole::App), app_url);
        assert_eq!(post_hook.child_role_url(ManagedRole::ReadOnly), ro_url);
    }

    #[test]
    fn credential_file_supplies_the_app_url_only_to_a_top_level_process_without_one() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let file = paths.config_dir.join(name::DATABASE_URL_FILE);
        fs::create_dir_all(&paths.config_dir).unwrap();
        fs::write(&file, "postgres://app:file@127.0.0.1/molds\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();

        let mut environment = BTreeMap::new();
        assert_eq!(
            database_url_source(&paths, &environment),
            Some(DatabaseUrlSource::CredentialFile)
        );
        assert!(read_credential_file(&paths, &mut environment).unwrap());
        assert_eq!(
            environment[name::MOLDS_DATABASE_URL],
            "postgres://app:file@127.0.0.1/molds"
        );

        // An injected URL wins, and a child runtime, which molds hands only
        // the URLs it may use, never reads the file's app URL.
        let env_url = "postgres://app:env@example.invalid/molds";
        for (mut environment, source) in [
            (
                runtime_environment(env_url),
                Some(DatabaseUrlSource::Environment),
            ),
            (
                BTreeMap::from([(name::MOLDS_INTERNAL_HOOK.to_string(), "1".to_string())]),
                None,
            ),
        ] {
            assert_eq!(database_url_source(&paths, &environment), source);
            let before = environment.clone();
            assert!(!read_credential_file(&paths, &mut environment).unwrap());
            assert_eq!(environment, before);
        }

        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(matches!(
            read_credential_file(&paths, &mut BTreeMap::new()),
            Err(ConfigError::CredentialFilePermissions(_))
        ));

        let target = temp.path().join("other-credential");
        fs::write(&target, "postgres://app:symlink@127.0.0.1/molds\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert!(matches!(
            read_credential_file(&paths, &mut BTreeMap::new()),
            Err(ConfigError::CredentialFileNotRegular(_))
        ));

        // Even a dangling symlink must be detected and refused, not treated as absent.
        fs::remove_file(&target).unwrap();
        assert_eq!(
            database_url_source(&paths, &BTreeMap::new()),
            Some(DatabaseUrlSource::CredentialFile)
        );
        assert!(matches!(
            read_credential_file(&paths, &mut BTreeMap::new()),
            Err(ConfigError::CredentialFileNotRegular(_))
        ));
    }
}
