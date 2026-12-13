//! Revision snapshots in the `documents` table: loading one historical
//! revision, the JSON codecs for its sections and `edges` columns, and the
//! section blocks a write stores (`SectionChains`).

use crate::error::{Result, StoreError};
use crate::store::transaction::ProjectCtx;
use molds_contract::Revision;
use molds_contract::doc::{Document, Section};
use molds_contract::events::DocumentChange;
use molds_contract::mold_id::MoldId;
use molds_contract::sha256::Sha256Digest;
use postgres::Transaction;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// A mold's outgoing edges as `(edge type, target sequence)`, in the order a
/// snapshot stores them.
pub(super) type OutEdges = BTreeSet<(String, i64)>;

/// The hash of each nonempty section's last block, by section name.
pub(super) type SectionHeads = BTreeMap<String, String>;

/// One revision snapshot: the document and the outgoing edges it records,
/// and where its sections' blocks end.
#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) doc: Document,
    pub(super) edges: OutEdges,
    pub(super) heads: SectionHeads,
}

/// Load one immutable historical materialization. `None` means that revision
/// never existed for this mold.
pub(super) fn load_revision(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    seq: i64,
    revision: Revision,
) -> Result<Option<Snapshot>> {
    let revision_i64 = revision.as_i64();
    let Some(row) = txn.query_opt(
        "select title, state, fields, sections, edges, section_blocks from document_contents
         where project_id = $1 and mold_seq = $2 and revision = $3",
        &[&ctx.project_id, &seq, &revision_i64],
    )?
    else {
        return Ok(None);
    };
    let fields: Value = row.try_get(2)?;
    Ok(Some(Snapshot {
        doc: Document {
            title: row.get(0),
            state: row.get(1),
            revision,
            fields: serde_json::from_value(fields)
                .map_err(|e| StoreError::Environment(format!("corrupt fields: {e}")))?,
            sections: sections_from_json(row.try_get(3)?)?,
        },
        edges: edges_from_json(row.try_get(4)?)?,
        heads: heads_from_json(row.try_get(5)?)?,
    }))
}

/// Render outgoing edges as the `edges` column: `[edge type, to mold id]`
/// pairs.
pub(super) fn edges_to_json(ctx: &ProjectCtx, edges: &OutEdges) -> Value {
    Value::Array(
        edges
            .iter()
            .map(|(edge_type, to)| serde_json::json!([edge_type, ctx.mold_id(*to)]))
            .collect(),
    )
}

pub(super) fn edges_from_json(value: Value) -> Result<OutEdges> {
    let corrupt = || StoreError::Environment("corrupt edges snapshot".to_string());
    let array = value.as_array().ok_or_else(corrupt)?;
    array
        .iter()
        .map(|pair| {
            let edge_type = pair.get(0).and_then(Value::as_str).ok_or_else(corrupt)?;
            let to = pair.get(1).and_then(Value::as_str).ok_or_else(corrupt)?;
            let to = MoldId::parse(to).map_err(|_| corrupt())?;
            Ok((edge_type.to_string(), to.seq()))
        })
        .collect()
}

pub(super) fn sections_to_json(sections: &[Section]) -> Value {
    Value::Array(
        sections
            .iter()
            .map(|section| serde_json::json!([section.name, section.content]))
            .collect(),
    )
}

pub(super) fn sections_from_json(value: Value) -> Result<Vec<Section>> {
    let corrupt = || StoreError::Environment("corrupt sections snapshot".to_string());
    let array = value.as_array().ok_or_else(corrupt)?;
    array
        .iter()
        .map(|pair| {
            let name = pair.get(0).and_then(Value::as_str).ok_or_else(corrupt)?;
            let content = pair.get(1).and_then(Value::as_str).ok_or_else(corrupt)?;
            Ok(Section {
                name: name.to_string(),
                content: content.to_string(),
            })
        })
        .collect()
}

pub(super) fn heads_from_json(value: Value) -> Result<SectionHeads> {
    let corrupt = || StoreError::Environment("corrupt section blocks snapshot".to_string());
    let array = value.as_array().ok_or_else(corrupt)?;
    let mut heads = SectionHeads::new();
    for pair in array {
        let name = pair.get(0).and_then(Value::as_str).ok_or_else(corrupt)?;
        match pair.get(1).ok_or_else(corrupt)? {
            Value::Null => {}
            Value::String(head) => {
                heads.insert(name.to_string(), head.clone());
            }
            _ => return Err(corrupt()),
        }
    }
    Ok(heads)
}

/// One block a write stores in `blocks`.
pub(super) struct NewBlock {
    pub(super) hash: String,
    pub(super) prev: Option<String>,
    pub(super) content: String,
}

/// A staged mold's section chains as its write has changed them so far:
/// where each nonempty section's blocks end, and the blocks the write adds.
/// Every section set and append the write stages stores its own block, so a
/// `core.section_set` or `core.section_append` event names the block holding
/// exactly the text that operation wrote, even when one write appends to a
/// section several times.
#[derive(Default)]
pub(super) struct SectionChains {
    heads: SectionHeads,
    pub(super) new_blocks: Vec<NewBlock>,
}

impl SectionChains {
    /// The chains of a loaded snapshot, which a write extends.
    pub(super) fn of_snapshot(snapshot: &Snapshot) -> Self {
        SectionChains {
            heads: snapshot.heads.clone(),
            new_blocks: Vec::new(),
        }
    }

    /// Record one staged document change and return the block holding the
    /// text a section set or append wrote. An append adds one block after
    /// the section's last, or starts its chain when the section was empty; a
    /// set starts a new chain of one block, or none when it empties the
    /// section; a remove ends the chain. Other changes have no block.
    pub(super) fn record_section_change(
        &mut self,
        change: &DocumentChange,
    ) -> Option<Sha256Digest> {
        let (section, block) = match change {
            DocumentChange::SectionAppend { section, content } => {
                let prev = self.heads.get(section);
                (
                    section,
                    Some(push_block(&mut self.new_blocks, prev, content)),
                )
            }
            DocumentChange::SectionSet { section, content } => (
                section,
                (!content.is_empty()).then(|| push_block(&mut self.new_blocks, None, content)),
            ),
            DocumentChange::SectionRemove { section } => (section, None),
            _ => return None,
        };
        match &block {
            Some(hash) => self.heads.insert(section.clone(), hash.to_string()),
            None => self.heads.remove(section),
        };
        block
    }

    /// The `section_blocks` column of a new snapshot of `doc`: each section
    /// with the hash of its chain's last block, null when it is empty.
    pub(super) fn section_blocks_to_json(&self, doc: &Document) -> Value {
        Value::Array(
            doc.sections
                .iter()
                .map(|section| serde_json::json!([section.name, self.heads.get(&section.name)]))
                .collect(),
        )
    }
}

/// Queue one block and return its hash: the sha256 of the hash it follows
/// and its content, so equal chains share their blocks.
fn push_block(blocks: &mut Vec<NewBlock>, prev: Option<&String>, content: &str) -> Sha256Digest {
    let mut hasher = Sha256::new();
    hasher.update(prev.map_or("", String::as_str));
    hasher.update("\n");
    hasher.update(content);
    let hash = Sha256Digest::from_sha256_bytes(hasher.finalize().into());
    blocks.push(NewBlock {
        hash: hash.to_string(),
        prev: prev.cloned(),
        content: content.to_string(),
    });
    hash
}
