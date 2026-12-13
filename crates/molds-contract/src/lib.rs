//! Shared domain identities and the frozen wire contract as Rust types.
//!
//! This crate owns validated value grammars used across Molds layers and the
//! typed mirror of `molds schema`. It contains no database access or CLI
//! execution; `molds-store` and `molds` depend on it, never the reverse.

/// Serialize a validated string newtype as its string and deserialize it
/// through its `parse`, so wire input is validated at decode time.
macro_rules! serde_via_parse {
    ($type:ty) => {
        impl serde::Serialize for $type {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> serde::Deserialize<'de> for $type {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = <String as serde::Deserialize>::deserialize(deserializer)?;
                <$type>::parse(&value).map_err(serde::de::Error::custom)
            }
        }
    };
}

pub mod actor;
pub mod batch_alias;
pub mod doc;
pub mod docs_topic;
pub mod edge_type;
pub mod events;
pub mod exit;
pub mod git_commit;
pub mod git_ref;
pub mod hooks;
pub mod idempotency_key;
pub mod installation_id;
pub mod json_value;
pub mod lease_note;
pub mod lease_purpose;
pub mod lease_ttl;
pub mod list_since_timestamp;
pub mod mold_id;
pub mod name;
pub mod ops;
pub mod page_limit;
pub mod profiles;
pub mod project_name;
pub mod read;
pub mod results;
pub mod revision;
pub mod schema;
pub mod session;
pub mod sha256;
pub mod state_name;
pub mod transition_mode;
pub mod type_name;

// The only root re-exports. Every other type is imported through its module.
pub use lease_ttl::LeaseTtl;
pub use page_limit::{EventsPageLimit, ListPageLimit};
pub use revision::Revision;
