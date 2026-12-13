//! `extension-package.json` (the package manifest), `profile-audit-envelope.json`,
//! and `profile-audit-result.json`. The envelope's installation id and project
//! name grammars are checked in `shared_grammars.rs`.

use super::support::*;
use crate::schema::*;
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn extension_package_schema_tracks_serialized_rust_fields() {
    let package = serde_json::to_value(crate::profiles::PackageManifest {
        name: "mirror".to_string(),
        version: "0.1.0".to_string(),
        compatibility: crate::profiles::ExtensionCompatibility {
            core: ">=0.1.0,<0.2.0".to_string(),
        },
        profile: None,
    })
    .unwrap();
    let package_fields = package
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    let extension_package = shape("extension_package");
    let package_required = extension_package["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key.as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    assert_eq!(package_fields, package_required);
    assert_fields(
        &extension_package["properties"]["compatibility"],
        package["compatibility"].clone(),
    );
}

#[test]
fn profile_audit_envelope_schema_tracks_serialized_rust_fields() {
    let envelope = serde_json::to_value(crate::profiles::ProfileAuditEnvelope {
        audit_version: crate::profiles::PROFILE_AUDIT_VERSION,
        project: "work".to_string(),
        installation_id: installation_id(),
        candidate: crate::profiles::default_profile_pin(),
        config: serde_json::json!({}),
        types: vec![type_definition()],
        renames: Some(profile_renames()),
        timeout_seconds: 10,
        output_limit_bytes: 1024,
    })
    .unwrap();
    let schema = shape("profile_audit_envelope");
    assert_fields(&schema, envelope.clone());
    for (definition, value) in [
        ("pin", &envelope["candidate"]),
        ("type", &envelope["types"][0]),
        ("state", &envelope["types"][0]["states"][0]),
        ("transition", &envelope["types"][0]["transitions"][0]),
        ("edge_rule", &envelope["types"][0]["edge_rules"][0]),
        ("renames", &envelope["renames"]),
    ] {
        assert_fields(&schema["$defs"][definition], value.clone());
    }
    let validator = validator("profile_audit_envelope");
    assert!(validator.is_valid(&envelope));
    let mut without_renames = envelope;
    without_renames["renames"] = Value::Null;
    assert!(validator.is_valid(&without_renames));
}

#[test]
fn profile_audit_result_schema_enforces_derived_compliance() {
    let validator = validator("profile_audit_result");
    let compliant = serde_json::json!({
        "audit_version": 1,
        "compliant": true,
        "violations": []
    });
    let noncompliant = serde_json::json!({
        "audit_version": 1,
        "compliant": false,
        "violations": [{"rule": "test.failure", "message": "failed"}]
    });
    assert!(validator.is_valid(&compliant));
    assert!(validator.is_valid(&noncompliant));

    let mut contradictory_compliant = noncompliant;
    contradictory_compliant["compliant"] = Value::Bool(true);
    assert!(!validator.is_valid(&contradictory_compliant));
    let mut contradictory_noncompliant = compliant;
    contradictory_noncompliant["compliant"] = Value::Bool(false);
    assert!(!validator.is_valid(&contradictory_noncompliant));
}

#[test]
fn extension_package_schema_tracks_the_manifest_type() {
    use crate::profiles::{
        ExtensionCompatibility, HookFilter, HookScope, PackageManifest, ProfileAuditCommand,
        ProfileHook, ProfileHooks, ProfileManifest,
    };
    let package_validator = validator("extension_package");
    let bare = PackageManifest {
        name: "mirror".to_string(),
        version: "0.1.0".to_string(),
        compatibility: ExtensionCompatibility {
            core: ">=0.1.0,<0.2.0".to_string(),
        },
        profile: None,
    };
    // Every optional profile field is populated so a field added to the real
    // manifest type but not to the schema fails `additionalProperties`.
    let filter = HookFilter {
        ops: Some(vec!["state".to_string()]),
        types: Some(vec!["task".to_string()]),
        to_states: Some(vec!["closed".to_string()]),
    };
    let pre_hook = ProfileHook {
        name: "check".to_string(),
        command: vec!["molds-mirror".to_string(), "hook".to_string()],
        timeout_seconds: Some(5),
        scope: Some(HookScope::Mold),
        filter: Some(filter.clone()),
    };
    let post_hook = ProfileHook {
        name: "notify".to_string(),
        command: vec!["molds-mirror".to_string(), "hook".to_string()],
        timeout_seconds: Some(5),
        scope: None,
        filter: Some(filter),
    };
    let with_profile = PackageManifest {
        profile: Some(ProfileManifest {
            config_schema: Some("config.schema.json".to_string()),
            default_config: serde_json::json!({"strict": true}),
            types: vec![type_definition()],
            renames: Some(profile_renames()),
            audit: Some(ProfileAuditCommand {
                command: vec!["molds-mirror".to_string(), "audit".to_string()],
                timeout_seconds: 60,
                output_limit_bytes: 1024,
            }),
            hooks: ProfileHooks {
                pre_write_budget_seconds: Some(10),
                post_write_budget_seconds: Some(10),
                pre_write: vec![pre_hook],
                post_write: vec![post_hook],
            },
            commands: BTreeMap::from([(
                "sync".to_string(),
                vec!["molds-mirror".to_string(), "sync".to_string()],
            )]),
            docs: BTreeMap::from([("guide".to_string(), "docs/guide.md".to_string())]),
        }),
        ..bare.clone()
    };
    for manifest in [&bare, &with_profile] {
        let value = serde_json::to_value(manifest).unwrap();
        assert!(package_validator.is_valid(&value), "{value}");
        assert_eq!(
            &serde_json::from_value::<PackageManifest>(value).unwrap(),
            manifest
        );
    }
    let package = serde_json::to_value(&bare).unwrap();
    let mut bad_package = package;
    bad_package["compatibility"]["core"] = serde_json::json!("");
    assert!(!package_validator.is_valid(&bad_package));
}
