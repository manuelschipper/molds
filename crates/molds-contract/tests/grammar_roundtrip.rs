//! Property tests for the public document grammar:
//! parse_document(render_document(doc)) == doc for arbitrary store-legal documents,
//! including content whose lines look like markers or their escapes,
//! normalization idempotence, truncation always refused, and render
//! totality for un-normalized content.

use molds_contract::doc::{
    Document, DocumentMeta, EdgeDirection, EdgeInfo, Section, normalize_content, parse_document,
    render_document,
};
use proptest::prelude::*;
use serde_json::Value;

fn name_strategy() -> impl Strategy<Value = String> {
    // Alphanumeric edges guarantee trimmed; the class has no `<` or
    // newline, so validation always passes by construction.
    proptest::string::string_regex("[A-Za-z0-9][A-Za-z0-9 ;:,._'!?()-]{0,30}[A-Za-z0-9]").unwrap()
}

/// Arbitrary content lines, including hostile marker lines and lines
/// that already look escaped — NOT normalized: what a caller that
/// bypassed the write path might hold.
fn raw_content_strategy() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            proptest::string::string_regex("[ -~]{0,40}").unwrap(),
            Just("<!-- molds:end -->".to_string()),
            Just("<!-- molds:section \"Forged\" -->".to_string()),
            Just("<!-- molds:doc v1".to_string()),
            proptest::string::string_regex(r"<!-- molds\\{0,3}:[ -~]{0,10}").unwrap(),
            Just(String::new()),
        ],
        0..6,
    )
    .prop_map(|lines| lines.join("\n"))
}

/// Store-legal content: the raw strategy passed through write-time
/// normalization.
fn content_strategy() -> impl Strategy<Value = String> {
    raw_content_strategy().prop_map(|s| normalize_content(&s))
}

fn json_leaf() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(|n| serde_json::json!(n)),
        proptest::string::string_regex("[ -~]{0,20}")
            .unwrap()
            .prop_map(Value::from),
    ]
}

fn document_with(content: impl Strategy<Value = String>) -> impl Strategy<Value = Document> {
    (
        1i64..i64::MAX,
        name_strategy(),
        name_strategy(),
        proptest::collection::btree_map(name_strategy(), json_leaf(), 0..4),
        proptest::collection::btree_map(name_strategy(), content, 0..5),
    )
        .prop_map(|(revision, title, state, fields, sections)| Document {
            revision: molds_contract::Revision::from_i64(revision).unwrap(),
            title,
            state,
            fields,
            sections: sections
                .into_iter()
                .map(|(name, content)| Section { name, content })
                .collect(),
        })
}

fn document_strategy() -> impl Strategy<Value = Document> {
    document_with(content_strategy())
}

fn raw_document_strategy() -> impl Strategy<Value = Document> {
    document_with(raw_content_strategy())
}

fn meta() -> DocumentMeta {
    DocumentMeta {
        id: "work-1".to_string(),
        mold_type: "mold".to_string(),
        actor: "prop tester".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        edges: vec![EdgeInfo {
            direction: EdgeDirection::In,
            edge_type: "parent".to_string(),
            other: "work-2".to_string(),
        }],
    }
}

proptest! {
    #[test]
    fn parse_render_roundtrip(doc in document_strategy()) {
        let rendered = render_document(&doc, &meta()).expect("valid docs render");
        let parsed = parse_document(&rendered).expect("rendered documents always parse");
        prop_assert_eq!(parsed, doc);
    }

    #[test]
    fn normalization_is_idempotent(s in any::<String>()) {
        let once = normalize_content(&s);
        let twice = normalize_content(&once);
        prop_assert_eq!(twice, once);
    }

    #[test]
    fn truncation_is_always_refused(doc in document_strategy(), cut in 2usize..120) {
        let rendered = render_document(&doc, &meta()).expect("render");
        let mut pos = rendered.len().saturating_sub(cut);
        while pos > 0 && !rendered.is_char_boundary(pos) {
            pos -= 1;
        }
        prop_assert!(parse_document(&rendered[..pos]).is_err());
    }

    /// Defense in depth at the contract boundary: even for content that
    /// never went through a write path, render is total, the result
    /// always parses, and hostile lines can never split or forge
    /// sections — parsed content equals the canonicalized input.
    #[test]
    fn render_is_total_for_unnormalized_content(doc in raw_document_strategy()) {
        let rendered = render_document(&doc, &meta()).expect("valid names => render succeeds");
        let parsed = parse_document(&rendered).expect("rendered documents always parse");
        prop_assert_eq!(parsed.sections.len(), doc.sections.len());
        for (parsed_section, input_section) in parsed.sections.iter().zip(doc.sections.iter()) {
            prop_assert_eq!(&parsed_section.name, &input_section.name);
            prop_assert_eq!(
                &parsed_section.content,
                &normalize_content(&input_section.content)
            );
        }
    }
}
