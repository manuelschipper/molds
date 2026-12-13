//! State existence and transition-policy validation for document
//! writes. Every check is against the mold's own type and its transition
//! mode.

use crate::error::{Result, StoreError};
use crate::store::transaction::ProjectCtx;
use postgres::Transaction;
use postgres::types::Type;

pub(super) fn validate_state_exists(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    mold_type: &str,
    state: &str,
) -> Result<()> {
    let exists: bool = txn
        .query_typed_one(
            "select exists(select 1 from states where project_id = $1 and type = $2 and name = $3)",
            &[
                (&ctx.project_id, Type::INT4),
                (&mold_type, Type::TEXT),
                (&state, Type::TEXT),
            ],
        )?
        .get(0);
    if !exists {
        return Err(StoreError::Invalid(format!(
            "state {state:?} does not exist in type {mold_type:?} of project {:?}",
            ctx.project
        )));
    }
    Ok(())
}

pub(super) fn validate_state_transition_rules(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    mold_type: &str,
    from: &str,
    to: &str,
) -> Result<()> {
    // An open type allows every transition, whatever rules it stores.
    let allowed: bool = txn
        .query_typed_one(
            "select mold_type.transition_mode = 'open'
                 or exists(select 1 from transitions
                            where project_id = $1 and type = $2
                              and from_state = $3 and to_state = $4)
             from types mold_type where mold_type.project_id = $1 and mold_type.name = $2",
            &[
                (&ctx.project_id, Type::INT4),
                (&mold_type, Type::TEXT),
                (&from, Type::TEXT),
                (&to, Type::TEXT),
            ],
        )?
        .get(0);
    if !allowed {
        return Err(StoreError::TransitionDenied {
            from: from.to_string(),
            to: to.to_string(),
        });
    }
    Ok(())
}

/// Refuse creating a mold in a state that is not initial while its type is
/// restricted.
pub(super) fn validate_initial_state(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    mold_type: &str,
    state: &str,
) -> Result<()> {
    let allowed: bool = txn
        .query_typed_one(
            "select mold_type.transition_mode = 'open'
                 or exists(select 1 from states
                            where project_id = $1 and type = $2 and name = $3 and is_initial)
             from types mold_type where mold_type.project_id = $1 and mold_type.name = $2",
            &[
                (&ctx.project_id, Type::INT4),
                (&mold_type, Type::TEXT),
                (&state, Type::TEXT),
            ],
        )?
        .get(0);
    if !allowed {
        return Err(StoreError::InitialStateDenied {
            state: state.to_string(),
        });
    }
    Ok(())
}

pub(super) fn validate_state_transition(
    txn: &mut Transaction<'_>,
    ctx: &ProjectCtx,
    mold_type: &str,
    from: &str,
    to: &str,
) -> Result<()> {
    validate_state_exists(txn, ctx, mold_type, to)?;
    validate_state_transition_rules(txn, ctx, mold_type, from, to)
}
