//! The vocabulary every schema shares: verbs, operations, event types, error
//! slugs, and version constants. Also the check that runs over every committed
//! schema at once.

use crate::results::*;
use crate::schema::*;

#[test]
fn schema_enumerates_the_frozen_vocabulary() {
    let schema = contract_schema();
    assert_eq!(schema.contract_schema_version, 1);
    assert_eq!(
        schema.environment,
        [
            "MOLDS_ADMIN_URL",
            "MOLDS_DATABASE_URL",
            "MOLDS_PROJECT",
            "MOLDS_ACTOR",
        ]
    );
    assert!(schema.operations.contains(&"section_remove".to_string()));
    assert!(schema.verbs.contains(&"title"));
    assert!(schema.verbs.contains(&"status"));
    assert_eq!(schema.api_v1_views[0].columns[0].sql_type, "text");
    assert_eq!(schema.api_v1_functions[0].default_arguments, 1);
}

#[test]
fn committed_json_schemas_track_the_rust_wire_vocabulary() {
    let schema = contract_schema();
    let shape = |name| {
        &schema
            .json_shapes
            .iter()
            .find(|shape| shape.name == name)
            .unwrap()
            .schema
    };
    let hook_ops = shape("hook_envelope")["$defs"]["operation"]["properties"]["op"]["enum"]
        .as_array()
        .unwrap();
    // Extension emits are outside profile policy, so hooks never see them.
    let mut operation_names = OpKind::ALL
        .into_iter()
        .filter(|operation| *operation != OpKind::Emit)
        .map(|operation| serde_json::to_value(operation).unwrap())
        .collect::<Vec<_>>();
    operation_names.push(Value::String(
        crate::hooks::TYPE_ADMIN_HOOK_OPERATION.to_string(),
    ));
    operation_names.push(Value::String(
        crate::hooks::STATE_ADMIN_HOOK_OPERATION.to_string(),
    ));
    assert_eq!(hook_ops, &operation_names);
    let filter_ops =
        shape("extension_package")["$defs"]["hook_filter"]["properties"]["ops"]["items"]["enum"]
            .as_array()
            .unwrap();
    assert_eq!(filter_ops, &operation_names);

    let core_events = shape("event")["properties"]["event_type"]["oneOf"][0]["enum"]
        .as_array()
        .unwrap();
    assert_eq!(
        core_events,
        &crate::events::CORE_EVENT_TYPES
            .iter()
            .map(|event| Value::String((*event).to_string()))
            .collect::<Vec<_>>()
    );

    let error_slugs = shape("error")["properties"]["error"]["enum"]
        .as_array()
        .unwrap();
    let exits = Exit::ALL.into_iter().filter(|exit| *exit != Exit::Ok);
    assert_eq!(
        error_slugs,
        &exits
            .map(|exit| Value::String(exit.slug().to_string()))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        shape("hook_envelope")["properties"]["envelope_version"]["const"],
        crate::hooks::HOOK_ENVELOPE_VERSION
    );
    assert_eq!(
        shape("result")["properties"]["schema_version"]["const"],
        WIRE_SCHEMA_VERSION
    );
    assert_eq!(
        shape("error")["properties"]["schema_version"]["const"],
        WIRE_SCHEMA_VERSION
    );
    assert_eq!(
        shape("warning")["properties"]["schema_version"]["const"],
        WIRE_SCHEMA_VERSION
    );
}

#[test]
fn committed_json_schemas_are_valid_draft_2020_12() {
    let schema = contract_schema();
    for shape in &schema.json_shapes {
        jsonschema::draft202012::meta::validate(&shape.schema)
            .unwrap_or_else(|error| panic!("{} is not a valid schema: {error}", shape.name));
    }
}
