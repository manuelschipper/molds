//! The canonical product name `molds` and the operational names built on it:
//! environment variables, the config dot-dir, the project binding file, the
//! package manifest file, the extension command prefix, installation-scoped
//! database role names, and the events channel.
//!
//! Every name but the database role name is a whole literal, so a value seen
//! in `env`, a log, a directory listing, or `pg_listening_channels()` greps
//! back to its owner. Help text, docs, and messages spell the same names
//! literally.
//!
//! Deliberately NOT derived from [`NAME`]: the document-grammar
//! tokens (`<!-- molds:...`) in [`crate::doc`] — the grammar is frozen
//! wire, and a product rename must never change how documents
//! materialize or parse.

/// The canonical product name.
pub const NAME: &str = "molds";

/// App-role connection URL. Set by the operator (or injected into hooks,
/// profile commands, and extensions); every ordinary command connects with it.
pub const MOLDS_DATABASE_URL: &str = "MOLDS_DATABASE_URL";

/// Administrator connection URL. Set by the operator per command; trusted only
/// by `init` and administration commands, and removed from every child process.
pub const MOLDS_ADMIN_URL: &str = "MOLDS_ADMIN_URL";

/// Ext-role connection URL. Injected into extensions; trusted by nested molds
/// commands only alongside [`MOLDS_INTERNAL_EXTENSION`].
pub const MOLDS_EXT_URL: &str = "MOLDS_EXT_URL";

/// Read-only-role connection URL. Injected into post-write hooks and profile
/// commands; trusted by nested molds commands alongside [`MOLDS_INTERNAL_HOOK`]
/// for post-write hooks or [`MOLDS_INTERNAL_PROFILE_COMMAND`].
pub const MOLDS_RO_URL: &str = "MOLDS_RO_URL";

/// Installation identity. Injected into hooks, auditors, extensions, and
/// profile commands; trusted by nested molds commands running as a child
/// runtime instead of discovering the installation from the database.
pub const MOLDS_INSTALLATION_ID: &str = "MOLDS_INSTALLATION_ID";

/// Selected project. Set by the user or injected into child processes; project
/// selection trusts it after `--project`.
pub const MOLDS_PROJECT: &str = "MOLDS_PROJECT";

/// Revision and event actor label. Set by the user or injected into child
/// processes; recorded on writes, never used for authentication.
pub const MOLDS_ACTOR: &str = "MOLDS_ACTOR";

/// Path of the running molds executable. Injected into hooks, auditors,
/// extensions, and profile commands for nested invocations; molds never reads it.
pub const MOLDS_BIN: &str = "MOLDS_BIN";

/// Pre-write hook marker. Set by molds for pre-write hooks and auditors and
/// inherited by their descendants; trusted to refuse writes and to serve reads
/// through `api_v1`.
pub const MOLDS_IN_HOOK: &str = "MOLDS_IN_HOOK";

/// Hook nesting depth. Set by molds for hooks to the number of hooks the
/// process runs inside, `1` for a hook of an ordinary write, and inherited by
/// nested molds commands; trusted to refuse a write whose hooks would nest
/// deeper than the bound.
pub const MOLDS_HOOK_DEPTH: &str = "MOLDS_HOOK_DEPTH";

/// Hook deadline: when the hook will be stopped, in milliseconds since the
/// Unix epoch. Set by molds for hooks and inherited by nested molds commands;
/// trusted to give the hooks of a nested write no longer than that.
pub const MOLDS_HOOK_DEADLINE: &str = "MOLDS_HOOK_DEADLINE";

/// Internal hook-child marker (`1`). Set by molds for hooks and auditors;
/// trusted by nested molds commands to refuse extension authority and select
/// the injected app or read-only URL for each allowed request.
pub const MOLDS_INTERNAL_HOOK: &str = "MOLDS_INTERNAL_HOOK";

/// Internal extension-child marker (`1`). Set by molds for extensions; trusted
/// by nested molds commands to route ext work and their own read-only queries
/// (`sql`/`read`) to [`MOLDS_EXT_URL`], while child runtimes they start still
/// receive the derived read-only role.
pub const MOLDS_INTERNAL_EXTENSION: &str = "MOLDS_INTERNAL_EXTENSION";

/// Internal profile-command marker (`1`). Set by molds for profile commands;
/// trusted by nested molds commands to refuse extension authority and route
/// read-only work to [`MOLDS_RO_URL`].
pub const MOLDS_INTERNAL_PROFILE_COMMAND: &str = "MOLDS_INTERNAL_PROFILE_COMMAND";

/// Child runtime markers: molds sets exactly one on a child it spawns and
/// removes the others.
pub const CHILD_RUNTIME_MARKERS: [&str; 3] = [
    MOLDS_INTERNAL_HOOK,
    MOLDS_INTERNAL_EXTENSION,
    MOLDS_INTERNAL_PROFILE_COMMAND,
];

/// Removed from every child environment before molds sets the variables that
/// child may have: the database URLs and the child runtime markers.
pub const CHILD_ENVIRONMENT_REMOVED: [&str; 7] = [
    MOLDS_ADMIN_URL,
    MOLDS_DATABASE_URL,
    MOLDS_EXT_URL,
    MOLDS_RO_URL,
    MOLDS_INTERNAL_HOOK,
    MOLDS_INTERNAL_EXTENSION,
    MOLDS_INTERNAL_PROFILE_COMMAND,
];

/// Persistent operational asset root. Injected into extensions; molds never
/// reads it.
pub const MOLDS_EXTENSION_STATE_DIR: &str = "MOLDS_EXTENSION_STATE_DIR";

/// Installed profile package root. Injected into profile commands; trusted by a
/// nested `profile activate` to resolve installed packages.
pub const MOLDS_HOST_PROFILES_DIR: &str = "MOLDS_HOST_PROFILES_DIR";

/// Profile package root. Set by the user or injected into child processes to
/// pin the active package snapshot; trusted by config discovery.
pub const MOLDS_PROFILES_DIR: &str = "MOLDS_PROFILES_DIR";

/// PostgreSQL download cache directory. Set by the user; local mode keeps the
/// verified PostgreSQL archives it downloads there, shared by every molds home on the
/// machine, instead of the platform cache directory's `molds`. Not in
/// [`CHILD_ENVIRONMENT_REMOVED`]: that list holds the database URLs and child
/// runtime markers, and this names a non-secret directory whose archives are
/// checked against the pinned digest on every use. A child runtime inherits
/// it but never installs PostgreSQL: it connects with injected URLs.
pub const MOLDS_POSTGRES_CACHE_DIR: &str = "MOLDS_POSTGRES_CACHE_DIR";

/// PostgreSQL channel used as the event-follow wake-up hint; `api_v1` SQL
/// notifies the same literal.
pub const EVENTS_CHANNEL: &str = "molds_events";

/// Config dot-dir: the directory under the user's home that holds the molds
/// configuration and, by default, installed profile packages.
pub const CONFIG_DOT_DIR: &str = ".molds";

/// Credential file in the config dot-dir: the app URL plus LF, owner-only.
/// Local `init` writes it; a top-level process without
/// [`MOLDS_DATABASE_URL`] reads it.
pub const DATABASE_URL_FILE: &str = "database-url";

/// Project binding file: a file of exactly `<project>` plus LF that selects
/// the project for its directory and descendants, after `--project` and
/// [`MOLDS_PROJECT`].
pub const PROJECT_BINDING_FILE: &str = ".molds-project";

/// Package manifest file at the root of every package; its shape is
/// `crate::profiles::PackageManifest`.
pub const PACKAGE_MANIFEST_FILE: &str = "molds-package.json";

/// Extension command prefix: an executable named `<prefix><verb>` on PATH
/// is an extension command, e.g. `molds-standup`.
pub const EXTENSION_COMMAND_PREFIX: &str = "molds-";

/// Installation-scoped database role name `molds_<installation id>_<role>`
/// for a role key: `app`, `ext`, or `ro`.
pub fn role_name(installation_id: &str, role: &str) -> String {
    format!("{NAME}_{installation_id}_{role}")
}
