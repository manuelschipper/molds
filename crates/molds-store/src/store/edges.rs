//! Typed directed-edge writes for the `edge` CLI verb, and the edge rules
//! every edge add is checked against. An edge belongs to its `from` mold: a
//! change gives that mold a new revision.

use super::Store;
use crate::error::{Result, StoreError};
use crate::store::documents::write_result;
use crate::store::idempotency::idempotency_fingerprint;
use crate::store::transaction::ProjectCtx;
use crate::store::write::{StagedOp, WriteCaller, WriteRequest};
use molds_contract::Revision;
use molds_contract::edge_type::EdgeType;
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::mold_id::MoldId;
use molds_contract::ops::{BatchOperation, MoldRef, OpKind};
use molds_contract::results::WriteResult;
use postgres::Transaction;
use postgres::types::Type;
use serde_json::json;

pub(super) fn validate_edge(from: &MoldId, to: &MoldId) -> Result<()> {
    if from.project() != to.project() {
        return Err(StoreError::Invalid(
            "cross-project edges are not supported in v1".to_string(),
        ));
    }
    if from == to {
        return Err(StoreError::Invalid("self-edges are refused".to_string()));
    }
    Ok(())
}

/// Refuse adding an edge of `edge_type` from a mold of `from_type` to a mold
/// of `target_type` unless `from_type` is open or one of its edge rules
/// allows it.
pub(super) fn validate_edge_rule(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    from_type: &str,
    edge_type: &str,
    target_type: &str,
) -> Result<()> {
    // An open type allows every edge, whatever rules it stores.
    let allowed: bool = txn
        .query_typed_one(
            "select mold_type.transition_mode = 'open'
                 or exists(select 1 from edge_rules
                            where project_id = $1 and type = $2
                              and edge_type = $3 and target_type = $4)
             from types mold_type where mold_type.project_id = $1 and mold_type.name = $2",
            &[
                (&ctx.project_id, Type::INT4),
                (&from_type, Type::TEXT),
                (&edge_type, Type::TEXT),
                (&target_type, Type::TEXT),
            ],
        )?
        .get(0);
    if !allowed {
        return Err(StoreError::EdgeDenied {
            edge_type: edge_type.to_string(),
            target_type: target_type.to_string(),
        });
    }
    Ok(())
}

impl Store {
    /// Add an edge, as exposed by `molds edge add`. An edge that already
    /// exists is an unchanged no-op.
    pub fn edge_add(
        &mut self,
        from: &MoldId,
        edge_type: &EdgeType,
        to: &MoldId,
        base_revision: Option<Revision>,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        self.edge_write(
            true,
            from,
            edge_type,
            to,
            base_revision,
            idempotency_key,
            lease_token,
        )
    }

    /// Remove an edge, as exposed by `molds edge remove`. An edge that is
    /// already absent is an unchanged no-op.
    pub fn edge_remove(
        &mut self,
        from: &MoldId,
        edge_type: &EdgeType,
        to: &MoldId,
        base_revision: Option<Revision>,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        self.edge_write(
            false,
            from,
            edge_type,
            to,
            base_revision,
            idempotency_key,
            lease_token,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn edge_write(
        &mut self,
        add: bool,
        from: &MoldId,
        edge_type: &EdgeType,
        to: &MoldId,
        base_revision: Option<Revision>,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        validate_edge(from, to)?;
        let kind = if add {
            OpKind::EdgeAdd
        } else {
            OpKind::EdgeRemove
        };
        let fingerprint = idempotency_fingerprint(
            kind.core_event_type().unwrap(),
            &json!({
                "from": from.to_string(), "type": edge_type.as_str(), "to": to.to_string(),
                "base_revision": base_revision, "lease": lease_token,
            }),
        );
        let (from_ref, edge_type, to) = (
            MoldRef::Id(from.clone()),
            edge_type.clone(),
            MoldRef::Id(to.clone()),
        );
        let operation = if add {
            BatchOperation::EdgeAdd {
                from: from_ref,
                edge_type,
                to,
                base_revision,
            }
        } else {
            BatchOperation::EdgeRemove {
                from: from_ref,
                edge_type,
                to,
                base_revision,
            }
        };
        self.write(
            WriteRequest {
                caller: WriteCaller::Verb,
                project: from.project(),
                fingerprint,
                idempotency_key,
                lease_token,
                rebase: false,
                operations: vec![StagedOp::Operation(operation)],
            },
            |result, _| write_result(from, result),
        )
    }
}
