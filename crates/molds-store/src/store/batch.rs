//! The `batch` CLI verb: a client operation list through the write kernel.

use super::Store;
use crate::error::{Result, StoreError};
use crate::store::idempotency::{Receipt, idempotency_fingerprint};
use crate::store::write::{StagedOp, WriteCaller, WriteRequest};
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::ops::BatchOperation;
use molds_contract::results::BatchResult;
use serde_json::json;

impl Receipt for BatchResult {
    const KIND: &'static str = "batch";

    fn mark_reused(&mut self) {
        self.reused = true;
    }
}

impl Store {
    /// Apply the `batch` operation vocabulary in one transaction. `rebase`
    /// applies to every guarded operation of the batch.
    pub fn batch_write(
        &mut self,
        project: &str,
        operations: Vec<BatchOperation>,
        rebase: bool,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<BatchResult> {
        if operations.is_empty() {
            return Err(StoreError::Invalid("batch must not be empty".to_string()));
        }
        let fingerprint = idempotency_fingerprint(
            "batch",
            &json!({ "operations": operations, "rebase": rebase, "lease": lease_token }),
        );
        self.write(
            WriteRequest {
                caller: WriteCaller::Batch,
                project,
                fingerprint,
                idempotency_key,
                lease_token,
                rebase,
                operations: operations.into_iter().map(StagedOp::Operation).collect(),
            },
            |result, _| result,
        )
    }
}
