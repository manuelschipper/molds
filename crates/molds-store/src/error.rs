//! `StoreError`: every store failure, its message, and its mapping to the
//! contract exit class (`StoreError::exit`).

use molds_contract::exit::Exit;
use molds_contract::results::ChangedScope;
use thiserror::Error;

/// Prose tail of a CAS conflict: how the current document differs from the
/// caller's base. How to retry depends on where the caller supplied its base
/// revision, so the caller adds that.
fn cas_conflict_detail(changed: &Option<ChangedScope>) -> String {
    let Some(changed) = changed else {
        return "; that base revision is not an earlier revision of this mold, so re-read it"
            .to_string();
    };
    // The scope is a net difference: revisions that undid each other leave
    // nothing to name.
    if changed.is_empty() {
        return "; the document equals that base again".to_string();
    }
    let mut scope = Vec::new();
    if changed.title {
        scope.push("title".to_string());
    }
    if changed.state {
        scope.push("state".to_string());
    }
    if !changed.fields.is_empty() {
        scope.push(format!("fields [{}]", changed.fields.join(", ")));
    }
    if !changed.sections.is_empty() {
        scope.push(format!("sections [{}]", changed.sections.join(", ")));
    }
    if !changed.edges.is_empty() {
        scope.push(format!("edges [{}]", changed.edges.join(", ")));
    }
    format!(
        "; since that base the document differs in {}",
        scope.join(", ")
    )
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("batch operation $[{index}] ({operation}): {source}")]
    BatchOperation {
        index: usize,
        operation: String,
        #[source]
        source: Box<StoreError>,
    },
    #[error("not found: {0}")]
    NotFound(String),
    #[error("mold {mold} projection is too large for one list page")]
    ProjectionTooLarge { mold: String },
    #[error("profile unavailable: project requires {expected}, caller supplied {supplied}")]
    ProfileUnavailable { expected: String, supplied: String },
    /// The caller's profile resolver could not build a runtime for the
    /// project's active profile: its package is missing, modified, or invalid
    /// on this machine.
    #[error("{0}")]
    ProfileRuntimeUnavailable(String),
    #[error(
        "CAS conflict: base revision {base}, current revision {current}{}",
        cas_conflict_detail(.changed)
    )]
    CasConflict {
        base: i64,
        current: i64,
        /// How the current document differs from the base. Absent when the
        /// base revision is not an earlier revision of this mold, which
        /// leaves nothing to diff.
        changed: Option<ChangedScope>,
        /// Whether `changed` overlaps the refused request's guarded writes to
        /// this mold: what its operations carrying a base revision write
        /// there. An unguarded section append is not counted. False without a
        /// `changed` to compare against.
        target_changed: bool,
    },
    #[error("transition {from:?} -> {to:?} is not allowed by this mold type's rules")]
    TransitionDenied { from: String, to: String },
    #[error(
        "state {state:?} is not an initial state, so this mold type's rules refuse creating a mold in it"
    )]
    InitialStateDenied { state: String },
    #[error(
        "edge {edge_type:?} to a mold of type {target_type:?} is not allowed by this mold type's rules"
    )]
    EdgeDenied {
        edge_type: String,
        target_type: String,
    },
    #[error(
        "profile {profile:?} owns this project's type and state vocabulary; activate a new profile or default instead"
    )]
    ProfileOwnsVocabulary { profile: String },
    #[error(
        "project {project:?} is archived and refuses writes; reads still work; run \
         `molds projects unarchive {project}` to write to it again"
    )]
    ProjectArchived { project: String },
    #[error("profile audit refused activation with {violations} violation(s)")]
    ProfileAuditFailed { violations: usize },
    #[error("hook {hook:?} vetoed the write: {message}")]
    HookVeto { hook: String, message: String },
    #[error("hook {hook:?} could not run: {message}")]
    HookExecution { hook: String, message: String },
    #[error("pre-write phase budget exceeded")]
    BudgetExceeded,
    #[error(
        "lease is held by {holder:?} until {deadline}{}",
        note.as_ref().map(|note| format!(" ({note:?})")).unwrap_or_default()
    )]
    LeaseHeld {
        /// The actor label the holder claimed under.
        holder: String,
        /// The lease's deadline when the claim was refused.
        deadline: String,
        /// The holder's `--note`, if it gave one.
        note: Option<String>,
    },
    #[error("invalid lease token format (expected the UUID a lease claim returned)")]
    InvalidLeaseToken,
    #[error("lease token is stale, expired, released, or does not apply to this mold")]
    LeaseStale,
    #[error(
        "idempotency key belongs to a different request; an uncertain retry must reuse the exact original request, while a new intent needs a fresh key"
    )]
    KeyMismatch,
    #[error("database is not initialized; run `init` first")]
    SchemaMissing,
    #[error(
        "database installation mismatch: configuration expects {expected}, connection reached {actual}"
    )]
    InstallationMismatch { expected: String, actual: String },
    #[error(
        "database schema is incompatible or incomplete: {detail}; \
         recreate the database, then run `init`"
    )]
    SchemaIncompatible { detail: String },
    #[error(
        "database schema {digest} needs an upgrade; run `molds init` with administrator authority \
         and the retained app URL (MOLDS_DATABASE_URL for operator-owned PostgreSQL); local init uses saved URLs"
    )]
    SchemaUpgradeRequired { digest: String },
    #[error(
        "schema upgrade timed out waiting for in-flight operations; stop callers, then retry \
         `molds init`; no schema changes were committed"
    )]
    SchemaUpgradeBusy,
    #[error("another `init` is running against this database; retry when it finishes")]
    InitLockBusy,
    #[error(
        "the project write lock is busy (another writer, its hooks, or another session holds \
         it); nothing was written; retry"
    )]
    WriteLockBusy,
    #[error("managed roles already exist")]
    RolesAlreadyProvisioned,
    #[error("managed roles are only partially provisioned")]
    RolesPartiallyProvisioned,
    /// The caller's input is malformed or violates a rule; the same request
    /// cannot succeed.
    #[error("invalid input: {0}")]
    Invalid(String),
    /// The connection, stored data, or local environment failed rather than
    /// the caller's input.
    #[error("{0}")]
    Environment(String),
    #[error("could not load system TLS root certificates: {0}")]
    TlsRoots(String),
    /// PostgreSQL refused the caller's own `sql` or `read` statement, such as
    /// a syntax error, a missing object or privilege, or an attempted write.
    /// Built only by [`StoreError::from_query`].
    #[error("invalid query: {0}")]
    Query(postgres::Error),
    #[error(transparent)]
    Db(#[from] postgres::Error),
}

impl StoreError {
    /// The failure of a read or write that reaches the current revision of a
    /// deleted mold: `revision` is its tombstone, where its history ends.
    pub(crate) fn mold_deleted(id: &str, revision: i64) -> StoreError {
        StoreError::NotFound(format!(
            "{id}, deleted at revision {revision}; its history stays readable with \
             `show {id} --revisions`"
        ))
    }

    /// Map store failures to the stable CLI exit classes.
    pub fn exit(&self) -> Exit {
        match self {
            StoreError::BatchOperation { source, .. } => source.exit(),
            StoreError::NotFound(_) => Exit::NotFound,
            StoreError::ProjectionTooLarge { .. } => Exit::ProjectionTooLarge,
            StoreError::ProjectArchived { .. } => Exit::ProjectArchived,
            StoreError::ProfileUnavailable { .. } | StoreError::ProfileRuntimeUnavailable(_) => {
                Exit::ProfileUnavailable
            }
            StoreError::CasConflict { .. } => Exit::CasConflict,
            StoreError::TransitionDenied { .. }
            | StoreError::InitialStateDenied { .. }
            | StoreError::EdgeDenied { .. }
            | StoreError::ProfileOwnsVocabulary { .. }
            | StoreError::ProfileAuditFailed { .. } => Exit::PolicyVeto,
            StoreError::HookVeto { .. } => Exit::PolicyVeto,
            StoreError::BudgetExceeded => Exit::BudgetExceeded,
            StoreError::LeaseHeld { .. } => Exit::LeaseHeld,
            StoreError::InvalidLeaseToken | StoreError::LeaseStale => Exit::LeaseStale,
            StoreError::KeyMismatch => Exit::KeyMismatch,
            StoreError::SchemaMissing
            | StoreError::InstallationMismatch { .. }
            | StoreError::SchemaIncompatible { .. }
            | StoreError::SchemaUpgradeRequired { .. }
            | StoreError::SchemaUpgradeBusy
            | StoreError::InitLockBusy
            | StoreError::WriteLockBusy
            | StoreError::RolesAlreadyProvisioned
            | StoreError::RolesPartiallyProvisioned
            | StoreError::HookExecution { .. }
            | StoreError::Environment(_)
            | StoreError::TlsRoots(_)
            | StoreError::Db(_) => Exit::Environment,
            StoreError::Invalid(_) | StoreError::Query(_) => Exit::Invalid,
        }
    }

    /// Whether this is a transient connection failure, which a read may
    /// repeat on a new connection: the server refused the connection, closed
    /// it during login (its authentication timeout ends the login without a
    /// message), or the connection dropped before a result returned,
    /// including a server shutting down, crashing, or starting up.
    ///
    /// Never a statement timeout or query cancellation (SQLSTATE 57014): that
    /// read was slow, and repeating it during an outage multiplies load. Never
    /// this process's own connect deadline (`connect_within`): a server
    /// silent for that long is not a brief hiccup, and the unanswered attempt
    /// holds its target anyway.
    pub fn is_transient_connection_failure(&self) -> bool {
        use postgres::error::SqlState;
        use std::io::ErrorKind;
        let StoreError::Db(error) = self else {
            return false;
        };
        if error.is_closed() {
            return true;
        }
        if let Some(code) = error.code() {
            return [
                SqlState::ADMIN_SHUTDOWN,
                SqlState::CRASH_SHUTDOWN,
                SqlState::CANNOT_CONNECT_NOW,
            ]
            .contains(code);
        }
        let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
        while let Some(cause) = current {
            if let Some(io) = cause.downcast_ref::<std::io::Error>() {
                return matches!(
                    io.kind(),
                    ErrorKind::ConnectionRefused
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::BrokenPipe
                        | ErrorKind::UnexpectedEof
                );
            }
            current = cause.source();
        }
        false
    }

    /// Classify a failure of a statement that runs the caller's `sql` or
    /// `read` query: errors the query itself caused are [`StoreError::Query`];
    /// cancellation and timeouts are retryable [`StoreError::Environment`];
    /// connection, authentication, TLS, and I/O failures carry no SQLSTATE
    /// of these classes and stay [`StoreError::Db`].
    pub(crate) fn from_query(error: postgres::Error) -> StoreError {
        if error.code() == Some(&postgres::error::SqlState::QUERY_CANCELED) {
            return StoreError::Environment(format!(
                "{}; query was canceled or timed out; retry; if this repeats, bound the scan with project_id",
                StoreError::Db(error).diagnostic_message()
            ));
        }
        let caused_by_query = error.code().is_some_and(|code| {
            let code = code.code();
            // Feature not supported, cardinality, data, transaction state
            // (read-only), invalid schema name, syntax or access rule,
            // program limit, PL/pgSQL raise, and the
            // object state a write to a non-updatable view reports.
            ["0A", "21", "22", "25", "3F", "42", "54", "P0"]
                .iter()
                .any(|class| code.starts_with(class))
                || code == "55000"
        });
        if caused_by_query {
            StoreError::Query(error)
        } else {
            StoreError::Db(error)
        }
    }

    /// Preserve actionable PostgreSQL causes without echoing URL passwords.
    pub fn diagnostic_message(&self) -> String {
        let error = match self {
            StoreError::BatchOperation {
                index,
                operation,
                source,
            } => {
                return format!(
                    "batch operation $[{index}] ({operation}): {}",
                    source.diagnostic_message()
                );
            }
            StoreError::Db(error) => error,
            StoreError::Query(error) => error,
            _ => return self.to_string(),
        };
        let mut messages = Vec::new();
        let mut current: &(dyn std::error::Error + 'static) = error;
        loop {
            let message = current.to_string();
            if message != "db error" && messages.last() != Some(&message) {
                messages.push(message);
            }
            let Some(source) = current.source() else {
                break;
            };
            current = source;
        }
        let prefix = if matches!(self, StoreError::Query(_)) {
            "invalid query"
        } else {
            "database error"
        };
        let detail = if messages.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}: {}", messages.join(": "))
        };
        crate::redact::redact_url_passwords(&detail)
    }
}

impl From<molds_contract::doc::ValidationError> for StoreError {
    fn from(e: molds_contract::doc::ValidationError) -> Self {
        StoreError::Invalid(e.to_string())
    }
}

impl From<molds_contract::doc::ParseError> for StoreError {
    fn from(e: molds_contract::doc::ParseError) -> Self {
        StoreError::Invalid(e.to_string())
    }
}

impl From<molds_contract::mold_id::MoldIdError> for StoreError {
    fn from(error: molds_contract::mold_id::MoldIdError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

impl From<molds_contract::project_name::ProjectNameError> for StoreError {
    fn from(error: molds_contract::project_name::ProjectNameError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

impl From<molds_contract::state_name::StateNameError> for StoreError {
    fn from(error: molds_contract::state_name::StateNameError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

impl From<molds_contract::type_name::TypeNameError> for StoreError {
    fn from(error: molds_contract::type_name::TypeNameError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

impl From<molds_contract::lease_purpose::LeasePurposeError> for StoreError {
    fn from(error: molds_contract::lease_purpose::LeasePurposeError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

impl From<molds_contract::edge_type::EdgeTypeError> for StoreError {
    fn from(error: molds_contract::edge_type::EdgeTypeError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

impl From<molds_contract::events::EventCursorError> for StoreError {
    fn from(error: molds_contract::events::EventCursorError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

impl From<molds_contract::revision::RevisionError> for StoreError {
    fn from(error: molds_contract::revision::RevisionError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

impl From<molds_contract::lease_ttl::LeaseTtlError> for StoreError {
    fn from(error: molds_contract::lease_ttl::LeaseTtlError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

impl From<molds_contract::page_limit::ListPageLimitError> for StoreError {
    fn from(error: molds_contract::page_limit::ListPageLimitError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

impl From<molds_contract::page_limit::EventsPageLimitError> for StoreError {
    fn from(error: molds_contract::page_limit::EventsPageLimitError) -> Self {
        StoreError::Invalid(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// The failure of a login whose server reads the startup message, sends
    /// `reply`, and closes the connection.
    fn login_answered_with(reply: Vec<u8>) -> StoreError {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut length = [0; 4];
            stream.read_exact(&mut length).unwrap();
            let mut startup = vec![0; u32::from_be_bytes(length) as usize - 4];
            stream.read_exact(&mut startup).unwrap();
            stream.write_all(&reply).unwrap();
        });
        crate::connect_postgres(&format!(
            "postgres://reader:secret@127.0.0.1:{port}/molds?sslmode=disable"
        ))
        .err()
        .expect("the server ends the login")
    }

    /// A FATAL `ErrorResponse` message with this SQLSTATE.
    fn fatal_error_response(code: &str) -> Vec<u8> {
        let mut fields = Vec::new();
        for (field, value) in [
            (b'S', "FATAL"),
            (b'V', "FATAL"),
            (b'C', code),
            (b'M', "ended"),
        ] {
            fields.push(field);
            fields.extend_from_slice(value.as_bytes());
            fields.push(0);
        }
        fields.push(0);
        let mut message = vec![b'E'];
        message.extend_from_slice(&(fields.len() as u32 + 4).to_be_bytes());
        message.extend_from_slice(&fields);
        message
    }

    #[test]
    fn transient_connection_failures_are_refusal_loss_and_shutdown_never_cancellation() {
        let released_port = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let refused = crate::connect_postgres(&format!(
            "postgres://reader:secret@127.0.0.1:{released_port}/molds?sslmode=disable"
        ))
        .err()
        .expect("nothing listens on a released port");
        assert!(refused.is_transient_connection_failure(), "{refused:?}");

        // The server's authentication timeout closes the login without a
        // message.
        let closed = login_answered_with(Vec::new());
        assert!(closed.is_transient_connection_failure(), "{closed:?}");

        for code in ["57P01", "57P03"] {
            let shutdown = login_answered_with(fatal_error_response(code));
            assert!(shutdown.is_transient_connection_failure(), "{shutdown:?}");
        }

        // Query cancellation and statement timeout share 57014, and a
        // rejected password is not a hiccup.
        for code in ["57014", "28P01"] {
            let refused_for_cause = login_answered_with(fatal_error_response(code));
            assert!(
                matches!(&refused_for_cause, StoreError::Db(error)
                    if error.code().map(|state| state.code()) == Some(code)),
                "{refused_for_cause:?}"
            );
            assert!(
                !refused_for_cause.is_transient_connection_failure(),
                "{refused_for_cause:?}"
            );
        }
        assert!(!StoreError::Environment("unanswered".into()).is_transient_connection_failure());
    }
}
