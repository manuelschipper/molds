//! Versioned JSON contract passed to pre- and post-write hooks.

use crate::Revision;
use crate::sha256::Sha256Digest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Hook envelope version: the `envelope_version` every pre- and post-write hook
/// envelope carries.
pub const HOOK_ENVELOPE_VERSION: u32 = 1;
/// Hook payload bound in bytes (8 KiB) of serialized JSON. A larger operation
/// value is replaced by null with `truncated: true`. Section events bound
/// their content bytes by the same number.
pub const HOOK_PAYLOAD_MAX_BYTES: usize = 8 * 1024;
/// Hook nesting bound: how deep hooks nest. A post-write hook's own write runs
/// hooks one level deeper; a write whose hooks would run deeper than this is
/// refused.
pub const HOOK_NESTING_MAX: u32 = 8;
/// Hook operation name for type administration (the `types` verb). It is not
/// a batch operation, so it is not an `OpKind`.
pub const TYPE_ADMIN_HOOK_OPERATION: &str = "types";
/// Hook operation name for state administration (the `states` verb). It is not
/// a batch operation, so it is not an `OpKind`.
pub const STATE_ADMIN_HOOK_OPERATION: &str = "states";

/// Hook phase: a pre-write hook runs before the write commits and can veto it;
/// a post-write hook runs after the commit and cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookPhase {
    PreWrite,
    PostWrite,
}

impl HookPhase {
    /// The phase as hook envelopes, hook timeout keys, and hook summaries
    /// spell it: `pre_write` or `post_write`.
    pub fn as_str(self) -> &'static str {
        match self {
            HookPhase::PreWrite => "pre_write",
            HookPhase::PostWrite => "post_write",
        }
    }
}

/// The hook envelope: the JSON a hook reads on standard input, naming every
/// operation and proposed state of one write. Its shape is the `hook_envelope`
/// schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookEnvelope {
    pub envelope_version: u32,
    pub phase: HookPhase,
    pub project: String,
    pub operations: Vec<HookOperation>,
    pub actor: String,
    pub proposed_states: Vec<ProposedState>,
    /// Populated for post-write batch hooks; empty for other writes.
    pub aliases: BTreeMap<String, String>,
    /// Empty for pre-write hooks; populated after commit.
    pub new_revisions: BTreeMap<String, Revision>,
}

/// One hook operation of the write: `op` is an `OpKind` wire name,
/// [`TYPE_ADMIN_HOOK_OPERATION`], or [`STATE_ADMIN_HOOK_OPERATION`], and `id`
/// is the mold it targets, absent for type and state administration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookOperation {
    pub op: String,
    pub id: Option<String>,
    pub base_revision: Option<Revision>,
    pub payload: HookPayload,
}

/// A hook payload: one operation's inline value, bounded by
/// [`HOOK_PAYLOAD_MAX_BYTES`]. `original_bytes` is its serialized size before
/// the bound was applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookPayload {
    pub value: Value,
    pub truncated: bool,
    pub original_bytes: usize,
}

impl HookPayload {
    /// Bound an operation's inline payload. When it is too large, the
    /// proposed-state file is the source of truth.
    pub fn bounded(value: Value) -> HookPayload {
        let original_bytes = serde_json::to_vec(&value)
            .expect("JSON values always serialize")
            .len();
        if original_bytes > HOOK_PAYLOAD_MAX_BYTES {
            HookPayload {
                value: Value::Null,
                truncated: true,
                original_bytes,
            }
        } else {
            HookPayload {
                value,
                truncated: false,
                original_bytes,
            }
        }
    }
}

/// A proposed state file: where a hook reads the full state of one mold the
/// write changes, the source of truth when the inline hook payload was
/// truncated. `bytes` and `sha256` describe the file at `path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedState {
    pub id: String,
    pub path: String,
    pub bytes: u64,
    pub sha256: Sha256Digest,
    /// The mold as it was committed before this write, so a hook can compare
    /// without reading it back; `None` for a mold the write creates.
    pub committed: Option<CommittedState>,
}

/// A committed state file: the mold as `show --json` printed it before the
/// write, in the form of the proposed state beside it. `bytes` and `sha256`
/// describe the file at `path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommittedState {
    pub path: String,
    pub bytes: u64,
    pub sha256: Sha256Digest,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_are_bounded_with_an_explicit_marker() {
        let small = HookPayload::bounded(serde_json::json!({ "content": "ok" }));
        assert!(!small.truncated);
        assert_ne!(small.value, Value::Null);

        let large = HookPayload::bounded(Value::String("x".repeat(HOOK_PAYLOAD_MAX_BYTES + 1)));
        assert!(large.truncated);
        assert_eq!(large.value, Value::Null);
        assert!(large.original_bytes > HOOK_PAYLOAD_MAX_BYTES);
    }
}
