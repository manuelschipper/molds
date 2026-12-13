//! Parse a materialized document (`apply` input). Strict by design:
//! anything that does not match the grammar fails loudly — a malformed
//! near-marker is never guessed at, and input without the terminator is
//! refused as possibly truncated.

use super::escape::unescape_line;
use super::{
    Document, FieldKey, HEADER_CLOSE, HEADER_DOC_PREFIX, HEADER_OPEN, INFO_DIVIDER, MARKER_PREFIX,
    MoldTitle, SECTION_OPEN, Section, SectionName, TERMINATOR, ValidationError,
};
use crate::Revision;
use crate::json_value::{JsonValueError, parse_json_value};
use crate::state_name::StateName;
use serde_json::Value;
use std::collections::BTreeMap;
use thiserror::Error;

/// Why a materialized document was refused by `apply`.
#[derive(Debug, Error)]
pub enum ParseError {
    #[error("missing header: first line must be `<!-- molds:doc v1`")]
    MissingHeader,
    #[error("unsupported grammar version: {0:?}")]
    BadVersion(String),
    #[error("line {line}: unknown or malformed header entry: {entry:?}")]
    BadHeaderEntry { line: usize, entry: String },
    #[error("line {line}: duplicate header key {key:?}")]
    DuplicateHeaderKey { line: usize, key: String },
    #[error("header is missing required key {0:?}")]
    MissingHeaderKey(&'static str),
    #[error("unterminated header: no `-->` line before end of input")]
    UnterminatedHeader,
    #[error("line {line}: expected the title as an H1 (`# <title>`)")]
    MissingTitle { line: usize },
    #[error("line {line}: content before the first section marker is not allowed")]
    PreambleContent { line: usize },
    #[error("line {line}: malformed marker: {entry:?}")]
    MalformedMarker { line: usize, entry: String },
    #[error("line {line}: duplicate section {name:?}")]
    DuplicateSection { line: usize, name: String },
    #[error(
        "missing end-of-document terminator `<!-- molds:end -->` — input may be truncated, refusing"
    )]
    MissingTerminator,
    #[error("line {line}: content after the end-of-document terminator")]
    TrailingContent { line: usize },
    #[error(
        "line {line}: writable entry below the informational divider: {entry:?} — move it \
         above the divider (below it, the entry would be silently ignored and, under apply's \
         deletion semantics, unset)"
    )]
    WritableBelowDivider { line: usize, entry: String },
    #[error("line {line}: {source}")]
    FieldValue { line: usize, source: JsonValueError },
    #[error("line {line}: state {state:?} is not a valid state name")]
    BadState { line: usize, state: String },
    #[error("document must not contain NUL")]
    Nul,
    #[error(transparent)]
    Invalid(#[from] ValidationError),
}

/// The informational header entries `apply` checks against its target: the
/// mold id and the mold type, each absent when the document leaves it out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeaderIdentity {
    pub id: Option<String>,
    pub mold_type: Option<String>,
}

/// Parse a materialized document, the form `show` prints, into the document
/// `apply` diffs against the stored one.
pub fn parse_document(input: &str) -> Result<Document, ParseError> {
    parse_document_with_header(input).map(|(document, _)| document)
}

/// Parse a materialized document and also return the mold id and type its
/// header names, if any. `apply` refuses a document that names another mold
/// or another type.
pub fn parse_document_with_header(input: &str) -> Result<(Document, HeaderIdentity), ParseError> {
    // PostgreSQL text cannot hold NUL, so no part of a document may carry it.
    if input.contains('\0') {
        return Err(ParseError::Nul);
    }
    // Liberal in line endings only: CRLF/CR input parses, everything
    // else is strict.
    let unified = input.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = unified.split('\n').collect();

    let first = lines.first().copied().unwrap_or("");
    if first != HEADER_OPEN {
        if first.starts_with(HEADER_DOC_PREFIX) {
            return Err(ParseError::BadVersion(first.to_string()));
        }
        return Err(ParseError::MissingHeader);
    }

    let mut revision: Option<Revision> = None;
    let mut state: Option<String> = None;
    let mut fields: BTreeMap<String, Value> = BTreeMap::new();
    let mut identity = HeaderIdentity::default();
    let mut informational = false;
    let mut i = 1usize;
    loop {
        let Some(&line) = lines.get(i) else {
            return Err(ParseError::UnterminatedHeader);
        };
        let line_no = i + 1;
        i += 1;
        if line == HEADER_CLOSE {
            break;
        }
        if line == INFO_DIVIDER {
            informational = true;
            continue;
        }
        if informational {
            // Everything below the divider is ignored by apply, except the
            // `id` and `type` it checks against its target and a
            // writable-shaped entry, which is almost certainly a misplaced
            // hand edit and would otherwise silently lose data under apply's
            // absence-is-removal semantics.
            let identity_entry = [("id", &mut identity.id), ("type", &mut identity.mold_type)]
                .into_iter()
                .find_map(|(key, slot)| {
                    let rest = line.strip_prefix(key)?.strip_prefix(": ")?;
                    Some((key, rest, slot))
                });
            if let Some((key, rest, slot)) = identity_entry {
                let value: String =
                    serde_json::from_str(rest).map_err(|_| ParseError::BadHeaderEntry {
                        line: line_no,
                        entry: line.to_string(),
                    })?;
                if slot.replace(value).is_some() {
                    return Err(ParseError::DuplicateHeaderKey {
                        line: line_no,
                        key: key.into(),
                    });
                }
                continue;
            }
            if line.starts_with("revision: ")
                || line.starts_with("state: ")
                || line.starts_with("field ")
            {
                return Err(ParseError::WritableBelowDivider {
                    line: line_no,
                    entry: line.to_string(),
                });
            }
            continue;
        }
        // Writable entries are machine-generated exact bytes; trailing
        // whitespace is never emitted and never accepted.
        if line != line.trim_end() {
            return Err(ParseError::BadHeaderEntry {
                line: line_no,
                entry: line.to_string(),
            });
        }
        if let Some(rest) = line.strip_prefix("revision: ") {
            // Strict decimal digits: no sign, no leading zeros.
            let strict = !rest.is_empty()
                && rest.bytes().all(|b| b.is_ascii_digit())
                && (rest.len() == 1 || !rest.starts_with('0'));
            let value = strict
                .then(|| rest.parse::<i64>().ok())
                .flatten()
                .and_then(|value| Revision::from_i64(value).ok())
                .ok_or_else(|| ParseError::BadHeaderEntry {
                    line: line_no,
                    entry: line.to_string(),
                })?;
            if revision.replace(value).is_some() {
                return Err(ParseError::DuplicateHeaderKey {
                    line: line_no,
                    key: "revision".into(),
                });
            }
        } else if let Some(rest) = line.strip_prefix("state: ") {
            let value: String =
                serde_json::from_str(rest).map_err(|_| ParseError::BadHeaderEntry {
                    line: line_no,
                    entry: line.to_string(),
                })?;
            if StateName::parse(&value).is_err() {
                return Err(ParseError::BadState {
                    line: line_no,
                    state: value,
                });
            }
            if state.replace(value).is_some() {
                return Err(ParseError::DuplicateHeaderKey {
                    line: line_no,
                    key: "state".into(),
                });
            }
        } else if let Some(rest) = line.strip_prefix("field ") {
            let (key, value) =
                parse_field_entry(rest).ok_or_else(|| ParseError::BadHeaderEntry {
                    line: line_no,
                    entry: line.to_string(),
                })?;
            let value = parse_json_value(value).map_err(|source| match source {
                JsonValueError::Syntax(_) => ParseError::BadHeaderEntry {
                    line: line_no,
                    entry: line.to_string(),
                },
                source => ParseError::FieldValue {
                    line: line_no,
                    source,
                },
            })?;
            FieldKey::parse(&key)?;
            if fields.contains_key(&key) {
                return Err(ParseError::DuplicateHeaderKey { line: line_no, key });
            }
            fields.insert(key, value);
        } else {
            return Err(ParseError::BadHeaderEntry {
                line: line_no,
                entry: line.to_string(),
            });
        }
    }
    let revision = revision.ok_or(ParseError::MissingHeaderKey("revision"))?;
    let state = state.ok_or(ParseError::MissingHeaderKey("state"))?;

    // The title: first non-blank line after the header must be the H1.
    while matches!(lines.get(i), Some(l) if l.trim().is_empty()) {
        i += 1;
    }
    let title_line_no = i + 1;
    let title = lines
        .get(i)
        .and_then(|l| l.strip_prefix("# "))
        .ok_or(ParseError::MissingTitle {
            line: title_line_no,
        })?
        .to_string();
    MoldTitle::parse(&title)?;
    i += 1;

    // Sections until the terminator. Non-blank content before the first
    // marker (the preamble) is refused.
    let mut sections: Vec<Section> = Vec::new();
    loop {
        while matches!(lines.get(i), Some(l) if l.trim().is_empty()) {
            i += 1;
        }
        let Some(&line) = lines.get(i) else {
            return Err(ParseError::MissingTerminator);
        };
        if line == TERMINATOR {
            i += 1;
            break;
        }
        if line.starts_with(MARKER_PREFIX) {
            let line_no = i + 1;
            let name = parse_section_marker(line).ok_or_else(|| ParseError::MalformedMarker {
                line: line_no,
                entry: line.to_string(),
            })?;
            SectionName::parse(&name)?;
            if sections.iter().any(|s| s.name == name) {
                return Err(ParseError::DuplicateSection {
                    line: line_no,
                    name,
                });
            }
            i += 1;
            let start = i;
            // Rendering escapes marker-like content lines, so any
            // column-0 marker line inside the body is structural intent,
            // never content.
            while matches!(lines.get(i), Some(l) if !l.starts_with(MARKER_PREFIX)) {
                i += 1;
            }
            if lines.get(i).is_none() {
                return Err(ParseError::MissingTerminator);
            }
            let content = strip_blank_edges(&lines[start..i]);
            sections.push(Section { name, content });
        } else {
            return Err(ParseError::PreambleContent { line: i + 1 });
        }
    }

    // Nothing but blank lines may follow the terminator.
    while let Some(&line) = lines.get(i) {
        if !line.trim().is_empty() {
            return Err(ParseError::TrailingContent { line: i + 1 });
        }
        i += 1;
    }

    let document = Document {
        revision,
        title,
        state,
        fields,
        sections,
    };
    Ok((document, identity))
}

/// Split `"<json-key>": <json-value>` after the `field ` prefix into the key
/// and the value's JSON text.
fn parse_field_entry(rest: &str) -> Option<(String, &str)> {
    let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
    let key = match stream.next() {
        Some(Ok(Value::String(k))) => k,
        _ => return None,
    };
    let tail = rest.get(stream.byte_offset()..)?;
    Some((key, tail.strip_prefix(": ")?))
}

/// Parse `<!-- molds:section "<name>" -->` into the name.
fn parse_section_marker(line: &str) -> Option<String> {
    let inner = line.strip_prefix(SECTION_OPEN)?.strip_suffix(" -->")?;
    serde_json::from_str(inner).ok()
}

/// Strip blank edge lines and unescape the rest into stored content.
fn strip_blank_edges(lines: &[&str]) -> String {
    let Some(start) = lines.iter().position(|l| !l.trim().is_empty()) else {
        return String::new();
    };
    let end = lines.iter().rposition(|l| !l.trim().is_empty()).unwrap();
    lines[start..=end]
        .iter()
        .map(|l| unescape_line(l))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::super::{DocumentMeta, EdgeDirection, EdgeInfo, render_document};
    use super::*;

    fn sample() -> Document {
        let mut fields = BTreeMap::new();
        fields.insert("priority".to_string(), serde_json::json!("high"));
        Document {
            revision: Revision::from_i64(7).unwrap(),
            title: "Fix the flaky lease test".to_string(),
            state: "open".to_string(),
            fields,
            sections: vec![
                Section {
                    name: "Problem".to_string(),
                    content: "The test races.\n\nInterior blank lines survive.".to_string(),
                },
                Section {
                    name: "Notes".to_string(),
                    content: String::new(),
                },
            ],
        }
    }

    fn meta() -> DocumentMeta {
        DocumentMeta {
            id: "work-12".to_string(),
            mold_type: "task".to_string(),
            actor: "tester".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-02T00:00:00Z".to_string(),
            edges: vec![EdgeInfo {
                direction: EdgeDirection::Out,
                edge_type: "parent".to_string(),
                other: "work-4".to_string(),
            }],
        }
    }

    #[test]
    fn crlf_input_parses() {
        let doc = sample();
        let rendered = render_document(&doc, &meta())
            .unwrap()
            .replace('\n', "\r\n");
        assert_eq!(parse_document(&rendered).unwrap(), doc);
    }

    #[test]
    fn missing_terminator_refused() {
        let rendered = render_document(&sample(), &meta()).unwrap();
        let cut = rendered.replace(TERMINATOR, "");
        assert!(matches!(
            parse_document(&cut),
            Err(ParseError::MissingTerminator)
        ));
    }

    #[test]
    fn informational_tampering_is_ignored() {
        let rendered = render_document(&sample(), &meta()).unwrap();
        let tampered = rendered.replace("actor: \"tester\"", "actor: not even json ~~~");
        assert_eq!(parse_document(&tampered).unwrap(), sample());
    }

    #[test]
    fn header_id_and_type_are_returned_and_must_be_one_json_string() {
        let rendered = render_document(&sample(), &meta()).unwrap();
        let (document, identity) = parse_document_with_header(&rendered).unwrap();
        assert_eq!(
            (document, identity),
            (
                sample(),
                HeaderIdentity {
                    id: Some(meta().id),
                    mold_type: Some(meta().mold_type),
                }
            )
        );
        for bad in [
            rendered.replace("\nhash: ", "\nid: \"work-2\"\nhash: "),
            rendered.replace("\nhash: ", "\nid: work-2\nhash: "),
            rendered.replace("\nhash: ", "\ntype: \"note\"\nhash: "),
            rendered.replace("\nhash: ", "\ntype: note\nhash: "),
        ] {
            assert!(parse_document(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unknown_header_key_refused() {
        let rendered = render_document(&sample(), &meta()).unwrap();
        let bad = rendered.replace("revision: 7\n", "revision: 7\npriority: 1\n");
        assert!(matches!(
            parse_document(&bad),
            Err(ParseError::BadHeaderEntry { .. })
        ));
    }

    #[test]
    fn duplicate_missing_and_malformed_structure_is_refused() {
        // A hand-edited document that repeats a writable entry must not
        // apply with the last value silently winning.
        let rendered = render_document(&sample(), &meta()).unwrap();
        let field = "field \"priority\": \"high\"\n";
        let duplicate = |error: &ParseError| matches!(error, ParseError::DuplicateHeaderKey { .. });
        type Expected<'a> = &'a dyn Fn(&ParseError) -> bool;
        let cases: [(String, Expected); 7] = [
            (
                rendered.replace("revision: 7\n", "revision: 7\nrevision: 8\n"),
                &duplicate,
            ),
            (
                rendered.replace("state: \"open\"\n", "state: \"open\"\nstate: \"closed\"\n"),
                &duplicate,
            ),
            (
                rendered.replace(field, &format!("{field}field \"priority\": \"low\"\n")),
                &duplicate,
            ),
            (rendered.replace("state: \"open\"\n", ""), &|error| {
                matches!(error, ParseError::MissingHeaderKey("state"))
            }),
            (rendered.replace("\n-->\n", "\n"), &|error| {
                matches!(error, ParseError::UnterminatedHeader)
            }),
            (
                rendered.replace("# Fix the flaky lease test\n", "Fix the flaky lease test\n"),
                &|error| matches!(error, ParseError::MissingTitle { .. }),
            ),
            (
                rendered.replace(
                    "<!-- molds:section \"Notes\" -->",
                    "<!-- molds:section Notes -->",
                ),
                &|error| matches!(error, ParseError::MalformedMarker { .. }),
            ),
        ];
        for (bad, expected) in cases {
            assert_ne!(bad, rendered);
            let error = parse_document(&bad).unwrap_err();
            assert!(expected(&error), "{error}");
        }
    }

    #[test]
    fn duplicate_section_refused() {
        // render refuses duplicates, so forge one by hand.
        let rendered = render_document(&sample(), &meta()).unwrap();
        let bad = rendered.replace(
            "<!-- molds:section \"Notes\" -->",
            "<!-- molds:section \"Problem\" -->",
        );
        assert!(matches!(
            parse_document(&bad),
            Err(ParseError::DuplicateSection { .. })
        ));
    }

    #[test]
    fn preamble_content_refused() {
        let rendered = render_document(&sample(), &meta()).unwrap();
        let bad = rendered.replace(
            "# Fix the flaky lease test\n",
            "# Fix the flaky lease test\nloose preamble text\n",
        );
        assert!(matches!(
            parse_document(&bad),
            Err(ParseError::PreambleContent { .. })
        ));
    }

    #[test]
    fn trailing_content_refused() {
        let rendered = render_document(&sample(), &meta()).unwrap();
        let bad = format!("{rendered}\nextra");
        assert!(matches!(
            parse_document(&bad),
            Err(ParseError::TrailingContent { .. })
        ));
    }

    #[test]
    fn wrong_version_refused() {
        let rendered = render_document(&sample(), &meta()).unwrap();
        let bad = rendered.replacen("v1", "v9", 1);
        assert!(matches!(
            parse_document(&bad),
            Err(ParseError::BadVersion(_))
        ));
    }

    #[test]
    fn marker_lines_are_escaped_in_render_and_round_trip() {
        let mut doc = sample();
        doc.sections[0].content =
            "before\n<!-- molds:end -->\n<!-- molds\\:section \"Forged\" -->\nafter".to_string();
        let rendered = render_document(&doc, &meta()).unwrap();
        assert!(rendered.contains("\n<!-- molds\\:end -->\n"));
        assert!(rendered.contains("\n<!-- molds\\\\:section \"Forged\" -->\n"));
        let parsed = parse_document(&rendered).unwrap();
        assert_eq!(parsed, doc);
    }

    #[test]
    fn hostile_section_name_in_input_refused() {
        // A hand-forged marker whose JSON name contains a marker fragment
        // must be refused by validation, not split the document.
        let rendered = render_document(&sample(), &meta()).unwrap();
        let bad = rendered.replace(
            "<!-- molds:section \"Notes\" -->",
            "<!-- molds:section \"evil --\\u003e forged\" -->",
        );
        assert!(parse_document(&bad).is_err());
    }

    #[test]
    fn revision_entry_is_strict_digits() {
        let rendered = render_document(&sample(), &meta()).unwrap();
        for bad in [
            "revision: 007",
            "revision: +7",
            "revision: 7 ",
            "revision: 0",
            "revision: -1",
        ] {
            let doc = rendered.replace("revision: 7", bad);
            assert!(
                matches!(parse_document(&doc), Err(ParseError::BadHeaderEntry { .. })),
                "{bad}"
            );
        }
    }

    #[test]
    fn writable_entry_below_divider_refused() {
        // A hand-edit hazard: a field moved below the divider would be
        // silently ignored and, under apply, unset. Loud beats silent.
        let rendered = render_document(&sample(), &meta()).unwrap();
        let moved = rendered
            .replace("field \"priority\": \"high\"\n", "")
            .replace(
                "# informational (apply checks id and type, ignores the rest):\n",
                "# informational (apply checks id and type, ignores the rest):\nfield \"priority\": \"high\"\n",
            );
        assert!(matches!(
            parse_document(&moved),
            Err(ParseError::WritableBelowDivider { .. })
        ));
    }

    #[test]
    fn render_refuses_invalid_structural_strings() {
        let mut doc = sample();
        doc.title = "evil -->".to_string();
        assert!(render_document(&doc, &meta()).is_err());

        let mut doc = sample();
        doc.fields.insert(String::new(), serde_json::json!(1));
        assert!(render_document(&doc, &meta()).is_err());

        let mut doc = sample();
        doc.sections[1].name = "Problem".to_string();
        assert!(matches!(
            render_document(&doc, &meta()),
            Err(ValidationError::DuplicateSection { .. })
        ));
    }
}
