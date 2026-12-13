//! `event.json`: one event and the payload of every core event type.

use super::support::*;
use crate::Revision;
use crate::events::{DocumentChange, EdgeChange, EventCursor};
use crate::hooks::{HookOperation, HookPayload};
use crate::results::*;
use crate::schema::*;

#[test]
fn event_schema_tracks_serialized_rust_fields() {
    assert_fields(
        &shape("event"),
        serde_json::to_value(Event {
            cursor: EventCursor::parse("epoch:work:1").unwrap(),
            seq: 1,
            event_type: "core.create".to_string(),
            mold: Some("work-1".to_string()),
            payload: serde_json::json!({
                "mold": "work-1", "title": "title", "type": "task", "state": "open", "revision": 1,
            }),
            actor: "tester".to_string(),
            session_principal: "molds_app".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
        })
        .unwrap(),
    );
}

#[test]
fn event_schema_validates_every_committed_event_shape() {
    let event_validator = validator("event");
    let event = serde_json::to_value(sample_event()).unwrap();
    assert!(event_validator.is_valid(&event));
    let mut bad_event = event;
    bad_event["payload"]
        .as_object_mut()
        .unwrap()
        .remove("revision");
    assert!(!event_validator.is_valid(&bad_event));

    let event_value = |event_type: &str, mold: Option<&str>, payload: Value| {
        serde_json::json!({
            "cursor": "epoch:work:1",
            "seq": 1,
            "event_type": event_type,
            "mold": mold,
            "payload": payload,
            "actor": "tester",
            "session_principal": "molds_app",
            "created_at": "2026-01-01T00:00:00Z"
        })
    };
    let core_events = [
        event_value(
            "project.registered",
            None,
            serde_json::json!({
                "project": "work",
                "profile": crate::profiles::default_profile_pin()
            }),
        ),
        event_value(
            "core.states",
            None,
            serde_json::json!({
                "action": "add", "type": "task", "state": "review"
            }),
        ),
        event_value(
            "core.types",
            None,
            serde_json::json!({
                "action": "add", "type": "task"
            }),
        ),
        event_value(
            "core.types",
            None,
            serde_json::json!({
                "action": "allow", "type": "task", "edge_type": "part-of", "target_type": "epic"
            }),
        ),
        event_value(
            "core.states",
            None,
            serde_json::json!({
                "action": "allow", "type": "task", "from": "open", "to": "review"
            }),
        ),
        event_value(
            "core.states",
            None,
            serde_json::json!({
                "action": "deny", "type": "task", "from": "open", "to": "review"
            }),
        ),
        event_value(
            "core.states",
            None,
            serde_json::json!({
                "action": "initial", "type": "task", "state": "review", "initial": true
            }),
        ),
        event_value(
            "core.states",
            None,
            serde_json::json!({
                "action": "mode", "type": "task", "mode": "restricted"
            }),
        ),
        event_value(
            "core.states",
            None,
            serde_json::json!({
                "action": "default", "type": "task", "state": "review"
            }),
        ),
        event_value(
            "core.states",
            None,
            serde_json::json!({
                "action": "rename", "type": "task", "from": "review", "to": "check"
            }),
        ),
        event_value(
            "core.types",
            None,
            serde_json::json!({
                "action": "rename", "type": "task", "to": "job"
            }),
        ),
        event_value(
            "core.lease_claim",
            Some("work-1"),
            serde_json::json!({
                "mold": "work-1", "purpose": "build", "claimed_revision": 1,
                "ttl_seconds": 30, "deadline": "2026-01-01T00:00:30Z"
            }),
        ),
        event_value(
            "core.lease_release",
            Some("work-1"),
            serde_json::json!({
                "purpose": "build"
            }),
        ),
        event_value(
            "core.hook_failed",
            None,
            serde_json::json!({
                "hook": "/repo/hook", "exit_code": 1, "timed_out": false, "stderr": "failed"
            }),
        ),
        event_value(
            "core.profile_activated",
            None,
            serde_json::json!({
                "old_profile": crate::profiles::default_profile_pin(),
                "new_profile": {
                    "name": "sample", "version": "1.0.0",
                    "digest": sha256_digest('b')
                },
                "config_hash": sha256_digest('c'),
                "hook_budgets": {}
            }),
        ),
        event_value(
            "core.profile_activated",
            None,
            serde_json::json!({
                "old_profile": {
                    "name": "sample", "version": "0.9.0",
                    "digest": sha256_digest('a')
                },
                "new_profile": {
                    "name": "sample", "version": "1.0.0",
                    "digest": sha256_digest('b')
                },
                "config_hash": sha256_digest('c'),
                "hook_budgets": {},
                "renames": profile_renames()
            }),
        ),
        event_value("core.project_archived", None, serde_json::json!({})),
        event_value("core.project_unarchived", None, serde_json::json!({})),
        event_value(
            "ext.runner.completed",
            None,
            serde_json::json!({"ok": true}),
        ),
    ];
    for event in core_events {
        assert!(event_validator.is_valid(&event), "{event}");
    }
    // Vocabulary operations carry their event payload as the hook value.
    let hook_validator = validator("hook_envelope");
    for (op, value) in [
        (
            crate::hooks::STATE_ADMIN_HOOK_OPERATION,
            serde_json::json!({"action": "rename", "type": "task", "from": "review", "to": "check"}),
        ),
        (
            crate::hooks::TYPE_ADMIN_HOOK_OPERATION,
            serde_json::json!({"action": "rename", "type": "task", "to": "job"}),
        ),
    ] {
        let hook = serde_json::json!({
            "envelope_version": crate::hooks::HOOK_ENVELOPE_VERSION,
            "phase": "pre_write", "project": "work", "actor": "tester",
            "operations": [HookOperation {
                op: op.to_string(),
                id: None,
                base_revision: None,
                payload: HookPayload::bounded(value),
            }],
            "proposed_states": [], "aliases": {}, "new_revisions": {}
        });
        assert!(hook_validator.is_valid(&hook), "{hook}");
    }

    // Every write path builds mold and edge events and hook operation
    // values through these constructors, so each must fit both schemas.
    let mold = crate::mold_id::MoldId::parse("work-1").unwrap();
    let text = |value: &str| value.to_string();
    let changes = [
        DocumentChange::Create {
            title: text("title"),
            mold_type: text("task"),
            state: text("open"),
        },
        DocumentChange::State {
            from: text("open"),
            to: text("closed"),
        },
        DocumentChange::SectionSet {
            section: text("Notes"),
            content: text("text"),
        },
        DocumentChange::SectionAppend {
            section: text("Notes"),
            content: text("more"),
        },
        // Over the bound: the event keeps only the byte count and block.
        DocumentChange::SectionSet {
            section: text("Notes"),
            content: "x".repeat(crate::hooks::HOOK_PAYLOAD_MAX_BYTES + 1),
        },
        // Emptying the section stores no block.
        DocumentChange::SectionSet {
            section: text("Notes"),
            content: String::new(),
        },
        DocumentChange::SectionRemove {
            section: text("Notes"),
        },
        DocumentChange::FieldSet {
            key: text("priority"),
            value: serde_json::json!("high"),
        },
        DocumentChange::FieldUnset {
            key: text("priority"),
        },
        DocumentChange::TitleSet {
            from: text("old"),
            to: text("new"),
        },
        DocumentChange::Delete,
    ];
    let edges = [true, false].map(|add| EdgeChange {
        add,
        from: mold.clone(),
        edge_type: crate::edge_type::EdgeType::parse("blocks").unwrap(),
        to: crate::mold_id::MoldId::parse("work-2").unwrap(),
    });
    let block = sha256_digest('b');
    let built = changes
        .iter()
        .map(|change| {
            let block = match change {
                DocumentChange::SectionSet { content, .. }
                | DocumentChange::SectionAppend { content, .. }
                    if !content.is_empty() =>
                {
                    Some(&block)
                }
                _ => None,
            };
            (
                change.op(),
                change.event_payload(&mold, Revision::FIRST, block),
                change.hook_value(),
            )
        })
        .chain(edges.iter().map(|edge| {
            (
                edge.op(),
                edge.event_payload(Revision::FIRST),
                edge.hook_value(),
            )
        }));
    for (op, payload, hook_value) in built {
        let event = event_value(op.core_event_type().unwrap(), Some("work-1"), payload);
        assert!(event_validator.is_valid(&event), "{event}");
        let hook = serde_json::json!({
            "envelope_version": crate::hooks::HOOK_ENVELOPE_VERSION,
            "phase": "pre_write", "project": "work", "actor": "tester",
            "operations": [HookOperation {
                op: op.as_str().to_string(),
                id: Some("work-1".to_string()),
                base_revision: None,
                payload: HookPayload::bounded(hook_value),
            }],
            "proposed_states": [], "aliases": {}, "new_revisions": {}
        });
        assert!(hook_validator.is_valid(&hook), "{hook}");
    }
    // An event written before the upgrade that added `block` stays valid
    // as stored, without one.
    let before_block = event_value(
        "core.section_append",
        Some("work-1"),
        serde_json::json!({
            "mold": "work-1", "section": "Notes", "content": "text",
            "content_bytes": 4, "truncated": false, "revision": 2
        }),
    );
    assert!(event_validator.is_valid(&before_block), "{before_block}");
    // Only a set that empties the section stores no block; an append always
    // stores one, so its `block` is never null.
    let null_block = serde_json::json!({
        "mold": "work-1", "section": "Notes", "content": "",
        "content_bytes": 0, "truncated": false, "block": null, "revision": 2
    });
    let emptying_set = event_value("core.section_set", Some("work-1"), null_block.clone());
    assert!(event_validator.is_valid(&emptying_set), "{emptying_set}");
    let blockless_append = event_value("core.section_append", Some("work-1"), null_block);
    assert!(
        !event_validator.is_valid(&blockless_append),
        "{blockless_append}"
    );
    for (event_type, stale_shape) in [
        (
            "core.section_set",
            serde_json::json!({
                "mold": "work-1", "section": "Notes", "revision": 2
            }),
        ),
        (
            "core.section_append",
            serde_json::json!({
                "mold": "work-1", "section": "Notes", "content": "text",
                "content_bytes": 4, "truncated": true, "block": null, "revision": 2
            }),
        ),
        (
            "core.field_set",
            serde_json::json!({
                "mold": "work-1", "fields": {"priority": "high"}, "revision": 2
            }),
        ),
    ] {
        let event = event_value(event_type, Some("work-1"), stale_shape);
        assert!(!event_validator.is_valid(&event), "{event}");
    }
    let old_default = event_value(
        "core.states",
        None,
        serde_json::json!({"action": "default", "from": "open", "to": "review"}),
    );
    assert!(!event_validator.is_valid(&old_default));
}
