//! Pure document mutations that staging and `apply` diffing make to a staged
//! document.

use molds_contract::doc::{Document, Section};
use serde_json::Value;

#[derive(Clone, Copy)]
pub(super) enum SectionMode {
    Set,
    Append,
}

pub(super) fn write_section(
    doc: &mut Document,
    section: &str,
    content: &str,
    mode: SectionMode,
) -> bool {
    // Appending nothing changes nothing, not even whether the section exists.
    if matches!(mode, SectionMode::Append) && content.is_empty() {
        return false;
    }
    match doc.sections.iter_mut().find(|item| item.name == section) {
        Some(existing) if matches!(mode, SectionMode::Append) && !existing.content.is_empty() => {
            existing.content = format!("{}\n\n{content}", existing.content);
            true
        }
        Some(existing) if existing.content == content => false,
        Some(existing) => {
            existing.content = content.to_string();
            true
        }
        None => {
            doc.sections.push(Section {
                name: section.to_string(),
                content: content.to_string(),
            });
            true
        }
    }
}

pub(super) fn remove_section(doc: &mut Document, section: &str) -> bool {
    let before = doc.sections.len();
    doc.sections.retain(|item| item.name != section);
    doc.sections.len() != before
}

pub(super) fn replace_title(doc: &mut Document, title: &str) -> String {
    std::mem::replace(&mut doc.title, title.to_string())
}

pub(super) fn set_field(doc: &mut Document, key: &str, value: &Value) -> bool {
    let changed = doc.fields.get(key) != Some(value);
    doc.fields.insert(key.to_string(), value.clone());
    changed
}

pub(super) fn unset_field(doc: &mut Document, key: &str) -> bool {
    doc.fields.remove(key).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use molds_contract::Revision;
    use molds_contract::doc::normalize_content;
    use std::collections::BTreeMap;

    fn document() -> Document {
        Document {
            revision: Revision::FIRST,
            title: "Original".to_string(),
            state: "open".to_string(),
            fields: BTreeMap::new(),
            sections: Vec::new(),
        }
    }

    #[test]
    fn section_writes_share_one_separator_and_normalization_rule() {
        let mut doc = document();
        let blank = normalize_content("  \n\t\n");
        assert!(!write_section(
            &mut doc,
            "notes",
            &blank,
            SectionMode::Append
        ));
        assert!(doc.sections.is_empty());
        let first = normalize_content("\r\nfirst\r\n");
        assert!(write_section(&mut doc, "notes", &first, SectionMode::Set));
        let second = normalize_content("\nsecond\n");
        assert!(write_section(
            &mut doc,
            "notes",
            &second,
            SectionMode::Append
        ));
        assert_eq!(doc.sections[0].content, "first\n\nsecond");

        assert!(!write_section(&mut doc, "notes", "", SectionMode::Append));
        assert!(!write_section(
            &mut doc,
            "notes",
            "first\n\nsecond",
            SectionMode::Set
        ));
        assert_eq!(doc.sections[0].content, "first\n\nsecond");
        assert!(remove_section(&mut doc, "notes"));
        assert!(!remove_section(&mut doc, "notes"));
    }

    #[test]
    fn field_and_title_mutations_report_document_changes() {
        let mut doc = document();
        assert_eq!(replace_title(&mut doc, "Retitled"), "Original");
        assert!(set_field(&mut doc, "priority", &serde_json::json!("high")));
        assert!(!set_field(&mut doc, "priority", &serde_json::json!("high")));
        assert!(unset_field(&mut doc, "priority"));
        assert!(!unset_field(&mut doc, "priority"));
    }
}
