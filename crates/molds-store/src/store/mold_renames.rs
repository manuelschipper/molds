//! Moving molds to renamed types and states: the step `states rename`,
//! `types rename`, and a profile activation that declares renames share.

use crate::error::{Result, StoreError};
use crate::store::event_append::{NewEvent, append_events};
use crate::store::snapshots::{edges_from_json, sections_from_json};
use crate::store::transaction::ProjectCtx;
use molds_contract::Revision;
use molds_contract::doc::{Document, content_hash};
use molds_contract::events::{DocumentChange, STATE_EVENT};
use molds_contract::mold_id::MoldId;
use postgres::Transaction;
use serde_json::Value;

/// How many molds one rename chunk reads, hashes, and writes at once, bounding
/// client memory and PostgreSQL statement size on large projects.
const RENAME_CHUNK_SIZE: usize = 128;

/// Move the molds of `from_type` in `from_state` to `to_type` in `to_state`.
pub(super) struct MoldRename<'a> {
    pub(super) from_type: &'a str,
    pub(super) from_state: &'a str,
    pub(super) to_type: &'a str,
    pub(super) to_state: &'a str,
}

/// What [`rename_molds`] did: how many molds it moved, and the `core.state`
/// event of each one it gave a new revision, in mold order, as
/// `(mold sequence, payload)`.
pub(super) struct RenamedMolds {
    pub(super) molds: u64,
    pub(super) state_events: Vec<(i64, Value)>,
}

/// Move every mold of a rename's type and state, deleted ones included, to
/// its new type and state. The renames apply at once, so they may swap names,
/// and every new type and state must already exist. Every moved mold advances
/// `updated_at` to `ctx.changed_at` so `list --since` pollers observe it. A
/// mold whose state changes also gets one revision (its current snapshot with
/// the new state, staying a tombstone for a deleted mold) and updates
/// `updated_by`. A mold whose type alone changes gets no revision, because the
/// type is not part of its document. The caller appends the returned events
/// after the vocabulary event that explains them.
pub(super) fn rename_molds(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    actor: &str,
    renames: &[MoldRename<'_>],
) -> Result<RenamedMolds> {
    let (mut from_types, mut from_states, mut to_types, mut to_states) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for rename in renames {
        if rename.from_type == rename.to_type && rename.from_state == rename.to_state {
            continue;
        }
        from_types.push(rename.from_type);
        from_states.push(rename.from_state);
        to_types.push(rename.to_type);
        to_states.push(rename.to_state);
    }
    if from_types.is_empty() {
        return Ok(RenamedMolds {
            molds: 0,
            state_events: Vec::new(),
        });
    }
    // Read every affected mold upfront so swaps across chunks never observe
    // another chunk's updated type or state.
    let moved = txn.query(
        "select r.seq, r.revision, r.state, rename.to_type, rename.to_state
           from molds r
           join unnest($2::text[], $3::text[], $4::text[], $5::text[])
                  as rename(from_type, from_state, to_type, to_state)
             on rename.from_type = r.type and rename.from_state = r.state
          where r.project_id = $1
          order by r.seq",
        &[
            &ctx.project_id,
            &from_types,
            &from_states,
            &to_types,
            &to_states,
        ],
    )?;
    let mut state_events = Vec::new();
    for chunk in moved.chunks(RENAME_CHUNK_SIZE) {
        let (mut seqs, mut types, mut states) = (
            Vec::with_capacity(chunk.len()),
            Vec::with_capacity(chunk.len()),
            Vec::with_capacity(chunk.len()),
        );
        let (mut revised_seqs, mut revised_revisions, mut revised_states, mut old_states) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for row in chunk {
            let (seq, revision, from_state, to_state) = (
                row.get::<_, i64>(0),
                row.get::<_, i64>(1),
                row.get::<_, String>(2),
                row.get::<_, String>(4),
            );
            seqs.push(seq);
            types.push(row.get::<_, String>(3));
            if from_state != to_state {
                revised_seqs.push(seq);
                revised_revisions.push(revision);
                revised_states.push(to_state.clone());
                old_states.push(from_state);
            }
            states.push(to_state);
        }
        let mut content_hashes = Vec::with_capacity(revised_seqs.len());
        if !revised_seqs.is_empty() {
            let documents = txn.query(
                "select d.title, d.fields, d.sections, d.edges
                   from unnest($2::bigint[], $3::bigint[]) with ordinality
                          as revised(seq, revision, position)
                   join document_contents d
                     on d.project_id = $1 and d.mold_seq = revised.seq
                    and d.revision = revised.revision
                  order by revised.position",
                &[&ctx.project_id, &revised_seqs, &revised_revisions],
            )?;
            for (index, row) in documents.iter().enumerate() {
                let fields: Value = row.try_get(1)?;
                let revision = Revision::from_i64(revised_revisions[index])?.next();
                let doc = Document {
                    title: row.get(0),
                    state: revised_states[index].clone(),
                    revision,
                    fields: serde_json::from_value(fields)
                        .map_err(|e| StoreError::Environment(format!("corrupt fields: {e}")))?,
                    sections: sections_from_json(row.try_get(2)?)?,
                };
                let edges = edges_from_json(row.try_get(3)?)?
                    .into_iter()
                    .map(|(edge_type, to)| (edge_type, ctx.mold_id(to)))
                    .collect::<Vec<_>>();
                content_hashes.push(
                    content_hash(
                        &doc,
                        edges
                            .iter()
                            .map(|(edge_type, to)| (edge_type.as_str(), to.as_str())),
                    )
                    .to_string(),
                );
                let mold = MoldId::parse(&ctx.mold_id(revised_seqs[index]))?;
                let change = DocumentChange::State {
                    from: old_states[index].clone(),
                    to: doc.state,
                };
                state_events.push((mold.seq(), change.event_payload(&mold, revision, None)));
            }
            // Each new snapshot is the current one with the new state.
            txn.execute(
                "insert into documents
                   (project_id, mold_seq, revision, title, state, fields, section_blocks, edges,
                    content_hash, actor, session_principal, created_at, deleted)
                 select d.project_id, d.mold_seq, d.revision + 1, d.title, revised.state, d.fields,
                        d.section_blocks, d.edges, revised.content_hash, $6::text, session_user,
                        $7::timestamptz, d.deleted
                   from unnest($2::bigint[], $3::bigint[], $4::text[], $5::text[])
                          as revised(seq, revision, state, content_hash)
                   join documents d
                     on d.project_id = $1 and d.mold_seq = revised.seq
                    and d.revision = revised.revision",
                &[
                    &ctx.project_id,
                    &revised_seqs,
                    &revised_revisions,
                    &revised_states,
                    &content_hashes,
                    &actor,
                    &ctx.changed_at,
                ],
            )?;
        }
        // Every seq in `moved` is distinct and every target (type, state)
        // already exists, so chunked updates preserve full swap semantics.
        // Advance `updated_at` for every moved mold so `list --since` polling
        // observes type-only renames too; only revised molds advance
        // `revision`, `content_hash`, and `updated_by`.
        txn.execute(
            "with revised as (
                 select * from unnest($5::bigint[], $6::text[]) as revised(seq, content_hash)
             )
             update molds r
                set type = moved.type, state = moved.state,
                    revision = r.revision + (revised.seq is not null)::integer,
                    content_hash = coalesce(revised.content_hash, r.content_hash),
                    updated_at = $7::timestamptz,
                    updated_by = case when revised.seq is null then r.updated_by
                                      else $8::text end
               from unnest($2::bigint[], $3::text[], $4::text[]) as moved(seq, type, state)
               left join revised on revised.seq = moved.seq
              where r.project_id = $1 and r.seq = moved.seq",
            &[
                &ctx.project_id,
                &seqs,
                &types,
                &states,
                &revised_seqs,
                &content_hashes,
                &ctx.changed_at,
                &actor,
            ],
        )?;
    }
    Ok(RenamedMolds {
        molds: moved.len() as u64,
        state_events,
    })
}

/// Append the `core.state` events of the molds a rename revised.
pub(super) fn append_state_events(
    txn: &mut Transaction<'_>,
    ctx: &mut ProjectCtx,
    actor: &str,
    renamed: &RenamedMolds,
) -> Result<()> {
    if renamed.state_events.is_empty() {
        return Ok(());
    }
    let events = renamed
        .state_events
        .iter()
        .map(|(seq, payload)| NewEvent {
            event_type: STATE_EVENT,
            mold_seq: Some(*seq),
            payload,
        })
        .collect::<Vec<_>>();
    append_events(txn, ctx, actor, &events)?;
    Ok(())
}
