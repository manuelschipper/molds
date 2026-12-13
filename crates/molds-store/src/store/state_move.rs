//! Mold state transitions for the `state` CLI verb.

use super::Store;
use crate::error::Result;
use crate::store::documents::write_result;
use crate::store::idempotency::idempotency_fingerprint;
use crate::store::write::{StagedOp, WriteCaller, WriteRequest};
use molds_contract::Revision;
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::mold_id::MoldId;
use molds_contract::ops::{BatchOperation, MoldRef};
use molds_contract::results::WriteResult;
use molds_contract::state_name::StateName;
use serde_json::json;

impl Store {
    /// Move a mold to another state, as exposed by `molds state`.
    pub fn state_move(
        &mut self,
        id: &MoldId,
        to: &StateName,
        base_revision: Revision,
        rebase: bool,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        let fingerprint = idempotency_fingerprint(
            "state",
            &json!({
                "mold": id.to_string(), "to": to.as_str(),
                "base_revision": base_revision, "rebase": rebase, "lease": lease_token,
            }),
        );
        self.write(
            WriteRequest {
                caller: WriteCaller::Verb,
                project: id.project(),
                fingerprint,
                idempotency_key,
                lease_token,
                rebase,
                operations: vec![StagedOp::Operation(BatchOperation::State {
                    id: MoldRef::Id(id.clone()),
                    state: to.clone(),
                    base_revision: Some(base_revision),
                })],
            },
            |result, _| write_result(id, result),
        )
    }
}
