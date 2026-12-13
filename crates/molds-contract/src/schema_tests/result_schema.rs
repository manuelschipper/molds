//! `result.json`: the success envelope and every result a verb returns.

use super::support::*;
use crate::doc::{Document, DocumentMeta};
use crate::events::EventCursor;
use crate::git_commit::GitCommit;
use crate::results::*;
use crate::schema::*;
use crate::{LeaseTtl, Revision};
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn result_schema_tracks_serialized_rust_fields() {
    let result = shape("result");
    assert_fields(
        &result,
        serde_json::to_value(JsonResult {
            schema_version: WIRE_SCHEMA_VERSION,
            result: true,
        })
        .unwrap(),
    );
    for (definition, value) in [
        (
            "change_result",
            serde_json::to_value(ChangeResult {
                changed: true,
                reused: false,
            })
            .unwrap(),
        ),
        (
            "rename_result",
            serde_json::to_value(RenameResult {
                changed: true,
                reused: false,
                molds: 2,
            })
            .unwrap(),
        ),
        (
            "profile_audit_report",
            serde_json::to_value(sample_profile_audit_report()).unwrap(),
        ),
        (
            "lease_claim_next_result",
            serde_json::to_value(LeaseClaimNextResult { claim: None }).unwrap(),
        ),
        (
            "lease_release_result",
            serde_json::to_value(LeaseReleaseResult {
                released: true,
                reused: false,
            })
            .unwrap(),
        ),
        (
            "init_result",
            serde_json::to_value(InitResult {
                database_url: Some("postgres://app:secret@example.invalid/molds".to_string()),
                backup: None,
            })
            .unwrap(),
        ),
        (
            "project_create_result",
            serde_json::to_value(ProjectCreateResult {
                project: "work".to_string(),
                profile: crate::profiles::default_profile_pin(),
                registered: true,
            })
            .unwrap(),
        ),
        (
            "project_archive_result",
            serde_json::to_value(ProjectArchiveResult {
                project: "work".to_string(),
                archived: true,
                changed: true,
                reused: false,
            })
            .unwrap(),
        ),
        (
            "local_backup_result",
            serde_json::to_value(LocalBackupResult {
                archive: "molds-local.tar".to_string(),
                server_running: true,
            })
            .unwrap(),
        ),
        (
            "local_stop_result",
            serde_json::to_value(LocalStopResult { stopped: true }).unwrap(),
        ),
        (
            "local_upgrade_backup",
            serde_json::to_value(local_upgrade_backup()).unwrap(),
        ),
        (
            "local_backups_list_result",
            serde_json::to_value(LocalBackupsListResult {
                backups: vec![local_upgrade_backup()],
            })
            .unwrap(),
        ),
        (
            "local_backups_prune_result",
            serde_json::to_value(LocalBackupsPruneResult {
                kept: vec![local_upgrade_backup()],
                pruned: Vec::new(),
                dry_run: true,
            })
            .unwrap(),
        ),
        (
            "schema_output",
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
        ),
        (
            "status_result",
            serde_json::to_value(sample_status_result(vec![])).unwrap(),
        ),
        (
            "type_definition",
            serde_json::to_value(type_definition()).unwrap(),
        ),
        (
            "edge_rules_result",
            serde_json::to_value(EdgeRulesResult {
                mold_type: "task".to_string(),
                transition_mode: crate::transition_mode::TransitionMode::Restricted,
                edge_rules: type_definition().edge_rules,
            })
            .unwrap(),
        ),
        (
            "profile_show_result",
            serde_json::to_value(ProfileShowResult {
                project: "work".to_string(),
                active: sample_project_profile(),
                types: vec![type_definition()],
                hooks: Vec::new(),
                profile_local: ProfileLocalState::BuiltIn,
            })
            .unwrap(),
        ),
    ] {
        assert_fields(&result["$defs"][definition], value);
    }
    assert_fields(
        &result["$defs"]["status_result"],
        serde_json::to_value(sample_status_result(vec![StatusIssue::DatabaseUnreachable])).unwrap(),
    );
    let list = ListResult {
        molds: vec![ListMold {
            id: "work-1".to_string(),
            title: "title".to_string(),
            mold_type: "task".to_string(),
            state: "open".to_string(),
            revision: Revision::FIRST,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            fields: None,
            sections: None,
        }],
        has_more: false,
        next_after: None,
    };
    assert_fields(
        &result["$defs"]["list_result"],
        serde_json::to_value(&list).unwrap(),
    );
    let mold = serde_json::to_value(&list.molds[0]).unwrap();
    let required = result["$defs"]["list_mold"]["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key.as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        mold.as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        required
    );
    let projection_properties = result["$defs"]["list_mold"]["properties"]
        .as_object()
        .unwrap();
    assert!(projection_properties.contains_key("fields"));
    assert!(projection_properties.contains_key("sections"));
}

/// Results of `create`, `show`, `list`, and `show --revisions`.
fn mold_result_samples() -> Vec<Value> {
    let hash = sha256_digest('a').to_string();
    vec![
        serde_json::to_value(CreateResult {
            id: "work-1".to_string(),
            revision: Revision::FIRST,
            changed: true,
            reused: false,
        })
        .unwrap(),
        serde_json::to_value(ShowResult {
            document: Document {
                revision: Revision::FIRST,
                title: "title".to_string(),
                state: "open".to_string(),
                fields: BTreeMap::new(),
                sections: Vec::new(),
            },
            meta: DocumentMeta {
                id: "work-1".to_string(),
                mold_type: "task".to_string(),
                actor: "tester".to_string(),
                created_at: "2026-01-01T00:00:00Z".to_string(),
                updated_at: "2026-01-01T00:00:00Z".to_string(),
                edges: Vec::new(),
            },
        })
        .unwrap(),
        serde_json::to_value(ListResult {
            molds: vec![ListMold {
                id: "work-1".to_string(),
                title: "title".to_string(),
                mold_type: "task".to_string(),
                state: "open".to_string(),
                revision: Revision::FIRST,
                created_at: "2026-01-01T00:00:00Z".to_string(),
                updated_at: "2026-01-01T00:00:00Z".to_string(),
                fields: None,
                sections: None,
            }],
            has_more: false,
            next_after: None,
        })
        .unwrap(),
        serde_json::to_value(ListResult {
            molds: vec![ListMold {
                id: "work-1".to_string(),
                title: "title".to_string(),
                mold_type: "task".to_string(),
                state: "open".to_string(),
                revision: Revision::FIRST,
                created_at: "2026-01-01T00:00:00Z".to_string(),
                updated_at: "2026-01-01T00:00:00Z".to_string(),
                fields: Some(BTreeMap::new()),
                sections: Some(Vec::new()),
            }],
            has_more: true,
            next_after: Some("work-1".to_string()),
        })
        .unwrap(),
        serde_json::to_value(vec![RevisionInfo {
            revision: Revision::FIRST,
            content_hash: hash,
            actor: "tester".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            deleted: false,
        }])
        .unwrap(),
        serde_json::to_value(vec![RevisionInfo {
            revision: Revision::FIRST,
            content_hash: "redacted".to_string(),
            actor: "tester".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            deleted: true,
        }])
        .unwrap(),
    ]
}

/// Results of `lease claim`, `lease beat`, and `lease release`.
fn lease_result_samples() -> Vec<Value> {
    vec![
        serde_json::to_value(LeaseClaimResult {
            token: "token".to_string(),
            id: "work-1".to_string(),
            purpose: "build".to_string(),
            claimed_revision: Revision::FIRST,
            ttl_seconds: LeaseTtl::from_i32(30).unwrap(),
            deadline: "2026-01-01T00:00:30Z".to_string(),
            live: true,
            reused: false,
            note: Some("pid 4242 on build-3".to_string()),
        })
        .unwrap(),
        serde_json::to_value(LeaseClaimNextResult {
            claim: Some(LeaseClaimResult {
                token: "token".to_string(),
                id: "work-1".to_string(),
                purpose: "build".to_string(),
                claimed_revision: Revision::FIRST,
                ttl_seconds: LeaseTtl::from_i32(30).unwrap(),
                deadline: "2026-01-01T00:00:30Z".to_string(),
                live: true,
                reused: false,
                note: None,
            }),
        })
        .unwrap(),
        serde_json::to_value(LeaseClaimNextResult { claim: None }).unwrap(),
        serde_json::to_value(LeaseBeatResult {
            token: "token".to_string(),
            ttl_seconds: LeaseTtl::from_i32(30).unwrap(),
            deadline: "2026-01-01T00:00:30Z".to_string(),
        })
        .unwrap(),
        serde_json::to_value(LeaseReleaseResult {
            released: true,
            reused: false,
        })
        .unwrap(),
    ]
}

/// Results of `batch`, and of `edge` and state administration.
fn batch_and_change_result_samples() -> Vec<Value> {
    vec![
        serde_json::to_value(BatchResult {
            aliases: BTreeMap::new(),
            writes: BTreeMap::new(),
            results: Vec::new(),
            reused: false,
        })
        .unwrap(),
        serde_json::to_value(ChangeResult {
            changed: true,
            reused: false,
        })
        .unwrap(),
        serde_json::to_value(RenameResult {
            changed: false,
            reused: true,
            molds: 0,
        })
        .unwrap(),
    ]
}

/// Results of `types list`, `types edges list`, `states list`, and the
/// state and transition lists.
fn state_result_samples() -> Vec<Value> {
    vec![
        serde_json::to_value(TypesResult {
            types: vec![type_definition()],
        })
        .unwrap(),
        serde_json::to_value(EdgeRulesResult {
            mold_type: "task".to_string(),
            transition_mode: crate::transition_mode::TransitionMode::Restricted,
            edge_rules: type_definition().edge_rules,
        })
        .unwrap(),
        serde_json::to_value(StatesResult {
            mold_type: "task".to_string(),
            transition_mode: crate::transition_mode::TransitionMode::Open,
            states: vec![StateDefinition {
                name: "open".to_string(),
                is_default: true,
                is_initial: true,
            }],
            transitions: Vec::new(),
        })
        .unwrap(),
        serde_json::to_value(vec![StateDefinition {
            name: "open".to_string(),
            is_default: true,
            is_initial: true,
        }])
        .unwrap(),
        serde_json::to_value(vec![TransitionDefinition {
            from: "open".to_string(),
            to: "closed".to_string(),
        }])
        .unwrap(),
    ]
}

fn local_upgrade_backup() -> LocalUpgradeBackup {
    LocalUpgradeBackup {
        path: "/home/user/.molds/backups/20261112T101500Z-aaaa.tar".to_string(),
        created_at: "2026-11-12T10:15:00.000000Z".to_string(),
        source_digest: sha256_digest('a'),
        bytes: 1024,
    }
}

/// Results of `schema`, `status`, `init`, `local`, `projects create/archive/unarchive`, and `update`.
fn installation_result_samples() -> Vec<Value> {
    vec![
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
        serde_json::to_value(InitResult {
            database_url: Some("postgres://app:secret@example.invalid/molds".to_string()),
            backup: Some("/home/user/.molds/backups/20261112T101500Z-3c1e58.tar".to_string()),
        })
        .unwrap(),
        serde_json::to_value(LocalBackupResult {
            archive: "molds-local.tar".to_string(),
            server_running: false,
        })
        .unwrap(),
        serde_json::to_value(LocalStopResult { stopped: true }).unwrap(),
        serde_json::to_value(LocalBackupsListResult {
            backups: Vec::new(),
        })
        .unwrap(),
        serde_json::to_value(LocalBackupsPruneResult {
            kept: vec![local_upgrade_backup()],
            pruned: vec![local_upgrade_backup()],
            dry_run: false,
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
        serde_json::to_value(sample_status_result(vec![])).unwrap(),
        serde_json::to_value(sample_status_result(vec![StatusIssue::DatabaseUnreachable])).unwrap(),
    ]
}

/// Results of `profile show`, `profile install`, and `profile remove`.
fn profile_result_samples() -> Vec<Value> {
    // SHA-1 and SHA-256 object names are the two resolved-commit lengths.
    let git_install = |length| {
        serde_json::to_value(ProfileInstallResult {
            pin: crate::profiles::ProfilePin {
                name: "sample".to_string(),
                version: "1".to_string(),
                digest: sha256_digest('a'),
            },
            source: crate::profiles::ProfilePackageSource::git(
                "https://example.test/sample.git".to_string(),
                GitCommit::parse(&"b".repeat(length)).unwrap(),
            )
            .unwrap(),
            installed: true,
        })
        .unwrap()
    };
    vec![
        serde_json::to_value(ProfileShowResult {
            project: "work".to_string(),
            active: sample_project_profile(),
            types: vec![type_definition()],
            hooks: Vec::new(),
            profile_local: ProfileLocalState::BuiltIn,
        })
        .unwrap(),
        serde_json::to_value(ProfileInstallResult {
            pin: crate::profiles::ProfilePin {
                name: "sample".to_string(),
                version: "1".to_string(),
                digest: sha256_digest('a'),
            },
            source: crate::profiles::ProfilePackageSource::local("/profiles/sample".to_string())
                .unwrap(),
            installed: true,
        })
        .unwrap(),
        git_install(40),
        git_install(64),
        serde_json::to_value(ProfileRemoveResult {
            pin: crate::profiles::default_profile_pin(),
            removed: true,
            forced: false,
        })
        .unwrap(),
        serde_json::to_value(sample_profile_audit_report()).unwrap(),
    ]
}

/// A noncompliant `profile audit` result planning a type and a state rename.
fn sample_profile_audit_report() -> ProfileAuditReport {
    ProfileAuditReport {
        audit: crate::profiles::ProfileAuditResult::new(vec![crate::profiles::ProfileViolation {
            rule: "core.profile_state".to_string(),
            mold: Some("work-1".to_string()),
            message: "not declared".to_string(),
        }]),
        renames: vec![
            PlannedRename {
                mold_type: "job".to_string(),
                state: None,
                to: "task".to_string(),
                molds: 1,
            },
            PlannedRename {
                mold_type: "task".to_string(),
                state: Some("todo".to_string()),
                to: "open".to_string(),
                molds: 0,
            },
        ],
    }
}

/// One event, and the results of `events` and `events emit`.
fn event_result_samples() -> Vec<Value> {
    let event = sample_event();
    vec![
        serde_json::to_value(event.clone()).unwrap(),
        serde_json::to_value(EventsResult {
            events: vec![event.clone()],
            start_cursor: EventCursor::parse("epoch:work:0").unwrap(),
            resume_cursor: event.cursor.clone(),
            reset_required: false,
            has_earlier: false,
            has_more: false,
        })
        .unwrap(),
        serde_json::to_value(EmitResult {
            cursor: EventCursor::parse("epoch:work:1").unwrap(),
            seq: 1,
            reused: false,
        })
        .unwrap(),
    ]
}

/// Results of `read`, `sql`, and `docs`.
fn query_and_docs_result_samples() -> Vec<Value> {
    vec![
        serde_json::to_value(ReadResult {
            results: vec![NamedReadResult {
                name: "molds".into(),
                rows: vec![
                    serde_json::value::to_raw_value(&serde_json::json!({"id": "work-1"})).unwrap(),
                ],
                truncation: None,
            }],
        })
        .unwrap(),
        serde_json::to_value(SqlQueryResult {
            rows: vec![serde_json::value::to_raw_value(&serde_json::json!({ "one": 1 })).unwrap()],
            truncation: None,
        })
        .unwrap(),
        serde_json::to_value(TopicResult {
            name: "setup".to_string(),
            contents: "text".to_string(),
        })
        .unwrap(),
        serde_json::to_value(vec![TopicSummaryResult {
            name: "setup".to_string(),
            summary: "Database setup.".to_string(),
        }])
        .unwrap(),
    ]
}

#[test]
fn result_schema_validates_rust_values_and_rejects_drift() {
    let result_values = [
        mold_result_samples(),
        lease_result_samples(),
        batch_and_change_result_samples(),
        state_result_samples(),
        installation_result_samples(),
        profile_result_samples(),
        event_result_samples(),
        query_and_docs_result_samples(),
        vec![Value::Bool(true), Value::String("text".to_string())],
    ]
    .concat();
    let result_validator = validator("result");
    let envelope = |result: &Value| {
        serde_json::json!({
            "schema_version": WIRE_SCHEMA_VERSION,
            "result": result,
        })
    };
    for result in result_values {
        assert!(result_validator.is_valid(&envelope(&result)), "{result}");
        // Every object result is closed, so a field the Rust type does not
        // emit is drift rather than an extension point.
        if let Value::Object(mut drifted) = result {
            drifted.insert("unexpected".to_string(), Value::Bool(true));
            let drifted = Value::Object(drifted);
            assert!(!result_validator.is_valid(&envelope(&drifted)), "{drifted}");
        }
    }
    let profile_pin = serde_json::json!({
        "name": "sample",
        "version": "1",
        "digest": sha256_digest('a'),
    });
    for result in [
        serde_json::json!({
            "pin": profile_pin, "source_kind": "archive", "source": "source",
            "resolved_commit": null, "installed": true
        }),
        serde_json::json!({
            "pin": profile_pin, "source_kind": "local", "source": "source",
            "resolved_commit": "b".repeat(40), "installed": true
        }),
        serde_json::json!({
            "pin": profile_pin, "source_kind": "git", "source": "source",
            "resolved_commit": null, "installed": true
        }),
        serde_json::json!({
            "pin": profile_pin, "source_kind": "git", "source": "source",
            "installed": true
        }),
        serde_json::json!({
            "pin": profile_pin, "source_kind": "local", "source": "source",
            "resolved_commit": null, "installed": true, "unexpected": true
        }),
    ] {
        assert!(!result_validator.is_valid(&serde_json::json!({
            "schema_version": 1,
            "result": result
        })));
    }
    for resolved_commit in malformed_git_commits() {
        let result = serde_json::json!({
            "schema_version": 1,
            "result": {
                "pin": profile_pin, "source_kind": "git", "source": "source",
                "resolved_commit": resolved_commit, "installed": true
            }
        });
        assert!(!result_validator.is_valid(&result), "{result}");
    }
    assert!(
        serde_json::from_value::<ProfileInstallResult>(serde_json::json!({
            "pin": profile_pin,
            "source_kind": "local",
            "source": "source",
            "resolved_commit": null,
            "installed": true,
            "unexpected": true
        }))
        .is_err()
    );
    assert!(!result_validator.is_valid(&serde_json::json!({
        "schema_version": 1,
        "result": {"uncommitted_shape": true}
    })));
    assert!(!result_validator.is_valid(&serde_json::json!({
        "schema_version": 1,
        "result": {}
    })));
    assert!(!result_validator.is_valid(&serde_json::json!({
        "schema_version": 1,
        "result": {"reused": false, "unrestricted": true}
    })));
    assert!(!result_validator.is_valid(&serde_json::json!({
        "schema_version": 1,
        "result": {"rows": [], "truncated": false, "truncation": null}
    })));
    assert!(!result_validator.is_valid(&serde_json::json!({
        "schema_version": 1,
        "result": {"id": "work-1", "revision": -1, "changed": true, "reused": false}
    })));
    assert!(!result_validator.is_valid(&serde_json::json!({
        "schema_version": 1,
        "result": {
            "events": [], "start_cursor": "epoch:work:0",
            "resume_cursor": "epoch:work:0", "reset_required": true,
            "has_earlier": false, "has_more": false
        }
    })));
    assert!(!result_validator.is_valid(&serde_json::json!({
        "schema_version": 1,
        "result": [{
            "id": "work-1", "title": "title", "type": "task", "state": "open",
            "revision": 1, "updated_at": "2026-01-01T00:00:00Z"
        }]
    })));
    assert!(result_validator.is_valid(&serde_json::json!({
        "schema_version": 1,
        "result": []
    })));
    assert!(!result_validator.is_valid(&serde_json::json!({
        "schema_version": 1,
        "result": {
            "events": [], "start_cursor": "epoch:work:0",
            "resume_cursor": "epoch:work:0", "reset_required": false,
            "has_earlier": false
        }
    })));
    assert!(!result_validator.is_valid(&serde_json::json!({
        "schema_version": 1,
        "result": {
            "cursor": "epoch:work:1", "seq": 1, "event_type": "core.create",
            "mold": "work-1", "payload": {}, "actor": "tester",
            "session_principal": "molds_app", "created_at": "2026-01-01T00:00:00Z"
        }
    })));
}

#[test]
fn list_result_schema_ties_next_after_to_has_more() {
    let result_validator = validator("result");
    for valid in [
        serde_json::json!({
            "molds": [{
                "id": "work-1", "title": "title", "type": "task", "state": "open", "revision": 1,
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z"
            }],
            "has_more": false, "next_after": null
        }),
        serde_json::json!({
            "molds": [{
                "id": "work-1", "title": "title", "type": "task", "state": "open", "revision": 1,
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z", "fields": {}
            }],
            "has_more": false, "next_after": null
        }),
        serde_json::json!({
            "molds": [{
                "id": "work-1", "title": "title", "type": "task", "state": "open", "revision": 1,
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z", "sections": []
            }],
            "has_more": true, "next_after": "work-1"
        }),
    ] {
        assert!(result_validator.is_valid(&serde_json::json!({
            "schema_version": 1,
            "result": valid
        })));
    }
    for result in [
        serde_json::json!({"molds": [], "has_more": true, "next_after": null}),
        serde_json::json!({"molds": [], "has_more": true, "next_after": "work-1"}),
        serde_json::json!({"molds": [], "has_more": false, "next_after": "work-1"}),
        serde_json::json!({
            "molds": [{
                "id": "work-1", "title": "title", "type": "task", "state": "open", "revision": 1,
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z", "fields": null
            }],
            "has_more": false, "next_after": null
        }),
        serde_json::json!({
            "molds": [{
                "id": "work-1", "title": "title", "type": "task", "state": "open", "revision": 1,
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z", "sections": null
            }],
            "has_more": false, "next_after": null
        }),
    ] {
        assert!(!result_validator.is_valid(&serde_json::json!({
            "schema_version": 1,
            "result": result
        })));
    }
}
