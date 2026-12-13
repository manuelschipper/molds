//! Persisting a staged write: loading and saving mold rows with their
//! revision snapshots, applying edge changes, and appending staged events.

use super::staging::{StagedEdge, StagedEvent, StagedMold, StagedResult};
use crate::error::{Result, StoreError};
use crate::store::event_append::{NewEvent, append_events};
use crate::store::snapshots::{
    NewBlock, Snapshot, edges_from_json, edges_to_json, heads_from_json, sections_from_json,
};
use crate::store::stored_json::{STATEMENT_JSON_WEIGHT, json_weight};
use crate::store::transaction::ProjectCtx;
use molds_contract::Revision;
use molds_contract::doc::{Document, content_hash};
use molds_contract::results::BatchWriteResult;
use postgres::Transaction;
use postgres::types::Type;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Load and lock one mold: its type and its current snapshot.
pub(super) fn load_mold(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    seq: i64,
) -> Result<(String, Snapshot)> {
    let row = txn
        .query_typed_opt(
            "select r.title, r.state, r.revision, r.fields, d.sections, d.edges, d.section_blocks,
                    r.deleted, r.type
               from molds r
               join document_contents d
                 on d.project_id = r.project_id and d.mold_seq = r.seq
                and d.revision = r.revision
              where r.project_id = $1 and r.seq = $2
                for update of r",
            &[(&ctx.project_id, Type::INT4), (&seq, Type::INT8)],
        )?
        .ok_or_else(|| StoreError::NotFound(ctx.mold_id(seq)))?;
    if row.get(7) {
        return Err(StoreError::mold_deleted(&ctx.mold_id(seq), row.get(2)));
    }
    let fields: Value = row.try_get(3)?;
    let snapshot = Snapshot {
        doc: Document {
            title: row.get(0),
            state: row.get(1),
            revision: Revision::from_i64(row.get(2))?,
            fields: serde_json::from_value(fields)
                .map_err(|e| StoreError::Environment(format!("corrupt fields: {e}")))?,
            sections: sections_from_json(row.try_get(4)?)?,
        },
        edges: edges_from_json(row.try_get(5)?)?,
        heads: heads_from_json(row.try_get(6)?)?,
    };
    Ok((row.get(8), snapshot))
}

/// The new revisions of a write, column by column: each becomes its mold's
/// row and that revision's snapshot, with the section blocks the snapshots
/// add.
#[derive(Default)]
struct NewRevisions {
    seqs: Vec<i64>,
    is_new: Vec<bool>,
    titles: Vec<String>,
    types: Vec<String>,
    states: Vec<String>,
    revisions: Vec<i64>,
    content_hashes: Vec<String>,
    fields: Vec<Value>,
    section_blocks: Vec<Value>,
    edges: Vec<Value>,
    deleted: Vec<bool>,
    /// What the rows held so far weigh, as [`STATEMENT_JSON_WEIGHT`] counts.
    weight: usize,
}

impl NewRevisions {
    /// Add one revision. Rows that together would weigh more than one
    /// statement should carry are written first, so a write over many large
    /// molds goes out as several statements of the same transaction.
    fn push(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        actor: &str,
        seq: i64,
        mold: &mut StagedMold,
    ) -> Result<()> {
        let (doc, out_edges) = (&mold.doc, &mold.edges);
        let fields = fields_to_json(&doc.fields);
        let section_blocks = mold.section_chains.section_blocks_to_json(doc);
        let edges = edges_to_json(ctx, out_edges);
        let edge_ids = out_edges
            .iter()
            .map(|(edge_type, to)| (edge_type.as_str(), ctx.mold_id(*to)))
            .collect::<Vec<_>>();
        let content_hash = content_hash(
            doc,
            edge_ids
                .iter()
                .map(|(edge_type, to)| (*edge_type, to.as_str())),
        )
        .to_string();
        let weight = json_weight(&fields)
            + json_weight(&section_blocks)
            + json_weight(&edges)
            + doc.title.len()
            + doc.state.len()
            + content_hash.len();
        if !self.seqs.is_empty() && self.weight + weight > STATEMENT_JSON_WEIGHT {
            std::mem::take(self).persist(txn, ctx, actor)?;
        }
        self.weight += weight;
        self.seqs.push(seq);
        self.is_new.push(mold.is_new);
        self.titles.push(doc.title.clone());
        self.types.push(mold.mold_type.clone());
        self.states.push(doc.state.clone());
        self.revisions.push(doc.revision.as_i64());
        self.content_hashes.push(content_hash);
        self.fields.push(fields);
        self.section_blocks.push(section_blocks);
        self.edges.push(edges);
        self.deleted.push(mold.deleted);
        Ok(())
    }

    /// Insert the new molds, update the existing molds, and insert every
    /// snapshot held, in one statement however many molds there are. The
    /// mold rows are written from a copy of the columns without the
    /// snapshot-only ones, because a row set that several parts of a
    /// statement read is stored first. The snapshots' blocks are already
    /// stored by [`flush_blocks`].
    fn persist(self, txn: &mut Transaction<'_>, ctx: &ProjectCtx, actor: &str) -> Result<()> {
        if self.seqs.is_empty() {
            return Ok(());
        }
        txn.query_typed(
            "with revised as (
                 select * from unnest($2::bigint[], $3::boolean[], $4::text[], $5::text[],
                                      $6::bigint[], $7::text[], $8::jsonb[], $13::boolean[],
                                      $14::text[])
                   as revised(seq, is_new, title, state, revision, content_hash, fields,
                              deleted, type)
             ), created as (
                 insert into molds
                   (project_id, seq, title, type, state, revision, content_hash, fields,
                    created_by, updated_by, created_at, updated_at, deleted)
                 select $1::integer, seq, title, type, state, revision, content_hash, fields,
                        $10::text, $10::text, $11::timestamptz, $11::timestamptz, deleted
                   from revised where is_new
             ), updated as (
                 update molds
                    set title = revised.title, state = revised.state,
                        revision = revised.revision, content_hash = revised.content_hash,
                        fields = revised.fields, updated_at = $11::timestamptz,
                        updated_by = $10::text, deleted = revised.deleted
                   from revised
                  where not revised.is_new
                    and molds.project_id = $1::integer and molds.seq = revised.seq
             )
             insert into documents
               (project_id, mold_seq, revision, title, state, fields, section_blocks, edges,
                content_hash, actor, session_principal, created_at, deleted)
             select $1::integer, seq, revision, title, state, fields, section_blocks, edges,
                    content_hash, $10::text, session_user, $11::timestamptz, deleted
               from unnest($2::bigint[], $6::bigint[], $4::text[], $5::text[], $8::jsonb[],
                           $9::jsonb[], $12::jsonb[], $7::text[], $13::boolean[])
                    as snapshot(seq, revision, title, state, fields, section_blocks, edges,
                                content_hash, deleted)",
            &[
                (&ctx.project_id, Type::INT4),
                (&self.seqs, Type::INT8_ARRAY),
                (&self.is_new, Type::BOOL_ARRAY),
                (&self.titles, Type::TEXT_ARRAY),
                (&self.states, Type::TEXT_ARRAY),
                (&self.revisions, Type::INT8_ARRAY),
                (&self.content_hashes, Type::TEXT_ARRAY),
                (&self.fields, Type::JSONB_ARRAY),
                (&self.section_blocks, Type::JSONB_ARRAY),
                (&actor, Type::TEXT),
                (&ctx.changed_at, Type::TIMESTAMPTZ),
                (&self.edges, Type::JSONB_ARRAY),
                (&self.deleted, Type::BOOL_ARRAY),
                (&self.types, Type::TEXT_ARRAY),
            ],
        )?;
        Ok(())
    }
}

fn fields_to_json(fields: &BTreeMap<String, Value>) -> Value {
    Value::Object(fields.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
}

/// Flush all content-addressed section blocks staged by `molds` before taking
/// the late commit latch (`EVENT_LOCK_CLASS`). Blocks carry no timestamp and
/// deduplicate with `ON CONFLICT DO NOTHING`, so writing multi-MiB section
/// payloads in parallel keeps the commit latch tiny.
///
/// Blocks are deduplicated and inserted in ascending hash order, the one
/// global block insert order: a writer waits on a block another
/// uncommitted writer inserted, so writers sharing blocks must insert them
/// in the same order or they deadlock. The order cannot depend on which of
/// a block's ancestors this write staged, since another write may stage
/// different ones. A child may therefore precede its parent, even in an
/// earlier statement; the `prev` foreign key is deferred to commit for
/// that reason (`schema.sql`).
pub(super) fn flush_blocks(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    molds: &mut BTreeMap<i64, StagedMold>,
) -> Result<()> {
    let mut unique: BTreeMap<String, (Option<String>, String)> = BTreeMap::new();
    for mold in molds.values_mut() {
        if !mold.write_touched || !mold.dirty {
            continue;
        }
        for NewBlock {
            hash,
            prev,
            content,
        } in std::mem::take(&mut mold.section_chains.new_blocks)
        {
            unique.entry(hash).or_insert((prev, content));
        }
    }

    let mut hashes = Vec::new();
    let mut prevs = Vec::new();
    let mut contents = Vec::new();
    let mut weight = 0usize;
    let flush = |txn: &mut Transaction<'_>,
                 hashes: &mut Vec<String>,
                 prevs: &mut Vec<Option<String>>,
                 contents: &mut Vec<String>|
     -> Result<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        txn.query_typed(
            "insert into blocks (project_id, hash, prev, content)
             select $1::integer, hash, prev, content
               from unnest($2::text[], $3::text[], $4::text[])
                 as block(hash, prev, content)
             on conflict do nothing",
            &[
                (&ctx.project_id, Type::INT4),
                (&*hashes, Type::TEXT_ARRAY),
                (&*prevs, Type::TEXT_ARRAY),
                (&*contents, Type::TEXT_ARRAY),
            ],
        )?;
        hashes.clear();
        prevs.clear();
        contents.clear();
        Ok(())
    };
    // `unique` iterates in ascending hash order.
    for (hash, (prev, content)) in unique {
        let block_weight = hash.len() * 2 + content.len();
        if !hashes.is_empty() && weight + block_weight > STATEMENT_JSON_WEIGHT {
            flush(txn, &mut hashes, &mut prevs, &mut contents)?;
            weight = 0;
        }
        weight += block_weight;
        hashes.push(hash);
        prevs.push(prev);
        contents.push(content);
    }
    flush(txn, &mut hashes, &mut prevs, &mut contents)
}

/// Give every changed mold its next revision and write the mold rows and
/// their snapshots.
pub(super) fn persist_molds(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    actor: &str,
    molds: &mut BTreeMap<i64, StagedMold>,
) -> Result<BTreeMap<String, BatchWriteResult>> {
    let mut writes = BTreeMap::new();
    let mut revised = NewRevisions::default();
    for (seq, mold) in molds {
        if !mold.write_touched {
            continue;
        }
        if mold.dirty {
            if !mold.is_new {
                mold.doc.revision = mold.doc.revision.next();
            }
            revised.push(txn, ctx, actor, *seq, mold)?;
        }
        writes.insert(
            ctx.mold_id(*seq),
            BatchWriteResult {
                revision: mold.doc.revision,
                changed: mold.dirty,
            },
        );
    }
    revised.persist(txn, ctx, actor)?;
    Ok(writes)
}

/// Apply the staged edge changes to the edges index. Their `from` molds'
/// new snapshots record the same change; their `to` molds are untouched.
pub(super) fn apply_edge_changes(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    edge_changes: &[StagedEdge],
) -> Result<()> {
    if edge_changes.is_empty() {
        return Ok(());
    }
    // Staging queues a change only when it flips the edge, so the changes to
    // one edge alternate. An edge whose first change removes it was stored
    // before this write; an edge whose last change adds it is stored after,
    // as a new row even when the write also removed the old one.
    let mut first_and_last = BTreeMap::new();
    for edge in edge_changes {
        first_and_last
            .entry((edge.from, edge.edge_type.as_str(), edge.to))
            .or_insert((edge.add, edge.add))
            .1 = edge.add;
    }
    let columns = |stored: &dyn Fn(bool, bool) -> bool| {
        let mut from = Vec::new();
        let mut edge_types = Vec::new();
        let mut to = Vec::new();
        for ((edge_from, edge_type, edge_to), (first, last)) in &first_and_last {
            if stored(*first, *last) {
                from.push(*edge_from);
                edge_types.push(*edge_type);
                to.push(*edge_to);
            }
        }
        (from, edge_types, to)
    };
    let (from, edge_types, to) = columns(&|first_adds, _| !first_adds);
    if !from.is_empty() {
        txn.query_typed(
            "delete from edges
              using unnest($2::bigint[], $3::text[], $4::bigint[])
                    as removed(from_seq, edge_type, to_seq)
              where edges.project_id = $1 and edges.from_seq = removed.from_seq
                and edges.edge_type = removed.edge_type and edges.to_seq = removed.to_seq",
            &[
                (&ctx.project_id, Type::INT4),
                (&from, Type::INT8_ARRAY),
                (&edge_types, Type::TEXT_ARRAY),
                (&to, Type::INT8_ARRAY),
            ],
        )?;
    }
    let (from, edge_types, to) = columns(&|_, last_adds| last_adds);
    if !from.is_empty() {
        txn.query_typed(
            "insert into edges (project_id, from_seq, edge_type, to_seq, created_at)
             select $1::integer, from_seq, edge_type, to_seq, $5::timestamptz
               from unnest($2::bigint[], $3::text[], $4::bigint[])
                    as added(from_seq, edge_type, to_seq)",
            &[
                (&ctx.project_id, Type::INT4),
                (&from, Type::INT8_ARRAY),
                (&edge_types, Type::TEXT_ARRAY),
                (&to, Type::INT8_ARRAY),
                (&ctx.changed_at, Type::TIMESTAMPTZ),
            ],
        )?;
    }
    Ok(())
}

/// Append the staged events to the project's stream in staged order.
pub(super) fn append_staged_events(
    txn: &mut Transaction<'_>,
    ctx: &mut ProjectCtx,
    actor: &str,
    events: Vec<StagedEvent>,
    results: &mut [StagedResult],
    writes: &BTreeMap<String, BatchWriteResult>,
) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    // (type, mold, payload, the result that reports this event's sequence)
    let rows: Vec<(&str, Option<i64>, Value, Option<usize>)> = events
        .iter()
        .map(|event| match event {
            StagedEvent::Document {
                change,
                mold,
                block,
            } => (
                change.op().core_event_type().unwrap(),
                Some(mold.seq()),
                change.event_payload(mold, writes[&mold.to_string()].revision, block.as_ref()),
                None,
            ),
            StagedEvent::Edge(change) => (
                change.op().core_event_type().unwrap(),
                Some(change.from.seq()),
                change.event_payload(writes[&change.from.to_string()].revision),
                None,
            ),
            StagedEvent::Extension {
                event_type,
                payload,
                result_index,
            } => (
                event_type.as_str(),
                None,
                payload.clone(),
                Some(*result_index),
            ),
        })
        .collect();
    let first_seq = append_events(
        txn,
        ctx,
        actor,
        &rows
            .iter()
            .map(|(event_type, mold_seq, payload, _)| NewEvent {
                event_type,
                mold_seq: *mold_seq,
                payload,
            })
            .collect::<Vec<_>>(),
    )?;
    for (position, (.., result_index)) in rows.iter().enumerate() {
        if let Some(result_index) = result_index
            && let StagedResult::Emit { seq, .. } = &mut results[*result_index]
        {
            *seq = Some(first_seq + position as i64);
        }
    }
    Ok(())
}

/// Render the staged results as the `results` member of `BatchResult`. A
/// document result also reports the revision the write left its mold at.
pub(super) fn write_results_json(
    results: &[StagedResult],
    writes: &BTreeMap<String, BatchWriteResult>,
) -> Vec<Value> {
    results
        .iter()
        .map(|result| match result {
            StagedResult::Document {
                id,
                changed,
                removed,
            } => {
                let mut value = json!({ "id": id, "changed": changed });
                let members = value.as_object_mut().expect("an object literal");
                if let Some(removed) = removed {
                    members.insert("removed".to_string(), json!(removed));
                }
                if let Some(write) = writes.get(id) {
                    members.insert("revision".to_string(), Value::from(write.revision.as_i64()));
                }
                value
            }
            StagedResult::Edge { from, to, changed } => {
                json!({ "from": from, "to": to, "changed": changed })
            }
            StagedResult::Emit { event_type, seq } => {
                let mut value = json!({ "event_type": event_type });
                if let Some(seq) = seq {
                    value
                        .as_object_mut()
                        .expect("an object literal")
                        .insert("seq".to_string(), Value::from(*seq));
                }
                value
            }
        })
        .collect()
}

pub(super) fn changed_revisions(
    writes: &BTreeMap<String, BatchWriteResult>,
) -> BTreeMap<String, Revision> {
    writes
        .iter()
        .filter(|(_, write)| write.changed)
        .map(|(id, write)| (id.clone(), write.revision))
        .collect()
}
