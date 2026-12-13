//! `hook-envelope.json`: the envelope pre- and post-write hooks read.

use super::support::*;
use crate::hooks::{
    CommittedState, HookEnvelope, HookOperation, HookPayload, HookPhase, ProposedState,
};
use crate::schema::*;
use std::collections::BTreeMap;

#[test]
fn hook_envelope_schema_tracks_serialized_rust_fields() {
    assert_fields(
        &shape("hook_envelope"),
        serde_json::to_value(HookEnvelope {
            envelope_version: crate::hooks::HOOK_ENVELOPE_VERSION,
            phase: HookPhase::PreWrite,
            project: "work".to_string(),
            operations: Vec::new(),
            actor: "tester".to_string(),
            proposed_states: Vec::new(),
            aliases: BTreeMap::new(),
            new_revisions: BTreeMap::new(),
        })
        .unwrap(),
    );
}

#[test]
fn hook_schema_validates_typed_envelopes_and_operation_payloads() {
    let hook_validator = validator("hook_envelope");
    let hook = serde_json::to_value(HookEnvelope {
        envelope_version: crate::hooks::HOOK_ENVELOPE_VERSION,
        phase: HookPhase::PreWrite,
        project: "work".to_string(),
        operations: vec![HookOperation {
            op: "create".to_string(),
            id: Some("work-1".to_string()),
            base_revision: None,
            payload: HookPayload::bounded(serde_json::json!({
                "title": "title",
                "type": "task",
                "state": "open",
            })),
        }],
        actor: "tester".to_string(),
        proposed_states: vec![ProposedState {
            id: "work-1".to_string(),
            path: "/tmp/state".to_string(),
            bytes: 10,
            sha256: sha256_digest('b'),
            committed: Some(CommittedState {
                path: "/tmp/committed".to_string(),
                bytes: 9,
                sha256: sha256_digest('c'),
            }),
        }],
        aliases: BTreeMap::new(),
        new_revisions: BTreeMap::new(),
    })
    .unwrap();
    assert!(hook_validator.is_valid(&hook));
    let mut created = hook.clone();
    created["proposed_states"][0]["committed"] = Value::Null;
    assert!(hook_validator.is_valid(&created));
    for field in ["sha256", "committed"] {
        let mut bad_hook = hook.clone();
        bad_hook["proposed_states"][0][field] = Value::String("bad".to_string());
        assert!(!hook_validator.is_valid(&bad_hook));
    }
    let mut bad_hook_payload = serde_json::to_value(HookEnvelope {
        envelope_version: crate::hooks::HOOK_ENVELOPE_VERSION,
        phase: HookPhase::PreWrite,
        project: "work".to_string(),
        operations: vec![HookOperation {
            op: "state".to_string(),
            id: Some("work-1".to_string()),
            base_revision: None,
            payload: HookPayload::bounded(serde_json::json!({
                "form": "open",
                "to": "closed",
            })),
        }],
        actor: "tester".to_string(),
        proposed_states: Vec::new(),
        aliases: BTreeMap::new(),
        new_revisions: BTreeMap::new(),
    })
    .unwrap();
    assert!(!hook_validator.is_valid(&bad_hook_payload));
    bad_hook_payload["operations"][0]["payload"] =
        serde_json::to_value(HookPayload::bounded(serde_json::json!({
            "from": "open",
            "to": "closed",
        })))
        .unwrap();
    assert!(hook_validator.is_valid(&bad_hook_payload));

    // The envelope is closed at every level a hook author reads.
    for (pointer, field) in [
        ("", "batch_id"),
        ("/operations/0", "mold"),
        ("/operations/0/payload", "bytes"),
    ] {
        let mut unknown = bad_hook_payload.clone();
        unknown
            .pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(field.to_string(), Value::from("x"));
        assert!(!hook_validator.is_valid(&unknown), "unknown {field}");
    }
}
