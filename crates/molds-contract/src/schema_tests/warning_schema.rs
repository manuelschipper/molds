//! `warning.json`: the post-write hook warning.

use super::support::*;
use crate::results::*;
use crate::schema::*;

#[test]
fn warning_schema_tracks_serialized_rust_fields() {
    assert_fields(
        &shape("warning"),
        serde_json::to_value(PostWriteHookWarning {
            schema_version: WIRE_SCHEMA_VERSION,
            warning: "post_write_hook_failed".to_string(),
            hook: "10-notify".to_string(),
            write_committed: true,
            failure_event_recorded: true,
        })
        .unwrap(),
    );
}

#[test]
fn warning_schema_requires_a_committed_write() {
    let warning_validator = validator("warning");
    let warning = serde_json::to_value(PostWriteHookWarning {
        schema_version: WIRE_SCHEMA_VERSION,
        warning: "post_write_hook_failed".to_string(),
        hook: "10-notify".to_string(),
        write_committed: true,
        failure_event_recorded: true,
    })
    .unwrap();
    assert!(warning_validator.is_valid(&warning));
    let mut uncommitted = warning;
    uncommitted["write_committed"] = Value::Bool(false);
    assert!(!warning_validator.is_valid(&uncommitted));
}
