//! molds-store: persistence correctness. The schema and its gate, the write
//! paths (listed in `store/transaction.rs`), reads, events, leases, hooks, and
//! profile runtimes. No CLI concerns; `molds` renders what this returns.

#[cfg(not(unix))]
compile_error!("molds supports Unix only");

mod connection;
pub mod error;
mod extension_provision;
mod hooks;
mod process_tree;
mod profile_audit;
mod profile_runtime;
mod profile_subprocess;
mod provision;
mod query;
mod redact;
pub mod schema;
mod status;
mod store;
mod subprocess_run_directory;

pub use connection::{OperationConnection, SessionConnection, connect_postgres};
pub use extension_provision::{
    extension_schema_uninstall_sql, isolated_extension_schema_sql, shared_extension_schema_sql,
};
pub use hooks::{HookBudgets, HookCommand, HookRunner, ensure_write_allowed};
pub use profile_audit::run_profile_audit;
pub use profile_runtime::{ProfileRuntime, profile_package_digest};
pub use profile_subprocess::end_process_with_profile_subprocesses;
pub use provision::{
    EXTENSION_TIMEOUT, RolePasswords, derive_role_passwords, foreign_relations, provision_roles,
    provision_roles_once, reset_roles,
};
pub use query::{
    SQL_DEFAULT_BYTE_CAP, SQL_DEFAULT_ROW_CAP, SQL_DEFAULT_TIMEOUT_MS, SqlLimits, read_queries,
    sql_query,
};
pub use status::{
    ManagedRoleStatusProbe, StatusManagedRole, StatusProbe, connect_status,
    probe_connected_managed_role, probe_status, write_lock_held,
};
pub use store::{
    EventsFilter, PostWriteHookDiagnostic, ProjectRegistration, RawListPage, ReadSurface, Store,
};
pub use subprocess_run_directory::isolated_home;
