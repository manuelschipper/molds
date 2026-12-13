//! Batch operation vocabulary. Hook envelopes use these wire
//! names and additionally use `types` and `states` for non-batch type and
//! state administration.

use crate::doc::{MoldTitle, SectionName, WritableFieldKey};
use crate::edge_type::EdgeType;
use crate::mold_id::MoldId;
use crate::state_name::StateName;
use crate::type_name::TypeName;
use crate::{Revision, batch_alias::BatchAlias, events, events::ExtensionEventType};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::Value;
use std::fmt;

/// Operation kind: the name of one batch operation, also the `op` of a hook
/// operation. An operation is not a verb: `section_remove` is `section remove`,
/// `field_unset` is `unset`, and `title_set` is `title`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpKind {
    Create,
    State,
    SectionSet,
    SectionAppend,
    /// Backed by `section remove`; also derived from `apply`.
    SectionRemove,
    FieldSet,
    /// Backed by the `unset` verb; also derived from `apply`.
    FieldUnset,
    /// Backed by the `title` verb; also derived from `apply`.
    TitleSet,
    EdgeAdd,
    EdgeRemove,
    /// Tombstones a mold; also derives an `edge_remove` for each of its
    /// outgoing edges.
    Delete,
    Emit,
}

/// A batch mold ref, the target of a batch operation: a canonical mold id,
/// or `$` plus the alias an earlier `create` in the same batch declared with
/// `as`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoldRef {
    Id(MoldId),
    Alias(BatchAlias),
}

impl MoldRef {
    pub fn parse(value: &str) -> Result<MoldRef, String> {
        match value.strip_prefix('$') {
            Some(alias) => BatchAlias::parse(alias)
                .map(MoldRef::Alias)
                .map_err(|error| error.to_string()),
            None => MoldId::parse(value)
                .map(MoldRef::Id)
                .map_err(|error| error.to_string()),
        }
    }
}

impl fmt::Display for MoldRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MoldRef::Id(id) => write!(formatter, "{id}"),
            MoldRef::Alias(alias) => write!(formatter, "${alias}"),
        }
    }
}

impl Serialize for MoldRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for MoldRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        MoldRef::parse(&value).map_err(de::Error::custom)
    }
}

/// Every field is a validated contract type, so a malformed title, section,
/// key, type, state, edge type, or target fails when the batch is decoded.
///
/// `base_revision` stays `Option` on the wire because its requirement depends
/// on durable state that JSON cannot describe: every document-mutating
/// operation must carry it when the target mold existed before the batch, and
/// must omit it when the target was created earlier in the same batch through
/// an alias. The store rejects a violating batch with an `invalid` error naming
/// the operation and mold. `section_append` is the designed lock-free path
/// and keeps the guard optional, as do edges, whose guard is on their `from`
/// mold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum BatchOperation {
    Create {
        title: MoldTitle,
        #[serde(rename = "type")]
        mold_type: Option<TypeName>,
        state: Option<StateName>,
        #[serde(rename = "as")]
        alias: Option<BatchAlias>,
    },
    State {
        id: MoldRef,
        state: StateName,
        #[serde(default)]
        base_revision: Option<Revision>,
    },
    SectionSet {
        id: MoldRef,
        section: SectionName,
        content: String,
        #[serde(default)]
        base_revision: Option<Revision>,
    },
    SectionAppend {
        id: MoldRef,
        section: SectionName,
        content: String,
        #[serde(default)]
        base_revision: Option<Revision>,
    },
    SectionRemove {
        id: MoldRef,
        section: SectionName,
        #[serde(default)]
        base_revision: Option<Revision>,
    },
    FieldSet {
        id: MoldRef,
        key: WritableFieldKey,
        value: Value,
        #[serde(default)]
        base_revision: Option<Revision>,
    },
    FieldUnset {
        id: MoldRef,
        key: WritableFieldKey,
        #[serde(default)]
        base_revision: Option<Revision>,
    },
    TitleSet {
        id: MoldRef,
        title: MoldTitle,
        #[serde(default)]
        base_revision: Option<Revision>,
    },
    EdgeAdd {
        from: MoldRef,
        edge_type: EdgeType,
        to: MoldRef,
        #[serde(default)]
        base_revision: Option<Revision>,
    },
    EdgeRemove {
        from: MoldRef,
        edge_type: EdgeType,
        to: MoldRef,
        #[serde(default)]
        base_revision: Option<Revision>,
    },
    Delete {
        id: MoldRef,
        #[serde(default)]
        base_revision: Option<Revision>,
    },
    Emit {
        event_type: ExtensionEventType,
        payload: Value,
    },
}

impl OpKind {
    /// The frozen wire name, as used in batch input and hook operations.
    pub const fn as_str(self) -> &'static str {
        match self {
            OpKind::Create => "create",
            OpKind::State => "state",
            OpKind::SectionSet => "section_set",
            OpKind::SectionAppend => "section_append",
            OpKind::SectionRemove => "section_remove",
            OpKind::FieldSet => "field_set",
            OpKind::FieldUnset => "field_unset",
            OpKind::TitleSet => "title_set",
            OpKind::EdgeAdd => "edge_add",
            OpKind::EdgeRemove => "edge_remove",
            OpKind::Delete => "delete",
            OpKind::Emit => "emit",
        }
    }

    /// The core event type each operation puts on the stream (wire
    /// names, frozen). `Emit` returns `None`: an emitted event carries
    /// its own `ext.*` type.
    pub const fn core_event_type(self) -> Option<&'static str> {
        match self {
            OpKind::Create => Some(events::CREATE_EVENT),
            OpKind::State => Some(events::STATE_EVENT),
            OpKind::SectionSet => Some(events::SECTION_SET_EVENT),
            OpKind::SectionAppend => Some(events::SECTION_APPEND_EVENT),
            OpKind::SectionRemove => Some(events::SECTION_REMOVE_EVENT),
            OpKind::FieldSet => Some(events::FIELD_SET_EVENT),
            OpKind::FieldUnset => Some(events::FIELD_UNSET_EVENT),
            OpKind::TitleSet => Some(events::TITLE_SET_EVENT),
            OpKind::EdgeAdd => Some(events::EDGE_ADD_EVENT),
            OpKind::EdgeRemove => Some(events::EDGE_REMOVE_EVENT),
            OpKind::Delete => Some(events::DELETE_EVENT),
            OpKind::Emit => None,
        }
    }

    pub const ALL: [OpKind; 12] = [
        OpKind::Create,
        OpKind::State,
        OpKind::SectionSet,
        OpKind::SectionAppend,
        OpKind::SectionRemove,
        OpKind::FieldSet,
        OpKind::FieldUnset,
        OpKind::TitleSet,
        OpKind::EdgeAdd,
        OpKind::EdgeRemove,
        OpKind::Delete,
        OpKind::Emit,
    ];
}

impl BatchOperation {
    pub const fn kind(&self) -> OpKind {
        match self {
            BatchOperation::Create { .. } => OpKind::Create,
            BatchOperation::State { .. } => OpKind::State,
            BatchOperation::SectionSet { .. } => OpKind::SectionSet,
            BatchOperation::SectionAppend { .. } => OpKind::SectionAppend,
            BatchOperation::SectionRemove { .. } => OpKind::SectionRemove,
            BatchOperation::FieldSet { .. } => OpKind::FieldSet,
            BatchOperation::FieldUnset { .. } => OpKind::FieldUnset,
            BatchOperation::TitleSet { .. } => OpKind::TitleSet,
            BatchOperation::EdgeAdd { .. } => OpKind::EdgeAdd,
            BatchOperation::EdgeRemove { .. } => OpKind::EdgeRemove,
            BatchOperation::Delete { .. } => OpKind::Delete,
            BatchOperation::Emit { .. } => OpKind::Emit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_names_are_snake_case() {
        let json = serde_json::to_string(&OpKind::SectionSet).unwrap();
        assert_eq!(json, "\"section_set\"");
        for kind in OpKind::ALL {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
        }
        let back: OpKind = serde_json::from_str("\"title_set\"").unwrap();
        assert_eq!(back, OpKind::TitleSet);
    }

    #[test]
    fn batch_operations_reject_unknown_fields() {
        let typo = r#"{"op":"title_set","id":"work-1","title":"x","base_revison":1}"#;
        assert!(serde_json::from_str::<BatchOperation>(typo).is_err());
    }

    #[test]
    fn batch_operations_validate_every_value_at_decode() {
        let valid = serde_json::from_str::<BatchOperation>(
            r#"{"op":"edge_add","from":"work-1","edge_type":"blocks","to":"$child"}"#,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&valid).unwrap(),
            r#"{"op":"edge_add","from":"work-1","edge_type":"blocks","to":"$child","base_revision":null}"#
        );
        for invalid in [
            r#"{"op":"title_set","id":"work-1","title":""}"#,
            r#"{"op":"title_set","id":"work-0","title":"x"}"#,
            r#"{"op":"title_set","id":"$bad alias","title":"x"}"#,
            r#"{"op":"state","id":"work-1","state":" open"}"#,
            r#"{"op":"section_set","id":"work-1","section":"a <!-- b","content":""}"#,
            r#"{"op":"field_set","id":"work-1","key":"core.private","value":1}"#,
            r#"{"op":"field_unset","id":"work-1","key":""}"#,
            r#"{"op":"edge_remove","from":"work-1","edge_type":"","to":"work-2"}"#,
            r#"{"op":"emit","event_type":"core.test","payload":{}}"#,
        ] {
            assert!(
                serde_json::from_str::<BatchOperation>(invalid).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn optional_batch_fields_may_be_omitted() {
        let create = r#"{"op":"create","title":"work"}"#;
        assert_eq!(
            serde_json::from_str::<BatchOperation>(create).unwrap(),
            BatchOperation::Create {
                title: MoldTitle::parse("work").unwrap(),
                mold_type: None,
                state: None,
                alias: None,
            }
        );
        let title = r#"{"op":"title_set","id":"work-1","title":"new"}"#;
        assert!(matches!(
            serde_json::from_str::<BatchOperation>(title).unwrap(),
            BatchOperation::TitleSet {
                base_revision: None,
                ..
            }
        ));
    }

    #[test]
    fn non_positive_batch_base_revision_is_rejected() {
        for revision in [0, -1] {
            let input = format!(
                r#"{{"op":"title_set","id":"work-1","title":"new","base_revision":{revision}}}"#
            );
            assert!(serde_json::from_str::<BatchOperation>(&input).is_err());
        }
    }
}
