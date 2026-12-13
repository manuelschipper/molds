//! `error.json`: the error envelope written to stderr under `--json`.

use super::support::*;
use crate::Revision;
use crate::events::EventCursor;
use crate::results::*;
use crate::schema::*;
use std::collections::BTreeSet;

#[test]
fn error_schema_tracks_serialized_rust_fields() {
    let error = serde_json::to_value(
        JsonError::from_exit(WIRE_SCHEMA_VERSION, Exit::NotFound, "missing".to_string()).unwrap(),
    )
    .unwrap();
    let error_fields = error
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    let error_schema = shape("error");
    let required_error_fields = error_schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key.as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    assert_eq!(error_fields, required_error_fields);
}

#[test]
fn error_schema_ties_conditional_fields_to_their_exit() {
    let error_validator = validator("error");
    let error = serde_json::to_value(
        JsonError::from_exit(WIRE_SCHEMA_VERSION, Exit::NotFound, "missing".to_string()).unwrap(),
    )
    .unwrap();
    assert!(error_validator.is_valid(&error));
    let future_error = serde_json::to_value(
        JsonError::from_exit(
            WIRE_SCHEMA_VERSION + 1,
            Exit::NotFound,
            "missing".to_string(),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(!error_validator.is_valid(&future_error));
    let mut mismatch = error;
    mismatch["exit_code"] = Value::from(20);
    assert!(!error_validator.is_valid(&mismatch));

    let operation_error = serde_json::to_value(
        JsonError::from_exit(
            WIRE_SCHEMA_VERSION,
            Exit::Environment,
            "invalid".to_string(),
        )
        .unwrap()
        .with_operation_index(1),
    )
    .unwrap();
    assert!(error_validator.is_valid(&operation_error));
    let mut negative_operation_index = operation_error;
    negative_operation_index["operation_index"] = Value::from(-1);
    assert!(!error_validator.is_valid(&negative_operation_index));

    let reset = serde_json::to_value(
        JsonError::from_exit(
            WIRE_SCHEMA_VERSION,
            Exit::ResetRequired,
            "rebuild".to_string(),
        )
        .unwrap()
        .with_reset_start_cursor(EventCursor::parse("new:work:0").unwrap()),
    )
    .unwrap();
    assert!(error_validator.is_valid(&reset));
    let reset_without_cursor = JsonError::from_exit(
        WIRE_SCHEMA_VERSION,
        Exit::ResetRequired,
        "rebuild".to_string(),
    )
    .unwrap();
    assert!(!error_validator.is_valid(&serde_json::to_value(reset_without_cursor).unwrap()));
    let non_reset_with_cursor =
        JsonError::from_exit(WIRE_SCHEMA_VERSION, Exit::NotFound, "missing".to_string())
            .unwrap()
            .with_reset_start_cursor(EventCursor::parse("new:work:0").unwrap());
    assert!(!error_validator.is_valid(&serde_json::to_value(non_reset_with_cursor).unwrap()));

    let scope = ChangedScope {
        title: false,
        state: true,
        fields: vec!["ext.ci.attempts".to_string()],
        sections: vec!["Log".to_string()],
        edges: vec!["blocks".to_string()],
    };
    let conflict =
        JsonError::from_exit(WIRE_SCHEMA_VERSION, Exit::CasConflict, "stale".to_string())
            .unwrap()
            .with_cas_conflict(Revision::from_i64(5).unwrap(), Some((scope, true)));
    let mut conflict = serde_json::to_value(conflict).unwrap();
    assert!(error_validator.is_valid(&conflict));
    // The scope and whether it covers the request's target travel together.
    conflict.as_object_mut().unwrap().remove("target_changed");
    assert!(!error_validator.is_valid(&conflict));
    // An unusable base revision leaves nothing to diff; the revision alone is
    // still enough to retry.
    let unknown_base =
        JsonError::from_exit(WIRE_SCHEMA_VERSION, Exit::CasConflict, "stale".to_string())
            .unwrap()
            .with_cas_conflict(Revision::from_i64(5).unwrap(), None);
    assert!(error_validator.is_valid(&serde_json::to_value(unknown_base).unwrap()));
    let conflict_without_revision =
        JsonError::from_exit(WIRE_SCHEMA_VERSION, Exit::CasConflict, "stale".to_string()).unwrap();
    assert!(!error_validator.is_valid(&serde_json::to_value(conflict_without_revision).unwrap()));
    let non_conflict_with_revision =
        JsonError::from_exit(WIRE_SCHEMA_VERSION, Exit::NotFound, "missing".to_string())
            .unwrap()
            .with_cas_conflict(Revision::from_i64(5).unwrap(), None);
    assert!(!error_validator.is_valid(&serde_json::to_value(non_conflict_with_revision).unwrap()));

    let oversized = JsonError::from_exit(
        WIRE_SCHEMA_VERSION,
        Exit::ProjectionTooLarge,
        "narrow projection".to_string(),
    )
    .unwrap()
    .with_mold("work-7".to_string());
    assert!(error_validator.is_valid(&serde_json::to_value(oversized).unwrap()));
    let oversized_without_mold = JsonError::from_exit(
        WIRE_SCHEMA_VERSION,
        Exit::ProjectionTooLarge,
        "narrow projection".to_string(),
    )
    .unwrap();
    assert!(!error_validator.is_valid(&serde_json::to_value(oversized_without_mold).unwrap()));
    let invalid_oversized_mold = JsonError::from_exit(
        WIRE_SCHEMA_VERSION,
        Exit::ProjectionTooLarge,
        "narrow projection".to_string(),
    )
    .unwrap()
    .with_mold("not-an-id".to_string());
    assert!(!error_validator.is_valid(&serde_json::to_value(invalid_oversized_mold).unwrap()));
    let unrelated_mold =
        JsonError::from_exit(WIRE_SCHEMA_VERSION, Exit::NotFound, "missing".to_string())
            .unwrap()
            .with_mold("work-7".to_string());
    assert!(!error_validator.is_valid(&serde_json::to_value(unrelated_mold).unwrap()));
}
