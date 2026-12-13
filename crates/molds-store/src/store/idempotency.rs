//! Idempotency fingerprints and durable replay results for writes.
//!
//! Second home: `api_v1.emit` (schema.sql) computes its own
//! fingerprint and replay in SQL.

use crate::error::{Result, StoreError};
use crate::store::transaction::ProjectCtx;
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::results::ChangeResult;
use molds_contract::sha256::Sha256Digest;
use postgres::Transaction;
use postgres::types::Type;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// A write result stored as its idempotency receipt and returned on replay.
pub(super) trait Receipt: Serialize + DeserializeOwned {
    /// Names the receipt in a corrupt-replay error.
    const KIND: &'static str;
    fn mark_reused(&mut self);
}

/// `edge` and `states` writes report only whether they changed anything.
impl Receipt for ChangeResult {
    const KIND: &'static str = "change";

    fn mark_reused(&mut self) {
        self.reused = true;
    }
}

/// Idempotency replay: the receipt stored under `key`, marked reused, or
/// `None` when the key is absent or new. A known key with another request's
/// fingerprint fails `KeyMismatch`; a receipt that does not decode as `R` is a
/// corrupt replay and fails as an environment error.
pub(super) fn idempotency_replay<R: Receipt>(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    key: Option<&IdempotencyKey>,
    fingerprint: &Sha256Digest,
) -> Result<Option<R>> {
    let Some(value) = idempotency_lookup(txn, ctx, key, fingerprint)? else {
        return Ok(None);
    };
    let mut receipt: R = serde_json::from_value(value)
        .map_err(|error| StoreError::Environment(format!("corrupt {} replay: {error}", R::KIND)))?;
    receipt.mark_reused();
    Ok(Some(receipt))
}

/// Emit keys, the idempotency keys of `events emit` and `api_v1.emit()`, live
/// in a namespace of their own (`idempotency_keys.emit = true`) and are
/// replayed inside `api_v1.emit` in SQL, not here. This lookup reads only the
/// other namespace.
fn idempotency_lookup(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    key: Option<&IdempotencyKey>,
    fingerprint: &Sha256Digest,
) -> Result<Option<Value>> {
    let Some(key) = key else { return Ok(None) };
    let Some(row) = txn.query_typed_opt(
        "select fingerprint, result from idempotency_keys
          where project_id = $1 and not emit and key = $2",
        &[(&ctx.project_id, Type::INT4), (&key.as_str(), Type::TEXT)],
    )?
    else {
        return Ok(None);
    };
    let stored: String = row.get(0);
    if stored != fingerprint.as_str() {
        return Err(StoreError::KeyMismatch);
    }
    Ok(Some(row.try_get(1)?))
}

/// Store `receipt` under `key` for idempotency replay; no-op without a key.
pub(super) fn idempotency_store<R: Receipt>(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    key: Option<&IdempotencyKey>,
    fingerprint: &Sha256Digest,
    receipt: &R,
) -> Result<()> {
    if let Some(key) = key {
        let result = serde_json::to_value(receipt).expect("idempotency receipt serializes");
        txn.query_typed(
            "insert into idempotency_keys (project_id, key, fingerprint, result)
             values ($1, $2, $3, $4)",
            &[
                (&ctx.project_id, Type::INT4),
                (&key.as_str(), Type::TEXT),
                (&fingerprint.as_str(), Type::TEXT),
                (&result, Type::JSONB),
            ],
        )?;
    }
    Ok(())
}

/// Request fingerprints retain no request payloads. `operation` is hashed
/// into the stored fingerprint; changing a label invalidates every stored key
/// for that operation.
pub(super) fn idempotency_fingerprint(operation: &str, payload: &Value) -> Sha256Digest {
    let mut hasher = Sha256::new();
    hasher.update(operation.as_bytes());
    hasher.update(b"\n");
    hasher.update(serde_json::to_vec(payload).expect("canonical json"));
    let digest: [u8; 32] = hasher.finalize().into();
    Sha256Digest::from_sha256_bytes(digest)
}
