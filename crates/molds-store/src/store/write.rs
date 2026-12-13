//! The document write kernel. `batch` and every standalone document verb (`create`,
//! `title`, `set`, `unset`, `section`, `state`, `apply`, `edge`, `delete`) build
//! staged operations and run this path; each keeps only its fingerprint and
//! result mapping.
//!
//! State administration, leases, project registration, profile activation,
//! `events emit`, and post-write hook failure events are separate write paths; see
//! `store/transaction.rs`.

mod base_revision;
mod document_diff;
mod document_mutations;
mod document_operations;
mod persistence;
mod proposed_states;
mod staging;

use self::persistence::{
    append_staged_events, apply_edge_changes, changed_revisions, flush_blocks, persist_molds,
    write_results_json,
};
use self::proposed_states::build_proposed_states;
pub(super) use self::staging::StagedResult;
use self::staging::StagedWrite;
use super::Store;
use crate::error::{Result, StoreError};
use crate::store::idempotency::{Receipt, idempotency_replay, idempotency_store};
use crate::store::leases::{assert_lease, assert_lease_deadline_live, end_leases};
use crate::store::transaction::{ProjectLockMode, begin_write_mode, extend_write_idle_timeout};
use molds_contract::doc::Document;
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::mold_id::MoldId;
use molds_contract::ops::{BatchOperation, MoldRef, OpKind};
use molds_contract::results::BatchResult;
use molds_contract::sha256::Sha256Digest;
use postgres::types::Type;
use std::collections::BTreeSet;
use std::time::Duration;

/// One operation of a write request as the kernel stages it.
pub(super) enum StagedOp {
    Operation(BatchOperation),
    /// `apply`: every difference between the mold and a parsed document,
    /// guarded by the document's header revision. `mold_type` is the type
    /// the document's header names, if any.
    Apply {
        id: MoldId,
        target: Document,
        mold_type: Option<String>,
    },
}

impl StagedOp {
    /// The mold a standalone verb's lease covers: the one it names, or an
    /// edge's `from` endpoint.
    fn named_mold(&self) -> Option<i64> {
        let target = match self {
            StagedOp::Apply { id, .. } => return Some(id.seq()),
            StagedOp::Operation(operation) => match operation {
                BatchOperation::State { id, .. }
                | BatchOperation::SectionSet { id, .. }
                | BatchOperation::SectionAppend { id, .. }
                | BatchOperation::SectionRemove { id, .. }
                | BatchOperation::FieldSet { id, .. }
                | BatchOperation::FieldUnset { id, .. }
                | BatchOperation::TitleSet { id, .. }
                | BatchOperation::Delete { id, .. } => id,
                BatchOperation::EdgeAdd { from, .. } | BatchOperation::EdgeRemove { from, .. } => {
                    from
                }
                BatchOperation::Create { .. } | BatchOperation::Emit { .. } => return None,
            },
        };
        match target {
            MoldRef::Id(id) => Some(id.seq()),
            MoldRef::Alias(_) => None,
        }
    }
    /// Existing mold sequences referenced in this project by this operation,
    /// used to pre-lock rows in ascending `seq` order under a shared project
    /// lock so concurrent batches and edges cannot deadlock.
    fn referenced_molds(&self, project: &str, out: &mut BTreeSet<i64>) {
        let mut push_ref = |mold_ref: &MoldRef| {
            if let MoldRef::Id(id) = mold_ref
                && id.project() == project
            {
                out.insert(id.seq());
            }
        };
        match self {
            StagedOp::Apply { id, .. } => {
                if id.project() == project {
                    out.insert(id.seq());
                }
            }
            StagedOp::Operation(operation) => match operation {
                BatchOperation::State { id, .. }
                | BatchOperation::SectionSet { id, .. }
                | BatchOperation::SectionAppend { id, .. }
                | BatchOperation::SectionRemove { id, .. }
                | BatchOperation::FieldSet { id, .. }
                | BatchOperation::FieldUnset { id, .. }
                | BatchOperation::TitleSet { id, .. }
                | BatchOperation::Delete { id, .. } => push_ref(id),
                BatchOperation::EdgeAdd { from, to, .. }
                | BatchOperation::EdgeRemove { from, to, .. } => {
                    push_ref(from);
                    push_ref(to);
                }
                BatchOperation::Create { .. } | BatchOperation::Emit { .. } => {}
            },
        }
    }

    fn hook_op_names(&self, out: &mut Vec<&'static str>) {
        match self {
            StagedOp::Operation(op) => {
                let kind = op.kind();
                if kind != OpKind::Emit {
                    out.push(kind.as_str());
                }
                // Deleting a mold also stages an `edge_remove` hook operation
                // for each of its outgoing edges.
                if kind == OpKind::Delete {
                    out.push(OpKind::EdgeRemove.as_str());
                }
            }
            StagedOp::Apply { .. } => {
                out.extend_from_slice(&[
                    OpKind::TitleSet.as_str(),
                    OpKind::State.as_str(),
                    OpKind::FieldSet.as_str(),
                    OpKind::FieldUnset.as_str(),
                    OpKind::SectionSet.as_str(),
                    OpKind::SectionRemove.as_str(),
                ]);
            }
        }
    }
}

/// Which entry point a write request came through.
pub(super) enum WriteCaller {
    /// Failures name their zero-based operation index, and a lease must cover
    /// the one existing mold the batch touches.
    Batch,
    /// Failures report unwrapped, and a lease covers the mold the verb names.
    Verb,
}

/// One request to the document write kernel: its operations and what guards
/// them (idempotency key and fingerprint, lease token).
pub(super) struct WriteRequest<'a> {
    pub(super) caller: WriteCaller,
    pub(super) project: &'a str,
    pub(super) fingerprint: Sha256Digest,
    pub(super) idempotency_key: Option<&'a IdempotencyKey>,
    pub(super) lease_token: Option<&'a str>,
    /// Apply a stale base revision at the current revision when nothing the
    /// request guards changed since it.
    pub(super) rebase: bool,
    pub(super) operations: Vec<StagedOp>,
}

impl Store {
    pub(super) fn write<R: Receipt>(
        &mut self,
        request: WriteRequest<'_>,
        finish: impl FnOnce(BatchResult, &[StagedResult]) -> R,
    ) -> Result<R> {
        let actor = self.actor.clone();
        let mut hook_ops = Vec::new();
        let mut has_create = false;
        for op in &request.operations {
            op.hook_op_names(&mut hook_ops);
            if matches!(op, StagedOp::Operation(BatchOperation::Create { .. })) {
                has_create = true;
            }
        }
        // Writes that create molds allocate `projects.next_mold_seq` during
        // staging, so taking `Exclusive` guarantees `EVENT_LOCK_CLASS`/
        // `projects(id)` never precede `molds`/`blocks`/`leases` row locks
        // AND freezes the set of existing molds for concurrent `Shared`
        // batches' ascending pre-lock.
        let (mut txn, mut ctx) = begin_write_mode!(self, request.project, |runtime| {
            if has_create
                || runtime
                    .hooks
                    .as_ref()
                    .is_some_and(|hooks| hooks.needs_exclusive_project_lock_for_ops(&hook_ops))
            {
                ProjectLockMode::Exclusive
            } else {
                ProjectLockMode::Shared
            }
        });
        let hooks = self.profile.runtime.hooks.clone();
        let key = request.idempotency_key;
        ctx.lock_idempotency_key(&mut txn, key)?;
        if let Some(result) = idempotency_replay(&mut txn, &ctx, key, &request.fingerprint)? {
            txn.commit()?;
            return Ok(result);
        }
        ctx.refuse_archived()?;

        // Under a shared project lock, pre-lock every existing target mold row
        // in strict ascending `seq` order so concurrent multi-mold batches and
        // opposing edge writes cannot deadlock.
        if ctx.lock_mode == ProjectLockMode::Shared {
            let mut target_seqs = BTreeSet::new();
            for operation in &request.operations {
                operation.referenced_molds(request.project, &mut target_seqs);
            }
            if !target_seqs.is_empty() {
                let seqs: Vec<i64> = target_seqs.into_iter().collect();
                txn.query_typed(
                    "select seq from molds
                      where project_id = $1 and seq = any($2)
                      order by seq
                      for update",
                    &[(&ctx.project_id, Type::INT4), (&seqs, Type::INT8_ARRAY)],
                )?;
            }
        }

        // A batch failure names the operation it comes from.
        let operation_error = |index: usize, source: StoreError| match (
            &request.caller,
            &request.operations[index],
        ) {
            (WriteCaller::Batch, StagedOp::Operation(operation)) => StoreError::BatchOperation {
                index,
                operation: operation.kind().as_str().to_string(),
                source: Box::new(source),
            },
            _ => source,
        };
        let mut staged = StagedWrite::new(&request.operations, request.rebase);
        for (index, operation) in request.operations.iter().enumerate() {
            staged
                .stage(&mut txn, &mut ctx, index, operation)
                .map_err(|source| operation_error(index, source))?;
        }
        staged.reconcile_document_changes();
        staged
            .check_document_sizes(&ctx)
            .map_err(|(index, source)| operation_error(index, source))?;
        // Every path asserts its lease after staging, so revision guards and
        // other staging checks report first. Batch fixes this order: it can
        // only name the leased mold after resolving aliases during staging.
        // The lease is asserted again immediately before commit.
        let leased_mold = match request.lease_token {
            None => None,
            Some(_) => Some(match request.caller {
                WriteCaller::Batch => staged.sole_existing_mold()?,
                WriteCaller::Verb => request.operations[0]
                    .named_mold()
                    .expect("a lease-asserting verb names an existing mold"),
            }),
        };
        if let Some(mold_seq) = leased_mold {
            assert_lease(&mut txn, &ctx, mold_seq, request.lease_token, false)?;
        }

        let has_matching_hooks = !staged.hook_operations.is_empty()
            && hooks.as_ref().is_some_and(|hooks| {
                let mold_of = |id: &str| {
                    id.rsplit_once('-')
                        .and_then(|(_, seq)| seq.parse::<i64>().ok())
                        .and_then(|seq| staged.molds.get(&seq))
                };
                hooks.any_matching_hook(
                    &staged.hook_operations,
                    &|id| mold_of(id).map(|mold| mold.mold_type.as_str()),
                    &|id| mold_of(id).map(|mold| mold.doc.state.as_str()),
                )
            });
        if has_matching_hooks && let Some(hooks) = &hooks {
            hooks.check_nesting_depth()?;
        }
        let mut proposed_states = if has_matching_hooks {
            build_proposed_states(&mut txn, &ctx, &actor, &staged.molds, &staged.edge_changes)?
        } else {
            Vec::new()
        };
        if has_matching_hooks
            && let Some(hooks) = &hooks
            && hooks.has_matching_pre_write_hooks(&staged.hook_operations, &proposed_states)
        {
            // The transaction idles while the hooks run.
            extend_write_idle_timeout(&mut txn, hooks.pre_write_budget())?;
            hooks.run_pre_write_hooks(
                request.project,
                &actor,
                &staged.hook_operations,
                &proposed_states,
            )?;
            extend_write_idle_timeout(&mut txn, Duration::ZERO)?;
        }

        // Flush heavy content-addressed blocks in parallel outside the late
        // commit latch, then check leases and end any deleted molds' leases
        // before acquiring `EVENT_LOCK_CLASS` so `leases` row locks strictly
        // precede `EVENT_LOCK_CLASS`.
        flush_blocks(&mut txn, &ctx, &mut staged.molds)?;
        // Lock the matching lease row `FOR UPDATE` (Step 4, strictly after
        // `molds` and before `EVENT_LOCK_CLASS`) so a concurrent
        // `lease_release` cannot delete the lease and commit ahead of this
        // leased write, and no beat can move the deadline read here.
        let lease_deadline = match leased_mold {
            Some(mold_seq) => assert_lease(&mut txn, &ctx, mold_seq, request.lease_token, true)?,
            None => None,
        };
        let deleted = staged
            .molds
            .iter()
            .filter(|(_, mold)| mold.deleted)
            .map(|(seq, _)| *seq)
            .collect::<Vec<_>>();
        end_leases(&mut txn, &ctx, &deleted)?;

        // Acquire the late commit latch only when the write actually persists
        // state or events, stamping authoritative monotonic `changed_at`.
        let writes_anything = !staged.events.is_empty()
            || !staged.edge_changes.is_empty()
            || staged
                .molds
                .values()
                .any(|mold| mold.write_touched && mold.dirty);
        if writes_anything {
            ctx.acquire_event_latch(&mut txn)?;
        }
        // The latch wait can outlast the lease, so judge the deadline locked
        // above against the database clock again before commit. A deleted
        // mold's lease row is already gone, which is why the deadline, not
        // the row, is checked.
        if let Some(deadline) = lease_deadline {
            assert_lease_deadline_live(&mut txn, deadline)?;
        }
        // Under a shared project lock, `acquire_event_latch` refreshed
        // `ctx.changed_at` right before commit; rebuild `proposed_states` for
        // matching post-write hooks so their `updated_at` matches `show`.
        if has_matching_hooks
            && ctx.lock_mode == ProjectLockMode::Shared
            && hooks.as_ref().is_some_and(|hooks| {
                hooks.has_matching_post_write_hooks(&staged.hook_operations, &proposed_states)
            })
        {
            proposed_states =
                build_proposed_states(&mut txn, &ctx, &actor, &staged.molds, &staged.edge_changes)?;
        }

        let writes = persist_molds(&mut txn, &ctx, &actor, &mut staged.molds)?;
        apply_edge_changes(&mut txn, &ctx, &staged.edge_changes)?;
        append_staged_events(
            &mut txn,
            &mut ctx,
            &actor,
            staged.events,
            &mut staged.results,
            &writes,
        )?;
        let results = write_results_json(&staged.results, &writes);
        let aliases = staged
            .aliases
            .into_iter()
            .map(|(alias, id)| (alias, id.to_string()))
            .collect::<std::collections::BTreeMap<_, _>>();
        let new_revisions = changed_revisions(&writes);
        let result = finish(
            BatchResult {
                aliases: aliases.clone(),
                writes,
                results,
                reused: false,
            },
            &staged.results,
        );
        idempotency_store(&mut txn, &ctx, key, &request.fingerprint, &result)?;
        txn.commit()?;
        if has_matching_hooks {
            self.run_post_write_hooks_after_commit(
                hooks.as_ref(),
                request.project,
                &staged.hook_operations,
                &proposed_states,
                aliases,
                new_revisions,
            );
        }
        Ok(result)
    }
}
