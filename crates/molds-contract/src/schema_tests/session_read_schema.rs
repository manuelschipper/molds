//! `session-request.json` and `read-request.json`: the two request shapes
//! molds decodes from caller input.
//! `session-response.json` is checked in `crates/molds-cli/tests/cli/session.rs`.

use super::support::*;
use crate::schema::*;

#[test]
fn session_request_schema_accepts_the_frames_the_binary_decodes() {
    // The request type only deserializes, so compare verdicts frame by frame.
    let schema = contract_schema();
    let shape = &schema
        .json_shapes
        .iter()
        .find(|shape| shape.name == "session_request")
        .unwrap()
        .schema;
    let validator = jsonschema::draft202012::new(shape).unwrap();
    for (frame, accepted) in [
        (serde_json::json!({"id": "1", "argv": ["status"]}), true),
        (
            serde_json::json!({"id": "1", "argv": ["batch", "--stdin"], "stdin": "[]"}),
            true,
        ),
        (serde_json::json!({"id": "1", "argv": []}), true),
        (
            serde_json::json!({"id": "1", "argv": ["status"], "stdin": null}),
            false,
        ),
        (
            serde_json::json!({"id": "1", "argv": ["status"], "env": {}}),
            false,
        ),
        (serde_json::json!({"id": "1"}), false),
        (serde_json::json!({"argv": ["status"]}), false),
        (serde_json::json!({"id": 1, "argv": ["status"]}), false),
        (serde_json::json!({"id": "1", "argv": [1]}), false),
    ] {
        assert_eq!(validator.is_valid(&frame), accepted, "{frame}");
        assert_eq!(
            serde_json::from_value::<crate::session::SessionRequest>(frame.clone()).is_ok(),
            accepted,
            "{frame}"
        );
    }
}

#[test]
fn read_request_schema_and_validation_reject_invalid_groups() {
    use crate::read::ReadRequest;
    let schema = validator("read_request");
    let valid = serde_json::json!({"queries": [{"name": "molds", "sql": "select 1"}]});
    let largest =
        serde_json::json!({"queries": [{"name": "molds", "sql": "select 1", "limit": 1000}]});
    for valid in [&valid, &largest] {
        assert!(schema.is_valid(valid));
        assert!(
            serde_json::from_value::<ReadRequest>(valid.clone())
                .unwrap()
                .validate()
                .is_ok()
        );
    }
    for invalid in [
        serde_json::json!({"queries": []}),
        serde_json::json!({"queries": [{"name": "", "sql": "select 1"}]}),
        serde_json::json!({"queries": [{"name": "a", "sql": ""}]}),
        serde_json::json!({"queries": [{"name": "a", "sql": "select 1", "op": "create"}]}),
        serde_json::json!({"queries": vec![valid["queries"][0].clone(); 17]}),
        serde_json::json!({"queries": [{"name": "a", "sql": "select 1", "limit": 0}]}),
        serde_json::json!({"queries": [{"name": "a", "sql": "select 1", "limit": 1001}]}),
        serde_json::json!({"queries": [{"name": "a", "sql": "select 1", "limit": null}]}),
    ] {
        assert!(!schema.is_valid(&invalid));
        assert!(
            serde_json::from_value::<ReadRequest>(invalid)
                .map(|r| r.validate().is_err())
                .unwrap_or(true)
        );
    }
    let duplicate = serde_json::json!({"queries": [
        {"name": "same", "sql": "select 1"}, {"name": "same", "sql": "select 2"}
    ]});
    assert!(
        serde_json::from_value::<ReadRequest>(duplicate)
            .unwrap()
            .validate()
            .is_err()
    );
}
