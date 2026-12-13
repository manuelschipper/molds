//! Shared by the schema tests: the committed schema of a shape, a validator
//! for it, and sample values.

use crate::events::EventCursor;
use crate::installation_id::InstallationId;
use crate::results::*;
use crate::schema::*;
use crate::sha256::Sha256Digest;
use std::collections::BTreeSet;

/// The committed JSON Schema published under a shape name.
pub(super) fn shape(name: &str) -> Value {
    contract_schema()
        .json_shapes
        .into_iter()
        .find(|shape| shape.name == name)
        .unwrap()
        .schema
}

/// Assert that a schema definition requires and allows exactly the keys the
/// serialized Rust value has.
pub(super) fn assert_fields(definition: &Value, value: Value) {
    let actual = value
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    let required = definition["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key.as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    let properties = definition["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    assert_eq!(actual, required);
    assert_eq!(actual, properties);
}

/// A sample type with every list populated, so a field of a nested shape
/// missing from a schema fails.
pub(super) fn type_definition() -> TypeDefinition {
    TypeDefinition {
        name: "task".to_string(),
        is_default: true,
        transition_mode: crate::transition_mode::TransitionMode::Restricted,
        states: vec![StateDefinition {
            name: "open".to_string(),
            is_default: true,
            is_initial: true,
        }],
        transitions: vec![TransitionDefinition {
            from: "open".to_string(),
            to: "open".to_string(),
        }],
        edge_rules: vec![EdgeRuleDefinition {
            edge_type: "part-of".to_string(),
            target_type: "task".to_string(),
        }],
    }
}

/// Sample renames with both kinds populated, so a missing field fails.
pub(super) fn profile_renames() -> crate::profiles::ProfileRenames {
    crate::profiles::ProfileRenames {
        from_version: "0.9.0".to_string(),
        types: std::collections::BTreeMap::from([("job".to_string(), "task".to_string())]),
        states: std::collections::BTreeMap::from([(
            "task".to_string(),
            std::collections::BTreeMap::from([("todo".to_string(), "open".to_string())]),
        )]),
    }
}

pub(super) fn sha256_digest(byte: char) -> Sha256Digest {
    Sha256Digest::parse(&format!("sha256:{}", byte.to_string().repeat(64))).unwrap()
}

pub(super) fn installation_id() -> InstallationId {
    InstallationId::parse("019c017705e77cc29ab9bd39aad01cb4").unwrap()
}

pub(super) fn malformed_installation_ids() -> [String; 7] {
    [
        String::new(),
        "a".repeat(31),
        "a".repeat(33),
        "019C017705E77CC29AB9BD39AAD01CB4".to_string(),
        "019c0177-05e7-7cc2-9ab9-bd39aad01cb4".to_string(),
        "sha256:019c017705e77cc29ab9bd39aad01cb4".to_string(),
        "bad".to_string(),
    ]
}

pub(super) fn malformed_project_names() -> [&'static str; 7] {
    [
        "",
        "Work",
        "1work",
        "work-1",
        "NOT_VALID",
        "work_1",
        "abcdefghijklmnopq",
    ]
}

pub(super) fn malformed_git_commits() -> [String; 10] {
    [
        String::new(),
        "a".repeat(39),
        "a".repeat(65),
        "A".repeat(40),
        format!("{}B", "a".repeat(39)),
        format!("{}-{}", "a".repeat(20), "a".repeat(20)),
        format!("{} ", "a".repeat(39)),
        format!("sha256:{}", "a".repeat(64)),
        "a".repeat(32),
        "bad".to_string(),
    ]
}

pub(super) fn malformed_sha256_digests() -> [String; 6] {
    [
        String::new(),
        "a".repeat(64),
        "sha256:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .to_string(),
        "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string(),
        format!("sha256:{}", "a".repeat(63)),
        format!("sha256:{}", "a".repeat(65)),
    ]
}

pub(super) fn sample_project_profile() -> ProjectProfile {
    let config = serde_json::json!({});
    ProjectProfile {
        pin: crate::profiles::default_profile_pin(),
        config_hash: crate::profiles::profile_config_hash(&config),
        config,
        hook_budgets: crate::profiles::ProfileHookBudgets::default(),
        activated_at: "2026-01-01T00:00:00Z".to_string(),
        activated_by: "tester".to_string(),
    }
}

pub(super) fn sample_status_result(issues: Vec<StatusIssue>) -> StatusResult {
    StatusResult {
        issues,
        configuration_valid: true,
        database_url_source: Some(DatabaseUrlSource::Environment),
        database_reachable: Some(true),
        managed_roles_valid: Some(true),
        installation_id: Some(installation_id()),
        supported_public_api_version: 1,
        supported_schema_digest: sha256_digest('c'),
        compatibility: StatusCompatibility::Compatible,
        project: Some("work".to_string()),
        project_source: Some(ProjectSource::Environment),
        project_readable: Some(true),
        profile: Some(sample_project_profile()),
        profile_local: Some(ProfileLocalState::BuiltIn),
        binding_file: None,
        extensions_enumerable: false,
    }
}

pub(super) fn validator(name: &str) -> jsonschema::Validator {
    let schema = contract_schema();
    let shape = schema
        .json_shapes
        .iter()
        .find(|shape| shape.name == name)
        .unwrap()
        .schema
        .clone();
    let registry = schema
        .json_shapes
        .iter()
        .fold(jsonschema::Registry::new(), |registry, shape| {
            registry
                .add(shape.schema["$id"].as_str().unwrap(), &shape.schema)
                .unwrap()
        })
        .prepare()
        .unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&shape)
        .unwrap()
}

pub(super) fn sample_event() -> Event {
    Event {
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
    }
}
