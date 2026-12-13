//! Materialize a document: what `show` prints and `apply` parses.
//! Layout is pinned by `docs/grammar.md`; changing a byte of
//! it is a grammar version bump.

use super::escape::escape_line;
use super::{
    Document, DocumentMeta, EdgeDirection, FieldKey, HEADER_CLOSE, HEADER_OPEN, INFO_DIVIDER,
    MoldTitle, SECTION_OPEN, SectionName, TERMINATOR, ValidationError, content_hash,
    normalize_content,
};
use std::collections::BTreeSet;

/// Materialize a document. Total and defensive at the contract
/// boundary: grammar-structural strings are validated (invalid title,
/// section name, field key, or a duplicate section name is an error,
/// never corrupt output), and section content is canonicalized through
/// [`normalize_content`] and its marker-like lines escaped, so the
/// rendered form always parses and content can never split or forge
/// sections. For store-legal documents (validated + normalized at write)
/// normalization is a no-op by idempotence.
pub fn render_document(doc: &Document, meta: &DocumentMeta) -> Result<String, ValidationError> {
    MoldTitle::parse(&doc.title)?;
    for key in doc.fields.keys() {
        FieldKey::parse(key)?;
    }
    let mut seen = BTreeSet::new();
    for section in &doc.sections {
        SectionName::parse(&section.name)?;
        if !seen.insert(section.name.as_str()) {
            return Err(ValidationError::DuplicateSection {
                name: section.name.clone(),
            });
        }
    }

    let mut out = String::new();

    // Header: writable entries first, informational entries after the divider.
    out.push_str(HEADER_OPEN);
    out.push('\n');
    out.push_str(&format!("revision: {}\n", doc.revision));
    out.push_str(&format!("state: {}\n", js(&doc.state)));
    for (key, value) in &doc.fields {
        out.push_str(&format!("field {}: {}\n", js(key), value));
    }
    out.push_str(INFO_DIVIDER);
    out.push('\n');
    out.push_str(&format!("id: {}\n", js(&meta.id)));
    out.push_str(&format!("type: {}\n", js(&meta.mold_type)));
    let out_edges = meta
        .edges
        .iter()
        .filter(|edge| edge.direction == EdgeDirection::Out)
        .map(|edge| (edge.edge_type.as_str(), edge.other.as_str()));
    let hash = content_hash(doc, out_edges);
    out.push_str(&format!("hash: {}\n", js(hash.as_str())));
    out.push_str(&format!("actor: {}\n", js(&meta.actor)));
    out.push_str(&format!("created: {}\n", js(&meta.created_at)));
    out.push_str(&format!("updated: {}\n", js(&meta.updated_at)));
    for edge in &meta.edges {
        let dir = match edge.direction {
            EdgeDirection::Out => "out",
            EdgeDirection::In => "in",
        };
        let entry = serde_json::json!({
            "dir": dir,
            "type": edge.edge_type,
            "other": edge.other,
        });
        out.push_str(&format!("edge: {entry}\n"));
    }
    out.push_str(HEADER_CLOSE);
    out.push('\n');

    // Title as the leading H1 — body, not metadata.
    out.push('\n');
    out.push_str(&format!("# {}\n", doc.title));

    for section in &doc.sections {
        out.push('\n');
        out.push_str(&format!("{}{} -->\n", SECTION_OPEN, js(&section.name)));
        let content = normalize_content(&section.content);
        if !content.is_empty() {
            for line in content.split('\n') {
                out.push_str(&escape_line(line));
                out.push('\n');
            }
        }
    }

    out.push('\n');
    out.push_str(TERMINATOR);
    out.push('\n');
    Ok(out)
}

fn js(s: &str) -> String {
    serde_json::to_string(s).expect("string to json never fails")
}
