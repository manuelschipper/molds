//! Store facade. Functional paths and their private helpers live in
//! focused sibling modules.
//!
//! Timestamp format: every timestamp a store result carries is RFC 3339 UTC
//! with microseconds, rendered by PostgreSQL in each query as
//! `to_char(<column> at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')`.

use crate::error::{Result, StoreError};
use crate::hooks::ensure_write_allowed;
use crate::profile_runtime::ProfileRuntime;
use molds_contract::installation_id::InstallationId;
use molds_contract::results::ProjectProfile;
use postgres::Config;

mod batch;
mod create;
mod documents;
mod edges;
mod event_append;
mod events;
mod idempotency;
mod leases;
mod mold_renames;
mod post_write_hooks;
pub(crate) mod profiles;
mod projects;
mod reads;
mod snapshots;
mod state_admin;
mod state_move;
mod state_transition;
mod stored_json;
mod transaction;
mod write;

pub use events::EventsFilter;
pub use projects::ProjectRegistration;

pub struct Store {
    connection: crate::OperationConnection,
    /// The settings a replacement connection is opened with.
    connection_config: Config,
    installation_id: Option<String>,
    session_principal: Option<String>,
    actor: String,
    profile: WriteProfile,
    post_write_hook_diagnostics: Vec<PostWriteHookDiagnostic>,
}

/// Builds the verified runtime of the profile a project has active.
type ProfileResolver = Box<dyn FnMut(ProjectProfile) -> Result<ProfileRuntime> + Send>;

/// The profile runtime this store's writes run under. A caller either
/// supplies it up front or supplies a resolver; a write that finds its
/// project on a profile the runtime does not match then has the resolver
/// build the runtime, once, before it opens its transaction again.
#[derive(Default)]
struct WriteProfile {
    runtime: ProfileRuntime,
    resolver: Option<ProfileResolver>,
}

/// One post-write hook that failed after its write committed, and whether
/// the `core.hook_failed` event for it could be recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostWriteHookDiagnostic {
    pub hook: String,
    pub failure_event_recorded: bool,
}

/// Raw PostgreSQL-rendered list molds admitted to one byte-bounded page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawListPage {
    pub molds: Vec<String>,
    pub has_more: bool,
    pub next_after: Option<String>,
}

/// The SQL surface a core read (`schema`, `states`, `list`, `show`, `events`, and the
/// project profile) queries. Both surfaces stay because each managed role can
/// read only one of them: the app role is granted the private tables but not the
/// `api_v1` views (it is `noinherit`, so its `ro` membership grants nothing),
/// while the ro role that a pre-write hook, an auditor, or a read-only
/// connection authenticates as is granted only `api_v1`. The two SQL spellings
/// of each read must return the same rows, columns, order, and errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadSurface {
    /// Private tables, for ordinary app-role reads.
    PrivateTables,
    /// The `api_v1` views, for a pre-write hook or another ro-role connection.
    ApiV1,
}

impl Store {
    /// Connect the persistence facade with an actor attributed to all writes.
    pub fn connect(url: &str, actor: &str) -> Result<Store> {
        // No connect-time schema gate: the gate is asserted per operation.
        let connection_config: Config = url.parse()?;
        let connection = crate::connection::connect_config(&connection_config)?;
        Ok(Store {
            connection: connection.into(),
            connection_config,
            installation_id: None,
            session_principal: None,
            actor: actor.to_string(),
            profile: WriteProfile::default(),
            post_write_hook_diagnostics: Vec::new(),
        })
    }

    /// Connect and bind this store to one immutable database installation
    /// and, when `session_principal` is given, to that login role. Test and
    /// diagnostic entry point; production binds a connection it already holds
    /// with [`Store::from_connected_bound`].
    pub fn connect_bound(
        url: &str,
        actor: &str,
        installation_id: &str,
        session_principal: Option<&str>,
    ) -> Result<Store> {
        let installation_id = InstallationId::parse(installation_id)
            .map_err(|error| StoreError::Invalid(error.to_string()))?;
        let connection_config: Config = url.parse()?;
        let connection = crate::connection::connect_config(&connection_config)?;
        Self::from_connected_bound(
            connection,
            connection_config,
            actor,
            installation_id.as_str(),
            session_principal,
        )
    }

    /// Bind an existing connection, validating its installation and login before use.
    /// Reconnects use the supplied settings and revalidate installation and login.
    pub fn from_connected_bound(
        connection: impl Into<crate::OperationConnection>,
        connection_config: Config,
        actor: &str,
        installation_id: &str,
        session_principal: Option<&str>,
    ) -> Result<Store> {
        let installation_id = InstallationId::parse(installation_id)
            .map_err(|error| StoreError::Invalid(error.to_string()))?;
        let mut store = Store {
            connection: connection.into(),
            connection_config,
            installation_id: Some(installation_id.to_string()),
            session_principal: session_principal.map(str::to_string),
            actor: actor.to_string(),
            profile: WriteProfile::default(),
            post_write_hook_diagnostics: Vec::new(),
        };
        store.assert_expected_connection()?;
        Ok(store)
    }

    fn assert_expected_connection(&mut self) -> Result<()> {
        Self::assert_connection(
            &mut self.connection,
            self.installation_id.as_deref(),
            self.session_principal.as_deref(),
        )
    }

    fn assert_connection(
        connection: &mut crate::OperationConnection,
        expected_installation: Option<&str>,
        expected_principal: Option<&str>,
    ) -> Result<()> {
        let Some(expected_installation) = expected_installation else {
            return Ok(());
        };
        let expected_installation = InstallationId::parse(expected_installation)
            .map_err(|error| StoreError::Invalid(error.to_string()))?;
        let (actual_installation, actual_principal) = connection.identity()?;
        if actual_installation.as_str() != expected_installation.as_str() {
            return Err(StoreError::InstallationMismatch {
                expected: expected_installation.to_string(),
                actual: actual_installation.to_string(),
            });
        }
        if let Some(expected_principal) = expected_principal
            && actual_principal != expected_principal
        {
            return Err(StoreError::Environment(format!(
                "database authenticated as {actual_principal:?}; expected managed role \
                 {expected_principal:?}"
            )));
        }
        Ok(())
    }

    /// Attach a complete, locally verified active profile runtime. Test entry
    /// point; production calls [`Store::with_profile_resolver`].
    pub fn with_profile_runtime(mut self, runtime: ProfileRuntime) -> Store {
        self.profile.runtime = runtime;
        self
    }

    /// Let a write resolve the runtime of its project's active profile, so
    /// the caller need not read the profile in a transaction of its own
    /// first. The write reads the profile as it opens; only when that is not
    /// the profile this store already holds a runtime for does it end its
    /// transaction, call the resolver with no transaction open, and open
    /// again. A failure the resolver returns fails the write.
    pub fn with_profile_resolver(
        mut self,
        resolver: impl FnMut(ProjectProfile) -> Result<ProfileRuntime> + Send + 'static,
    ) -> Store {
        self.profile.resolver = Some(Box::new(resolver));
        self
    }

    /// Attach hooks for focused hook-runner tests. The runtime stops counting
    /// as verified, so a custom profile's writes fail before mutation.
    #[cfg(feature = "test-support")]
    pub fn with_hooks(mut self, hooks: crate::hooks::HookRunner) -> Store {
        self.profile.runtime.set_test_hooks(hooks);
        self
    }

    /// Take the post-write hook failures of the writes made since the last
    /// call, for the caller to report.
    pub fn take_post_write_hook_diagnostics(&mut self) -> Vec<PostWriteHookDiagnostic> {
        std::mem::take(&mut self.post_write_hook_diagnostics)
    }

    /// Install the schema on an empty database, as used by `molds init`.
    pub fn schema_install(&mut self) -> Result<()> {
        ensure_write_allowed()?;
        crate::schema::install_schema(&mut self.connection)
    }

    /// Return the immutable identity of the connected installation.
    pub fn installation_id(&mut self) -> Result<InstallationId> {
        crate::schema::installation_id(&mut *self.connection)
    }
}
