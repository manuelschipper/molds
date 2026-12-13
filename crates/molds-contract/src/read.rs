//! Ordered queries sharing a single bounded database snapshot.

use crate::page_limit::QueryRowLimit;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Most queries one read request may hold.
pub const READ_MAX_QUERIES: usize = 16;
/// Read request input bound in bytes (256 KiB) of raw `--stdin` or `--file`
/// input.
pub const READ_MAX_INPUT_BYTES: usize = 256 * 1024;
/// Maximum complete version-1 response envelope, excluding the terminating LF.
pub const READ_MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// One read query: SQL run against `api_v1`, the unique name its rows are
/// returned under, and the most rows it returns
/// ([`QueryRowLimit::DEFAULT`] when absent).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadQuery {
    pub name: String,
    pub sql: String,
    /// Absent selects the default; an explicit null is refused, as the
    /// `read_request` schema does.
    #[serde(
        default,
        deserialize_with = "present_limit",
        skip_serializing_if = "Option::is_none"
    )]
    pub limit: Option<QueryRowLimit>,
}

fn present_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<QueryRowLimit>, D::Error> {
    QueryRowLimit::deserialize(deserializer).map(Some)
}

/// A read request: the `read` verb's input, 1 to [`READ_MAX_QUERIES`] queries
/// answered in order from one database snapshot. Its shape is the
/// `read_request` schema.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    pub queries: Vec<ReadQuery>,
}

impl ReadRequest {
    /// Validate group limits and identifiers before opening a database connection.
    pub fn validate(&self) -> Result<(), String> {
        if self.queries.is_empty() || self.queries.len() > READ_MAX_QUERIES {
            return Err("read requires 1 to 16 queries".into());
        }
        let mut names = HashSet::new();
        for query in &self.queries {
            if query.name.is_empty() || !names.insert(&query.name) {
                return Err("read query names must be nonempty and unique".into());
            }
            if query.sql.trim().is_empty() {
                return Err("read SQL must not be empty".into());
            }
        }
        Ok(())
    }
}
