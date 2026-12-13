//! Staging: resolves each operation's target, checks its guards, and queues
//! the document changes, edge changes, events, and hook operations to persist.

use super::StagedOp;
use super::base_revision::base_revision_conflict;
use super::document_mutations::SectionMode;
use super::persistence::load_mold;
use crate::error::{Result, StoreError};
use crate::store::edges::{validate_edge, validate_edge_rule};
use crate::store::events::validate_extension_event_payload;
use crate::store::snapshots::{OutEdges, SectionChains, Snapshot};
use crate::store::stored_json::storable_json;
use crate::store::transaction::ProjectCtx;
use molds_contract::Revision;
use molds_contract::doc::{DOCUMENT_MAX_BYTES, Document};
use molds_contract::edge_type::EdgeType;
use molds_contract::events::{DocumentChange, EdgeChange, ExtensionEventType};
use molds_contract::hooks::{HookOperation, HookPayload};
use molds_contract::mold_id::MoldId;
use molds_contract::ops::{BatchOperation, MoldRef, OpKind};
use molds_contract::results::RemovedScope;
use molds_contract::sha256::Sha256Digest;
use postgres::Transaction;
use postgres::types::Type;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// One mold a write touches: its document and outgoing edges as staged, and
/// its snapshot as loaded when it existed before the write.
pub(super) struct StagedMold {
    /// The mold's type, fixed at create: its state vocabulary and rules.
    pub(super) mold_type: String,
    pub(super) doc: Document,
    pub(super) edges: OutEdges,
    pub(super) original: Option<Snapshot>,
    pub(super) is_new: bool,
    pub(super) dirty: bool,
    pub(super) write_touched: bool,
    /// Whether the write deletes the mold: its new revision is the tombstone.
    pub(super) deleted: bool,
    /// The section chains the new snapshot stores, with the blocks each
    /// section set and append of the write adds.
    pub(super) section_chains: SectionChains,
    /// The index of the write's last operation that changed this mold's
    /// document, which a batch names when the result is refused.
    pub(super) last_change: Option<usize>,
}

pub(super) enum StagedEvent {
    Document {
        change: DocumentChange,
        mold: MoldId,
        /// The stored block holding a section set or append's text.
        block: Option<Sha256Digest>,
    },
    Edge(EdgeChange),
    Extension {
        event_type: ExtensionEventType,
        payload: Value,
        result_index: usize,
    },
}

/// One operation's result as the write kernel stages it, in operation order.
/// `write_results_json` renders these as the `results` member of
/// `BatchResult`, whose member names are wire contract.
pub(in crate::store) enum StagedResult {
    /// A document operation: its mold and whether the mold changed.
    /// `removed` is what `apply` deleted; no other operation sets it.
    Document {
        id: String,
        changed: bool,
        removed: Option<RemovedScope>,
    },
    /// An edge operation and whether it changed the edge.
    Edge {
        from: String,
        to: String,
        changed: bool,
    },
    /// An extension event; `seq` is its event sequence once it is appended.
    Emit {
        event_type: String,
        seq: Option<i64>,
    },
}

/// One edge added or removed between two mold sequences of the project.
pub(super) struct StagedEdge {
    pub(super) add: bool,
    pub(super) from: i64,
    pub(super) edge_type: EdgeType,
    pub(super) to: i64,
}

pub(super) struct StagedWrite<'a> {
    /// The whole request, kept to tell a base-revision conflict which of the
    /// mold's scopes it writes.
    operations: &'a [StagedOp],
    /// Whether a stale base revision whose changes miss the request's guarded
    /// writes is applied at the current revision instead of failing.
    rebase: bool,
    pub(super) aliases: BTreeMap<String, MoldId>,
    pub(super) molds: BTreeMap<i64, StagedMold>,
    pub(super) events: Vec<StagedEvent>,
    pub(super) hook_operations: Vec<HookOperation>,
    pub(super) edge_changes: Vec<StagedEdge>,
    /// Existing molds an edge targets that no operation loaded, with their
    /// types: found and locked, but not read, since an edge does not change
    /// its `to` mold.
    edge_endpoints: BTreeMap<i64, String>,
    /// How many molds the write's operations create, and the sequences
    /// reserved for them once the first one is staged.
    creates: i64,
    pub(super) created: Option<CreatedMolds>,
    /// Types already found in the project's vocabulary with their default
    /// states, `(type, state)` pairs already found in it and already found
    /// allowed to create in, `(type, from, to)` transitions already found
    /// allowed, and `(type, edge type, target type)` edges already found
    /// allowed: a batch asks about each once.
    pub(super) default_states: BTreeMap<String, String>,
    pub(super) known_states: BTreeSet<(String, String)>,
    pub(super) initial_states: BTreeSet<(String, String)>,
    pub(super) allowed_transitions: BTreeSet<(String, String, String)>,
    allowed_edges: BTreeSet<(String, String, String)>,
    /// `(mold seq, stale base_revision)` pairs already verified disjoint and
    /// rebased to the mold's durable revision: a multi-op `--rebase` batch
    /// loads and diffs each historical revision once.
    rebased_bases: BTreeSet<(i64, Revision)>,
    pub(super) results: Vec<StagedResult>,
    /// The index of the operation being staged.
    operation_index: usize,
}

/// The mold sequences one write reserved for its creates, with what every
/// create needs from the project.
pub(super) struct CreatedMolds {
    pub(super) next_seq: i64,
    pub(super) default_type: String,
}

impl<'a> StagedWrite<'a> {
    pub(super) fn new(operations: &'a [StagedOp], rebase: bool) -> Self {
        let operation_count = operations.len();
        let creates = operations
            .iter()
            .filter(|operation| {
                matches!(
                    operation,
                    StagedOp::Operation(BatchOperation::Create { .. })
                )
            })
            .count() as i64;
        Self {
            operations,
            rebase,
            aliases: BTreeMap::new(),
            molds: BTreeMap::new(),
            events: Vec::with_capacity(operation_count),
            hook_operations: Vec::with_capacity(operation_count),
            edge_changes: Vec::new(),
            edge_endpoints: BTreeMap::new(),
            creates,
            created: None,
            default_states: BTreeMap::new(),
            known_states: BTreeSet::new(),
            initial_states: BTreeSet::new(),
            allowed_transitions: BTreeSet::new(),
            allowed_edges: BTreeSet::new(),
            rebased_bases: BTreeSet::new(),
            results: Vec::with_capacity(operation_count),
            operation_index: 0,
        }
    }

    pub(super) fn reconcile_document_changes(&mut self) {
        let unchanged = self
            .molds
            .iter_mut()
            .filter_map(|(seq, mold)| {
                let unchanged = mold.dirty
                    && !mold.deleted
                    && mold.original.as_ref().is_some_and(|original| {
                        original.doc == mold.doc && original.edges == mold.edges
                    });
                if unchanged {
                    mold.dirty = false;
                    Some(*seq)
                } else {
                    None
                }
            })
            .collect::<BTreeSet<_>>();
        if unchanged.is_empty() {
            return;
        }

        // Each document and edge event is appended together with its hook
        // operation, in the same order, so canceled document and edge
        // operations are removed as pairs. Extension events have no hook
        // operation: they are outside profile policy.
        self.edge_changes
            .retain(|edge| !unchanged.contains(&edge.from));
        let mut hook_operations = std::mem::take(&mut self.hook_operations).into_iter();
        self.events.retain(|event| {
            let keep = match event {
                StagedEvent::Document { mold, .. } => !unchanged.contains(&mold.seq()),
                StagedEvent::Edge(change) => !unchanged.contains(&change.from.seq()),
                StagedEvent::Extension { .. } => return true,
            };
            let operation = hook_operations
                .next()
                .expect("document and edge events have hook operations");
            if keep {
                self.hook_operations.push(operation);
            }
            keep
        });
        debug_assert!(hook_operations.next().is_none());
    }

    /// Refuse a write that would leave a changed mold's document over
    /// [`DOCUMENT_MAX_BYTES`], naming the last operation that changed it.
    pub(super) fn check_document_sizes(
        &self,
        ctx: &ProjectCtx,
    ) -> std::result::Result<(), (usize, StoreError)> {
        for (seq, mold) in &self.molds {
            if !mold.dirty {
                continue;
            }
            // An edge-only revision does not change title, fields, or sections,
            // so it never grows a document past the cap (and must not panic if
            // an existing mold already exceeds it, e.g., after redaction).
            let Some(index) = mold.last_change else {
                continue;
            };
            let doc = &mold.doc;
            let bytes = doc.title.len()
                + serde_json::to_string(&doc.fields)
                    .expect("stored fields serialize")
                    .len()
                + doc
                    .sections
                    .iter()
                    .map(|section| section.name.len() + section.content.len())
                    .sum::<usize>();
            if bytes > DOCUMENT_MAX_BYTES {
                return Err((
                    index,
                    StoreError::Invalid(format!(
                        "mold {} would hold {bytes} bytes of title, fields, and sections; \
                         a document holds at most {DOCUMENT_MAX_BYTES} bytes (4 MiB)",
                        ctx.mold_id(*seq)
                    )),
                ));
            }
        }
        Ok(())
    }

    /// The one existing mold a lease-asserted batch may touch.
    pub(super) fn sole_existing_mold(&self) -> Result<i64> {
        let touched = self
            .molds
            .keys()
            .chain(self.edge_endpoints.keys())
            .collect::<BTreeSet<_>>();
        match (touched.len(), touched.first()) {
            (1, Some(&&mold_seq)) if self.molds.get(&mold_seq).is_none_or(|mold| !mold.is_new) => {
                Ok(mold_seq)
            }
            _ => Err(StoreError::Invalid(
                "lease-asserted batch must touch exactly one existing mold; \
                 moldless emits may accompany it"
                    .to_string(),
            )),
        }
    }

    pub(super) fn stage(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &mut ProjectCtx,
        index: usize,
        operation: &StagedOp,
    ) -> Result<()> {
        self.operation_index = index;
        let operation = match operation {
            StagedOp::Operation(operation) => operation,
            StagedOp::Apply {
                id,
                target,
                mold_type,
            } => return self.stage_apply(txn, ctx, id, target, mold_type.as_deref()),
        };
        match operation {
            BatchOperation::Create {
                title,
                mold_type,
                state,
                alias,
            } => self.stage_create(
                txn,
                ctx,
                title.as_str(),
                mold_type.as_ref(),
                state.as_ref(),
                alias.as_ref(),
            ),
            BatchOperation::State {
                id,
                state,
                base_revision,
            } => self.stage_state(txn, ctx, id, state.as_str(), *base_revision),
            BatchOperation::SectionSet {
                id,
                section,
                content,
                base_revision,
            } => self.stage_section(
                txn,
                ctx,
                id,
                section.as_str(),
                content,
                *base_revision,
                SectionMode::Set,
            ),
            BatchOperation::SectionAppend {
                id,
                section,
                content,
                base_revision,
            } => self.stage_section(
                txn,
                ctx,
                id,
                section.as_str(),
                content,
                *base_revision,
                SectionMode::Append,
            ),
            BatchOperation::SectionRemove {
                id,
                section,
                base_revision,
            } => self.stage_section_remove(txn, ctx, id, section.as_str(), *base_revision),
            BatchOperation::FieldSet {
                id,
                key,
                value,
                base_revision,
            } => self.stage_field_set(txn, ctx, id, key.as_str(), value, *base_revision),
            BatchOperation::FieldUnset {
                id,
                key,
                base_revision,
            } => self.stage_field_unset(txn, ctx, id, key.as_str(), *base_revision),
            BatchOperation::TitleSet {
                id,
                title,
                base_revision,
            } => self.stage_title_set(txn, ctx, id, title.as_str(), *base_revision),
            BatchOperation::EdgeAdd {
                from,
                edge_type,
                to,
                base_revision,
            } => self.stage_edge(txn, ctx, from, edge_type, to, *base_revision, true),
            BatchOperation::EdgeRemove {
                from,
                edge_type,
                to,
                base_revision,
            } => self.stage_edge(txn, ctx, from, edge_type, to, *base_revision, false),
            BatchOperation::Delete { id, base_revision } => {
                self.stage_delete(txn, ctx, id, *base_revision)
            }
            BatchOperation::Emit {
                event_type,
                payload,
            } => self.stage_emit(event_type, payload),
        }
    }

    /// Resolve and load an operation's target and check its guard. Returns
    /// the base revision the write proceeds from, which differs from the
    /// requested one when the write was rebased.
    pub(super) fn touch_guarded(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        target: &MoldRef,
        base_revision: Option<Revision>,
        kind: OpKind,
    ) -> Result<(MoldId, Option<Revision>)> {
        let id = self.touch(txn, ctx, target)?;
        if base_revision.is_none() && !self.molds[&id.seq()].is_new && guard_is_required(kind) {
            // The JSON schema cannot express "required only when the mold already
            // exists", so the requirement is enforced here instead.
            return Err(StoreError::Invalid(format!(
                "batch operation {} on existing mold {id} requires base_revision; \
                 pass that mold's current revision",
                kind.as_str()
            )));
        }
        let base_revision = self.assert_base_revision(txn, ctx, &id, base_revision)?;
        Ok((id, base_revision))
    }

    pub(super) fn touch(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        target: &MoldRef,
    ) -> Result<MoldId> {
        let id = self.resolve(ctx, target)?;
        self.ensure_loaded(txn, ctx, id.seq())?;
        let staged = self.mold(&id);
        if staged.deleted {
            return Err(deleted_in_this_write(&id));
        }
        staged.write_touched = true;
        Ok(id)
    }

    pub(super) fn mold(&mut self, id: &MoldId) -> &mut StagedMold {
        self.molds
            .get_mut(&id.seq())
            .expect("a resolved target is loaded before it is staged")
    }

    /// Queue one document change's hook operation and event together.
    pub(super) fn stage_change(
        &mut self,
        id: &MoldId,
        base_revision: Option<Revision>,
        change: DocumentChange,
    ) {
        let index = self.operation_index;
        let staged = self.mold(id);
        staged.last_change = Some(index);
        let block = staged.section_chains.record_section_change(&change);
        self.hook_operations.push(HookOperation {
            op: change.op().as_str().to_string(),
            id: Some(id.to_string()),
            base_revision,
            payload: HookPayload::bounded(change.hook_value()),
        });
        self.events.push(StagedEvent::Document {
            change,
            mold: id.clone(),
            block,
        });
    }

    pub(super) fn push_result(&mut self, id: &MoldId, changed: bool) {
        self.results.push(StagedResult::Document {
            id: id.to_string(),
            changed,
            removed: None,
        });
    }

    fn resolve(&self, ctx: &ProjectCtx, target: &MoldRef) -> Result<MoldId> {
        let id = match target {
            MoldRef::Id(id) => id.clone(),
            MoldRef::Alias(alias) => {
                self.aliases.get(alias.as_str()).cloned().ok_or_else(|| {
                    StoreError::Invalid(format!("unknown batch alias {:?}", target.to_string()))
                })?
            }
        };
        if id.project() != ctx.project {
            return Err(StoreError::Invalid(
                "batch operations must target one project".to_string(),
            ));
        }
        Ok(id)
    }

    fn ensure_loaded(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        seq: i64,
    ) -> Result<()> {
        if let std::collections::btree_map::Entry::Vacant(entry) = self.molds.entry(seq) {
            let (mold_type, snapshot) = load_mold(txn, ctx, seq)?;
            entry.insert(StagedMold {
                mold_type,
                doc: snapshot.doc.clone(),
                edges: snapshot.edges.clone(),
                section_chains: SectionChains::of_snapshot(&snapshot),
                original: Some(snapshot),
                is_new: false,
                dirty: false,
                write_touched: false,
                deleted: false,
                last_change: None,
            });
        }
        Ok(())
    }

    /// Check a base revision against the mold as the write loaded it, and
    /// return the revision the write proceeds from: the requested one, or
    /// the current one when a stale base is rebased.
    pub(super) fn assert_base_revision(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        id: &MoldId,
        base_revision: Option<Revision>,
    ) -> Result<Option<Revision>> {
        let staged = &self.molds[&id.seq()];
        if staged.is_new {
            if base_revision.is_some() {
                return Err(StoreError::Invalid(
                    "batch-created molds do not accept a base revision".to_string(),
                ));
            }
            return Ok(None);
        }
        let Some(base) = base_revision else {
            return Ok(None);
        };
        // Diff against the durable materialization the write loaded, never the
        // copy this write has already staged edits into.
        let durable = staged
            .original
            .as_ref()
            .expect("an existing staged mold keeps its loaded snapshot");
        let durable_revision = durable.doc.revision;
        if base == durable_revision {
            return Ok(Some(base));
        }
        if self.rebased_bases.contains(&(id.seq(), base)) {
            return Ok(Some(durable_revision));
        }
        let conflict = base_revision_conflict(txn, ctx, id.seq(), durable, base, self.operations)?;
        // A rebase needs an earlier base to diff (`changed`), and none of the
        // request's guarded writes may land in what changed since.
        let disjoint = matches!(
            conflict,
            StoreError::CasConflict {
                changed: Some(_),
                target_changed: false,
                ..
            }
        );
        if self.rebase && disjoint {
            self.rebased_bases.insert((id.seq(), base));
            return Ok(Some(durable_revision));
        }
        Err(conflict)
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_edge(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        from: &MoldRef,
        edge_type: &EdgeType,
        to: &MoldRef,
        base_revision: Option<Revision>,
        add: bool,
    ) -> Result<()> {
        let kind = if add {
            OpKind::EdgeAdd
        } else {
            OpKind::EdgeRemove
        };
        let from = self.resolve(ctx, from)?;
        let to = self.resolve(ctx, to)?;
        validate_edge(&from, &to)?;
        // An edge belongs to its `from` mold: its outgoing edges are part of
        // that mold's snapshot, so a change gives it a new revision.
        let (from, base_revision) =
            self.touch_guarded(txn, ctx, &MoldRef::Id(from), base_revision, kind)?;
        let target_type = self.ensure_endpoint_exists(txn, ctx, &to)?;
        let edge = (edge_type.as_str().to_string(), to.seq());
        let staged = self.mold(&from);
        if add == staged.edges.contains(&edge) {
            // The edge is already in the requested state: a no-op with no edge
            // change, hook operation, or event, like an unchanged document.
            self.results.push(StagedResult::Edge {
                from: from.to_string(),
                to: to.to_string(),
                changed: false,
            });
            return Ok(());
        }
        if add {
            // Only an edge this write adds is checked: an existing one stays
            // whatever the rules now say.
            let rule = (
                staged.mold_type.clone(),
                edge_type.as_str().to_string(),
                target_type,
            );
            if !self.allowed_edges.contains(&rule) {
                validate_edge_rule(txn, ctx, &rule.0, &rule.1, &rule.2)?;
                self.allowed_edges.insert(rule);
            }
        }
        let staged = self.mold(&from);
        if add {
            staged.edges.insert(edge);
        } else {
            staged.edges.remove(&edge);
        }
        staged.dirty = true;
        self.stage_edge_change(
            EdgeChange {
                add,
                from: from.clone(),
                edge_type: edge_type.clone(),
                to: to.clone(),
            },
            base_revision,
        );
        self.results.push(StagedResult::Edge {
            from: from.to_string(),
            to: to.to_string(),
            changed: true,
        });
        Ok(())
    }

    /// Queue one edge change for the edges index with its hook operation and
    /// event. The caller has already changed the `from` mold's staged edges.
    pub(super) fn stage_edge_change(
        &mut self,
        change: EdgeChange,
        base_revision: Option<Revision>,
    ) {
        self.edge_changes.push(StagedEdge {
            add: change.add,
            from: change.from.seq(),
            edge_type: change.edge_type.clone(),
            to: change.to.seq(),
        });
        self.hook_operations.push(HookOperation {
            op: change.op().as_str().to_string(),
            id: Some(change.from.to_string()),
            base_revision,
            payload: HookPayload::bounded(change.hook_value()),
        });
        self.events.push(StagedEvent::Edge(change));
    }

    /// Find an edge's `to` mold and return its type. An edge does not change
    /// its `to` mold, so a target the write has not loaded is only found and
    /// locked, not read: a mold's sections can be megabytes.
    fn ensure_endpoint_exists(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        to: &MoldId,
    ) -> Result<String> {
        let seq = to.seq();
        if let Some(staged) = self.molds.get(&seq) {
            if staged.deleted {
                return Err(deleted_in_this_write(to));
            }
            return Ok(staged.mold_type.clone());
        }
        if let Some(mold_type) = self.edge_endpoints.get(&seq) {
            return Ok(mold_type.clone());
        }
        let row = txn
            .query_typed_opt(
                "select deleted, revision, type from molds
                  where project_id = $1 and seq = $2 for update",
                &[(&ctx.project_id, Type::INT4), (&seq, Type::INT8)],
            )?
            .ok_or_else(|| StoreError::NotFound(ctx.mold_id(seq)))?;
        if row.get(0) {
            return Err(StoreError::mold_deleted(&ctx.mold_id(seq), row.get(1)));
        }
        let mold_type: String = row.get(2);
        self.edge_endpoints.insert(seq, mold_type.clone());
        Ok(mold_type)
    }

    /// Reserve the sequences of every mold this write creates, on its first
    /// create, and read the project's default type with them.
    pub(super) fn next_created_mold(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &mut ProjectCtx,
    ) -> Result<&mut CreatedMolds> {
        if self.created.is_none() {
            // Updating `projects.next_mold_seq` takes a row lock on `projects`,
            // which must always happen strictly after `EVENT_LOCK_CLASS`.
            ctx.acquire_event_latch(txn)?;
            let row = txn.query_typed_one(
                "update projects set next_mold_seq = next_mold_seq + $2
                  where id = $1
                 returning next_mold_seq - $2,
                           (select name from types
                             where project_id = projects.id and is_default)",
                &[(&ctx.project_id, Type::INT4), (&self.creates, Type::INT8)],
            )?;
            self.created = Some(CreatedMolds {
                next_seq: row.get(0),
                default_type: row.try_get(1)?,
            });
        }
        Ok(self.created.as_mut().expect("reserved above"))
    }

    /// The default state of a type, which a create that names no state
    /// starts in. Every type has one, so a type without one does not exist.
    pub(super) fn default_state(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        mold_type: &str,
    ) -> Result<String> {
        if let Some(state) = self.default_states.get(mold_type) {
            return Ok(state.clone());
        }
        let state: String = txn
            .query_typed_opt(
                "select name from states where project_id = $1 and type = $2 and is_default",
                &[(&ctx.project_id, Type::INT4), (&mold_type, Type::TEXT)],
            )?
            .ok_or_else(|| {
                StoreError::Invalid(format!(
                    "type {mold_type:?} does not exist in project {:?}",
                    ctx.project
                ))
            })?
            .get(0);
        self.default_states
            .insert(mold_type.to_string(), state.clone());
        Ok(state)
    }

    fn stage_emit(&mut self, event_type: &ExtensionEventType, payload: &Value) -> Result<()> {
        let payload = storable_json(payload)?;
        validate_extension_event_payload(&payload)?;
        let result_index = self.results.len();
        self.events.push(StagedEvent::Extension {
            event_type: event_type.clone(),
            payload,
            result_index,
        });
        self.results.push(StagedResult::Emit {
            event_type: event_type.as_str().to_string(),
            seq: None,
        });
        Ok(())
    }
}

/// A later operation of the write that deleted the mold reaches it no more
/// than a later write would.
fn deleted_in_this_write(id: &MoldId) -> StoreError {
    StoreError::NotFound(format!("{id}, deleted earlier in this write"))
}

/// `section_append` and edges mirror the CLI's lock-free paths, so they
/// still accept an optional guard. Every other document operation must carry
/// one when it targets a mold that existed before the write.
const fn guard_is_required(kind: OpKind) -> bool {
    !matches!(
        kind,
        OpKind::SectionAppend | OpKind::EdgeAdd | OpKind::EdgeRemove
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use molds_contract::doc::Section;
    use std::time::SystemTime;

    fn test_ctx() -> ProjectCtx {
        ProjectCtx {
            project_id: 1,
            project: "work".to_string(),
            changed_at: SystemTime::UNIX_EPOCH,
            archived: false,
            lock_mode: crate::store::transaction::ProjectLockMode::Shared,
            event_latch_held: false,
        }
    }

    fn oversized_mold(last_change: Option<usize>) -> StagedMold {
        StagedMold {
            mold_type: "mold".to_string(),
            doc: Document {
                revision: Revision::FIRST,
                title: "oversized".to_string(),
                state: "open".to_string(),
                fields: BTreeMap::new(),
                sections: vec![Section {
                    name: "Body".to_string(),
                    content: "x".repeat(DOCUMENT_MAX_BYTES + 1),
                }],
            },
            edges: OutEdges::default(),
            original: None,
            is_new: false,
            dirty: true,
            write_touched: true,
            deleted: false,
            section_chains: SectionChains::default(),
            last_change,
        }
    }

    #[test]
    fn check_document_sizes_skips_edge_only_revision_and_refuses_document_change() {
        let ctx = test_ctx();
        let mut staged = StagedWrite::new(&[], false);
        staged.molds.insert(1, oversized_mold(None));
        assert!(staged.check_document_sizes(&ctx).is_ok());

        staged.molds.insert(1, oversized_mold(Some(2)));
        let (index, error) = staged.check_document_sizes(&ctx).unwrap_err();
        assert_eq!(index, 2);
        assert!(matches!(error, StoreError::Invalid(_)));
    }
}
