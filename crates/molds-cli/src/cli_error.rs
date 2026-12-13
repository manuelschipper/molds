//! CLI error mapping: how store, config, and package errors become an exit
//! code, a JSON error envelope, and recovery text.

use crate::builtin_docs::DocsError;
use crate::config::{ConfigError, describe_database_url_source};
use crate::profile_package::PackageError;
use molds_contract::Revision;
use molds_contract::events::EventCursor;
use molds_contract::exit::Exit;
use molds_contract::results::{ChangedScope, DatabaseUrlSource, JsonError, WIRE_SCHEMA_VERSION};
use molds_store::error::StoreError;
use thiserror::Error;

#[derive(Debug, Error)]
#[error("{message}")]
pub struct CliError {
    pub exit: Exit,
    message: String,
    start_cursor: Option<Box<EventCursor>>,
    operation_index: Option<usize>,
    conflict: Option<Box<CasConflictDetail>>,
    projection_mold: Option<String>,
    /// `lease_held` detail: the holder's actor label, the lease deadline, and
    /// the holder's note.
    lease_holder: Option<Box<(String, String, Option<String>)>>,
    /// Whether a wrong database URL can cause this failure, so its message
    /// should name where the URL came from
    /// ([`CliError::naming_database_url_source`]).
    database_url_failure: bool,
    /// Whether the store classed this failure as transient, so a one-shot
    /// read may repeat it ([`StoreError::is_transient_connection_failure`]).
    transient_connection_failure: bool,
    /// Whether this failure could occur after a write reached PostgreSQL, so
    /// a write command's recovery text must warn that the outcome may be
    /// uncertain instead of treating it as failed closed.
    uncertain_write_outcome: bool,
}

/// `cas_conflict` detail.
#[derive(Debug)]
struct CasConflictDetail {
    current_revision: i64,
    /// When the caller's base revision is diffable: how the document differs
    /// from it, and whether that difference overlaps the request's guarded
    /// writes.
    changed: Option<(ChangedScope, bool)>,
}

impl CliError {
    pub(crate) fn diagnostic_message(&self) -> &str {
        &self.message
    }

    pub(crate) fn is_transient_connection_failure(&self) -> bool {
        self.transient_connection_failure
    }

    /// The same failure, classified as before, under another message.
    pub(crate) fn with_message(&self, message: String) -> CliError {
        CliError {
            exit: self.exit,
            message,
            start_cursor: None,
            operation_index: None,
            conflict: None,
            projection_mold: None,
            lease_holder: None,
            database_url_failure: self.database_url_failure,
            transient_connection_failure: self.transient_connection_failure,
            uncertain_write_outcome: self.uncertain_write_outcome,
        }
    }

    pub fn render(&self, json: bool) -> String {
        if json {
            let mut error =
                JsonError::from_exit(WIRE_SCHEMA_VERSION, self.exit, self.message.clone())
                    .expect("error exits always have an envelope");
            if let Some(start_cursor) = &self.start_cursor {
                error = error.with_reset_start_cursor(start_cursor.as_ref().clone());
            }
            if let Some(operation_index) = self.operation_index {
                error = error.with_operation_index(operation_index);
            }
            if let Some(conflict) = &self.conflict {
                error = error.with_cas_conflict(
                    Revision::from_i64(conflict.current_revision)
                        .expect("CAS current revision is positive"),
                    conflict.changed.clone(),
                );
            }
            if let Some(mold) = &self.projection_mold {
                error = error.with_mold(mold.clone());
            }
            if let Some(lease_holder) = &self.lease_holder {
                let (holder, deadline, note) = lease_holder.as_ref();
                error = error.with_lease_holder(holder.clone(), deadline.clone(), note.clone());
            }
            format!(
                "{}\n",
                serde_json::to_string(&error).expect("error envelopes serialize")
            )
        } else {
            format!("{}\n", self.message)
        }
    }

    pub(crate) fn environment(error: impl ToString) -> CliError {
        CliError {
            exit: Exit::Environment,
            message: error.to_string(),
            start_cursor: None,
            operation_index: None,
            conflict: None,
            projection_mold: None,
            lease_holder: None,
            database_url_failure: false,
            transient_connection_failure: false,
            uncertain_write_outcome: false,
        }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> CliError {
        CliError {
            exit: Exit::Invalid,
            message: message.into(),
            start_cursor: None,
            operation_index: None,
            conflict: None,
            projection_mold: None,
            lease_holder: None,
            database_url_failure: false,
            transient_connection_failure: false,
            uncertain_write_outcome: false,
        }
    }

    pub(crate) fn reset_required(start_cursor: EventCursor) -> CliError {
        CliError {
            exit: Exit::ResetRequired,
            message: format!(
                "event cursor reset required; discard derived state and rebuild from {:?}",
                start_cursor.to_string()
            ),
            start_cursor: Some(Box::new(start_cursor)),
            operation_index: None,
            conflict: None,
            projection_mold: None,
            lease_holder: None,
            database_url_failure: false,
            transient_connection_failure: false,
            uncertain_write_outcome: false,
        }
    }

    pub(crate) fn profile_unavailable(message: impl Into<String>) -> CliError {
        CliError {
            exit: Exit::ProfileUnavailable,
            message: message.into(),
            start_cursor: None,
            operation_index: None,
            conflict: None,
            projection_mold: None,
            lease_holder: None,
            database_url_failure: false,
            transient_connection_failure: false,
            uncertain_write_outcome: false,
        }
    }

    /// Name where the database URL came from on a failure a wrong URL can
    /// cause, such as a stale `MOLDS_DATABASE_URL` overriding the credential
    /// file, so the reader knows what to unset or fix.
    pub(crate) fn naming_database_url_source(mut self, source: DatabaseUrlSource) -> CliError {
        if self.database_url_failure {
            self.message.push_str(&format!(
                " (database URL: {})",
                describe_database_url_source(source)
            ));
        }
        self
    }

    /// Finish a CAS conflict's message with what to do next. When the changes
    /// since the base do not overlap this request's guarded writes, the message
    /// offers the retry spelling (in the form this command accepts) with advice
    /// to use it only if the caller's decision still holds given what changed,
    /// and otherwise to re-read; when they overlap, it directs the caller to
    /// re-read.
    pub(crate) fn with_cas_retry(mut self, guard: RevisionGuard) -> CliError {
        if let Some(conflict) = &self.conflict
            && let Some((changed, target_changed)) = &conflict.changed
        {
            let current = conflict.current_revision;
            let retry = match guard {
                RevisionGuard::Flag => format!("--base-revision {current}"),
                RevisionGuard::RebasableFlag => {
                    format!("--base-revision {current} or pass --rebase")
                }
                RevisionGuard::BatchField => format!("base_revision {current} or pass --rebase"),
                RevisionGuard::DocumentHeader => format!("header revision {current}"),
            };
            self.message.push_str(&match (target_changed, guard) {
                (true, RevisionGuard::DocumentHeader) => {
                    "; re-read the mold and reapply your edit, because apply writes the whole \
                     document"
                        .to_string()
                }
                (true, _) => "; that overlaps this request's guarded writes, so re-read the mold \
                     before writing again"
                    .to_string(),
                (false, _) if changed.is_empty() => format!(
                    "; retry with {retry} only if your decision still holds; otherwise re-read"
                ),
                (false, _) => format!(
                    "; none of that overlaps this request's guarded writes; retry with {retry} \
                     only if your decision still holds given what changed; otherwise re-read"
                ),
            });
        }
        self
    }

    /// Marks this failure as having failed closed before a write reached
    /// PostgreSQL, so write-command recovery text will not call its outcome
    /// uncertain.
    pub(crate) fn failed_closed(mut self) -> CliError {
        self.uncertain_write_outcome = false;
        self
    }

    /// Finish an uncertain `environment` failure on a write command with
    /// recovery text warning that the write may have committed and telling the
    /// caller how to recover without duplicating the mutation.
    pub(crate) fn with_write_environment_recovery(mut self, recovery: WriteRecovery) -> CliError {
        if self.exit == Exit::Environment && self.uncertain_write_outcome {
            match recovery {
                WriteRecovery::None => {}
                WriteRecovery::KeyedWrite => {
                    self.message.push_str(
                        "; write outcome may be uncertain; replay the exact same request with \
                         the same --idempotency-key",
                    );
                }
                WriteRecovery::UnkeyedWrite => {
                    self.message.push_str(
                        "; write outcome may be uncertain; read durable state before retrying \
                         (for future writes, pass --idempotency-key before sending so an \
                         uncertain retry can replay the exact same request)",
                    );
                }
                WriteRecovery::KeylessWrite => {
                    self.message.push_str(
                        "; write outcome may be uncertain; read durable state before retrying",
                    );
                }
            }
        }
        self
    }
}

/// Whether a command writes durable state and whether this invocation supplied
/// `--idempotency-key`, so an uncertain `environment` failure can tell the
/// caller how to recover without duplicating the write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriteRecovery {
    None,
    KeyedWrite,
    UnkeyedWrite,
    /// A write command that does not accept `--idempotency-key`
    /// (`projects create`, `lease beat`).
    KeylessWrite,
}

/// Where a command takes the base revision that guards its write.
#[derive(Clone, Copy)]
pub(crate) enum RevisionGuard {
    Flag,
    /// A flag on a verb that also takes `--rebase`.
    RebasableFlag,
    BatchField,
    DocumentHeader,
}

impl From<StoreError> for CliError {
    fn from(error: StoreError) -> Self {
        fn operation_index(error: &StoreError) -> Option<usize> {
            match error {
                StoreError::BatchOperation { index, .. } => Some(*index),
                _ => None,
            }
        }

        fn conflict(error: &StoreError) -> Option<CasConflictDetail> {
            match error {
                StoreError::BatchOperation { source, .. } => conflict(source),
                StoreError::CasConflict {
                    current,
                    changed,
                    target_changed,
                    ..
                } => Some(CasConflictDetail {
                    current_revision: *current,
                    changed: changed.clone().map(|changed| (changed, *target_changed)),
                }),
                _ => None,
            }
        }

        fn innermost(error: &StoreError) -> &StoreError {
            match error {
                StoreError::BatchOperation { source, .. } => innermost(source),
                error => error,
            }
        }

        let conflict = conflict(&error).map(Box::new);
        let operation_index = operation_index(&error);
        let projection_mold = match &error {
            StoreError::ProjectionTooLarge { mold } => Some(mold.clone()),
            _ => None,
        };
        let lease_holder = match &error {
            StoreError::LeaseHeld {
                holder,
                deadline,
                note,
            } => Some(Box::new((holder.clone(), deadline.clone(), note.clone()))),
            _ => None,
        };
        let database_url_failure = wrong_database_url_can_cause(innermost(&error));
        let transient_connection_failure = error.is_transient_connection_failure();
        let uncertain_write_outcome = may_have_committed(innermost(&error));
        let mut exit = error.exit();
        let mut message = error.diagnostic_message();
        match innermost(&error) {
            // Every command resolves its runtime from the project's own pin
            // just before writing, so the store can only meet a different pin
            // when an activation committed in between. Nothing is missing and
            // the unchanged command succeeds on retry.
            StoreError::ProfileUnavailable { .. } => {
                exit = Exit::Environment;
                message = format!(
                    "the project's active profile changed while this command was starting \
                     ({message}); nothing was written; retry"
                );
            }
            StoreError::HookExecution { .. } => {
                message.push_str("; nothing was written; retry");
            }
            StoreError::ProjectionTooLarge { mold } => message.push_str(&format!(
                "; omit --fields, select fewer --section values, or use `molds show {mold}`"
            )),
            StoreError::RolesAlreadyProvisioned => message.push_str(
                "; supply MOLDS_DATABASE_URL to reconcile them, or run \
                 `molds init --reset-credentials` to replace their credentials",
            ),
            StoreError::RolesPartiallyProvisioned => message.push_str(
                "; run `molds init --reset-credentials` to repair and replace their credentials",
            ),
            _ => {}
        }
        CliError {
            exit,
            message,
            start_cursor: None,
            operation_index,
            conflict,
            projection_mold,
            lease_holder,
            database_url_failure,
            transient_connection_failure,
            uncertain_write_outcome,
        }
    }
}

/// Whether a store failure can occur after a write reached PostgreSQL, leaving
/// its commit outcome uncertain. Pre-commit failures such as a busy project
/// lock, a changed profile pin, a pre-write hook execution failure, TLS setup,
/// and schema-gate rejections fail closed before commit.
fn may_have_committed(error: &StoreError) -> bool {
    matches!(error, StoreError::Db(_) | StoreError::Environment(_))
}

/// Whether a wrong database URL can cause this failure of an established
/// connection: the database it reached is not initialized, belongs to another
/// installation, or records a schema this binary cannot open. Failing to
/// establish the connection is [`ConfigError::Connect`].
fn wrong_database_url_can_cause(error: &StoreError) -> bool {
    matches!(
        error,
        StoreError::SchemaMissing
            | StoreError::SchemaIncompatible { .. }
            | StoreError::SchemaUpgradeRequired { .. }
            | StoreError::InstallationMismatch { .. }
    )
}

impl From<ConfigError> for CliError {
    fn from(error: ConfigError) -> Self {
        match error {
            // Configuration and connection setup fail before any write reaches
            // PostgreSQL, so they always fail closed.
            ConfigError::Store(error) => CliError {
                uncertain_write_outcome: false,
                ..error.into()
            },
            ConfigError::Connect(error) => CliError {
                database_url_failure: true,
                uncertain_write_outcome: false,
                ..error.into()
            },
            ConfigError::Db(error) => CliError {
                uncertain_write_outcome: false,
                ..StoreError::Db(error).into()
            },
            ConfigError::MissingProject
            | ConfigError::InvalidLocalBackupDestination(_)
            | ConfigError::InvalidActor(_)
            | ConfigError::BindingInvalid { .. }
            | ConfigError::EmptyProject
            | ConfigError::InvalidProject
            | ConfigError::ProjectMismatch { .. } => CliError::invalid(error.to_string()),
            ConfigError::AuthorityPrincipalMismatch { .. } => CliError {
                database_url_failure: true,
                ..CliError::environment(error)
            },
            error => CliError::environment(error),
        }
    }
}

impl From<DocsError> for CliError {
    fn from(error: DocsError) -> Self {
        CliError::invalid(error.to_string())
    }
}

impl From<serde_json::Error> for CliError {
    fn from(error: serde_json::Error) -> Self {
        CliError {
            uncertain_write_outcome: true,
            ..CliError::environment(error)
        }
    }
}

impl From<std::io::Error> for CliError {
    fn from(error: std::io::Error) -> Self {
        CliError::environment(error)
    }
}

impl From<PackageError> for CliError {
    fn from(error: PackageError) -> Self {
        match error {
            // The caller's own argument is at fault, so it is theirs to correct.
            PackageError::Invalid(_) | PackageError::UnsafeSource => {
                CliError::invalid(error.to_string())
            }
            PackageError::NotInstalled(_) => CliError {
                exit: Exit::NotFound,
                ..CliError::environment(error)
            },
            _ => CliError::environment(error),
        }
    }
}

impl From<postgres::Error> for CliError {
    fn from(error: postgres::Error) -> Self {
        CliError {
            uncertain_write_outcome: true,
            ..CliError::environment(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exit code tells an unattended caller whether to fix its request
    /// or retry, so a bad selector, a missing package, and a damaged local
    /// store must not all read as an environment failure.
    #[test]
    fn package_and_binding_errors_exit_by_cause() {
        for (error, exit) in [
            (PackageError::Invalid("bad selector".into()), Exit::Invalid),
            (PackageError::NotInstalled("nope@9".into()), Exit::NotFound),
            (PackageError::Store("residue".into()), Exit::Environment),
        ] {
            assert_eq!(CliError::from(error).exit, exit);
        }
        let binding = ConfigError::BindingInvalid {
            path: ".molds-project".into(),
            message: "must end with exactly one LF byte".into(),
        };
        assert_eq!(CliError::from(binding).exit, Exit::Invalid);
        let actor = ConfigError::InvalidActor("control character".into());
        assert_eq!(CliError::from(actor).exit, Exit::Invalid);
    }

    #[test]
    fn batch_errors_keep_operation_and_conflict_context() {
        let error: CliError = StoreError::BatchOperation {
            index: 2,
            operation: "title_set".to_string(),
            source: Box::new(StoreError::CasConflict {
                base: 1,
                current: 3,
                changed: Some(ChangedScope {
                    title: true,
                    state: false,
                    fields: Vec::new(),
                    sections: Vec::new(),
                    edges: Vec::new(),
                }),
                target_changed: false,
            }),
        }
        .into();
        let error = error.with_cas_retry(RevisionGuard::BatchField);
        let value: serde_json::Value = serde_json::from_str(&error.render(true)).unwrap();
        assert_eq!(value["error"], "cas_conflict");
        assert_eq!(value["exit_code"], 20);
        assert_eq!(value["operation_index"], 2);
        assert_eq!(value["current_revision"], 3);
        assert_eq!(value["changed"]["title"], true);
        assert_eq!(value["target_changed"], false);
        let message = value["message"].as_str().unwrap();
        assert!(message.contains("$[2] (title_set)"), "{message}");
        // Batch callers guard with the operation's JSON field, not a flag.
        assert!(message.contains("base_revision 3"), "{message}");
        assert!(message.contains("--rebase"), "{message}");
        assert!(!message.contains("--base-revision"), "{message}");
    }
}
