//! JSON-facing result types. Persistence code fills these in;
//! the CLI adds the top-level versioned envelope and renders them.
//!
//! Timestamps (every `*_at` field and `deadline`) are UTC strings from the
//! database clock with microseconds: `YYYY-MM-DDTHH:MM:SS.ffffffZ`.

use crate::doc::{Document, DocumentMeta, Section};
use crate::events::EventCursor;
use crate::exit::Exit;
use crate::hooks::HookPhase;
use crate::installation_id::InstallationId;
use crate::profiles::{ProfileAuditResult, ProfileHookBudgets, ProfilePackageSource, ProfilePin};
use crate::sha256::Sha256Digest;
use crate::transition_mode::TransitionMode;
use crate::{LeaseTtl, Revision};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use std::collections::BTreeMap;

/// Wire schema version: the `schema_version` of every result, error, and
/// warning envelope. Not the contract schema version, which
/// lives in `crate::schema`.
pub const WIRE_SCHEMA_VERSION: u32 = 1;
/// Maximum UTF-8 bytes in a `list --json` success envelope, excluding its LF;
/// mold-count limits live on `ListPageLimit`.
pub const LIST_PAGE_MAX_BYTES: usize = 256 * 1024;

/// The `show --json` result: a mold's document and its informational header.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShowResult {
    pub document: Document,
    pub meta: DocumentMeta,
}

/// The `docs <topic> --json` result: one documentation topic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicResult {
    pub name: String,
    pub contents: String,
}

/// One entry of the `docs --json` topic list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicSummaryResult {
    pub name: String,
    pub summary: String,
}

/// The success envelope: every `--json` result is wrapped as
/// `{schema_version, result}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonResult<T> {
    pub schema_version: u32,
    pub result: T,
}

/// The changed scope: how one revision of a mold differs from an earlier
/// one, the net difference between the two documents, not a log of what the
/// revisions in between touched. A `cas_conflict` reports this alongside
/// `target_changed` so a losing writer can tell whether any concurrent change
/// overlaps its guarded writes or invalidates the decision behind the write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangedScope {
    pub title: bool,
    pub state: bool,
    /// Field keys whose value was added, removed, or modified.
    pub fields: Vec<String>,
    /// Section names that were added, removed, or modified.
    pub sections: Vec<String>,
    /// Edge types whose outgoing edges were added or removed.
    pub edges: Vec<String>,
}

impl ChangedScope {
    pub fn is_empty(&self) -> bool {
        !self.title
            && !self.state
            && self.fields.is_empty()
            && self.sections.is_empty()
            && self.edges.is_empty()
    }
}

/// The error envelope written to stderr under `--json`: the error slug and exit
/// code of an [`Exit`], a message, and the detail fields some errors carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JsonError {
    schema_version: u32,
    error: String,
    exit_code: i32,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_cursor: Option<EventCursor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_revision: Option<Revision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changed: Option<ChangedScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_changed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mold: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    holder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deadline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

impl JsonError {
    pub fn from_exit(schema_version: u32, exit: Exit, message: String) -> Option<JsonError> {
        (exit != Exit::Ok).then(|| JsonError {
            schema_version,
            error: exit.slug().to_string(),
            exit_code: exit.code(),
            message,
            operation_index: None,
            start_cursor: None,
            current_revision: None,
            changed: None,
            target_changed: None,
            mold: None,
            holder: None,
            deadline: None,
            note: None,
        })
    }

    /// Attach who holds a lease and until when, for `lease_held`. `holder`
    /// is the actor label the holder claimed under; `deadline` is the lease's
    /// database-clock deadline as this error was made, which a `lease beat`
    /// moves; `note` is the holder's `--note`, absent when it gave none.
    pub fn with_lease_holder(
        mut self,
        holder: String,
        deadline: String,
        note: Option<String>,
    ) -> JsonError {
        self.holder = Some(holder);
        self.deadline = Some(deadline);
        self.note = note;
        self
    }

    pub fn with_mold(mut self, mold: String) -> JsonError {
        self.mold = Some(mold);
        self
    }

    pub fn with_operation_index(mut self, operation_index: usize) -> JsonError {
        self.operation_index = Some(operation_index);
        self
    }

    pub fn with_reset_start_cursor(mut self, start_cursor: EventCursor) -> JsonError {
        self.start_cursor = Some(start_cursor);
        self
    }

    /// Attach the conflict detail: how the current document differs from the
    /// caller's base, and whether that difference overlaps the request's
    /// guarded writes. Both are absent when the caller's base revision is not a real
    /// earlier revision, so nothing can be diffed.
    pub fn with_cas_conflict(
        mut self,
        current_revision: Revision,
        changed: Option<(ChangedScope, bool)>,
    ) -> JsonError {
        self.current_revision = Some(current_revision);
        (self.changed, self.target_changed) = changed.unzip();
        self
    }
}

/// A post-write hook warning, written to stderr after a write that committed
/// and whose post-write hook then failed. Its shape is the `warning` schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostWriteHookWarning {
    pub schema_version: u32,
    pub warning: String,
    pub hook: String,
    pub write_committed: bool,
    pub failure_event_recorded: bool,
}

/// The `create` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateResult {
    pub id: String,
    pub revision: Revision,
    pub changed: bool,
    pub reused: bool,
}

/// The write result of the single-mold verbs `title`, `state`, `set`, and
/// `section`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteResult {
    pub id: String,
    pub revision: Revision,
    pub changed: bool,
    pub reused: bool,
}

/// The result of `apply`. Replacing the whole document deletes whatever the
/// submitted document left out, so the result names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyResult {
    pub id: String,
    pub revision: Revision,
    pub changed: bool,
    pub removed: RemovedScope,
    pub reused: bool,
}

/// What a write deleted from a mold's document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovedScope {
    /// Field keys that were unset.
    pub fields: Vec<String>,
    /// Section names that were removed.
    pub sections: Vec<String>,
}

/// The `lease claim` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseClaimResult {
    pub token: String,
    pub id: String,
    pub purpose: String,
    pub claimed_revision: Revision,
    pub ttl_seconds: LeaseTtl,
    /// The deadline the claim set; a later `lease beat` moves the real one.
    pub deadline: String,
    /// Whether `token` holds the lease as this result is returned, by the
    /// database clock. A fresh claim is always live; a replayed one is live
    /// only while the lease it made has neither expired nor been released.
    pub live: bool,
    pub reused: bool,
    /// The holder's `--note`, or null when it gave none.
    pub note: Option<String>,
}

/// The `lease claim-next` result: the claimed lease, or null when no matching
/// unleased mold was available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseClaimNextResult {
    pub claim: Option<LeaseClaimResult>,
}

/// The `lease beat` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseBeatResult {
    pub token: String,
    pub ttl_seconds: LeaseTtl,
    pub deadline: String,
}

/// The `batch` result: the mold id each alias resolved to, the revision each
/// written mold reached, and one result per operation in input order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchResult {
    pub aliases: BTreeMap<String, String>,
    pub writes: BTreeMap<String, BatchWriteResult>,
    pub results: Vec<Value>,
    pub reused: bool,
}

/// One mold's outcome in a batch result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchWriteResult {
    pub revision: Revision,
    pub changed: bool,
}

/// A state definition: one state a type's molds may be in. A restricted type
/// creates molds only in initial states; the default is always one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateDefinition {
    pub name: String,
    pub is_default: bool,
    pub is_initial: bool,
}

/// A transition definition: one allowed state change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionDefinition {
    pub from: String,
    pub to: String,
}

/// An edge rule: molds of the type that holds it may start an edge of
/// `edge_type` to a mold of `target_type`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeRuleDefinition {
    pub edge_type: String,
    pub target_type: String,
}

/// A type definition: one kind of mold a project holds, with its own
/// transition mode, states, transitions, and edge rules. A project has
/// exactly one default type, which `create` uses when it names none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeDefinition {
    pub name: String,
    pub is_default: bool,
    pub transition_mode: TransitionMode,
    pub states: Vec<StateDefinition>,
    #[serde(default)]
    pub transitions: Vec<TransitionDefinition>,
    #[serde(default)]
    pub edge_rules: Vec<EdgeRuleDefinition>,
}

/// The `types list` result: every type of a project, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypesResult {
    pub types: Vec<TypeDefinition>,
}

/// The `states list` result: one type's transition mode, state definitions,
/// and transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatesResult {
    #[serde(rename = "type")]
    pub mold_type: String,
    pub transition_mode: TransitionMode,
    pub states: Vec<StateDefinition>,
    pub transitions: Vec<TransitionDefinition>,
}

/// The `types edges list` result: one type's transition mode, which decides
/// whether its edge rules are enforced, and the rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeRulesResult {
    #[serde(rename = "type")]
    pub mold_type: String,
    pub transition_mode: TransitionMode,
    pub edge_rules: Vec<EdgeRuleDefinition>,
}

/// The project schema: the database-observed half of `molds schema --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSchema {
    pub installation_id: InstallationId,
    pub project: String,
    pub profile: ProjectProfile,
    pub types: Vec<TypeDefinition>,
    pub edge_types: Vec<String>,
}

/// A project's active profile: its profile pin, configuration, config hash
/// (SHA-256 of the configuration JSON), and hook budgets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectProfile {
    pub pin: ProfilePin,
    pub config: Value,
    pub config_hash: Sha256Digest,
    pub hook_budgets: ProfileHookBudgets,
    pub activated_at: String,
    pub activated_by: String,
}

/// Profile local state: whether the package a project pins is present and
/// unmodified on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileLocalState {
    BuiltIn,
    Ready,
    Missing,
    Modified,
}

impl ProfileLocalState {
    /// Built-in and ready profiles permit writes; missing and modified profiles do not.
    pub fn write_ready(self) -> bool {
        matches!(self, ProfileLocalState::BuiltIn | ProfileLocalState::Ready)
    }
}

/// One hook of the active profile, as listed by `profile show`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileHookSummary {
    pub phase: HookPhase,
    pub name: String,
    pub timeout_seconds: u64,
}

/// The `profile show` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileShowResult {
    pub project: String,
    pub active: ProjectProfile,
    pub types: Vec<TypeDefinition>,
    pub hooks: Vec<ProfileHookSummary>,
    pub profile_local: ProfileLocalState,
}

/// The `profile install` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileInstallResult {
    pub pin: ProfilePin,
    #[serde(flatten)]
    pub source: ProfilePackageSource,
    pub installed: bool,
}

/// The `profile remove` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileRemoveResult {
    pub pin: ProfilePin,
    pub removed: bool,
    pub forced: bool,
}

/// The `profile activate` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileActivateResult {
    pub project: String,
    pub previous: ProfilePin,
    pub active: ProfilePin,
    pub config_hash: Sha256Digest,
    pub changed: bool,
    /// Whether the profile's audit command ran. False when the profile
    /// declares none, for `default`, and when nothing changed.
    pub audited: bool,
    pub reused: bool,
}

/// The `profile audit` result: the candidate profile's audit result and the
/// renames its activation would apply before auditing, empty unless the
/// candidate declares renames from the project's active version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileAuditReport {
    #[serde(flatten)]
    pub audit: ProfileAuditResult,
    pub renames: Vec<PlannedRename>,
}

/// One rename a profile activation applies, and how many molds it moves,
/// deleted ones included. A type rename names the old type and its new name
/// `to`; a state rename names its type as the candidate declares it, the old
/// `state`, and its new name `to`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedRename {
    #[serde(rename = "type")]
    pub mold_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub to: String,
    pub molds: u64,
}

/// The `states rename` and `types rename` result. `molds` counts the molds
/// the rename moved, deleted ones included: a state rename gives each one
/// revision, while a type rename gives none, because a mold's type is not part
/// of its document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameResult {
    pub changed: bool,
    pub reused: bool,
    pub molds: u64,
}

/// The change result of type and state administration (`types`, `states`),
/// which produces no mold revision to report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeResult {
    pub changed: bool,
    pub reused: bool,
}

/// The `lease release` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseReleaseResult {
    pub released: bool,
    pub reused: bool,
}

/// The `init` result. `backup` is the archive local `init` wrote before
/// upgrading the schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitResult {
    pub database_url: Option<String>,
    pub backup: Option<String>,
}

/// The `local backup` result. `server_running` is the restored server state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalBackupResult {
    pub archive: String,
    pub server_running: bool,
}

/// One pre-upgrade backup file local `init` wrote to `~/.molds/backups/`.
/// `source_digest` is the schema digest of the database it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalUpgradeBackup {
    pub path: String,
    pub created_at: String,
    pub source_digest: Sha256Digest,
    pub bytes: u64,
}

/// The `local backups list` result, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalBackupsListResult {
    pub backups: Vec<LocalUpgradeBackup>,
}

/// The `local backups prune` result, each list oldest first. With `dry_run`,
/// `pruned` names the files a run without it would delete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalBackupsPruneResult {
    pub kept: Vec<LocalUpgradeBackup>,
    pub pruned: Vec<LocalUpgradeBackup>,
    pub dry_run: bool,
}

/// The `local stop` result, including an already stopped server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalStopResult {
    pub stopped: bool,
}

/// The `projects create` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCreateResult {
    pub project: String,
    pub profile: ProfilePin,
    pub registered: bool,
}

/// The `projects archive` and `projects unarchive` result. `archived` is the
/// project's state after the request; `changed` is false when it was already
/// in that state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectArchiveResult {
    pub project: String,
    pub archived: bool,
    pub changed: bool,
    pub reused: bool,
}

/// How the database schema the database records compares to the one this
/// build supports, as reported by `status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusCompatibility {
    Compatible,
    Missing,
    Incompatible,
    Unknown,
}

/// Which step of project selection chose the project: `--project`,
/// `MOLDS_PROJECT`, or a `.molds-project` binding file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSource {
    Explicit,
    Environment,
    Directory,
}

/// Where the app database URL came from: `MOLDS_DATABASE_URL`, which wins
/// when set, or the credential file `~/.molds/database-url` local `init` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatabaseUrlSource {
    Environment,
    CredentialFile,
}

/// A status issue: one reason `status` reports the installation unhealthy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusIssue {
    ConfigurationInvalid,
    BindingInvalid,
    DatabaseUnreachable,
    DatabaseUnreadable,
    SchemaMissing,
    SchemaIncompatible,
    AuthorityMismatch,
    WriteLockHeld,
    ProjectInvalid,
    ProjectMissing,
    ProjectArchived,
    ProfileUnavailable,
}

/// The `status` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusResult {
    /// Empty means healthy; any issue means unhealthy.
    pub issues: Vec<StatusIssue>,
    pub configuration_valid: bool,
    /// Null when neither source supplies a database URL.
    pub database_url_source: Option<DatabaseUrlSource>,
    pub database_reachable: Option<bool>,
    pub managed_roles_valid: Option<bool>,
    pub installation_id: Option<InstallationId>,
    pub supported_public_api_version: i32,
    /// The schema digest this binary requires a database to record.
    pub supported_schema_digest: Sha256Digest,
    pub compatibility: StatusCompatibility,
    pub project: Option<String>,
    pub project_source: Option<ProjectSource>,
    pub project_readable: Option<bool>,
    pub profile: Option<ProjectProfile>,
    pub profile_local: Option<ProfileLocalState>,
    pub binding_file: Option<String>,
    pub extensions_enumerable: bool,
}

/// One mold of a `list` page. Fields and sections are present only when the
/// request projected them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListMold {
    pub id: String,
    pub title: String,
    #[serde(rename = "type")]
    pub mold_type: String,
    pub state: String,
    pub revision: Revision,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sections: Option<Vec<Section>>,
}

/// The `list` result: one page of molds and its continuation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListResult<R = ListMold> {
    pub molds: Vec<R>,
    pub has_more: bool,
    pub next_after: Option<String>,
}

/// Bytes the `list --json` success envelope adds around its comma-joined
/// molds, excluding the LF, so the store can hold a whole page to
/// `LIST_PAGE_MAX_BYTES`. `next_after` is the continuation mold ID.
pub fn list_envelope_overhead(next_after: Option<&str>) -> usize {
    let envelope = JsonResult {
        schema_version: WIRE_SCHEMA_VERSION,
        result: ListResult::<ListMold> {
            molds: Vec::new(),
            has_more: next_after.is_some(),
            next_after: next_after.map(str::to_string),
        },
    };
    serde_json::to_vec(&envelope)
        .expect("list envelope serializes")
        .len()
}

/// One event of a project stream. The session principal (`session_principal`)
/// is the database role that appended it; `actor` is the declared actor label.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub cursor: EventCursor,
    pub seq: i64,
    pub event_type: String,
    pub mold: Option<String>,
    pub payload: Value,
    pub actor: String,
    pub session_principal: String,
    pub created_at: String,
}

/// One revision of a mold, as listed by `show --revisions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevisionInfo {
    pub revision: Revision,
    pub content_hash: String,
    pub actor: String,
    pub created_at: String,
    /// Whether this revision is the tombstone `delete` left: the mold's last.
    pub deleted: bool,
}

/// The `events` result: one page of events and its cursors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsResult {
    pub events: Vec<Event>,
    pub start_cursor: EventCursor,
    pub resume_cursor: EventCursor,
    pub reset_required: bool,
    pub has_earlier: bool,
    pub has_more: bool,
}

/// The `events emit` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmitResult {
    pub cursor: EventCursor,
    pub seq: i64,
    pub reused: bool,
}

/// Why a query result is incomplete: the row cap or the byte cap stopped it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqlTruncation {
    RowCap,
    ByteCap,
}

/// The `sql` result. Each row is the JSON text PostgreSQL produced, passed
/// through undecoded: a `numeric` keeps every digit and nesting has no reader
/// limit.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqlQueryResult {
    pub rows: Vec<Box<RawValue>>,
    pub truncation: Option<SqlTruncation>,
}

/// The `read` result. Results retain request order; null truncation means that
/// query is complete.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadResult {
    pub results: Vec<NamedReadResult>,
}

/// One named query's rows in a read result.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedReadResult {
    pub name: String,
    pub rows: Vec<Box<RawValue>>,
    pub truncation: Option<SqlTruncation>,
}
