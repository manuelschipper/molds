//! Materialized proposed states passed to write hooks, each with the
//! committed state of a mold that already exists.
//!
//! Building them costs a metadata read plus a full edge read for the molds
//! that already exist, all inside the per-project write lock. Pre-write and
//! post-write hooks are the only readers, so callers must skip construction
//! entirely when the active profile declares no hooks — the built-in
//! `default` profile never does.

use super::staging::{StagedEdge, StagedMold};
use crate::error::{Result, StoreError};
use crate::hooks::ProposedStateInput;
use crate::store::transaction::ProjectCtx;
use molds_contract::doc::{Document, DocumentMeta, EdgeDirection, EdgeInfo};
use molds_contract::results::ShowResult;
use postgres::Transaction;
use postgres::types::Type;
use std::collections::BTreeMap;

pub(super) fn build_proposed_states(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    actor: &str,
    molds: &BTreeMap<i64, StagedMold>,
    edge_changes: &[StagedEdge],
) -> Result<Vec<ProposedStateInput>> {
    // The molds the write revises. An edge change revises its `from` mold
    // only, so its `to` mold has no proposed state of its own.
    let proposed = molds
        .iter()
        .filter(|(_, mold)| mold.dirty)
        .collect::<Vec<_>>();
    if proposed.is_empty() {
        return Ok(Vec::new());
    }
    let existing = proposed
        .iter()
        .filter(|(_, mold)| !mold.is_new)
        .map(|(seq, _)| **seq)
        .collect::<Vec<_>>();

    // Two reads cover every mold of the write. The first returns this
    // write's change time, under no sequence, and when each existing mold
    // was created, last updated, and by whom; PostgreSQL renders the times,
    // as it does for `show`. Each is sent with its parameter types, which
    // spares it the round trip that would prepare it: the hooks wait on these
    // reads under the project lock.
    let mut changed_at = String::new();
    let mut committed_meta = BTreeMap::new();
    for row in txn.query_typed(
        "select null::bigint,
                to_char($3::timestamptz at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                null, null
         union all
         select seq, to_char(created_at at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                to_char(updated_at at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                updated_by
           from molds where project_id = $1 and seq = any($2)",
        &[
            (&ctx.project_id, Type::INT4),
            (&existing, Type::INT8_ARRAY),
            (&ctx.changed_at, Type::TIMESTAMPTZ),
        ],
    )? {
        match row.get::<_, Option<i64>>(0) {
            None => changed_at = row.get(1),
            Some(seq) => {
                committed_meta.insert(
                    seq,
                    (
                        row.get::<_, String>(1),
                        row.get::<_, String>(2),
                        row.get::<_, String>(3),
                    ),
                );
            }
        }
    }
    let mut stored_edges: BTreeMap<i64, Vec<EdgeInfo>> = BTreeMap::new();
    if !existing.is_empty() {
        for row in txn.query_typed(
            "select from_seq, 'out', edge_type, to_seq from edges
              where project_id = $1 and from_seq = any($2)
             union all
             select to_seq, 'in', edge_type, from_seq from edges
              where project_id = $1 and to_seq = any($2)
             order by 2 desc, 3, 4",
            &[(&ctx.project_id, Type::INT4), (&existing, Type::INT8_ARRAY)],
        )? {
            let direction: &str = row.get(1);
            stored_edges.entry(row.get(0)).or_default().push(EdgeInfo {
                direction: if direction == "out" {
                    EdgeDirection::Out
                } else {
                    EdgeDirection::In
                },
                edge_type: row.get(2),
                other: ctx.mold_id(row.get(3)),
            });
        }
    }

    proposed
        .into_iter()
        .map(|(seq, mold)| {
            let id = ctx.mold_id(*seq);
            let stored_edges = stored_edges.remove(seq).unwrap_or_default();
            let mut document = mold.doc.clone();
            let (created_at, committed) = if mold.is_new {
                (changed_at.clone(), None)
            } else {
                document.revision = document.revision.next();
                let (created_at, updated_at, updated_by) = committed_meta
                    .remove(seq)
                    .expect("the write loaded and locked this mold");
                let committed = DocumentMeta {
                    id: id.clone(),
                    mold_type: mold.mold_type.clone(),
                    actor: updated_by,
                    created_at: created_at.clone(),
                    updated_at,
                    edges: stored_edges.clone(),
                };
                let original = &mold
                    .original
                    .as_ref()
                    .expect("an existing staged mold keeps its loaded snapshot")
                    .doc;
                (created_at, Some(show_json(original, committed)?))
            };
            let meta = DocumentMeta {
                id: id.clone(),
                mold_type: mold.mold_type.clone(),
                actor: actor.to_string(),
                created_at,
                updated_at: changed_at.clone(),
                edges: edges_after_changes(stored_edges, *seq, &ctx.project, edge_changes),
            };
            Ok(ProposedStateInput::new(
                id,
                mold.mold_type.clone(),
                document.state.clone(),
                show_json(&document, meta)?,
                committed,
            ))
        })
        .collect()
}

/// A mold as `show --json` prints it.
fn show_json(document: &Document, meta: DocumentMeta) -> Result<String> {
    serde_json::to_string(&ShowResult {
        document: document.clone(),
        meta,
    })
    .map_err(|error| StoreError::Environment(format!("could not serialize a mold state: {error}")))
}

fn edges_after_changes(
    mut edges: Vec<EdgeInfo>,
    mold_seq: i64,
    project: &str,
    changes: &[StagedEdge],
) -> Vec<EdgeInfo> {
    for change in changes {
        let edge_type = change.edge_type.as_str();
        let edge = if mold_seq == change.from {
            Some((EdgeDirection::Out, change.to))
        } else if mold_seq == change.to {
            Some((EdgeDirection::In, change.from))
        } else {
            None
        };
        let Some((direction, other_seq)) = edge else {
            continue;
        };
        let other = format!("{project}-{other_seq}");
        edges.retain(|edge| {
            !(edge.direction == direction && edge.edge_type == edge_type && edge.other == other)
        });
        if change.add {
            edges.push(EdgeInfo {
                direction,
                edge_type: edge_type.to_string(),
                other,
            });
        }
    }
    edges.sort_by(|left, right| {
        let direction = |edge: &EdgeInfo| match edge.direction {
            EdgeDirection::Out => 0,
            EdgeDirection::In => 1,
        };
        direction(left)
            .cmp(&direction(right))
            .then_with(|| left.edge_type.cmp(&right.edge_type))
            .then_with(|| edge_mold_seq(left).cmp(&edge_mold_seq(right)))
    });
    edges
}

fn edge_mold_seq(edge: &EdgeInfo) -> i64 {
    edge.other
        .rsplit_once('-')
        .and_then(|(_, seq)| seq.parse().ok())
        .unwrap_or(i64::MAX)
}
