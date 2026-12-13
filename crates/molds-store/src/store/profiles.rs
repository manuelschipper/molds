//! Project-owned active profile reads and atomic activation.

use super::{ReadSurface, Store};
use crate::error::{Result, StoreError};
use crate::store::event_append::append_event;
use crate::store::idempotency::{
    Receipt, idempotency_fingerprint, idempotency_replay, idempotency_store,
};
use crate::store::mold_renames::{MoldRename, RenamedMolds, append_state_events, rename_molds};
use crate::store::transaction::{
    ProjectCtx, begin_gated_write, begin_read, extend_write_idle_timeout,
};
use molds_contract::events::PROFILE_ACTIVATED_EVENT;
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::profiles::{
    ProfileAuditResult, ProfileHookBudgets, ProfilePin, ProfileRenames, ProfileViolation,
    default_profile_pin, profile_config_hash, validate_profile_pin, validate_timeout,
    validate_types,
};
use molds_contract::results::{
    PlannedRename, ProfileActivateResult, ProjectProfile, TypeDefinition,
};
use molds_contract::sha256::Sha256Digest;
use molds_contract::transition_mode::TransitionMode;
use postgres::Row;
use postgres::types::Type;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeSet;
use std::time::Duration;

/// A project's active profile as [`profile_from_row`] reads it. Built-in
/// functions are schema-qualified because `status` reads it too.
pub(crate) const PROFILE_COLUMNS: &str = "profile_name, profile_version, profile_digest,
     profile_config, profile_hook_budgets,
     pg_catalog.to_char(profile_activated_at at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
     profile_activated_by";

pub(crate) fn profile_from_row(row: &Row, offset: usize) -> Result<ProjectProfile> {
    let config: Value = row.try_get(offset + 3)?;
    let budgets: Value = row.try_get(offset + 4)?;
    let hook_budgets = serde_json::from_value::<ProfileHookBudgets>(budgets).map_err(|error| {
        StoreError::SchemaIncompatible {
            detail: format!("project has invalid profile hook budgets: {error}"),
        }
    })?;
    Ok(ProjectProfile {
        pin: ProfilePin {
            name: row.get(offset),
            version: row.get(offset + 1),
            digest: Sha256Digest::parse(&row.get::<_, String>(offset + 2)).map_err(|error| {
                StoreError::SchemaIncompatible {
                    detail: format!("project has invalid profile_digest: {error}"),
                }
            })?,
        },
        config_hash: profile_config_hash(&config),
        config,
        hook_budgets,
        activated_at: row.get(offset + 5),
        activated_by: row.get(offset + 6),
    })
}

impl Receipt for ProfileActivateResult {
    const KIND: &'static str = "profile activation";

    fn mark_reused(&mut self) {
        self.reused = true;
    }
}

impl Store {
    /// The molds whose type, or whose state in its type, the candidate
    /// profile does not declare, as profile violations in mold order.
    pub fn profile_state_violations(
        &mut self,
        project: &str,
        declared_types: &[TypeDefinition],
    ) -> Result<Vec<ProfileViolation>> {
        let (types, states) = declared_pairs(declared_types);
        let mut txn = begin_read(&mut self.connection)?;
        // A deleted mold keeps its type and last state, so both must stay in
        // the vocabulary as well; its last tombstone records them.
        let rows = txn.query_typed(
            &format!(
                "select id, seq, type, state, false from api_v1.molds_meta
                 where project = $1
                   and not exists(select 1 from unnest($2::text[], $3::text[])
                                                as declared(type, state)
                                   where declared.type = molds_meta.type
                                     and declared.state = molds_meta.state)
                 union all
                 select id, mold_seq, type, state, true from ({DELETED_MOLDS}) deleted
                 where not exists(select 1 from unnest($2::text[], $3::text[])
                                              as declared(type, state)
                                   where declared.type = deleted.type
                                     and declared.state = deleted.state)
                 order by 2"
            ),
            &[
                (&project, Type::TEXT),
                (&types, Type::TEXT_ARRAY),
                (&states, Type::TEXT_ARRAY),
            ],
        )?;
        let declared_type_names = declared_types
            .iter()
            .map(|definition| definition.name.as_str())
            .collect::<BTreeSet<_>>();
        let violations = rows
            .into_iter()
            .map(|row| {
                let mold: String = row.get(0);
                let mold_type: String = row.get(2);
                let state: String = row.get(3);
                let deleted = if row.get(4) {
                    " of the deleted mold"
                } else {
                    ""
                };
                let message = if declared_type_names.contains(mold_type.as_str()) {
                    format!(
                        "state {state:?} of type {mold_type:?}{deleted} is not declared by the candidate profile"
                    )
                } else {
                    format!("type {mold_type:?}{deleted} is not declared by the candidate profile")
                };
                ProfileViolation {
                    rule: "core.profile_state".to_string(),
                    mold: Some(mold),
                    message,
                }
            })
            .collect();
        txn.commit()?;
        Ok(violations)
    }

    /// The renames a candidate profile's activation would apply, each with
    /// the number of molds it moves, deleted ones included: its type renames,
    /// then its state renames, each in name order.
    pub fn profile_rename_plan(
        &mut self,
        project: &str,
        renames: &ProfileRenames,
    ) -> Result<Vec<PlannedRename>> {
        let mut txn = begin_read(&mut self.connection)?;
        let rows = txn.query_typed(
            &format!(
                "select type, state, count(*) from (
                     select type, state from api_v1.molds_meta where project = $1
                     union all
                     select type, state from ({DELETED_MOLDS}) deleted
                 ) mold
                 group by type, state"
            ),
            &[(&project, Type::TEXT)],
        )?;
        txn.commit()?;
        let pairs = rows
            .iter()
            .map(|row| {
                (
                    row.get::<_, String>(0),
                    row.get::<_, String>(1),
                    row.get::<_, i64>(2) as u64,
                )
            })
            .collect::<Vec<_>>();
        let mut plan = renames
            .types
            .iter()
            .map(|(from, to)| PlannedRename {
                mold_type: from.clone(),
                state: None,
                to: to.clone(),
                molds: pairs
                    .iter()
                    .filter(|(mold_type, ..)| mold_type == from)
                    .map(|(.., molds)| molds)
                    .sum(),
            })
            .collect::<Vec<_>>();
        for (renamed_type, states) in &renames.states {
            for (from, to) in states {
                plan.push(PlannedRename {
                    mold_type: renamed_type.clone(),
                    state: Some(from.clone()),
                    to: to.clone(),
                    molds: pairs
                        .iter()
                        .filter(|(mold_type, state, _)| {
                            renames.rename(mold_type, state) == (renamed_type.as_str(), to.as_str())
                                && state == from
                        })
                        .map(|(.., molds)| molds)
                        .sum(),
                });
            }
        }
        Ok(plan)
    }

    /// The edges a restricted type of the candidate profile starts without
    /// one of its edge rules allowing them, as profile violations in source
    /// mold order.
    pub fn profile_edge_violations(
        &mut self,
        project: &str,
        declared_types: &[TypeDefinition],
    ) -> Result<Vec<ProfileViolation>> {
        let (restricted, rule_types, rule_edge_types, rule_targets) =
            declared_edge_rules(declared_types);
        let mut txn = begin_read(&mut self.connection)?;
        // Edges join live molds only: a deleted mold has no outgoing edges,
        // and no mold may be deleted while another has an edge to it.
        let rows = txn.query_typed(
            "select edge.from_id, source.type, edge.edge_type, edge.to_id, target.type
               from api_v1.edges edge
               join api_v1.molds_meta source
                 on source.project_id = edge.project_id and source.seq = edge.from_seq
               join api_v1.molds_meta target
                 on target.project_id = edge.project_id and target.seq = edge.to_seq
              where edge.project = $1
                and source.type = any($2)
                and not exists(select 1
                                 from unnest($3::text[], $4::text[], $5::text[])
                                      as rule(type, edge_type, target_type)
                                where rule.type = source.type
                                  and rule.edge_type = edge.edge_type
                                  and rule.target_type = target.type)
              order by edge.from_seq, edge.edge_type, edge.to_seq",
            &[
                (&project, Type::TEXT),
                (&restricted, Type::TEXT_ARRAY),
                (&rule_types, Type::TEXT_ARRAY),
                (&rule_edge_types, Type::TEXT_ARRAY),
                (&rule_targets, Type::TEXT_ARRAY),
            ],
        )?;
        let violations = rows
            .into_iter()
            .map(|row| {
                let source_type: String = row.get(1);
                let edge_type: String = row.get(2);
                let to: String = row.get(3);
                let target_type: String = row.get(4);
                ProfileViolation {
                    rule: "core.profile_edge".to_string(),
                    mold: Some(row.get(0)),
                    message: format!(
                        "edge {edge_type:?} to {to} of type {target_type:?} is not allowed by the \
                         candidate profile's edge rules for type {source_type:?}"
                    ),
                }
            })
            .collect();
        txn.commit()?;
        Ok(violations)
    }

    /// Whether any project has the profile `pin` active.
    pub fn profile_in_use(&mut self, pin: &ProfilePin) -> Result<bool> {
        let mut txn = crate::store::transaction::begin_read(&mut self.connection)?;
        let in_use = txn
            .query_typed_opt(
                "select project from api_v1.projects
                 where profile_name = $1 and profile_version = $2 and profile_digest = $3
                 limit 1",
                &[
                    (&pin.name, Type::TEXT),
                    (&pin.version, Type::TEXT),
                    (&pin.digest.as_str(), Type::TEXT),
                ],
            )?
            .is_some();
        txn.commit()?;
        Ok(in_use)
    }

    /// Read a project's active profile pin, configuration, and hook budgets
    /// from the given read surface.
    pub fn project_profile(
        &mut self,
        project: &str,
        surface: ReadSurface,
    ) -> Result<ProjectProfile> {
        let mut txn = begin_read(&mut self.connection)?;
        let projects = match surface {
            ReadSurface::ApiV1 => "api_v1.projects where project = $1",
            ReadSurface::PrivateTables => "projects where name = $1",
        };
        let row = txn
            .query_typed_opt(
                &format!("select {PROFILE_COLUMNS} from {projects}"),
                &[(&project, Type::TEXT)],
            )?
            .ok_or_else(|| StoreError::NotFound(format!("project {project:?}")))?;
        let profile = profile_from_row(&row, 0)?;
        txn.commit()?;
        Ok(profile)
    }

    /// Activate a profile on a project, as exposed by `molds profile
    /// activate`: under the project lock, run `audit` (which returns `None`
    /// when the profile declares no audit command), replace the type
    /// vocabulary for a custom profile, store the pin, configuration, and
    /// hook budgets, and append the profile-activated event. The default
    /// profile passes no types.
    #[allow(clippy::too_many_arguments)]
    pub fn profile_activate<F>(
        &mut self,
        project: &str,
        candidate: ProfilePin,
        config: Value,
        hook_budgets: ProfileHookBudgets,
        types: &[TypeDefinition],
        renames: Option<&ProfileRenames>,
        idempotency_key: Option<&IdempotencyKey>,
        // How long `audit` may run. The transaction sits idle meanwhile, so
        // its write idle timeout is extended by exactly this much.
        audit_budget: Duration,
        // Receives the renames the activation applied before it.
        audit: F,
    ) -> Result<ProfileActivateResult>
    where
        F: FnOnce(Option<&ProfileRenames>) -> Result<Option<ProfileAuditResult>>,
    {
        validate_profile_pin(&candidate).map_err(StoreError::Invalid)?;
        if !config.is_object() {
            return Err(StoreError::Invalid(
                "profile configuration must be an object".to_string(),
            ));
        }
        validate_timeout(
            hook_budgets.pre_write_budget_seconds,
            "pre-write phase budget",
        )
        .map_err(StoreError::Invalid)?;
        validate_timeout(
            hook_budgets.post_write_budget_seconds,
            "post-write phase budget",
        )
        .map_err(StoreError::Invalid)?;
        for timeout in hook_budgets.hook_timeouts.values() {
            validate_timeout(*timeout, "hook timeout").map_err(StoreError::Invalid)?;
        }
        let is_default = candidate == default_profile_pin();
        if !is_default {
            validate_types(types).map_err(|error| {
                StoreError::Invalid(format!("custom profile vocabulary: {error}"))
            })?;
        } else if !types.is_empty()
            || renames.is_some()
            || config != json!({})
            || hook_budgets != ProfileHookBudgets::default()
        {
            return Err(StoreError::Invalid(
                "default activation preserves vocabulary and accepts no types, renames, configuration, or budget overrides"
                    .to_string(),
            ));
        }

        let actor = self.actor.clone();
        let config_hash = profile_config_hash(&config);
        let budgets_json =
            serde_json::to_value(&hook_budgets).expect("profile hook budgets serialize");
        let mut txn = begin_gated_write(&mut self.connection)?;
        let row = txn
            .query_typed_opt(
                "select id from projects where name = $1",
                &[(&project, Type::TEXT)],
            )?
            .ok_or_else(|| StoreError::NotFound(format!("project {project:?}")))?;
        let mut ctx = ProjectCtx::lock(&mut txn, row.get(0), project)?;

        let locked_row = txn.query_one(
            &format!("select {PROFILE_COLUMNS} from projects where id = $1"),
            &[&ctx.project_id],
        )?;
        let previous = profile_from_row(&locked_row, 0)?;
        let mut request = json!({
            "candidate": candidate,
            "config": config,
            "hook_budgets": hook_budgets,
            "types": types,
        });
        // Only a candidate with renames adds them, so a receipt stored before
        // renames existed still replays.
        if let Some(renames) = renames {
            request["renames"] = json!(renames);
        }
        let fingerprint = idempotency_fingerprint("profile_activate", &request);
        if let Some(result) = idempotency_replay(&mut txn, &ctx, idempotency_key, &fingerprint)? {
            txn.commit()?;
            return Ok(result);
        }
        ctx.refuse_archived()?;

        let unchanged = previous.pin == candidate
            && previous.config == config
            && previous.hook_budgets == hook_budgets;
        if unchanged {
            let result = ProfileActivateResult {
                project: project.to_string(),
                previous: previous.pin.clone(),
                active: candidate,
                config_hash,
                changed: false,
                audited: false,
                reused: false,
            };
            idempotency_store(&mut txn, &ctx, idempotency_key, &fingerprint, &result)?;
            txn.commit()?;
            return Ok(result);
        }

        let mut audited = false;
        let renames = renames.filter(|renames| renames.apply_to(&previous.pin, &candidate));
        let mut renamed = None;
        if !is_default {
            // The molds are judged by their current names against the
            // candidate's vocabulary under the names its renames move from,
            // as `profile audit` judges them, so a refused candidate fails
            // before any mold moves to a name it does not declare.
            let preimage = renames.map(|renames| renames.preimage(types));
            let checked = preimage.as_deref().unwrap_or(types);
            // Deleted molds count too: they keep their type and last state.
            let (declared_types, declared_states) = declared_pairs(checked);
            let invalid_molds: i64 = txn
                .query_one(
                    "select count(*) from molds
                     where project_id = $1
                       and not exists(select 1
                                        from unnest($2::text[], $3::text[]) as declared(type, state)
                                       where declared.type = molds.type
                                         and declared.state = molds.state)",
                    &[&ctx.project_id, &declared_types, &declared_states],
                )?
                .get(0);
            let (restricted, rule_types, rule_edge_types, rule_targets) =
                declared_edge_rules(checked);
            let invalid_edges: i64 = txn
                .query_one(
                    "select count(*) from edges edge
                       join molds source
                         on source.project_id = edge.project_id and source.seq = edge.from_seq
                       join molds target
                         on target.project_id = edge.project_id and target.seq = edge.to_seq
                      where edge.project_id = $1
                        and source.type = any($2)
                        and not exists(select 1
                                         from unnest($3::text[], $4::text[], $5::text[])
                                              as rule(type, edge_type, target_type)
                                        where rule.type = source.type
                                          and rule.edge_type = edge.edge_type
                                          and rule.target_type = target.type)",
                    &[
                        &ctx.project_id,
                        &restricted,
                        &rule_types,
                        &rule_edge_types,
                        &rule_targets,
                    ],
                )?
                .get(0);
            if invalid_molds + invalid_edges != 0 {
                return Err(StoreError::ProfileAuditFailed {
                    violations: (invalid_molds + invalid_edges) as usize,
                });
            }
            if let Some(renames) = renames {
                renamed = Some(apply_profile_renames(
                    &mut txn, &ctx, &actor, types, renames,
                )?);
            }
            // The transaction idles while the auditor runs.
            extend_write_idle_timeout(&mut txn, audit_budget)?;
            let audit_result = audit(renames)?;
            extend_write_idle_timeout(&mut txn, Duration::ZERO)?;
            if let Some(audit_result) = audit_result {
                if !audit_result.compliant() {
                    return Err(StoreError::ProfileAuditFailed {
                        violations: audit_result.violations().len(),
                    });
                }
                audited = true;
            }
            replace_vocabulary(&mut txn, ctx.project_id, types)?;
        }

        txn.execute(
            "update projects
             set profile_name = $2, profile_version = $3, profile_digest = $4,
                 profile_config = $5, profile_hook_budgets = $6,
                 profile_activated_at = clock_timestamp(), profile_activated_by = $7
             where id = $1",
            &[
                &ctx.project_id,
                &candidate.name,
                &candidate.version,
                &candidate.digest.as_str(),
                &config,
                &budgets_json,
                &actor,
            ],
        )?;
        let mut payload = json!({
            "old_profile": previous.pin,
            "new_profile": candidate,
            "config_hash": config_hash,
            "hook_budgets": hook_budgets,
        });
        if let Some(renames) = renames {
            payload["renames"] = json!(renames);
        }
        append_event(
            &mut txn,
            &mut ctx,
            PROFILE_ACTIVATED_EVENT,
            None,
            &payload,
            &actor,
        )?;
        // The mold events follow the activation that explains them.
        if let Some(renamed) = &renamed {
            append_state_events(&mut txn, &mut ctx, &actor, renamed)?;
        }
        let result = ProfileActivateResult {
            project: project.to_string(),
            previous: previous.pin,
            active: candidate,
            config_hash,
            changed: true,
            audited,
            reused: false,
        };
        idempotency_store(&mut txn, &ctx, idempotency_key, &fingerprint, &result)?;
        txn.commit()?;
        Ok(result)
    }
}

/// The deleted molds of project `$1` with the type and state of their last
/// tombstone, which a rename may have written after the one `delete` wrote.
const DELETED_MOLDS: &str = "select id, mold_seq, type, state from api_v1.documents tombstone
     where project = $1 and deleted
       and not exists(select 1 from api_v1.documents later
                       where later.project_id = tombstone.project_id
                         and later.mold_seq = tombstone.mold_seq
                         and later.revision > tombstone.revision)";

/// Apply a candidate profile's `renames` to every mold, deleted ones
/// included, once the core checks passed and before the auditor runs. The
/// candidate's types and states are added first, so the molds can move to
/// them; replacing the vocabulary later removes the names they left.
fn apply_profile_renames(
    txn: &mut postgres::Transaction<'_>,
    ctx: &ProjectCtx,
    actor: &str,
    types: &[TypeDefinition],
    renames: &ProfileRenames,
) -> Result<RenamedMolds> {
    for definition in types {
        txn.execute(
            "insert into types (project_id, name) values ($1, $2) on conflict do nothing",
            &[&ctx.project_id, &definition.name],
        )?;
        for state in &definition.states {
            txn.execute(
                "insert into states (project_id, type, name) values ($1, $2, $3)
                 on conflict do nothing",
                &[&ctx.project_id, &definition.name, &state.name],
            )?;
        }
    }
    let pairs = txn
        .query(
            "select distinct type, state from molds where project_id = $1",
            &[&ctx.project_id],
        )?
        .iter()
        .map(|row| (row.get::<_, String>(0), row.get::<_, String>(1)))
        .collect::<Vec<_>>();
    let mold_renames = pairs
        .iter()
        .filter_map(|(mold_type, state)| {
            let (to_type, to_state) = renames.rename(mold_type, state);
            ((to_type, to_state) != (mold_type.as_str(), state.as_str())).then_some(MoldRename {
                from_type: mold_type,
                from_state: state,
                to_type,
                to_state,
            })
        })
        .collect::<Vec<_>>();
    rename_molds(txn, ctx, actor, &mold_renames)
}

/// Every declared `(type, state)` pair, as two parallel arrays.
fn declared_pairs(types: &[TypeDefinition]) -> (Vec<&str>, Vec<&str>) {
    types
        .iter()
        .flat_map(|definition| {
            definition
                .states
                .iter()
                .map(|state| (definition.name.as_str(), state.name.as_str()))
        })
        .unzip()
}

/// The declared restricted type names, and every declared edge rule as
/// three parallel arrays: its type, edge type, and target type.
fn declared_edge_rules(types: &[TypeDefinition]) -> (Vec<&str>, Vec<&str>, Vec<&str>, Vec<&str>) {
    let restricted = types
        .iter()
        .filter(|definition| definition.transition_mode == TransitionMode::Restricted)
        .map(|definition| definition.name.as_str())
        .collect();
    let (mut rule_types, mut rule_edge_types, mut rule_targets) =
        (Vec::new(), Vec::new(), Vec::new());
    for definition in types {
        for rule in &definition.edge_rules {
            rule_types.push(definition.name.as_str());
            rule_edge_types.push(rule.edge_type.as_str());
            rule_targets.push(rule.target_type.as_str());
        }
    }
    (restricted, rule_types, rule_edge_types, rule_targets)
}

/// Replace a project's whole type vocabulary with `types`. Every mold is
/// already of a declared type and in one of its declared states.
fn replace_vocabulary(
    txn: &mut postgres::Transaction<'_>,
    project_id: i32,
    types: &[TypeDefinition],
) -> Result<()> {
    for table in ["edge_rules", "transitions"] {
        txn.execute(
            &format!("delete from {table} where project_id = $1"),
            &[&project_id],
        )?;
    }
    txn.execute(
        "update types set is_default = false where project_id = $1",
        &[&project_id],
    )?;
    txn.execute(
        "update states set is_default = false where project_id = $1",
        &[&project_id],
    )?;
    for definition in types {
        txn.execute(
            "insert into types (project_id, name, transition_mode) values ($1, $2, $3)
             on conflict (project_id, name)
             do update set transition_mode = excluded.transition_mode",
            &[
                &project_id,
                &definition.name,
                &definition.transition_mode.as_str(),
            ],
        )?;
        // Defaults are cleared above and set last, so the default state is
        // always initial: the upsert may unmark a former default.
        for state in &definition.states {
            txn.execute(
                "insert into states (project_id, type, name, is_initial)
                 values ($1, $2, $3, $4)
                 on conflict (project_id, type, name)
                 do update set is_initial = excluded.is_initial",
                &[
                    &project_id,
                    &definition.name,
                    &state.name,
                    &state.is_initial,
                ],
            )?;
        }
        let default = definition
            .states
            .iter()
            .find(|state| state.is_default)
            .expect("a validated type has one default state");
        txn.execute(
            "update states set is_default = true
              where project_id = $1 and type = $2 and name = $3",
            &[&project_id, &definition.name, &default.name],
        )?;
        for transition in &definition.transitions {
            txn.execute(
                "insert into transitions (project_id, type, from_state, to_state)
                 values ($1, $2, $3, $4)",
                &[
                    &project_id,
                    &definition.name,
                    &transition.from,
                    &transition.to,
                ],
            )?;
        }
    }
    // Every declared type exists by now, so a rule may target any of them.
    for definition in types {
        for rule in &definition.edge_rules {
            txn.execute(
                "insert into edge_rules (project_id, type, edge_type, target_type)
                 values ($1, $2, $3, $4)",
                &[
                    &project_id,
                    &definition.name,
                    &rule.edge_type,
                    &rule.target_type,
                ],
            )?;
        }
    }
    let default = types
        .iter()
        .find(|definition| definition.is_default)
        .expect("a validated vocabulary has one default type");
    txn.execute(
        "update types set is_default = true where project_id = $1 and name = $2",
        &[&project_id, &default.name],
    )?;
    let (declared_types, declared_states) = declared_pairs(types);
    txn.execute(
        "delete from states
          where project_id = $1
            and not exists(select 1 from unnest($2::text[], $3::text[]) as declared(type, state)
                            where declared.type = states.type and declared.state = states.name)",
        &[&project_id, &declared_types, &declared_states],
    )?;
    let type_names = types
        .iter()
        .map(|definition| definition.name.as_str())
        .collect::<Vec<_>>();
    txn.execute(
        "delete from types where project_id = $1 and not (name = any($2))",
        &[&project_id, &type_names],
    )?;
    Ok(())
}
