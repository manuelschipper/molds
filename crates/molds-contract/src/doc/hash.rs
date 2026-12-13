//! Content hash: SHA-256 over a canonical JSON projection of one revision
//! snapshot — title, state, fields (sorted keys), sections in stored
//! order, and the mold's outgoing edges (sorted). The revision is
//! deliberately excluded: it is bookkeeping, not content. Informational in
//! the header; the store uses it for snapshot addressing.

use super::Document;
use crate::sha256::Sha256Digest;
use sha2::{Digest, Sha256};

/// Hash a document with its outgoing edges, given as `(edge type, target mold
/// id)` pairs in any order. Edges are not writable document content, but a
/// snapshot records them, so two snapshots that differ only in outgoing edges
/// hash differently.
pub fn content_hash<'a>(
    doc: &Document,
    out_edges: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Sha256Digest {
    let mut edges = out_edges.into_iter().collect::<Vec<_>>();
    edges.sort_unstable();
    let canonical = serde_json::json!({
        "title": doc.title,
        "state": doc.state,
        "fields": doc.fields,
        "sections": doc.sections.iter().map(|s| [&s.name, &s.content]).collect::<Vec<_>>(),
        "edges": edges.iter().map(|(edge_type, to)| [edge_type, to]).collect::<Vec<_>>(),
    });
    let bytes = serde_json::to_vec(&canonical).expect("canonical json never fails");
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let digest: [u8; 32] = hasher.finalize().into();
    Sha256Digest::from_sha256_bytes(digest)
}

#[cfg(test)]
mod tests {
    use super::super::Section;
    use super::*;
    use crate::Revision;
    use std::collections::BTreeMap;

    fn doc() -> Document {
        Document {
            revision: Revision::FIRST,
            title: "t".into(),
            state: "open".into(),
            fields: BTreeMap::new(),
            sections: vec![Section {
                name: "Notes".into(),
                content: "hello".into(),
            }],
        }
    }

    #[test]
    fn revision_does_not_change_hash() {
        let a = doc();
        let mut b = doc();
        b.revision = Revision::from_i64(99).unwrap();
        assert_eq!(content_hash(&a, []), content_hash(&b, []));
    }

    #[test]
    fn content_changes_hash() {
        let a = doc();
        let mut b = doc();
        b.sections[0].content = "world".into();
        assert_ne!(content_hash(&a, []), content_hash(&b, []));
        assert_ne!(
            content_hash(&a, []),
            content_hash(&a, [("blocks", "work-2")])
        );
    }
}
