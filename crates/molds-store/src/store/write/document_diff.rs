//! Document diffing: `apply` turns a target document into operations in the
//! frozen vocabulary, and a base-revision conflict reports how the mold
//! differs from the base and whether that reaches the request's guarded writes.

use super::StagedOp;
use super::document_mutations::{
    SectionMode, remove_section, replace_title, set_field, unset_field, write_section,
};
use crate::error::Result;
use crate::store::snapshots::Snapshot;
use crate::store::state_transition::validate_state_transition;
use crate::store::transaction::ProjectCtx;
use molds_contract::doc::{Document, Section};
use molds_contract::events::DocumentChange;
use molds_contract::ops::{BatchOperation, MoldRef};
use molds_contract::results::ChangedScope;
use postgres::Transaction;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn apply_document(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    mold_type: &str,
    doc: &mut Document,
    target: Document,
) -> Result<Vec<DocumentChange>> {
    let mut operations = Vec::new();

    if doc.title != target.title {
        let from = replace_title(doc, &target.title);
        operations.push(DocumentChange::TitleSet {
            from,
            to: target.title,
        });
    }

    if doc.state != target.state {
        validate_state_transition(txn, ctx, mold_type, &doc.state, &target.state)?;
        let from = std::mem::replace(&mut doc.state, target.state.clone());
        operations.push(DocumentChange::State {
            from,
            to: target.state,
        });
    }

    for (key, value) in &target.fields {
        if set_field(doc, key, value) {
            operations.push(DocumentChange::FieldSet {
                key: key.clone(),
                value: value.clone(),
            });
        }
    }
    let removed_fields = doc
        .fields
        .keys()
        .filter(|key| !target.fields.contains_key(*key))
        .cloned()
        .collect::<Vec<_>>();
    for key in removed_fields {
        unset_field(doc, &key);
        operations.push(DocumentChange::FieldUnset { key });
    }

    let target_sections: BTreeMap<&str, &Section> = target
        .sections
        .iter()
        .map(|section| (section.name.as_str(), section))
        .collect();
    let existing_sections = doc.sections.clone();
    let existing_names: BTreeSet<String> = existing_sections
        .iter()
        .map(|section| section.name.clone())
        .collect();
    for current in &existing_sections {
        match target_sections.get(current.name.as_str()) {
            Some(target) => {
                if current.content != target.content {
                    write_section(doc, &current.name, &target.content, SectionMode::Set);
                    operations.push(DocumentChange::SectionSet {
                        section: current.name.clone(),
                        content: target.content.clone(),
                    });
                }
            }
            None => {
                remove_section(doc, &current.name);
                operations.push(DocumentChange::SectionRemove {
                    section: current.name.clone(),
                });
            }
        }
    }
    for section in target.sections {
        if !existing_names.contains(&section.name) {
            write_section(doc, &section.name, &section.content, SectionMode::Set);
            operations.push(DocumentChange::SectionSet {
                section: section.name,
                content: section.content,
            });
        }
    }
    Ok(operations)
}

/// Compare two snapshots of one mold without touching either. Unlike
/// `apply_document`, this reports scope only: it emits no operations, runs no
/// transition rules, and does not need a transaction.
///
/// The scope is the net difference between the two documents. Revisions in
/// between that undid each other leave no trace in it, which is what a losing
/// writer needs: a target that reads as it did at the base is safe to write
/// from the current revision.
pub(super) fn changed_scope(base_snapshot: &Snapshot, current_snapshot: &Snapshot) -> ChangedScope {
    let (base, current) = (&base_snapshot.doc, &current_snapshot.doc);
    let field_keys: BTreeSet<&String> = base.fields.keys().chain(current.fields.keys()).collect();
    let fields = field_keys
        .into_iter()
        .filter(|key| base.fields.get(*key) != current.fields.get(*key))
        .cloned()
        .collect();

    let section_content = |doc: &Document| -> BTreeMap<String, String> {
        doc.sections
            .iter()
            .map(|section| (section.name.clone(), section.content.clone()))
            .collect()
    };
    let base_sections = section_content(base);
    let current_sections = section_content(current);
    let sections = base_sections
        .keys()
        .chain(current_sections.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|name| base_sections.get(*name) != current_sections.get(*name))
        .cloned()
        .collect();

    // Edges that are in exactly one of the two snapshots, by type.
    let edges = base_snapshot
        .edges
        .symmetric_difference(&current_snapshot.edges)
        .map(|(edge_type, _)| edge_type.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    ChangedScope {
        title: base.title != current.title,
        state: base.state != current.state,
        fields,
        sections,
        edges,
    }
}

/// Whether a guarded operation writes, in mold `seq`, something `changed`
/// names. An operation without a base revision made no claim about the
/// mold's content, so a difference never collides with it.
pub(super) fn writes_into(operation: &StagedOp, seq: i64, changed: &ChangedScope) -> bool {
    let operation = match operation {
        // `apply` writes the whole document, so any difference is in its way.
        StagedOp::Apply { id, .. } => return id.seq() == seq && !changed.is_empty(),
        StagedOp::Operation(operation) => operation,
    };
    let (id, base_revision, in_scope) = match operation {
        BatchOperation::State {
            id, base_revision, ..
        } => (id, base_revision, changed.state),
        BatchOperation::TitleSet {
            id, base_revision, ..
        } => (id, base_revision, changed.title),
        BatchOperation::SectionSet {
            id,
            section,
            base_revision,
            ..
        }
        | BatchOperation::SectionAppend {
            id,
            section,
            base_revision,
            ..
        }
        | BatchOperation::SectionRemove {
            id,
            section,
            base_revision,
        } => (
            id,
            base_revision,
            changed.sections.iter().any(|name| name == section.as_str()),
        ),
        BatchOperation::FieldSet {
            id,
            key,
            base_revision,
            ..
        }
        | BatchOperation::FieldUnset {
            id,
            key,
            base_revision,
        } => (
            id,
            base_revision,
            changed.fields.iter().any(|name| name == key.as_str()),
        ),
        BatchOperation::EdgeAdd {
            from,
            edge_type,
            base_revision,
            ..
        }
        | BatchOperation::EdgeRemove {
            from,
            edge_type,
            base_revision,
            ..
        } => (
            from,
            base_revision,
            changed.edges.iter().any(|name| name == edge_type.as_str()),
        ),
        // A deletion ends the whole mold, so any difference is in its way.
        BatchOperation::Delete { id, base_revision } => (id, base_revision, !changed.is_empty()),
        BatchOperation::Create { .. } | BatchOperation::Emit { .. } => return false,
    };
    // An alias names a mold this batch creates, which cannot conflict.
    matches!(id, MoldRef::Id(id) if id.seq() == seq) && base_revision.is_some() && in_scope
}
