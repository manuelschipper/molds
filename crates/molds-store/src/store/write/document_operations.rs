//! Staging for each document operation: create, state, section, field,
//! title, delete, and `apply`.

use super::document_diff::apply_document;
use super::document_mutations::{
    SectionMode, remove_section, replace_title, set_field, unset_field, write_section,
};
use super::staging::{StagedMold, StagedResult, StagedWrite};
use crate::error::{Result, StoreError};
use crate::store::snapshots::SectionChains;
use crate::store::state_transition::{
    validate_initial_state, validate_state_exists, validate_state_transition_rules,
};
use crate::store::stored_json::storable_json;
use crate::store::transaction::ProjectCtx;
use molds_contract::Revision;
use molds_contract::batch_alias::BatchAlias;
use molds_contract::doc::{Document, normalize_content};
use molds_contract::edge_type::EdgeType;
use molds_contract::events::{DocumentChange, EdgeChange};
use molds_contract::mold_id::MoldId;
use molds_contract::ops::{MoldRef, OpKind};
use molds_contract::results::RemovedScope;
use molds_contract::state_name::StateName;
use molds_contract::type_name::TypeName;
use postgres::Transaction;
use postgres::types::Type;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

impl StagedWrite<'_> {
    pub(super) fn stage_create(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &mut ProjectCtx,
        title: &str,
        mold_type: Option<&TypeName>,
        state: Option<&StateName>,
        alias: Option<&BatchAlias>,
    ) -> Result<()> {
        if let Some(alias) = alias
            && self.aliases.contains_key(alias.as_str())
        {
            return Err(StoreError::Invalid(format!(
                "duplicate batch alias {:?}",
                alias.as_str()
            )));
        }
        let created = self.next_created_mold(txn, ctx)?;
        let seq = created.next_seq;
        let mold_type = mold_type.map_or_else(
            || created.default_type.clone(),
            |mold_type| mold_type.to_string(),
        );
        let default_state = self.default_state(txn, ctx, &mold_type)?;
        let state = match state {
            Some(state) => {
                let key = (mold_type.clone(), state.to_string());
                self.ensure_state_exists(txn, ctx, &mold_type, state.as_str())?;
                if !self.initial_states.contains(&key) {
                    validate_initial_state(txn, ctx, &mold_type, state.as_str())?;
                    self.initial_states.insert(key);
                }
                state.to_string()
            }
            None => default_state,
        };
        self.created
            .as_mut()
            .expect("reserved by next_created_mold")
            .next_seq += 1;
        let id = MoldId::parse(&ctx.mold_id(seq))?;
        if let Some(alias) = alias {
            self.aliases.insert(alias.as_str().to_string(), id.clone());
        }
        self.molds.insert(
            seq,
            StagedMold {
                mold_type: mold_type.clone(),
                doc: Document {
                    revision: Revision::FIRST,
                    title: title.to_string(),
                    state: state.clone(),
                    fields: BTreeMap::new(),
                    sections: Vec::new(),
                },
                edges: Default::default(),
                original: None,
                is_new: true,
                dirty: true,
                write_touched: true,
                deleted: false,
                section_chains: SectionChains::default(),
                last_change: None,
            },
        );
        let change = DocumentChange::Create {
            title: title.to_string(),
            mold_type,
            state,
        };
        self.stage_change(&id, None, change);
        self.push_result(&id, true);
        Ok(())
    }

    fn ensure_state_exists(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        mold_type: &str,
        state: &str,
    ) -> Result<()> {
        let key = (mold_type.to_string(), state.to_string());
        if !self.known_states.contains(&key) {
            validate_state_exists(txn, ctx, mold_type, state)?;
            self.known_states.insert(key);
        }
        Ok(())
    }

    pub(super) fn stage_state(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        target: &MoldRef,
        state: &str,
        base_revision: Option<Revision>,
    ) -> Result<()> {
        let (id, base_revision) =
            self.touch_guarded(txn, ctx, target, base_revision, OpKind::State)?;
        let staged = self.mold(&id);
        if staged.doc.state == state {
            self.push_result(&id, false);
            return Ok(());
        }
        let from = staged.doc.state.clone();
        let mold_type = staged.mold_type.clone();
        self.ensure_state_exists(txn, ctx, &mold_type, state)?;
        let transition = (mold_type, from.clone(), state.to_string());
        if !self.allowed_transitions.contains(&transition) {
            validate_state_transition_rules(txn, ctx, &transition.0, &from, state)?;
            self.allowed_transitions.insert(transition);
        }
        let staged = self.mold(&id);
        staged.doc.state = state.to_string();
        staged.dirty = true;
        self.stage_change(
            &id,
            base_revision,
            DocumentChange::State {
                from,
                to: state.to_string(),
            },
        );
        self.push_result(&id, true);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn stage_section(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        target: &MoldRef,
        section: &str,
        content: &str,
        base_revision: Option<Revision>,
        mode: SectionMode,
    ) -> Result<()> {
        let kind = match mode {
            SectionMode::Set => OpKind::SectionSet,
            SectionMode::Append => OpKind::SectionAppend,
        };
        if content.contains('\0') {
            return Err(StoreError::Invalid(
                "section content must not contain NUL".to_string(),
            ));
        }
        let normalized = normalize_content(content);
        let (id, base_revision) = self.touch_guarded(txn, ctx, target, base_revision, kind)?;
        let staged = self.mold(&id);
        if !write_section(&mut staged.doc, section, &normalized, mode) {
            self.push_result(&id, false);
            return Ok(());
        }
        staged.dirty = true;
        let section = section.to_string();
        let change = match mode {
            SectionMode::Set => DocumentChange::SectionSet {
                section,
                content: normalized,
            },
            SectionMode::Append => DocumentChange::SectionAppend {
                section,
                content: normalized,
            },
        };
        self.stage_change(&id, base_revision, change);
        self.push_result(&id, true);
        Ok(())
    }

    pub(super) fn stage_section_remove(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        target: &MoldRef,
        section: &str,
        base_revision: Option<Revision>,
    ) -> Result<()> {
        let (id, base_revision) =
            self.touch_guarded(txn, ctx, target, base_revision, OpKind::SectionRemove)?;
        let staged = self.mold(&id);
        if !remove_section(&mut staged.doc, section) {
            self.push_result(&id, false);
            return Ok(());
        }
        staged.dirty = true;
        self.stage_change(
            &id,
            base_revision,
            DocumentChange::SectionRemove {
                section: section.to_string(),
            },
        );
        self.push_result(&id, true);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn stage_field_set(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        target: &MoldRef,
        key: &str,
        value: &Value,
        base_revision: Option<Revision>,
    ) -> Result<()> {
        let value = &storable_json(value)?;
        let (id, base_revision) =
            self.touch_guarded(txn, ctx, target, base_revision, OpKind::FieldSet)?;
        let staged = self.mold(&id);
        if !set_field(&mut staged.doc, key, value) {
            self.push_result(&id, false);
            return Ok(());
        }
        staged.dirty = true;
        self.stage_change(
            &id,
            base_revision,
            DocumentChange::FieldSet {
                key: key.to_string(),
                value: value.clone(),
            },
        );
        self.push_result(&id, true);
        Ok(())
    }

    pub(super) fn stage_field_unset(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        target: &MoldRef,
        key: &str,
        base_revision: Option<Revision>,
    ) -> Result<()> {
        let (id, base_revision) =
            self.touch_guarded(txn, ctx, target, base_revision, OpKind::FieldUnset)?;
        let staged = self.mold(&id);
        if !unset_field(&mut staged.doc, key) {
            self.push_result(&id, false);
            return Ok(());
        }
        staged.dirty = true;
        self.stage_change(
            &id,
            base_revision,
            DocumentChange::FieldUnset {
                key: key.to_string(),
            },
        );
        self.push_result(&id, true);
        Ok(())
    }

    pub(super) fn stage_title_set(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        target: &MoldRef,
        title: &str,
        base_revision: Option<Revision>,
    ) -> Result<()> {
        let (id, base_revision) =
            self.touch_guarded(txn, ctx, target, base_revision, OpKind::TitleSet)?;
        let staged = self.mold(&id);
        let from = replace_title(&mut staged.doc, title);
        if from == title {
            self.push_result(&id, false);
            return Ok(());
        }
        staged.dirty = true;
        self.stage_change(
            &id,
            base_revision,
            DocumentChange::TitleSet {
                from,
                to: title.to_string(),
            },
        );
        self.push_result(&id, true);
        Ok(())
    }

    /// Stage `delete`: the mold's tombstone revision keeps its document and
    /// drops its outgoing edges, each removal staged as its own edge change.
    /// Transition rules do not apply: the mold leaves no state behind to
    /// move from.
    pub(super) fn stage_delete(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        target: &MoldRef,
        base_revision: Option<Revision>,
    ) -> Result<()> {
        let (id, base_revision) =
            self.touch_guarded(txn, ctx, target, base_revision, OpKind::Delete)?;
        self.refuse_incoming_edges(txn, ctx, &id)?;
        let staged = self.mold(&id);
        staged.deleted = true;
        staged.dirty = true;
        for (edge_type, to) in std::mem::take(&mut staged.edges) {
            let change = EdgeChange {
                add: false,
                from: id.clone(),
                edge_type: EdgeType::parse(&edge_type).expect("a stored edge type is valid"),
                to: MoldId::parse(&ctx.mold_id(to))?,
            };
            self.stage_edge_change(change, base_revision);
        }
        self.stage_change(&id, base_revision, DocumentChange::Delete);
        self.push_result(&id, true);
        Ok(())
    }

    /// Refuse to delete a mold another live mold still has an edge to, as
    /// the write would leave it: stored edges of molds the write has not
    /// loaded, and the staged edges of those it has.
    fn refuse_incoming_edges(
        &self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        id: &MoldId,
    ) -> Result<()> {
        let mut incoming = BTreeSet::new();
        for row in txn.query_typed(
            "select from_seq, edge_type from edges where project_id = $1 and to_seq = $2",
            &[(&ctx.project_id, Type::INT4), (&id.seq(), Type::INT8)],
        )? {
            let from: i64 = row.get(0);
            if !self.molds.contains_key(&from) {
                incoming.insert((from, row.get::<_, String>(1)));
            }
        }
        for (from, staged) in &self.molds {
            for (edge_type, to) in &staged.edges {
                if *to == id.seq() {
                    incoming.insert((*from, edge_type.clone()));
                }
            }
        }
        if incoming.is_empty() {
            return Ok(());
        }
        let edges = incoming
            .into_iter()
            .map(|(from, edge_type)| format!("{} {edge_type} {id}", ctx.mold_id(from)))
            .collect::<Vec<_>>();
        Err(StoreError::Invalid(format!(
            "{id} still has incoming edges ({}); remove them before deleting it",
            edges.join(", ")
        )))
    }

    /// Stage `apply`: every difference between the mold and the parsed
    /// document, guarded by the document's header revision. `mold_type` is
    /// the type the document's header names, if any; a mold's type never
    /// changes, so naming another one is refused.
    pub(super) fn stage_apply(
        &mut self,
        txn: &mut Transaction<'_>,
        ctx: &ProjectCtx,
        id: &MoldId,
        target: &Document,
        mold_type: Option<&str>,
    ) -> Result<()> {
        let base_revision = Some(target.revision);
        let id = self.touch(txn, ctx, &MoldRef::Id(id.clone()))?;
        self.assert_base_revision(txn, ctx, &id, base_revision)?;
        let staged = self.mold(&id);
        if let Some(mold_type) = mold_type
            && mold_type != staged.mold_type
        {
            return Err(StoreError::Invalid(format!(
                "document header names type {mold_type:?}, but {id} is of type {:?}; \
                 a mold's type never changes",
                staged.mold_type
            )));
        }
        let mut target = target.clone();
        for value in target.fields.values_mut() {
            *value = storable_json(value)?;
        }
        let changes = apply_document(txn, ctx, &staged.mold_type, &mut staged.doc, target)?;
        let changed = !changes.is_empty();
        staged.dirty |= changed;
        // The caller sent a whole document, so what it left out was deleted
        // without being named; the result names it.
        let mut removed = RemovedScope::default();
        for change in changes {
            match &change {
                DocumentChange::FieldUnset { key } => removed.fields.push(key.clone()),
                DocumentChange::SectionRemove { section } => {
                    removed.sections.push(section.clone());
                }
                _ => {}
            }
            self.stage_change(&id, base_revision, change);
        }
        self.results.push(StagedResult::Document {
            id: id.to_string(),
            changed,
            removed: Some(removed),
        });
        Ok(())
    }
}
