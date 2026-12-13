//! Enriched base-revision conflicts: how the mold differs from the revision
//! a losing writer based its write on, and whether that reaches its target.

use super::StagedOp;
use super::document_diff::{changed_scope, writes_into};
use crate::error::{Result, StoreError};
use crate::store::snapshots::{Snapshot, load_revision};
use crate::store::transaction::ProjectCtx;
use molds_contract::Revision;
use postgres::Transaction;

/// Build the enriched conflict. Both materializations are durable history, so
/// the scope of the losing writer's staleness is computed in the same
/// transaction that rejected the write. `operations` is the whole request: a
/// batch may write to the mold in several places, and a retry resends all
/// of them.
pub(super) fn base_revision_conflict(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    seq: i64,
    current: &Snapshot,
    base_revision: Revision,
    operations: &[StagedOp],
) -> Result<StoreError> {
    let changed = load_revision(txn, ctx, seq, base_revision)?
        .map(|base_snapshot| changed_scope(&base_snapshot, current));
    let target_changed = changed.as_ref().is_some_and(|changed| {
        operations
            .iter()
            .any(|operation| writes_into(operation, seq, changed))
    });
    Ok(StoreError::CasConflict {
        base: base_revision.as_i64(),
        current: current.doc.revision.as_i64(),
        changed,
        target_changed,
    })
}
