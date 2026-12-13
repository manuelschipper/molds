//! `batch-operation.json` and `batch-result.json`: the input and result of
//! `batch`.

use super::support::*;
use crate::batch_alias::BatchAlias;
use crate::doc::{MoldTitle, SectionName, WritableFieldKey};
use crate::edge_type::EdgeType;
use crate::events::ExtensionEventType;
use crate::mold_id::MoldId;
use crate::ops::{BatchOperation, MoldRef};
use crate::results::*;
use crate::schema::*;
use crate::state_name::StateName;
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn batch_result_schema_tracks_serialized_rust_fields() {
    assert_fields(
        &shape("batch_result"),
        serde_json::to_value(BatchResult {
            aliases: BTreeMap::new(),
            writes: BTreeMap::new(),
            results: Vec::new(),
            reused: false,
        })
        .unwrap(),
    );
}

#[test]
fn batch_operation_schema_tracks_serialized_rust_fields() {
    let batch_operation = shape("batch_operation");
    let mold = MoldRef::Id(MoldId::parse("work-1").unwrap());
    let operations = [
        BatchOperation::Create {
            title: MoldTitle::parse("title").unwrap(),
            mold_type: Some(crate::type_name::TypeName::parse("task").unwrap()),
            state: None,
            alias: Some(BatchAlias::parse("child").unwrap()),
        },
        BatchOperation::State {
            id: mold.clone(),
            state: StateName::parse("closed").unwrap(),
            base_revision: None,
        },
        BatchOperation::SectionSet {
            id: mold.clone(),
            section: SectionName::parse("Notes").unwrap(),
            content: "text".to_string(),
            base_revision: None,
        },
        BatchOperation::SectionAppend {
            id: mold.clone(),
            section: SectionName::parse("Notes").unwrap(),
            content: "text".to_string(),
            base_revision: None,
        },
        BatchOperation::SectionRemove {
            id: mold.clone(),
            section: SectionName::parse("Notes").unwrap(),
            base_revision: None,
        },
        BatchOperation::FieldSet {
            id: mold.clone(),
            key: WritableFieldKey::parse("priority").unwrap(),
            value: Value::Null,
            base_revision: None,
        },
        BatchOperation::FieldUnset {
            id: mold.clone(),
            key: WritableFieldKey::parse("priority").unwrap(),
            base_revision: None,
        },
        BatchOperation::TitleSet {
            id: mold.clone(),
            title: MoldTitle::parse("title").unwrap(),
            base_revision: None,
        },
        BatchOperation::EdgeAdd {
            from: mold.clone(),
            edge_type: EdgeType::parse("blocks").unwrap(),
            to: MoldRef::Alias(BatchAlias::parse("child").unwrap()),
            base_revision: None,
        },
        BatchOperation::EdgeRemove {
            from: mold.clone(),
            edge_type: EdgeType::parse("blocks").unwrap(),
            to: MoldRef::Alias(BatchAlias::parse("child").unwrap()),
            base_revision: None,
        },
        BatchOperation::Delete {
            id: mold.clone(),
            base_revision: None,
        },
        BatchOperation::Emit {
            event_type: ExtensionEventType::parse("ext.test").unwrap(),
            payload: Value::Null,
        },
    ];
    assert_eq!(
        batch_operation["$defs"]["batch_alias"],
        serde_json::json!({
            "type": "string",
            "pattern": "^[A-Za-z0-9_-]{1,64}$"
        })
    );
    assert_eq!(
        batch_operation["oneOf"][0]["properties"]["as"],
        serde_json::json!({
            "anyOf": [
                { "type": "null" },
                { "$ref": "#/$defs/batch_alias" }
            ]
        })
    );
    // A new operation must be added to the list above and to the schema.
    let all_operations = OpKind::ALL
        .into_iter()
        .map(|operation| operation.as_str().to_string())
        .collect::<BTreeSet<_>>();
    let schema_operations = batch_operation["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|definition| {
            let op = &definition["properties"]["op"];
            op["enum"]
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![op["const"].clone()])
        })
        .map(|op| op.as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    assert_eq!(schema_operations, all_operations);
    let mut serialized_operations = BTreeSet::new();
    let batch_operation_validator = jsonschema::draft202012::new(&batch_operation).unwrap();
    for operation in operations {
        let value = serde_json::to_value(operation).unwrap();
        serialized_operations.insert(value["op"].as_str().unwrap().to_string());
        assert!(batch_operation_validator.is_valid(&value), "{value}");
        let op = &value["op"];
        let definition = batch_operation["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|definition| {
                definition["properties"]["op"]["const"] == *op
                    || definition["properties"]["op"]["enum"]
                        .as_array()
                        .is_some_and(|names| names.contains(op))
            })
            .unwrap();
        let actual = value.as_object().unwrap().keys().collect::<BTreeSet<_>>();
        let properties = definition["properties"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<BTreeSet<_>>();
        let required = definition["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|field| field.as_str().unwrap())
            .collect::<BTreeSet<_>>();
        assert_eq!(actual, properties);
        assert!(required.iter().all(|field| value.get(*field).is_some()));
    }
    assert_eq!(serialized_operations, all_operations);
    for omitted_optional in [
        serde_json::json!({"op": "create", "title": "work"}),
        serde_json::json!({"op": "title_set", "id": "work-1", "title": "new"}),
    ] {
        assert!(
            batch_operation_validator.is_valid(&omitted_optional),
            "{omitted_optional}"
        );
    }
}

#[test]
fn batch_result_schema_requires_each_result_entry_shape() {
    let batch_result_validator = validator("batch_result");
    assert!(batch_result_validator.is_valid(&serde_json::json!({
        "aliases": {"child": "work-1"},
        "writes": {"work-1": {"revision": 1, "changed": true}},
        "results": [
            {"id": "work-1", "revision": 1, "changed": true},
            {"from": "work-1", "to": "work-2", "changed": true},
            {"event_type": "ext.done", "seq": 2}
        ],
        "reused": false
    })));
    assert!(!batch_result_validator.is_valid(&serde_json::json!({
        "aliases": {}, "writes": {},
        "results": [{"id": "work-1", "revision": 1}], "reused": false
    })));
}
