//! Value grammars that several schemas each carry a copy of: event cursors,
//! extension event types, batch aliases, lease TTLs, SHA-256 digests,
//! installation ids, and project names.

use super::support::*;
use crate::events::ExtensionEventType;
use crate::hooks::{HookEnvelope, HookPhase};
use crate::results::*;
use crate::schema::*;
use crate::{LeaseTtl, Revision};
use std::collections::BTreeMap;

#[test]
fn event_cursor_schema_is_shared_by_event_result_and_error_shapes() {
    let event_validator = validator("event");
    let result_validator = validator("result");
    let error_validator = validator("error");
    let canonical = "restored:work2:9223372036854775807";

    let mut event = serde_json::to_value(sample_event()).unwrap();
    event["cursor"] = Value::from(canonical);
    assert!(event_validator.is_valid(&event));

    let page = serde_json::json!({
        "schema_version": 1,
        "result": {
            "events": [], "start_cursor": canonical, "resume_cursor": canonical,
            "reset_required": false, "has_earlier": false, "has_more": false
        }
    });
    assert!(result_validator.is_valid(&page));
    let emit = serde_json::json!({
        "schema_version": 1,
        "result": {"cursor": canonical, "seq": 1, "reused": false}
    });
    assert!(result_validator.is_valid(&emit));
    let reset = serde_json::json!({
        "schema_version": 1, "error": "reset_required", "exit_code": 24,
        "message": "rebuild", "start_cursor": canonical
    });
    assert!(error_validator.is_valid(&reset));

    for invalid in [
        "epoch:work",
        "epoch:work:1:extra",
        ":work:1",
        "epoch:Work:1",
        "epoch:work:01",
        "epoch:work:+1",
        "epoch:work:1\n",
        "epoch:work:9223372036854775808",
    ] {
        let mut invalid_event = event.clone();
        invalid_event["cursor"] = Value::from(invalid);
        assert!(!event_validator.is_valid(&invalid_event), "{invalid}");

        let mut invalid_start = page.clone();
        invalid_start["result"]["start_cursor"] = Value::from(invalid);
        assert!(!result_validator.is_valid(&invalid_start), "{invalid}");
        let mut invalid_resume = page.clone();
        invalid_resume["result"]["resume_cursor"] = Value::from(invalid);
        assert!(!result_validator.is_valid(&invalid_resume), "{invalid}");
        let mut invalid_emit = emit.clone();
        invalid_emit["result"]["cursor"] = Value::from(invalid);
        assert!(!result_validator.is_valid(&invalid_emit), "{invalid}");

        let mut invalid_reset = reset.clone();
        invalid_reset["start_cursor"] = Value::from(invalid);
        assert!(!error_validator.is_valid(&invalid_reset), "{invalid}");
    }
}

#[test]
fn extension_event_type_schemas_match_the_validated_rust_contract() {
    let event_validator = validator("event");
    let batch_validator = validator("batch_operation");
    let event = |event_type: &str| {
        serde_json::json!({
            "cursor": "epoch:work:1",
            "seq": 1,
            "event_type": event_type,
            "mold": null,
            "payload": {},
            "actor": "tester",
            "session_principal": "molds_app",
            "created_at": "2026-01-01T00:00:00Z"
        })
    };
    let batch = |event_type: &str| {
        serde_json::json!({
            "op": "emit", "event_type": event_type, "payload": {}
        })
    };

    let exact = format!("ext.{}", "a".repeat(196));
    assert_eq!(exact.len(), 200);
    assert!(exact.parse::<ExtensionEventType>().is_ok());
    assert!(event_validator.is_valid(&event(&exact)));
    assert!(batch_validator.is_valid(&batch(&exact)));

    let oversized = format!("ext.{}", "a".repeat(197));
    for invalid in ["ext.", "core.test", "ext.bad/slash", "ext.café", &oversized] {
        assert!(
            invalid.parse::<ExtensionEventType>().is_err(),
            "{invalid:?}"
        );
        assert!(!event_validator.is_valid(&event(invalid)), "{invalid:?}");
        assert!(!batch_validator.is_valid(&batch(invalid)), "{invalid:?}");
    }
}

#[test]
fn schemas_reject_malformed_batch_aliases() {
    let validator = validator("batch_operation");
    let create = |alias: &str| {
        serde_json::json!({
            "op": "create", "title": "work", "as": alias
        })
    };

    assert!(validator.is_valid(&create("child")));
    for alias in [
        String::new(),
        "a".repeat(65),
        "$bad".to_string(),
        "bad alias".to_string(),
        "child$".to_string(),
    ] {
        assert!(!validator.is_valid(&create(&alias)), "{alias:?}");
    }
}

#[test]
fn schemas_reject_non_positive_lease_ttls() {
    let result_validator = validator("result");
    let event_validator = validator("event");
    let lease_claim = serde_json::to_value(JsonResult {
        schema_version: WIRE_SCHEMA_VERSION,
        result: LeaseClaimResult {
            token: "token".to_string(),
            id: "work-1".to_string(),
            purpose: "build".to_string(),
            claimed_revision: Revision::FIRST,
            ttl_seconds: LeaseTtl::from_i32(30).unwrap(),
            deadline: "2026-01-01T00:00:30Z".to_string(),
            live: true,
            reused: false,
            note: None,
        },
    })
    .unwrap();
    let lease_beat = serde_json::to_value(JsonResult {
        schema_version: WIRE_SCHEMA_VERSION,
        result: LeaseBeatResult {
            token: "token".to_string(),
            ttl_seconds: LeaseTtl::from_i32(30).unwrap(),
            deadline: "2026-01-01T00:00:30Z".to_string(),
        },
    })
    .unwrap();
    let lease_claim_event = serde_json::json!({
        "cursor": "epoch:work:1",
        "seq": 1,
        "event_type": "core.lease_claim",
        "mold": "work-1",
        "payload": {
            "mold": "work-1",
            "purpose": "build",
            "claimed_revision": 1,
            "ttl_seconds": 30,
            "deadline": "2026-01-01T00:00:30Z"
        },
        "actor": "tester",
        "session_principal": "molds_app",
        "created_at": "2026-01-01T00:00:00Z"
    });

    for ttl_seconds in [0, -1] {
        let mut claim = lease_claim.clone();
        claim["result"]["ttl_seconds"] = Value::from(ttl_seconds);
        assert!(!result_validator.is_valid(&claim), "{claim}");
        assert!(
            serde_json::from_value::<LeaseClaimResult>(claim["result"].clone()).is_err(),
            "{claim}"
        );

        let mut beat = lease_beat.clone();
        beat["result"]["ttl_seconds"] = Value::from(ttl_seconds);
        assert!(!result_validator.is_valid(&beat), "{beat}");
        assert!(
            serde_json::from_value::<LeaseBeatResult>(beat["result"].clone()).is_err(),
            "{beat}"
        );

        let mut event = lease_claim_event.clone();
        event["payload"]["ttl_seconds"] = Value::from(ttl_seconds);
        assert!(!event_validator.is_valid(&event), "{event}");
    }
}

#[test]
fn schemas_reject_malformed_sha256_digests() {
    let result_validator = validator("result");
    let hook_validator = validator("hook_envelope");
    let event_validator = validator("event");

    for digest in malformed_sha256_digests() {
        let result = serde_json::json!({
            "schema_version": WIRE_SCHEMA_VERSION,
            "result": {
                "pin": { "name": "sample", "version": "1", "digest": digest },
                "source_kind": "local", "source": "/profiles/sample",
                "resolved_commit": null, "installed": true
            }
        });
        assert!(!result_validator.is_valid(&result), "{result}");

        let hook = serde_json::json!({
            "envelope_version": crate::hooks::HOOK_ENVELOPE_VERSION,
            "phase": "pre_write", "project": "work", "operations": [], "actor": "tester",
            "proposed_states": [{ "id": "work-1", "path": "/tmp/state", "bytes": 0, "sha256": digest, "committed": null }],
            "aliases": {}, "new_revisions": {}
        });
        assert!(!hook_validator.is_valid(&hook), "{hook}");

        let registered = serde_json::json!({
            "cursor": "epoch:work:1", "seq": 1, "event_type": "project.registered",
            "mold": null,
            "payload": { "project": "work", "profile": { "name": "sample", "version": "1", "digest": digest } },
            "actor": "tester", "session_principal": "molds_app", "created_at": "2026-01-01T00:00:00Z"
        });
        assert!(!event_validator.is_valid(&registered), "{registered}");

        let activated = serde_json::json!({
            "cursor": "epoch:work:1", "seq": 1, "event_type": "core.profile_activated",
            "mold": null,
            "payload": {
                "old_profile": crate::profiles::default_profile_pin(),
                "new_profile": { "name": "sample", "version": "1", "digest": sha256_digest('a') },
                "config_hash": digest, "hook_budgets": {}
            },
            "actor": "tester", "session_principal": "molds_app", "created_at": "2026-01-01T00:00:00Z"
        });
        assert!(!event_validator.is_valid(&activated), "{activated}");

        let appended = serde_json::json!({
            "cursor": "epoch:work:2", "seq": 2, "event_type": "core.section_append",
            "mold": "work-1",
            "payload": {
                "mold": "work-1", "section": "Notes", "content": "text", "content_bytes": 4,
                "truncated": false, "block": digest, "revision": 2
            },
            "actor": "tester", "session_principal": "molds_app", "created_at": "2026-01-01T00:00:00Z"
        });
        assert!(!event_validator.is_valid(&appended), "{appended}");
    }
}

#[test]
fn schemas_reject_malformed_installation_ids() {
    let result_validator = validator("result");
    let audit_validator = validator("profile_audit_envelope");
    let result_is_valid = |result: &Value| {
        result_validator.is_valid(&serde_json::json!({
            "schema_version": WIRE_SCHEMA_VERSION,
            "result": result,
        }))
    };
    let project = || ProjectSchema {
        installation_id: installation_id(),
        project: "work".to_string(),
        profile: sample_project_profile(),
        types: vec![type_definition()],
        edge_types: Vec::new(),
    };
    let project_schema = serde_json::to_value(project()).unwrap();
    let schema_output = serde_json::to_value(SchemaOutput {
        contract: contract_schema(),
        project: project(),
        profile_local: ProfileLocalState::BuiltIn,
    })
    .unwrap();
    let status = serde_json::to_value(sample_status_result(Vec::new())).unwrap();
    let audit_envelope = serde_json::to_value(crate::profiles::ProfileAuditEnvelope {
        audit_version: crate::profiles::PROFILE_AUDIT_VERSION,
        project: "work".to_string(),
        installation_id: installation_id(),
        candidate: crate::profiles::default_profile_pin(),
        config: serde_json::json!({}),
        types: vec![type_definition()],
        renames: None,
        timeout_seconds: 1,
        output_limit_bytes: 1,
    })
    .unwrap();
    assert!(audit_validator.is_valid(&audit_envelope));

    // The result and audit schemas each carry their own copy of the grammar,
    // so every location gets the whole list.
    for installation_id in malformed_installation_ids() {
        for value in [&project_schema, &schema_output, &status] {
            let mut value = value.clone();
            value["installation_id"] = Value::String(installation_id.clone());
            assert!(!result_is_valid(&value), "result {installation_id}");
        }
        let mut envelope = audit_envelope.clone();
        envelope["installation_id"] = Value::String(installation_id.clone());
        assert!(
            !audit_validator.is_valid(&envelope),
            "audit {installation_id}"
        );
    }
}

#[test]
fn schemas_reject_malformed_project_names() {
    let result_validator = validator("result");
    let hook_validator = validator("hook_envelope");
    let audit_validator = validator("profile_audit_envelope");
    let result_values = [
        serde_json::to_value(ProjectSchema {
            installation_id: installation_id(),
            project: "work".to_string(),
            profile: sample_project_profile(),
            types: vec![type_definition()],
            edge_types: Vec::new(),
        })
        .unwrap(),
        serde_json::to_value(SchemaOutput {
            contract: contract_schema(),
            project: ProjectSchema {
                installation_id: installation_id(),
                project: "work".to_string(),
                profile: sample_project_profile(),
                types: vec![type_definition()],
                edge_types: Vec::new(),
            },
            profile_local: ProfileLocalState::BuiltIn,
        })
        .unwrap(),
        serde_json::to_value(ProjectCreateResult {
            project: "work".to_string(),
            profile: crate::profiles::default_profile_pin(),
            registered: true,
        })
        .unwrap(),
        serde_json::to_value(ProjectArchiveResult {
            project: "work".to_string(),
            archived: true,
            changed: true,
            reused: false,
        })
        .unwrap(),
        serde_json::to_value(ProfileShowResult {
            project: "work".to_string(),
            active: sample_project_profile(),
            types: vec![type_definition()],
            hooks: Vec::new(),
            profile_local: ProfileLocalState::BuiltIn,
        })
        .unwrap(),
        serde_json::to_value(ProfileActivateResult {
            project: "work".to_string(),
            previous: crate::profiles::default_profile_pin(),
            active: crate::profiles::default_profile_pin(),
            config_hash: sha256_digest('a'),
            changed: true,
            audited: false,
            reused: false,
        })
        .unwrap(),
    ];
    let hook_envelope = serde_json::to_value(HookEnvelope {
        envelope_version: crate::hooks::HOOK_ENVELOPE_VERSION,
        phase: HookPhase::PreWrite,
        project: "work".to_string(),
        operations: Vec::new(),
        actor: "tester".to_string(),
        proposed_states: Vec::new(),
        aliases: BTreeMap::new(),
        new_revisions: BTreeMap::new(),
    })
    .unwrap();
    let audit_envelope = serde_json::to_value(crate::profiles::ProfileAuditEnvelope {
        audit_version: crate::profiles::PROFILE_AUDIT_VERSION,
        project: "work".to_string(),
        installation_id: installation_id(),
        candidate: crate::profiles::default_profile_pin(),
        config: serde_json::json!({}),
        types: vec![type_definition()],
        renames: None,
        timeout_seconds: 1,
        output_limit_bytes: 1,
    })
    .unwrap();

    for value in &result_values {
        assert!(
            result_validator.is_valid(&serde_json::json!({
                "schema_version": WIRE_SCHEMA_VERSION,
                "result": value,
            })),
            "{value}"
        );
    }
    assert!(hook_validator.is_valid(&hook_envelope));
    assert!(audit_validator.is_valid(&audit_envelope));

    let mut status = serde_json::to_value(sample_status_result(Vec::new())).unwrap();
    status["project"] = Value::String("NOT_VALID".to_string());
    assert!(result_validator.is_valid(&serde_json::json!({
        "schema_version": WIRE_SCHEMA_VERSION,
        "result": status,
    })));

    // The result, hook and audit schemas each carry their own copy of the
    // grammar, so every location gets the whole list.
    for project in malformed_project_names() {
        for value in &result_values {
            let mut value = value.clone();
            value["project"] = Value::from(project);
            assert!(
                !result_validator.is_valid(&serde_json::json!({
                    "schema_version": WIRE_SCHEMA_VERSION,
                    "result": value,
                })),
                "result {project}"
            );
        }
        let mut hook = hook_envelope.clone();
        hook["project"] = Value::from(project);
        assert!(!hook_validator.is_valid(&hook), "hook {project}");
        let mut audit = audit_envelope.clone();
        audit["project"] = Value::from(project);
        assert!(!audit_validator.is_valid(&audit), "audit {project}");
    }
}
