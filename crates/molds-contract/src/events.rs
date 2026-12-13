//! Frozen core event vocabulary and validated identity for events in the
//! separate `ext.*` namespace.

use crate::Revision;
use crate::edge_type::EdgeType;
use crate::hooks::HOOK_PAYLOAD_MAX_BYTES;
use crate::mold_id::MoldId;
use crate::ops::OpKind;
use crate::project_name::ProjectName;
use crate::sha256::Sha256Digest;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Value, json};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// Extension event payload bound in bytes (256 KiB) of serialized JSON, shared
/// by `events emit` raw input, batch `emit`, and SQL `api_v1.emit`.
pub const EXTENSION_EVENT_PAYLOAD_MAX_BYTES: usize = 256 * 1024;

/// A validated event type in the extension-owned `ext.*` namespace.
///
/// Values match `ext.[A-Za-z0-9._-]+` exactly and contain at most 200
/// UTF-8 bytes in total. Because the grammar is ASCII-only, the byte and
/// character limits are equivalent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionEventType(String);

impl ExtensionEventType {
    pub fn parse(value: &str) -> Result<ExtensionEventType, ExtensionEventTypeError> {
        let valid = value.starts_with("ext.")
            && (5..=200).contains(&value.len())
            && value.as_bytes()[4..]
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        if !valid {
            return Err(ExtensionEventTypeError);
        }
        Ok(ExtensionEventType(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ExtensionEventType {
    type Err = ExtensionEventTypeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        ExtensionEventType::parse(value)
    }
}

serde_via_parse!(ExtensionEventType);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("extension event type must match `ext.[A-Za-z0-9._-]+` (max 200 bytes)")]
pub struct ExtensionEventTypeError;

/// A validated event type of either namespace: one of [`CORE_EVENT_TYPES`]
/// or an [`ExtensionEventType`]. This is the `event_type` grammar of
/// `event.json`, so a value refused here can never name an event in a stream.
/// `molds events --type` reads one type's history with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventType(String);

impl EventType {
    pub fn parse(value: &str) -> Result<EventType, EventTypeError> {
        if CORE_EVENT_TYPES.contains(&value) {
            return Ok(EventType(value.to_string()));
        }
        ExtensionEventType::parse(value)
            .map(|event_type| EventType(event_type.0))
            .map_err(|_| EventTypeError)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is one of the [`SECTION_EVENT_TYPES`], the only types a
    /// section-filtered read (`molds events --section`) can return.
    pub fn is_section_event(&self) -> bool {
        SECTION_EVENT_TYPES.contains(&self.as_str())
    }
}

impl FromStr for EventType {
    type Err = EventTypeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        EventType::parse(value)
    }
}

serde_via_parse!(EventType);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error(
    "event type must be a core event type (`event_types` in `molds schema --json`) or match `ext.[A-Za-z0-9._-]+` (max 200 bytes)"
)]
pub struct EventTypeError;

/// A canonical event continuation token `<epoch>:<project>:<sequence>`.
///
/// The epoch is nonempty and colon-free, the project is a canonical project
/// name, and the sequence is a nonnegative `i64`. Sequence zero identifies
/// the stable start of the current project stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventCursor {
    epoch: String,
    project: String,
    sequence: i64,
}

impl EventCursor {
    pub fn new(epoch: &str, project: &str, sequence: i64) -> Result<EventCursor, EventCursorError> {
        if epoch.is_empty() || epoch.contains(':') {
            return Err(EventCursorError(format!(
                "event cursor epoch {epoch:?} must be nonempty and colon-free"
            )));
        }
        ProjectName::parse(project).map_err(|_| {
            EventCursorError(format!(
                "event cursor project {project:?} must match [a-z][a-z0-9]{{0,15}}"
            ))
        })?;
        if sequence < 0 {
            return Err(EventCursorError(format!(
                "event cursor sequence {sequence} must be nonnegative"
            )));
        }
        Ok(EventCursor {
            epoch: epoch.to_string(),
            project: project.to_string(),
            sequence,
        })
    }

    pub fn parse(value: &str) -> Result<EventCursor, EventCursorError> {
        let mut parts = value.split(':');
        let (Some(epoch), Some(project), Some(sequence), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(EventCursorError(format!(
                "event cursor {value:?} must have the exact shape <epoch>:<project>:<sequence>"
            )));
        };
        let parsed = sequence.parse::<i64>().map_err(|_| {
            EventCursorError(format!(
                "event cursor sequence {sequence:?} must be a nonnegative i64"
            ))
        })?;
        if parsed.to_string() != sequence {
            return Err(EventCursorError(format!(
                "event cursor sequence {sequence:?} must use canonical unsigned decimal notation"
            )));
        }
        EventCursor::new(epoch, project, parsed)
    }

    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn sequence(&self) -> i64 {
        self.sequence
    }
}

impl fmt::Display for EventCursor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}:{}:{}",
            self.epoch, self.project, self.sequence
        )
    }
}

impl FromStr for EventCursor {
    type Err = EventCursorError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        EventCursor::parse(value)
    }
}

impl Serialize for EventCursor {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for EventCursor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        EventCursor::parse(&value).map_err(de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct EventCursorError(String);

/// One change to a mold's document. Every write path builds both its hook
/// operation value and its `core.*` event payload here, so each core event
/// type has exactly one payload shape whichever verb wrote it.
#[derive(Debug, Clone, PartialEq)]
pub enum DocumentChange {
    Create {
        title: String,
        mold_type: String,
        state: String,
    },
    State {
        from: String,
        to: String,
    },
    SectionSet {
        section: String,
        content: String,
    },
    SectionAppend {
        section: String,
        content: String,
    },
    SectionRemove {
        section: String,
    },
    FieldSet {
        key: String,
        value: Value,
    },
    FieldUnset {
        key: String,
    },
    TitleSet {
        from: String,
        to: String,
    },
    Delete,
}

impl DocumentChange {
    pub const fn op(&self) -> OpKind {
        match self {
            DocumentChange::Create { .. } => OpKind::Create,
            DocumentChange::State { .. } => OpKind::State,
            DocumentChange::SectionSet { .. } => OpKind::SectionSet,
            DocumentChange::SectionAppend { .. } => OpKind::SectionAppend,
            DocumentChange::SectionRemove { .. } => OpKind::SectionRemove,
            DocumentChange::FieldSet { .. } => OpKind::FieldSet,
            DocumentChange::FieldUnset { .. } => OpKind::FieldUnset,
            DocumentChange::TitleSet { .. } => OpKind::TitleSet,
            DocumentChange::Delete => OpKind::Delete,
        }
    }

    /// The inline hook operation value: what the write asks for, including
    /// section content so pre-write policy can inspect it.
    pub fn hook_value(&self) -> Value {
        match self {
            DocumentChange::Create {
                title,
                mold_type,
                state,
            } => json!({ "title": title, "type": mold_type, "state": state }),
            DocumentChange::State { from, to } | DocumentChange::TitleSet { from, to } => {
                json!({ "from": from, "to": to })
            }
            DocumentChange::SectionSet { section, content }
            | DocumentChange::SectionAppend { section, content } => {
                json!({ "section": section, "content": content })
            }
            DocumentChange::SectionRemove { section } => json!({ "section": section }),
            DocumentChange::FieldSet { key, value } => json!({ "key": key, "value": value }),
            DocumentChange::FieldUnset { key } => json!({ "key": key }),
            DocumentChange::Delete => json!({}),
        }
    }

    /// The durable event payload, naming the mold and the revision the
    /// write produced. Section events carry the written content (the new
    /// section for `section_set`, the appended block for `section_append`)
    /// up to [`HOOK_PAYLOAD_MAX_BYTES`]; larger content is replaced by null
    /// with `truncated: true`. Either way they carry `block`, the hash of the
    /// stored block holding exactly that text (`api_v1.blocks`), null for a
    /// set that empties the section. `block` is that hash for a section set
    /// or append and `None` for every other change.
    pub fn event_payload(
        &self,
        mold: &MoldId,
        revision: Revision,
        block: Option<&Sha256Digest>,
    ) -> Value {
        let mut payload = match self {
            DocumentChange::SectionSet { section, content }
            | DocumentChange::SectionAppend { section, content } => {
                let truncated = content.len() > HOOK_PAYLOAD_MAX_BYTES;
                json!({
                    "section": section,
                    "content": (!truncated).then_some(content),
                    "content_bytes": content.len(),
                    "truncated": truncated,
                    "block": block.map(Sha256Digest::as_str),
                })
            }
            _ => {
                debug_assert!(block.is_none(), "only section writes store a block");
                self.hook_value()
            }
        };
        let object = payload
            .as_object_mut()
            .expect("document change payload is an object");
        object.insert("mold".to_string(), Value::String(mold.to_string()));
        object.insert("revision".to_string(), Value::from(revision.as_i64()));
        payload
    }
}

/// One typed directed-edge change. Its hook operation value is the
/// `{from, type, to}` object; its `core.edge_*` event payload adds the
/// revision the change gave its `from` mold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeChange {
    pub add: bool,
    pub from: MoldId,
    pub edge_type: EdgeType,
    pub to: MoldId,
}

impl EdgeChange {
    pub const fn op(&self) -> OpKind {
        if self.add {
            OpKind::EdgeAdd
        } else {
            OpKind::EdgeRemove
        }
    }

    pub fn hook_value(&self) -> Value {
        json!({
            "from": self.from.to_string(),
            "type": self.edge_type.as_str(),
            "to": self.to.to_string(),
        })
    }

    pub fn event_payload(&self, from_revision: Revision) -> Value {
        let mut payload = self.hook_value();
        payload
            .as_object_mut()
            .expect("edge change payload is an object")
            .insert("revision".to_string(), Value::from(from_revision.as_i64()));
        payload
    }
}

// Core event types: every `core.*` literal (and `project.registered`) is
// written exactly once, here. Search the constant to find where an event
// type is appended; `OpKind::core_event_type` maps operations onto them.

/// Event type of the first event in a project stream. The one core event type
/// outside the `core.` namespace.
pub const PROJECT_REGISTERED_EVENT: &str = "project.registered";
pub const CREATE_EVENT: &str = "core.create";
pub const STATE_EVENT: &str = "core.state";
pub const SECTION_SET_EVENT: &str = "core.section_set";
pub const SECTION_APPEND_EVENT: &str = "core.section_append";
pub const SECTION_REMOVE_EVENT: &str = "core.section_remove";
pub const FIELD_SET_EVENT: &str = "core.field_set";
pub const FIELD_UNSET_EVENT: &str = "core.field_unset";
pub const TITLE_SET_EVENT: &str = "core.title_set";
pub const EDGE_ADD_EVENT: &str = "core.edge_add";
pub const EDGE_REMOVE_EVENT: &str = "core.edge_remove";
pub const DELETE_EVENT: &str = "core.delete";
/// Event type of a type administration change (`types` verb).
pub const TYPES_EVENT: &str = "core.types";
/// Event type of a state administration change (`states` verb); not the
/// mold state change, which is [`STATE_EVENT`].
pub const STATES_EVENT: &str = "core.states";
pub const LEASE_CLAIM_EVENT: &str = "core.lease_claim";
pub const LEASE_RELEASE_EVENT: &str = "core.lease_release";
pub const HOOK_FAILED_EVENT: &str = "core.hook_failed";
pub const PROFILE_ACTIVATED_EVENT: &str = "core.profile_activated";
/// Event type of `projects archive`: the last event of the project's stream
/// until it is unarchived.
pub const PROJECT_ARCHIVED_EVENT: &str = "core.project_archived";
pub const PROJECT_UNARCHIVED_EVENT: &str = "core.project_unarchived";

/// The core event types molds itself appends, published as `event_types` in
/// `molds schema --json`. Extension event types (`ext.*`) are not listed.
pub const CORE_EVENT_TYPES: &[&str] = &[
    PROJECT_REGISTERED_EVENT,
    CREATE_EVENT,
    STATE_EVENT,
    SECTION_SET_EVENT,
    SECTION_APPEND_EVENT,
    SECTION_REMOVE_EVENT,
    FIELD_SET_EVENT,
    FIELD_UNSET_EVENT,
    TITLE_SET_EVENT,
    EDGE_ADD_EVENT,
    EDGE_REMOVE_EVENT,
    DELETE_EVENT,
    TYPES_EVENT,
    STATES_EVENT,
    LEASE_CLAIM_EVENT,
    LEASE_RELEASE_EVENT,
    HOOK_FAILED_EVENT,
    PROFILE_ACTIVATED_EVENT,
    PROJECT_ARCHIVED_EVENT,
    PROJECT_UNARCHIVED_EVENT,
];

/// The core section event types, whose `section` payload key names the
/// section written. Listed in the order of the `events_by_section` index
/// predicate in `schema.sql`, so a read can state that predicate verbatim
/// and use the index.
pub const SECTION_EVENT_TYPES: &[&str] = &[
    SECTION_SET_EVENT,
    SECTION_APPEND_EVENT,
    SECTION_REMOVE_EVENT,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::OpKind;

    #[test]
    fn extension_event_type_constructs_parses_and_serializes_as_a_string() {
        let event_type = ExtensionEventType::parse("ext.runner.completed").unwrap();
        assert_eq!(event_type.as_str(), "ext.runner.completed");
        assert_eq!(
            "ext.runner.completed"
                .parse::<ExtensionEventType>()
                .unwrap(),
            event_type
        );
        assert_eq!(
            serde_json::to_string(&event_type).unwrap(),
            r#""ext.runner.completed""#
        );
        assert_eq!(
            serde_json::from_str::<ExtensionEventType>(r#""ext.runner.completed""#).unwrap(),
            event_type
        );
    }

    #[test]
    fn extension_event_type_accepts_exactly_200_ascii_bytes() {
        let exact = format!("ext.{}", "a".repeat(196));
        assert_eq!(exact.len(), 200);
        assert_eq!(ExtensionEventType::parse(&exact).unwrap().as_str(), exact);
    }

    #[test]
    fn extension_event_type_rejects_malformed_and_overlong_values() {
        let oversized = format!("ext.{}", "a".repeat(197));
        assert_eq!(oversized.len(), 201);
        for value in ["ext.", "core.test", "ext.bad/slash", "ext.café", &oversized] {
            assert!(ExtensionEventType::parse(value).is_err(), "{value:?}");
            assert!(value.parse::<ExtensionEventType>().is_err(), "{value:?}");
            assert!(
                serde_json::from_value::<ExtensionEventType>(serde_json::json!(value)).is_err(),
                "{value:?}"
            );
        }
    }

    #[test]
    fn event_type_accepts_both_namespaces_and_nothing_a_stream_cannot_hold() {
        for value in CORE_EVENT_TYPES
            .iter()
            .copied()
            .chain(["ext.swarmr.journal"])
        {
            assert_eq!(EventType::parse(value).unwrap().as_str(), value);
        }
        for value in ["", "core.bogus", "project.archived", "ext.", "mold.created"] {
            assert!(value.parse::<EventType>().is_err(), "{value:?}");
        }
    }

    #[test]
    fn event_cursor_constructs_parses_and_serializes_as_one_canonical_string() {
        let cursor = EventCursor::new("restored", "work2", 42).unwrap();
        assert_eq!(cursor.epoch(), "restored");
        assert_eq!(cursor.project(), "work2");
        assert_eq!(cursor.sequence(), 42);
        assert_eq!(cursor.to_string(), "restored:work2:42");
        assert_eq!(EventCursor::parse(&cursor.to_string()).unwrap(), cursor);
        assert_eq!(
            serde_json::to_string(&cursor).unwrap(),
            r#""restored:work2:42""#
        );
        assert_eq!(
            serde_json::from_str::<EventCursor>(r#""restored:work2:42""#).unwrap(),
            cursor
        );
        assert_eq!(
            EventCursor::new("epoch", "work", i64::MAX)
                .unwrap()
                .to_string(),
            "epoch:work:9223372036854775807"
        );
        // Only the constructor can be handed an epoch that would break the
        // three-part string; `parse` splits on the colon first.
        assert!(EventCursor::new("bad:epoch", "work", 0).is_err());
    }

    #[test]
    fn event_cursor_rejects_malformed_and_noncanonical_strings() {
        for value in [
            "",
            "epoch",
            "epoch:work",
            "epoch:work:0:extra",
            ":work:0",
            "epoch::0",
            "epoch:Work:0",
            "epoch:abcdefghijklmnopq:0",
            "epoch:work:-1",
            "epoch:work:-0",
            "epoch:work:+1",
            "epoch:work:01",
            "epoch:work:1\n",
            "epoch:work:9223372036854775808",
        ] {
            assert!(EventCursor::parse(value).is_err(), "{value}");
            assert!(
                serde_json::from_value::<EventCursor>(serde_json::json!(value)).is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn every_operation_event_is_in_the_core_catalog() {
        for event_type in OpKind::ALL.into_iter().filter_map(OpKind::core_event_type) {
            assert!(CORE_EVENT_TYPES.contains(&event_type), "{event_type}");
        }
    }
}
