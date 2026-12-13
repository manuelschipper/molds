//! The round-trippable document grammar used by `show` and `apply`.
//!
//! This is the materialized form `show` prints and `apply` parses. The
//! authoritative prose grammar lives in `docs/grammar.md`;
//! this module is its executable form. Grammar tokens are frozen wire
//! and deliberately do not derive from [`crate::name::NAME`] — a
//! product rename must never change how documents materialize or parse.

mod escape;
mod field_key;
mod hash;
mod normalize;
mod parse;
mod render;
mod section_name;
mod title;
mod validate;

pub use field_key::{FieldKey, WritableFieldKey};
pub use hash::content_hash;
pub use normalize::normalize_content;
pub use parse::{HeaderIdentity, ParseError, parse_document, parse_document_with_header};
pub use render::render_document;
pub use section_name::SectionName;
pub use title::MoldTitle;
pub use validate::ValidationError;
pub(crate) use validate::validate_line;

use crate::Revision;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Column-0 introducer every structural marker starts with. Markers are
/// recognized only at the start of a line; rendering escapes content
/// lines that begin with it (see `escape`), so a rendered document never
/// carries one as content.
pub(crate) const MARKER_PREFIX: &str = "<!-- molds:";

/// Header-open line, carrying the grammar version.
pub(crate) const HEADER_OPEN: &str = "<!-- molds:doc v1";

/// Prefix used to distinguish a wrong-version header from a missing one.
pub(crate) const HEADER_DOC_PREFIX: &str = "<!-- molds:doc";

/// Header-close line.
pub(crate) const HEADER_CLOSE: &str = "-->";

/// Divider inside the header: entries below it are informational. `apply`
/// checks the `id` and `type` against its target and ignores the rest (the
/// rendered header says so in place).
pub(crate) const INFO_DIVIDER: &str =
    "# informational (apply checks id and type, ignores the rest):";

/// Section marker: this prefix, the JSON-encoded section name, ` -->`.
pub(crate) const SECTION_OPEN: &str = "<!-- molds:section ";

/// End-of-document terminator: `show` always emits it and `apply`
/// refuses input without it — the truncation guard.
pub(crate) const TERMINATOR: &str = "<!-- molds:end -->";

/// The most UTF-8 bytes a stored document may hold, counting its title, its
/// fields as compact JSON, and each section's name and content. A write
/// whose resulting document is larger fails `invalid`.
pub const DOCUMENT_MAX_BYTES: usize = 4 * 1024 * 1024;

/// A document's writable truth: exactly what `apply` diffs.
/// Edges are excluded: they render as information only and change only
/// through `edge`, although a revision snapshot records the mold's outgoing
/// edges and its content hash covers them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    /// The CAS base: current revision when rendered by `show`, asserted
    /// revision when parsed by `apply` for mandatory CAS.
    pub revision: Revision,
    pub title: String,
    pub state: String,
    pub fields: BTreeMap<String, Value>,
    /// Stored order. Order is NOT diffable state: the op vocabulary has
    /// no reorder op, so `apply` treats input order as insignificant
    /// and `show` renders stored order.
    pub sections: Vec<Section>,
}

/// One named section of a document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Section {
    pub name: String,
    /// Normalized content (see [`normalize_content`]): LF line endings,
    /// no leading/trailing blank lines. Marker-like lines are kept as
    /// written.
    pub content: String,
}

/// Informational header entries: rendered for humans and tooling,
/// ignored by `apply`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentMeta {
    pub id: String,
    /// The mold's type, fixed at create.
    #[serde(rename = "type")]
    pub mold_type: String,
    pub actor: String,
    pub created_at: String,
    pub updated_at: String,
    pub edges: Vec<EdgeInfo>,
}

/// One edge of a mold as its informational header lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeInfo {
    pub direction: EdgeDirection,
    pub edge_type: String,
    /// The mold id at the other end.
    pub other: String,
}

/// Edge direction seen from the mold: `out` when it is the edge's `from`,
/// `in` when it is the `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeDirection {
    Out,
    In,
}
