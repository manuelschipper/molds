//! Type and state vocabulary administration for the `types` and `states`
//! CLI verbs.

use super::{ReadSurface, Store};
use crate::error::{Result, StoreError};
use crate::store::event_append::append_event;
use crate::store::idempotency::{
    Receipt, idempotency_fingerprint, idempotency_replay, idempotency_store,
};
use crate::store::mold_renames::{MoldRename, append_state_events, rename_molds};
use crate::store::projects::insert_starter_states;
use crate::store::reads::read_type_vocabulary;
use crate::store::transaction::{ProjectCtx, begin_read, begin_write, extend_write_idle_timeout};
use molds_contract::edge_type::EdgeType;
use molds_contract::events::{STATES_EVENT, TYPES_EVENT};
use molds_contract::hooks::{
    HookOperation, HookPayload, STATE_ADMIN_HOOK_OPERATION, TYPE_ADMIN_HOOK_OPERATION,
};
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::results::{
    ChangeResult, EdgeRulesResult, RenameResult, StatesResult, TypesResult,
};
use molds_contract::sha256::Sha256Digest;
use molds_contract::state_name::StateName;
use molds_contract::transition_mode::TransitionMode;
use molds_contract::type_name::TypeName;
use postgres::Transaction;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

const CHANGED: ChangeResult = ChangeResult {
    changed: true,
    reused: false,
};

const UNCHANGED: ChangeResult = ChangeResult {
    changed: false,
    reused: false,
};

/// The type one vocabulary write acts on.
enum TypeScope<'a> {
    /// A type a `types` change names, which it need not hold yet.
    Named(&'a str),
    /// The existing type a `states` change scopes to: the named one, or the
    /// project's default type when none is named.
    Existing(Option<&'a str>),
}

/// Decide a rename of `from`, described by `what`, to `to` by which of them
/// exist: it proceeds when only `from` does, and is an unchanged no-op when it
/// already happened (only `to` exists) or names one existing name twice.
fn rename_check(
    from_exists: bool,
    to_exists: bool,
    same: bool,
    what: String,
    to: &str,
) -> Result<Option<RenameResult>> {
    let unchanged = RenameResult {
        changed: false,
        reused: false,
        molds: 0,
    };
    match (from_exists, to_exists) {
        (true, false) => Ok(None),
        (false, true) => Ok(Some(unchanged)),
        (true, true) if same => Ok(Some(unchanged)),
        (true, true) => Err(StoreError::Invalid(format!(
            "{what} cannot be renamed to {to:?}, which already exists"
        ))),
        (false, false) => Err(StoreError::NotFound(what)),
    }
}

impl Receipt for RenameResult {
    const KIND: &'static str = "rename";

    fn mark_reused(&mut self) {
        self.reused = true;
    }
}

/// The type a `states` change scopes to, under the project lock: the named
/// type, which must exist, or the project's default type.
fn resolve_type(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    mold_type: Option<&str>,
) -> Result<String> {
    let row = txn.query_opt(
        "select name from types
          where project_id = $1 and (name = $2 or ($2::text is null and is_default))",
        &[&ctx.project_id, &mold_type],
    )?;
    match (row, mold_type) {
        (Some(row), _) => Ok(row.get(0)),
        (None, Some(mold_type)) => Err(StoreError::NotFound(format!("type {mold_type:?}"))),
        (None, None) => unreachable!("a project always has a default type"),
    }
}

impl Store {
    /// Runs one type- or state-administration write: idempotency replay,
    /// resolving its type, `check`, pre-write hooks, the `event_type` event,
    /// `apply`, the receipt, commit, then post-write hooks. `check`
    /// fails the write or returns the result of a no-op, which is stored and
    /// returned without hooks or an event. `action` with the resolved type is
    /// both the hook operation payload and the event payload; `check` and
    /// `apply` receive the resolved type.
    #[allow(clippy::too_many_arguments)]
    fn vocabulary_write<R: Receipt>(
        &mut self,
        project: &str,
        idempotency_key: Option<&IdempotencyKey>,
        fingerprint: Sha256Digest,
        event_type: &str,
        hook_operation: &str,
        scope: TypeScope<'_>,
        mut action: Value,
        check: impl FnOnce(&mut Transaction<'_>, &ProjectCtx, &str) -> Result<Option<R>>,
        apply: impl FnOnce(&mut Transaction<'_>, &mut ProjectCtx, &str) -> Result<R>,
    ) -> Result<R> {
        let actor = self.actor.clone();
        let (mut txn, mut ctx) = begin_write!(self, project);
        // The runtime is known only once the write has resolved it.
        let hooks = self.profile.runtime.hooks.clone();
        // The replay comes first: a write that committed while the default
        // profile was active keeps its receipt after a profile takes over the
        // vocabulary.
        if let Some(result) = idempotency_replay(&mut txn, &ctx, idempotency_key, &fingerprint)? {
            txn.commit()?;
            return Ok(result);
        }
        ctx.refuse_archived()?;
        let pin = &self.profile.runtime.pin;
        if !pin.is_default() {
            return Err(StoreError::ProfileOwnsVocabulary {
                profile: format!("{}@{}", pin.name, pin.version),
            });
        }
        let mold_type = match scope {
            TypeScope::Named(mold_type) => mold_type.to_string(),
            TypeScope::Existing(mold_type) => resolve_type(&mut txn, &ctx, mold_type)?,
        };
        if let Some(result) = check(&mut txn, &ctx, &mold_type)? {
            idempotency_store(&mut txn, &ctx, idempotency_key, &fingerprint, &result)?;
            txn.commit()?;
            return Ok(result);
        }
        action
            .as_object_mut()
            .expect("an administration action is an object")
            .insert("type".to_string(), Value::String(mold_type.clone()));
        let event_payload = action.clone();
        let operation = HookOperation {
            op: hook_operation.to_string(),
            id: None,
            base_revision: None,
            payload: HookPayload::bounded(action),
        };
        if let Some(hooks) = &hooks {
            if hooks.any_matching_hook(std::slice::from_ref(&operation), &|_| None, &|_| None) {
                hooks.check_nesting_depth()?;
            }
            if hooks.has_matching_pre_write_hooks(std::slice::from_ref(&operation), &[]) {
                // The transaction idles while the hooks run.
                extend_write_idle_timeout(&mut txn, hooks.pre_write_budget())?;
                hooks.run_pre_write_hooks(
                    project,
                    &actor,
                    std::slice::from_ref(&operation),
                    &[],
                )?;
                extend_write_idle_timeout(&mut txn, Duration::ZERO)?;
            }
        }
        // The event comes first, so the mold events a rename appends follow
        // the vocabulary change that explains them.
        append_event(&mut txn, &mut ctx, event_type, None, &event_payload, &actor)?;
        let result = apply(&mut txn, &mut ctx, &mold_type)?;
        idempotency_store(&mut txn, &ctx, idempotency_key, &fingerprint, &result)?;
        txn.commit()?;
        self.run_post_write_hooks_after_commit(
            hooks.as_ref(),
            project,
            &[operation],
            &[],
            BTreeMap::new(),
            BTreeMap::new(),
        );
        Ok(result)
    }

    /// Runs one `states` write on the named type, or on the default type.
    #[allow(clippy::too_many_arguments)]
    fn state_admin_write<R: Receipt>(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        idempotency_key: Option<&IdempotencyKey>,
        fingerprint: Sha256Digest,
        action: Value,
        check: impl FnOnce(&mut Transaction<'_>, &ProjectCtx, &str) -> Result<Option<R>>,
        apply: impl FnOnce(&mut Transaction<'_>, &mut ProjectCtx, &str) -> Result<R>,
    ) -> Result<R> {
        self.vocabulary_write(
            project,
            idempotency_key,
            fingerprint,
            STATES_EVENT,
            STATE_ADMIN_HOOK_OPERATION,
            TypeScope::Existing(mold_type),
            action,
            check,
            apply,
        )
    }

    /// Runs one `types` write, `action`, on the named type.
    fn type_admin_write(
        &mut self,
        project: &str,
        mold_type: &str,
        idempotency_key: Option<&IdempotencyKey>,
        action: &str,
        check: impl FnOnce(&mut Transaction<'_>, &ProjectCtx, &str) -> Result<Option<ChangeResult>>,
        apply: impl FnOnce(&mut Transaction<'_>, &mut ProjectCtx, &str) -> Result<ChangeResult>,
    ) -> Result<ChangeResult> {
        TypeName::parse(mold_type)?;
        self.vocabulary_write(
            project,
            idempotency_key,
            idempotency_fingerprint(&format!("types_{action}"), &json!({ "type": mold_type })),
            TYPES_EVENT,
            TYPE_ADMIN_HOOK_OPERATION,
            TypeScope::Named(mold_type),
            json!({ "action": action }),
            check,
            apply,
        )
    }

    /// Runs one `types edges` write, `action`, on the edge rule of the
    /// existing type `mold_type` for `edge_type` edges to `target_type`.
    #[allow(clippy::too_many_arguments)]
    fn edge_rule_write(
        &mut self,
        project: &str,
        mold_type: &str,
        edge_type: &str,
        target_type: &str,
        idempotency_key: Option<&IdempotencyKey>,
        action: &str,
        check: impl FnOnce(&mut Transaction<'_>, &ProjectCtx, &str) -> Result<Option<ChangeResult>>,
        apply: impl FnOnce(&mut Transaction<'_>, &mut ProjectCtx, &str) -> Result<ChangeResult>,
    ) -> Result<ChangeResult> {
        TypeName::parse(mold_type)?;
        EdgeType::parse(edge_type)?;
        TypeName::parse(target_type)?;
        self.vocabulary_write(
            project,
            idempotency_key,
            idempotency_fingerprint(
                &format!("types_edges_{action}"),
                &json!({ "type": mold_type, "edge_type": edge_type, "target_type": target_type }),
            ),
            TYPES_EVENT,
            TYPE_ADMIN_HOOK_OPERATION,
            TypeScope::Existing(Some(mold_type)),
            json!({ "action": action, "edge_type": edge_type, "target_type": target_type }),
            check,
            apply,
        )
    }

    /// Add a type with the starter states, as exposed by `molds types add`.
    /// An existing name is an unchanged no-op.
    pub fn types_add(
        &mut self,
        project: &str,
        mold_type: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        self.type_admin_write(
            project,
            mold_type,
            idempotency_key,
            "add",
            |txn, ctx, mold_type| {
                let exists: bool = txn
                    .query_one(
                        "select exists(select 1 from types where project_id = $1 and name = $2)",
                        &[&ctx.project_id, &mold_type],
                    )?
                    .get(0);
                Ok(exists.then_some(UNCHANGED))
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "insert into types (project_id, name) values ($1, $2)",
                    &[&ctx.project_id, &mold_type],
                )?;
                insert_starter_states(txn, ctx.project_id, mold_type)?;
                Ok(CHANGED)
            },
        )
    }

    /// Remove an unused non-default type with its states, transition rules,
    /// and edge rules, as exposed by `molds types remove`; refused while
    /// another type's edge rule targets it. A type that is already absent is
    /// an unchanged no-op.
    pub fn types_remove(
        &mut self,
        project: &str,
        mold_type: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        self.type_admin_write(
            project,
            mold_type,
            idempotency_key,
            "remove",
            |txn, ctx, mold_type| {
                let Some(row) = txn.query_opt(
                    "select is_default from types where project_id = $1 and name = $2",
                    &[&ctx.project_id, &mold_type],
                )?
                else {
                    return Ok(Some(UNCHANGED));
                };
                if row.get::<_, bool>(0) {
                    return Err(StoreError::Invalid(
                        "the default type cannot be removed; move the default first".to_string(),
                    ));
                }
                // A deleted mold keeps its type, so it still references it.
                // The refusal says so, since `list` no longer shows that mold.
                let row = txn.query_one(
                    "select exists(select 1 from molds
                                    where project_id = $1 and type = $2 and not deleted),
                            exists(select 1 from molds
                                    where project_id = $1 and type = $2 and deleted)",
                    &[&ctx.project_id, &mold_type],
                )?;
                if row.get::<_, bool>(0) {
                    return Err(StoreError::Invalid(format!(
                        "type {mold_type:?} is still referenced by molds"
                    )));
                }
                if row.get::<_, bool>(1) {
                    return Err(StoreError::Invalid(format!(
                        "type {mold_type:?} is still referenced by deleted molds, \
                         which keep their type"
                    )));
                }
                let targeted: bool = txn
                    .query_one(
                        "select exists(select 1 from edge_rules
                                        where project_id = $1 and target_type = $2
                                          and type <> $2)",
                        &[&ctx.project_id, &mold_type],
                    )?
                    .get(0);
                if targeted {
                    return Err(StoreError::Invalid(format!(
                        "type {mold_type:?} is still the target of another type's edge rules"
                    )));
                }
                Ok(None)
            },
            |txn, ctx, mold_type| {
                for table in ["edge_rules", "transitions", "states"] {
                    txn.execute(
                        &format!("delete from {table} where project_id = $1 and type = $2"),
                        &[&ctx.project_id, &mold_type],
                    )?;
                }
                txn.execute(
                    "delete from types where project_id = $1 and name = $2",
                    &[&ctx.project_id, &mold_type],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Select the default type, as exposed by `molds types default`.
    pub fn types_default(
        &mut self,
        project: &str,
        mold_type: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        self.type_admin_write(
            project,
            mold_type,
            idempotency_key,
            "default",
            |txn, ctx, mold_type| {
                let row = txn
                    .query_opt(
                        "select is_default from types where project_id = $1 and name = $2",
                        &[&ctx.project_id, &mold_type],
                    )?
                    .ok_or_else(|| StoreError::NotFound(format!("type {mold_type:?}")))?;
                Ok(row.get::<_, bool>(0).then_some(UNCHANGED))
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "update types set is_default = false where project_id = $1 and is_default",
                    &[&ctx.project_id],
                )?;
                txn.execute(
                    "update types set is_default = true where project_id = $1 and name = $2",
                    &[&ctx.project_id, &mold_type],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Rename a type, as exposed by `molds types rename`: its states with
    /// their markers, transition mode and rules, its edge rules and the rules
    /// that target it, its default marker, and every mold of it, deleted ones
    /// included, move to the new name. No mold gets a revision, because a
    /// mold's type is not part of its document. A rename that already
    /// happened, `from` absent and `to` present, is an unchanged no-op.
    pub fn types_rename(
        &mut self,
        project: &str,
        from: &str,
        to: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<RenameResult> {
        TypeName::parse(from)?;
        TypeName::parse(to)?;
        let actor = self.actor.clone();
        self.vocabulary_write(
            project,
            idempotency_key,
            idempotency_fingerprint("types_rename", &json!({ "type": from, "to": to })),
            TYPES_EVENT,
            TYPE_ADMIN_HOOK_OPERATION,
            TypeScope::Named(from),
            json!({ "action": "rename", "to": to }),
            |txn, ctx, from| {
                let exists = |txn: &mut Transaction<'_>, name: &str| -> Result<bool> {
                    Ok(txn
                        .query_one(
                            "select exists(select 1 from types where project_id = $1 and name = $2)",
                            &[&ctx.project_id, &name],
                        )?
                        .get(0))
                };
                let from_exists = exists(txn, from)?;
                let to_exists = exists(txn, to)?;
                rename_check(from_exists, to_exists, from == to, format!("type {from:?}"), to)
            },
            |txn, ctx, from| {
                txn.execute(
                    "insert into types (project_id, name, transition_mode)
                     select project_id, $3, transition_mode from types
                      where project_id = $1 and name = $2",
                    &[&ctx.project_id, &from, &to],
                )?;
                txn.execute(
                    "insert into states (project_id, type, name, is_initial)
                     select project_id, $3, name, is_initial from states
                      where project_id = $1 and type = $2",
                    &[&ctx.project_id, &from, &to],
                )?;
                txn.execute(
                    "update states set is_default = true
                      where project_id = $1 and type = $3
                        and name = (select name from states
                                     where project_id = $1 and type = $2 and is_default)",
                    &[&ctx.project_id, &from, &to],
                )?;
                txn.execute(
                    "insert into transitions (project_id, type, from_state, to_state)
                     select project_id, $3, from_state, to_state from transitions
                      where project_id = $1 and type = $2",
                    &[&ctx.project_id, &from, &to],
                )?;
                // A rule of the type that targets the type itself keeps doing so.
                txn.execute(
                    "insert into edge_rules (project_id, type, edge_type, target_type)
                     select project_id, $3, edge_type,
                            case when target_type = $2 then $3 else target_type end
                       from edge_rules
                      where project_id = $1 and type = $2",
                    &[&ctx.project_id, &from, &to],
                )?;
                txn.execute(
                    "update edge_rules set target_type = $3
                      where project_id = $1 and target_type = $2 and type <> $2",
                    &[&ctx.project_id, &from, &to],
                )?;
                let states = txn
                    .query(
                        "select name from states where project_id = $1 and type = $2",
                        &[&ctx.project_id, &from],
                    )?
                    .iter()
                    .map(|row| row.get::<_, String>(0))
                    .collect::<Vec<_>>();
                let renames = states
                    .iter()
                    .map(|state| MoldRename {
                        from_type: from,
                        from_state: state,
                        to_type: to,
                        to_state: state,
                    })
                    .collect::<Vec<_>>();
                let renamed = rename_molds(txn, ctx, &actor, &renames)?;
                for table in ["edge_rules", "transitions", "states"] {
                    txn.execute(
                        &format!("delete from {table} where project_id = $1 and type = $2"),
                        &[&ctx.project_id, &from],
                    )?;
                }
                let was_default = txn.execute(
                    "update types set is_default = false
                      where project_id = $1 and name = $2 and is_default",
                    &[&ctx.project_id, &from],
                )? == 1;
                if was_default {
                    txn.execute(
                        "update types set is_default = true where project_id = $1 and name = $2",
                        &[&ctx.project_id, &to],
                    )?;
                }
                txn.execute(
                    "delete from types where project_id = $1 and name = $2",
                    &[&ctx.project_id, &from],
                )?;
                Ok(RenameResult {
                    changed: true,
                    reused: false,
                    molds: renamed.molds,
                })
            },
        )
    }

    /// Allow a type's molds to start `edge_type` edges to molds of
    /// `target_type`, as exposed by `molds types edges allow`. An existing
    /// rule is an unchanged no-op.
    pub fn types_edges_allow(
        &mut self,
        project: &str,
        mold_type: &str,
        edge_type: &str,
        target_type: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        self.edge_rule_write(
            project,
            mold_type,
            edge_type,
            target_type,
            idempotency_key,
            "allow",
            |txn, ctx, mold_type| {
                let target_exists: bool = txn
                    .query_one(
                        "select exists(select 1 from types where project_id = $1 and name = $2)",
                        &[&ctx.project_id, &target_type],
                    )?
                    .get(0);
                if !target_exists {
                    return Err(StoreError::Invalid(format!(
                        "type {target_type:?} does not exist in project {project:?}"
                    )));
                }
                let exists: bool = txn
                    .query_one(
                        "select exists(select 1 from edge_rules
                          where project_id = $1 and type = $2
                            and edge_type = $3 and target_type = $4)",
                        &[&ctx.project_id, &mold_type, &edge_type, &target_type],
                    )?
                    .get(0);
                Ok(exists.then_some(UNCHANGED))
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "insert into edge_rules (project_id, type, edge_type, target_type)
                     values ($1, $2, $3, $4)",
                    &[&ctx.project_id, &mold_type, &edge_type, &target_type],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Deny a previously allowed edge rule of a type, as exposed by `molds
    /// types edges deny`. Existing edges stay. A rule that is already absent
    /// is an unchanged no-op.
    pub fn types_edges_deny(
        &mut self,
        project: &str,
        mold_type: &str,
        edge_type: &str,
        target_type: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        self.edge_rule_write(
            project,
            mold_type,
            edge_type,
            target_type,
            idempotency_key,
            "deny",
            |txn, ctx, mold_type| {
                let exists: bool = txn
                    .query_one(
                        "select exists(select 1 from edge_rules
                          where project_id = $1 and type = $2
                            and edge_type = $3 and target_type = $4)",
                        &[&ctx.project_id, &mold_type, &edge_type, &target_type],
                    )?
                    .get(0);
                Ok((!exists).then_some(UNCHANGED))
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "delete from edge_rules
                     where project_id = $1 and type = $2 and edge_type = $3 and target_type = $4",
                    &[&ctx.project_id, &mold_type, &edge_type, &target_type],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Read one type's transition mode and edge rules for `molds types edges
    /// list` from the given read surface.
    pub fn types_edges_read(
        &mut self,
        project: &str,
        mold_type: &str,
        surface: ReadSurface,
    ) -> Result<EdgeRulesResult> {
        let mut txn = begin_read(&mut self.connection)?;
        let types = read_type_vocabulary(&mut txn, project, surface)?;
        txn.commit()?;
        let definition = types
            .into_iter()
            .find(|definition| definition.name == mold_type)
            .ok_or_else(|| StoreError::NotFound(format!("type {mold_type:?}")))?;
        Ok(EdgeRulesResult {
            mold_type: definition.name,
            transition_mode: definition.transition_mode,
            edge_rules: definition.edge_rules,
        })
    }

    /// Read every type with its vocabulary for `molds types list` from the
    /// given read surface.
    pub fn types_read(&mut self, project: &str, surface: ReadSurface) -> Result<TypesResult> {
        let mut txn = begin_read(&mut self.connection)?;
        let types = read_type_vocabulary(&mut txn, project, surface)?;
        txn.commit()?;
        Ok(TypesResult { types })
    }

    /// Add a state to a type, as exposed by `molds states add`. An existing
    /// name is an unchanged no-op. A deterministic idempotency key lets an
    /// installer recover the original `changed` outcome after an ambiguous
    /// commit.
    pub fn states_add(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        state: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        StateName::parse(state)?;
        self.state_admin_write(
            project,
            mold_type,
            idempotency_key,
            idempotency_fingerprint("states_add", &json!({ "type": mold_type, "state": state })),
            json!({ "action": "add", "state": state }),
            |txn, ctx, mold_type| {
                let exists: bool = txn
                    .query_one(
                        "select exists(select 1 from states
                                        where project_id = $1 and type = $2 and name = $3)",
                        &[&ctx.project_id, &mold_type, &state],
                    )?
                    .get(0);
                Ok(exists.then_some(UNCHANGED))
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "insert into states (project_id, type, name) values ($1, $2, $3)",
                    &[&ctx.project_id, &mold_type, &state],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Allow a transition in a type, as exposed by `molds states allow`.
    pub fn states_allow(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        from: &str,
        to: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        self.state_admin_write(
            project,
            mold_type,
            idempotency_key,
            idempotency_fingerprint(
                "states_allow",
                &json!({ "type": mold_type, "from": from, "to": to }),
            ),
            json!({ "action": "allow", "from": from, "to": to }),
            |txn, ctx, mold_type| {
                // Explicit existence checks (under the project lock, so no TOCTOU):
                // a clean typed error beats a raw FK violation.
                for state in [from, to] {
                    let exists: bool = txn
                        .query_one(
                            "select exists(select 1 from states
                                            where project_id = $1 and type = $2 and name = $3)",
                            &[&ctx.project_id, &mold_type, &state],
                        )?
                        .get(0);
                    if !exists {
                        return Err(StoreError::Invalid(format!(
                            "state {state:?} does not exist in type {mold_type:?} of project {project:?}"
                        )));
                    }
                }
                let exists: bool = txn
                    .query_one(
                        "select exists(select 1 from transitions
                          where project_id = $1 and type = $2
                            and from_state = $3 and to_state = $4)",
                        &[&ctx.project_id, &mold_type, &from, &to],
                    )?
                    .get(0);
                Ok(exists.then_some(UNCHANGED))
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "insert into transitions (project_id, type, from_state, to_state)
                     values ($1, $2, $3, $4)",
                    &[&ctx.project_id, &mold_type, &from, &to],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Remove an unused non-default state from a type, as exposed by
    /// `molds states remove`. A state that is already absent is an unchanged
    /// no-op.
    pub fn states_remove(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        state: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        StateName::parse(state)?;
        self.state_admin_write(
            project,
            mold_type,
            idempotency_key,
            idempotency_fingerprint(
                "states_remove",
                &json!({ "type": mold_type, "state": state }),
            ),
            json!({ "action": "remove", "state": state }),
            |txn, ctx, mold_type| {
                let Some(row) = txn.query_opt(
                    "select is_default from states
                      where project_id = $1 and type = $2 and name = $3",
                    &[&ctx.project_id, &mold_type, &state],
                )?
                else {
                    return Ok(Some(UNCHANGED));
                };
                if row.get::<_, bool>(0) {
                    return Err(StoreError::Invalid(
                        "the default state cannot be removed; move the default first".to_string(),
                    ));
                }
                // A deleted mold keeps its last state, so it still references
                // it. The refusal says so, since `list` no longer shows that
                // mold.
                let row = txn.query_one(
                    "select exists(select 1 from molds
                                    where project_id = $1 and type = $2 and state = $3
                                      and not deleted)
                         or exists(select 1 from transitions
                                   where project_id = $1 and type = $2
                                     and (from_state = $3 or to_state = $3)),
                            exists(select 1 from molds
                                    where project_id = $1 and type = $2 and state = $3
                                      and deleted)",
                    &[&ctx.project_id, &mold_type, &state],
                )?;
                if row.get::<_, bool>(0) {
                    return Err(StoreError::Invalid(format!(
                        "state {state:?} is still referenced"
                    )));
                }
                if row.get::<_, bool>(1) {
                    return Err(StoreError::Invalid(format!(
                        "state {state:?} is still referenced by deleted molds, \
                         which keep their last state"
                    )));
                }
                Ok(None)
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "delete from states where project_id = $1 and type = $2 and name = $3",
                    &[&ctx.project_id, &mold_type, &state],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Deny a previously allowed transition in a type, as exposed by
    /// `molds states deny`. A rule that is already absent is an unchanged
    /// no-op.
    pub fn states_deny(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        from: &str,
        to: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        self.state_admin_write(
            project,
            mold_type,
            idempotency_key,
            idempotency_fingerprint(
                "states_deny",
                &json!({ "type": mold_type, "from": from, "to": to }),
            ),
            json!({ "action": "deny", "from": from, "to": to }),
            |txn, ctx, mold_type| {
                let exists: bool = txn
                    .query_one(
                        "select exists(select 1 from transitions
                          where project_id = $1 and type = $2
                            and from_state = $3 and to_state = $4)",
                        &[&ctx.project_id, &mold_type, &from, &to],
                    )?
                    .get(0);
                Ok((!exists).then_some(UNCHANGED))
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "delete from transitions
                     where project_id = $1 and type = $2 and from_state = $3 and to_state = $4",
                    &[&ctx.project_id, &mold_type, &from, &to],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Set a type's transition mode, as exposed by `molds states mode`.
    pub fn states_mode(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        mode: TransitionMode,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        self.state_admin_write(
            project,
            mold_type,
            idempotency_key,
            idempotency_fingerprint("states_mode", &json!({ "type": mold_type, "mode": mode })),
            json!({ "action": "mode", "mode": mode }),
            |txn, ctx, mold_type| {
                let current: String = txn
                    .query_one(
                        "select transition_mode from types where project_id = $1 and name = $2",
                        &[&ctx.project_id, &mold_type],
                    )?
                    .get(0);
                Ok((current == mode.as_str()).then_some(UNCHANGED))
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "update types set transition_mode = $3 where project_id = $1 and name = $2",
                    &[&ctx.project_id, &mold_type, &mode.as_str()],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Mark or unmark a state of a type as initial, as exposed by `molds
    /// states initial`. The default state is always initial.
    pub fn states_initial(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        state: &str,
        initial: bool,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        StateName::parse(state)?;
        self.state_admin_write(
            project,
            mold_type,
            idempotency_key,
            idempotency_fingerprint(
                "states_initial",
                &json!({ "type": mold_type, "state": state, "initial": initial }),
            ),
            json!({ "action": "initial", "state": state, "initial": initial }),
            |txn, ctx, mold_type| {
                let row = txn
                    .query_opt(
                        "select is_default, is_initial from states
                         where project_id = $1 and type = $2 and name = $3",
                        &[&ctx.project_id, &mold_type, &state],
                    )?
                    .ok_or_else(|| StoreError::NotFound(format!("state {state:?}")))?;
                if !initial && row.get::<_, bool>(0) {
                    return Err(StoreError::Invalid(
                        "the default state is always initial; move the default first".to_string(),
                    ));
                }
                Ok((row.get::<_, bool>(1) == initial).then_some(UNCHANGED))
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "update states set is_initial = $4
                      where project_id = $1 and type = $2 and name = $3",
                    &[&ctx.project_id, &mold_type, &state, &initial],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Select a type's default state, as exposed by `molds states default`.
    /// The new default is also marked initial.
    pub fn states_default(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        state: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<ChangeResult> {
        StateName::parse(state)?;
        self.state_admin_write(
            project,
            mold_type,
            idempotency_key,
            idempotency_fingerprint(
                "states_default",
                &json!({ "type": mold_type, "state": state }),
            ),
            json!({ "action": "default", "state": state }),
            |txn, ctx, mold_type| {
                let row = txn
                    .query_opt(
                        "select is_default from states
                          where project_id = $1 and type = $2 and name = $3",
                        &[&ctx.project_id, &mold_type, &state],
                    )?
                    .ok_or_else(|| StoreError::NotFound(format!("state {state:?}")))?;
                Ok(row.get::<_, bool>(0).then_some(UNCHANGED))
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "update states set is_default = false
                      where project_id = $1 and type = $2 and is_default",
                    &[&ctx.project_id, &mold_type],
                )?;
                txn.execute(
                    "update states set is_default = true, is_initial = true
                     where project_id = $1 and type = $2 and name = $3",
                    &[&ctx.project_id, &mold_type, &state],
                )?;
                Ok(CHANGED)
            },
        )
    }

    /// Rename a state of a type, as exposed by `molds states rename`: its
    /// default and initial markers, its transition rules, and every mold in
    /// it, deleted ones included, move to the new name. Each mold gets one
    /// revision and a `core.state` event, which follow the `core.states`
    /// event. A rename that already happened, `from` absent and `to` present,
    /// is an unchanged no-op.
    pub fn states_rename(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        from: &str,
        to: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<RenameResult> {
        StateName::parse(from)?;
        StateName::parse(to)?;
        let actor = self.actor.clone();
        self.state_admin_write(
            project,
            mold_type,
            idempotency_key,
            idempotency_fingerprint(
                "states_rename",
                &json!({ "type": mold_type, "from": from, "to": to }),
            ),
            json!({ "action": "rename", "from": from, "to": to }),
            |txn, ctx, mold_type| {
                let exists = |txn: &mut Transaction<'_>, state: &str| -> Result<bool> {
                    Ok(txn
                        .query_one(
                            "select exists(select 1 from states
                                            where project_id = $1 and type = $2 and name = $3)",
                            &[&ctx.project_id, &mold_type, &state],
                        )?
                        .get(0))
                };
                let from_exists = exists(txn, from)?;
                let to_exists = exists(txn, to)?;
                rename_check(
                    from_exists,
                    to_exists,
                    from == to,
                    format!("state {from:?} of type {mold_type:?}"),
                    to,
                )
            },
            |txn, ctx, mold_type| {
                txn.execute(
                    "insert into states (project_id, type, name, is_initial)
                     select project_id, type, $4, is_initial from states
                      where project_id = $1 and type = $2 and name = $3",
                    &[&ctx.project_id, &mold_type, &from, &to],
                )?;
                txn.execute(
                    "update transitions
                        set from_state = case when from_state = $3 then $4 else from_state end,
                            to_state = case when to_state = $3 then $4 else to_state end
                      where project_id = $1 and type = $2 and $3 in (from_state, to_state)",
                    &[&ctx.project_id, &mold_type, &from, &to],
                )?;
                let renamed = rename_molds(
                    txn,
                    ctx,
                    &actor,
                    &[MoldRename {
                        from_type: mold_type,
                        from_state: from,
                        to_type: mold_type,
                        to_state: to,
                    }],
                )?;
                append_state_events(txn, ctx, &actor, &renamed)?;
                let was_default = txn.execute(
                    "update states set is_default = false
                      where project_id = $1 and type = $2 and name = $3 and is_default",
                    &[&ctx.project_id, &mold_type, &from],
                )? == 1;
                if was_default {
                    txn.execute(
                        "update states set is_default = true
                          where project_id = $1 and type = $2 and name = $3",
                        &[&ctx.project_id, &mold_type, &to],
                    )?;
                }
                txn.execute(
                    "delete from states where project_id = $1 and type = $2 and name = $3",
                    &[&ctx.project_id, &mold_type, &from],
                )?;
                Ok(RenameResult {
                    changed: true,
                    reused: false,
                    molds: renamed.molds,
                })
            },
        )
    }

    /// Read one type's transition mode, state vocabulary, and transition
    /// rules for `molds states list` from the given read surface: the named
    /// type, or the project's default type.
    pub fn states_read(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        surface: ReadSurface,
    ) -> Result<StatesResult> {
        let mut txn = begin_read(&mut self.connection)?;
        let types = read_type_vocabulary(&mut txn, project, surface)?;
        txn.commit()?;
        let definition = types
            .into_iter()
            .find(|definition| match mold_type {
                Some(mold_type) => definition.name == mold_type,
                None => definition.is_default,
            })
            .ok_or_else(|| StoreError::NotFound(format!("type {:?}", mold_type.unwrap_or(""))))?;
        Ok(StatesResult {
            mold_type: definition.name,
            transition_mode: definition.transition_mode,
            states: definition.states,
            transitions: definition.transitions,
        })
    }
}
