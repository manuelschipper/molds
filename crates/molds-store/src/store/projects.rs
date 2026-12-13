//! Project registration, archiving, listing, and existence checks.

use super::Store;
use crate::error::{Result, StoreError};
use crate::store::event_append::append_event;
use crate::store::idempotency::{
    Receipt, idempotency_fingerprint, idempotency_replay, idempotency_store,
};
use crate::store::transaction::{ProjectCtx, begin_gated_write, begin_read};
use molds_contract::events::{
    PROJECT_ARCHIVED_EVENT, PROJECT_REGISTERED_EVENT, PROJECT_UNARCHIVED_EVENT,
};
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::profiles::{ProfileHookBudgets, default_profile_pin};
use molds_contract::project_name::ProjectName;
use molds_contract::results::ProjectArchiveResult;
use molds_contract::sha256::Sha256Digest;
use postgres::types::Type;
use serde_json::json;

/// The default type a new project starts with.
const STARTER_TYPE: &str = "mold";

/// Give a new type the starter states: open (default, so initial) and closed,
/// with no transition rules.
pub(super) fn insert_starter_states(
    txn: &mut postgres::Transaction<'_>,
    project_id: i32,
    mold_type: &str,
) -> Result<()> {
    txn.execute(
        "insert into states (project_id, type, name, is_default, is_initial)
         values ($1, $2, 'open', true, true), ($1, $2, 'closed', false, false)",
        &[&project_id, &mold_type],
    )?;
    Ok(())
}

/// Fail `LeaseHeld`, naming one holder, while any lease in the project is
/// live. The lease rows are locked first: `lease beat` takes no project lock,
/// so a renewal in flight is waited for and its new deadline judged.
fn refuse_live_lease(txn: &mut postgres::Transaction<'_>, ctx: &ProjectCtx) -> Result<()> {
    txn.execute(
        "select from leases where project_id = $1 for update",
        &[&ctx.project_id],
    )?;
    if let Some(held) = txn.query_opt(
        "select holder,
                to_char(deadline at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                note
         from leases where project_id = $1 and deadline > clock_timestamp()
         order by deadline desc limit 1",
        &[&ctx.project_id],
    )? {
        return Err(StoreError::LeaseHeld {
            holder: held.get(0),
            deadline: held.get(1),
            note: held.get(2),
        });
    }
    Ok(())
}

impl Receipt for ProjectArchiveResult {
    const KIND: &'static str = "project archive";

    fn mark_reused(&mut self) {
        self.reused = true;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRegistration {
    pub registered: bool,
    pub profile: molds_contract::profiles::ProfilePin,
}

impl Store {
    /// Register a project and return its profile while holding the project
    /// lock. Project registration is idempotent by design: re-registering an
    /// existing project is a no-op that reports `registered: false`. An
    /// archived project's name stays taken and fails `ProjectArchived`.
    pub fn project_register(&mut self, project: &str) -> Result<ProjectRegistration> {
        ProjectName::parse(project)?;
        let actor = self.actor.clone();
        let profile = default_profile_pin();
        let config = json!({});
        let budgets = serde_json::to_value(ProfileHookBudgets::default())
            .expect("default profile hook budgets serialize");
        let mut txn = begin_gated_write(&mut self.connection)?;
        // Concurrency-safe idempotence: the unique index arbitrates. The
        // loser of a same-project race blocks on the winner's speculative
        // insert, then sees no returned row and reports "already
        // registered" instead of a constraint error.
        let inserted = txn.query_opt(
            "insert into projects
               (name, profile_name, profile_version, profile_digest,
                profile_config, profile_hook_budgets,
                profile_activated_at, profile_activated_by)
             values ($1, $2, $3, $4, $5, $6, clock_timestamp(), $7)
             on conflict (name) do nothing returning id",
            &[
                &project,
                &profile.name,
                &profile.version,
                &profile.digest.as_str(),
                &config,
                &budgets,
                &actor,
            ],
        )?;
        let Some(row) = inserted else {
            let row = txn.query_one("select id from projects where name = $1", &[&project])?;
            let ctx = ProjectCtx::lock(&mut txn, row.get(0), project)?;
            ctx.refuse_archived()?;
            let row = txn.query_one(
                "select profile_name, profile_version, profile_digest
                 from projects where id = $1",
                &[&ctx.project_id],
            )?;
            let profile = molds_contract::profiles::ProfilePin {
                name: row.get(0),
                version: row.get(1),
                digest: Sha256Digest::parse(&row.get::<_, String>(2)).map_err(|error| {
                    StoreError::SchemaIncompatible {
                        detail: format!("project has invalid profile_digest: {error}"),
                    }
                })?,
            };
            txn.commit()?;
            return Ok(ProjectRegistration {
                registered: false,
                profile,
            });
        };
        let project_id: i32 = row.get(0);
        let mut ctx = ProjectCtx::lock(&mut txn, project_id, project)?;
        // Seed one open default type, `mold`, with the starter states. These
        // are changeable starter values, not hard-coded vocabulary.
        txn.execute(
            "insert into types (project_id, name, is_default) values ($1, $2, true)",
            &[&project_id, &STARTER_TYPE],
        )?;
        insert_starter_states(&mut txn, project_id, STARTER_TYPE)?;
        append_event(
            &mut txn,
            &mut ctx,
            PROJECT_REGISTERED_EVENT,
            None,
            &json!({ "project": project, "profile": profile }),
            &actor,
        )?;
        txn.commit()?;
        Ok(ProjectRegistration {
            registered: true,
            profile,
        })
    }

    /// Archive (`archived`) or unarchive a project, as exposed by `molds
    /// projects archive` and `unarchive`, under the project lock: set or clear
    /// `archived_at` and append the archive event. A project already in the
    /// requested state reports `changed: false` and appends nothing. Archive
    /// is refused `LeaseHeld` while any lease in the project is live, since a
    /// live lease is a run in progress. Neither runs profile code, so both work
    /// when the project's profile package is gone.
    pub fn project_archive_set(
        &mut self,
        project: &str,
        archived: bool,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ProjectArchiveResult> {
        ProjectName::parse(project)?;
        let actor = self.actor.clone();
        let mut txn = begin_gated_write(&mut self.connection)?;
        let row = txn
            .query_opt("select id from projects where name = $1", &[&project])?
            .ok_or_else(|| StoreError::NotFound(format!("project {project:?}")))?;
        let mut ctx = ProjectCtx::lock(&mut txn, row.get(0), project)?;
        let operation = if archived {
            "project_archive"
        } else {
            "project_unarchive"
        };
        let fingerprint = idempotency_fingerprint(operation, &json!({}));
        if let Some(result) = idempotency_replay(&mut txn, &ctx, idempotency_key, &fingerprint)? {
            txn.commit()?;
            return Ok(result);
        }
        let changed = ctx.archived != archived;
        if changed {
            if archived {
                refuse_live_lease(&mut txn, &ctx)?;
            }
            txn.execute(
                "update projects set archived_at = $2 where id = $1",
                &[&ctx.project_id, &archived.then_some(ctx.changed_at)],
            )?;
            let event_type = if archived {
                PROJECT_ARCHIVED_EVENT
            } else {
                PROJECT_UNARCHIVED_EVENT
            };
            append_event(&mut txn, &mut ctx, event_type, None, &json!({}), &actor)?;
        }
        let result = ProjectArchiveResult {
            project: project.to_string(),
            archived,
            changed,
            reused: false,
        };
        idempotency_store(&mut txn, &ctx, idempotency_key, &fingerprint, &result)?;
        txn.commit()?;
        Ok(result)
    }

    /// List the registered projects that are archived (`archived`) or not,
    /// through the frozen read-only API.
    pub fn projects_list(&mut self, archived: bool) -> Result<Vec<String>> {
        let mut txn = begin_read(&mut self.connection)?;
        let projects = txn
            .query_typed(
                "select project from api_v1.projects
                 where (archived_at is not null) = $1 order by project",
                &[(&archived, Type::BOOL)],
            )?
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        txn.commit()?;
        Ok(projects)
    }

    /// Check a binding target through the frozen read-only API.
    pub fn project_exists(&mut self, project: &str) -> Result<bool> {
        let mut txn = begin_read(&mut self.connection)?;
        let exists = txn
            .query_typed_opt(
                "select project from api_v1.projects where project = $1",
                &[(&project, Type::TEXT)],
            )?
            .is_some();
        txn.commit()?;
        Ok(exists)
    }
}
