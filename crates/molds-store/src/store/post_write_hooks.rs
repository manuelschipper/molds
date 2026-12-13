//! Post-commit hook execution and failure-event recording.

use super::Store;
use crate::error::{Result, StoreError};
use crate::hooks::{HookFailure, HookRunner, ProposedStateInput};
use crate::store::event_append::append_event;
use crate::store::transaction::{ProjectCtx, begin_gated_write};
use molds_contract::Revision;
use molds_contract::events::HOOK_FAILED_EVENT;
use molds_contract::hooks::HookOperation;
use postgres::types::Type;
use serde_json::json;
use std::collections::BTreeMap;

impl Store {
    /// Run the post-write hooks of a write that has committed and record a
    /// `core.hook_failed` event and a diagnostic for each hook that failed.
    pub(super) fn run_post_write_hooks_after_commit(
        &mut self,
        hooks: Option<&HookRunner>,
        project: &str,
        operations: &[HookOperation],
        states: &[ProposedStateInput],
        aliases: BTreeMap<String, String>,
        new_revisions: BTreeMap<String, Revision>,
    ) {
        let Some(hooks) = hooks else { return };
        let failures = hooks.run_post_write_hooks(
            project,
            &self.actor,
            operations,
            states,
            aliases,
            new_revisions,
        );
        for failure in failures {
            let failure_event_recorded = self.record_hook_failure(project, &failure).is_ok();
            self.post_write_hook_diagnostics
                .push(super::PostWriteHookDiagnostic {
                    hook: failure.hook,
                    failure_event_recorded,
                });
        }
    }

    fn record_hook_failure(&mut self, project: &str, failure: &HookFailure) -> Result<()> {
        let actor = self.actor.clone();
        // The failure is a fact about a write that already committed, and
        // recording it runs no profile code. So this takes the project lock
        // without checking the profile, as `events emit` does: an activation
        // that landed while the hook ran must not cost the event.
        let mut txn = begin_gated_write(&mut self.connection)?;
        let project_id: i32 = txn
            .query_typed_opt(
                "select id from projects where name = $1",
                &[(&project, Type::TEXT)],
            )?
            .ok_or_else(|| StoreError::NotFound(format!("project {project:?}")))?
            .get(0);
        let mut ctx = ProjectCtx::lock_shared(&mut txn, project_id, project)?;
        ctx.refuse_archived()?;
        append_event(
            &mut txn,
            &mut ctx,
            HOOK_FAILED_EVENT,
            None,
            &json!({
                "hook": failure.hook,
                "exit_code": failure.exit_code,
                "timed_out": failure.timed_out,
                "stderr": failure.stderr,
            }),
            &actor,
        )?;
        txn.commit()?;
        Ok(())
    }
}
