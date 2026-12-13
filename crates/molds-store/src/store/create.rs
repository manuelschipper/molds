//! Mold creation for the `create` CLI verb.

use super::Store;
use crate::error::Result;
use crate::store::idempotency::{Receipt, idempotency_fingerprint};
use crate::store::write::{StagedOp, WriteCaller, WriteRequest};
use molds_contract::doc::MoldTitle;
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::ops::BatchOperation;
use molds_contract::results::CreateResult;
use molds_contract::state_name::StateName;
use molds_contract::type_name::TypeName;
use serde_json::json;

impl Receipt for CreateResult {
    const KIND: &'static str = "create";

    fn mark_reused(&mut self) {
        self.reused = true;
    }
}

impl Store {
    /// Create one mold, as exposed by `molds create`.
    pub fn mold_create(
        &mut self,
        project: &str,
        title: &MoldTitle,
        mold_type: Option<&TypeName>,
        state: Option<&StateName>,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<CreateResult> {
        let fingerprint = idempotency_fingerprint(
            "create",
            &json!({
                "title": title.as_str(),
                "type": mold_type.map(TypeName::as_str),
                "state": state.map(StateName::as_str),
            }),
        );
        self.write(
            WriteRequest {
                caller: WriteCaller::Verb,
                project,
                fingerprint,
                idempotency_key,
                lease_token: None,
                rebase: false,
                operations: vec![StagedOp::Operation(BatchOperation::Create {
                    title: title.clone(),
                    mold_type: mold_type.cloned(),
                    state: state.cloned(),
                    alias: None,
                })],
            },
            |result, _| {
                let (id, write) = result
                    .writes
                    .into_iter()
                    .next()
                    .expect("create writes its mold");
                CreateResult {
                    id,
                    revision: write.revision,
                    changed: write.changed,
                    reused: false,
                }
            },
        )
    }
}
