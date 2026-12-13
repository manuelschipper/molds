//! Lease lifecycle, token validation, and write assertions.

use super::Store;
use crate::error::{Result, StoreError};
use crate::store::event_append::append_event;
use crate::store::idempotency::{
    Receipt, idempotency_fingerprint, idempotency_replay, idempotency_store,
};
use crate::store::profiles::PROFILE_COLUMNS;
use crate::store::transaction::{
    ProjectCtx, begin_gated_write_resolving, begin_write_shared, verify_profile_runtime,
};
use molds_contract::events::{LEASE_CLAIM_EVENT, LEASE_RELEASE_EVENT};
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::lease_note::LeaseNote;
use molds_contract::lease_purpose::LeasePurpose;
use molds_contract::mold_id::MoldId;
use molds_contract::results::{
    LeaseBeatResult, LeaseClaimNextResult, LeaseClaimResult, LeaseReleaseResult,
};
use molds_contract::state_name::StateName;
use molds_contract::type_name::TypeName;
use molds_contract::{LeaseTtl, Revision};
use postgres::types::Type;
use serde_json::json;
use std::time::SystemTime;

/// Check that `token` names a live lease on `mold_seq`, judged by the
/// database clock, and return the lease deadline. With `lock_row` the lease
/// row is locked `FOR UPDATE`, so no beat, release, or reclaim changes that
/// deadline before commit. No token asserts nothing and returns `None`.
pub(super) fn assert_lease(
    txn: &mut postgres::Transaction<'_>,
    ctx: &ProjectCtx,
    mold_seq: i64,
    token: Option<&str>,
    lock_row: bool,
) -> Result<Option<SystemTime>> {
    let Some(token) = token else { return Ok(None) };
    validate_lease_token(token)?;
    let sql = if lock_row {
        "select deadline from leases
          where project_id = $1 and mold_seq = $2 and token = $3::text::uuid
            and deadline > pg_catalog.clock_timestamp()
          for update"
    } else {
        "select deadline from leases
          where project_id = $1 and mold_seq = $2 and token = $3::text::uuid
            and deadline > pg_catalog.clock_timestamp()"
    };
    let row = txn
        .query_typed_opt(
            sql,
            &[
                (&ctx.project_id, Type::INT4),
                (&mold_seq, Type::INT8),
                (&token, Type::TEXT),
            ],
        )?
        .ok_or(StoreError::LeaseStale)?;
    Ok(Some(row.get(0)))
}

/// Fail `lease_stale` when a lease deadline that [`assert_lease`] read under
/// its row lock has passed by the database clock. A leased write calls this
/// after the late commit latch, whose wait can outlast the lease.
pub(super) fn assert_lease_deadline_live(
    txn: &mut postgres::Transaction<'_>,
    deadline: SystemTime,
) -> Result<()> {
    let live: bool = txn
        .query_typed_one(
            "select $1 > pg_catalog.clock_timestamp()",
            &[(&deadline, Type::TIMESTAMPTZ)],
        )?
        .get(0);
    if !live {
        return Err(StoreError::LeaseStale);
    }
    Ok(())
}

/// Take the late commit latch, then restart the claimed lease's TTL from the
/// database clock and return its new deadline in UTC. A claim locks its lease
/// row before the latch, and the latch wait can outlast a short TTL, so the
/// deadline it commits, records in its event, and returns counts from after
/// that wait.
fn start_claimed_lease_ttl(
    txn: &mut postgres::Transaction<'_>,
    ctx: &mut ProjectCtx,
    token: &str,
) -> Result<String> {
    ctx.acquire_event_latch(txn)?;
    let row = txn.query_typed_one(
        "update leases
         set claimed_at = clock_timestamp(),
             deadline = clock_timestamp() + make_interval(secs => ttl_seconds::double precision)
         where token = $1::text::uuid
         returning to_char(deadline at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
        &[(&token, Type::TEXT)],
    )?;
    Ok(row.get(0))
}

/// End every lease on the deleted molds `mold_seqs`. Their tokens stay
/// mapped, so beating or releasing one fails `lease_stale` rather than
/// `not_found`.
pub(super) fn end_leases(
    txn: &mut postgres::Transaction<'_>,
    ctx: &ProjectCtx,
    mold_seqs: &[i64],
) -> Result<()> {
    if !mold_seqs.is_empty() {
        txn.query_typed(
            "delete from leases where project_id = $1 and mold_seq = any($2)",
            &[
                (&ctx.project_id, Type::INT4),
                (&mold_seqs, Type::INT8_ARRAY),
            ],
        )?;
    }
    Ok(())
}

pub(super) fn validate_lease_token(token: &str) -> Result<()> {
    let bytes = token.as_bytes();
    let valid = bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        });
    if !valid {
        return Err(StoreError::InvalidLeaseToken);
    }
    Ok(())
}

impl Receipt for LeaseClaimResult {
    const KIND: &'static str = "lease claim";

    fn mark_reused(&mut self) {
        self.reused = true;
    }
}

impl Receipt for LeaseReleaseResult {
    const KIND: &'static str = "lease release";

    fn mark_reused(&mut self) {
        self.reused = true;
    }
}

impl Store {
    /// The project of the lease a token names, live or not; an unknown token
    /// fails as a stale lease.
    pub fn lease_token_project(&mut self, token: &str) -> Result<String> {
        validate_lease_token(token)?;
        let mut txn = crate::store::transaction::begin_read(&mut self.connection)?;
        let project = txn
            .query_typed_opt(
                "select p.name
                 from lease_tokens lt join projects p on p.id = lt.project_id
                 where lt.token = $1::text::uuid",
                &[(&token, Type::TEXT)],
            )?
            .ok_or(StoreError::LeaseStale)?
            .get(0);
        txn.commit()?;
        Ok(project)
    }

    /// Claim a lease, as exposed by `molds lease claim`.
    pub fn lease_claim(
        &mut self,
        id: &MoldId,
        purpose: Option<&str>,
        ttl_seconds: LeaseTtl,
        note: Option<&LeaseNote>,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<LeaseClaimResult> {
        let purpose = purpose.unwrap_or(LeasePurpose::DEFAULT);
        LeasePurpose::parse(purpose)?;
        let note = note.map(LeaseNote::as_str);
        let actor = self.actor.clone();
        let (mut txn, mut ctx) = begin_write_shared!(self, id.project());
        ctx.lock_idempotency_key(&mut txn, idempotency_key)?;
        // The actor is part of a claim, unlike any other keyed write: a
        // replay hands back the token, so a key another worker reuses must
        // not replay as that worker's lease.
        let mut request = json!({
            "mold": id.to_string(),
            "purpose": purpose,
            "ttl_seconds": ttl_seconds,
            "actor": actor,
        });
        // A note joins the request only when given, so a note-less claim
        // keeps the fingerprint it was stored under before notes existed and
        // still replays after `init` upgrades the database.
        if let Some(note) = note {
            request["note"] = json!(note);
        }
        let fingerprint = idempotency_fingerprint("lease_claim", &request);
        if let Some(mut result) =
            idempotency_replay::<LeaseClaimResult>(&mut txn, &ctx, idempotency_key, &fingerprint)?
        {
            // The receipt records the claim, not the lease's fate since: the
            // token it names may have expired or been released.
            result.live = txn
                .query_typed_one(
                    "select exists(select 1 from leases
                      where token = $1::text::uuid and deadline > clock_timestamp())",
                    &[(&result.token, Type::TEXT)],
                )?
                .get(0);
            txn.commit()?;
            return Ok(result);
        }
        ctx.refuse_archived()?;
        let mold = txn
            .query_typed_opt(
                "select revision, deleted from molds where project_id = $1 and seq = $2 for update",
                &[(&ctx.project_id, Type::INT4), (&id.seq(), Type::INT8)],
            )?
            .ok_or_else(|| StoreError::NotFound(id.to_string()))?;
        if mold.get(1) {
            return Err(StoreError::mold_deleted(&id.to_string(), mold.get(0)));
        }
        let claimed_revision = Revision::from_i64(mold.get(0))?;
        let claimed_revision_i64 = claimed_revision.as_i64();
        let row = txn.query_typed_opt(
            "insert into leases
               (project_id, mold_seq, purpose, holder, note, claimed_revision, ttl_seconds,
                deadline)
             values ($1, $2, $3, $4, $5, $6, $7,
                     clock_timestamp() + make_interval(secs => $8))
             on conflict (project_id, mold_seq, purpose) do update
             set token = gen_random_uuid(), holder = excluded.holder, note = excluded.note,
                 claimed_revision = excluded.claimed_revision,
                 ttl_seconds = excluded.ttl_seconds,
                 deadline = clock_timestamp()
                            + make_interval(secs => excluded.ttl_seconds::double precision),
                 claimed_at = clock_timestamp()
             where leases.deadline <= clock_timestamp()
             returning token::text",
            &[
                (&ctx.project_id, Type::INT4),
                (&id.seq(), Type::INT8),
                (&purpose, Type::TEXT),
                (&actor, Type::TEXT),
                (&note, Type::TEXT),
                (&claimed_revision_i64, Type::INT8),
                (&ttl_seconds.as_i32(), Type::INT4),
                (&f64::from(ttl_seconds.as_i32()), Type::FLOAT8),
            ],
        )?;
        let Some(row) = row else {
            let held = txn.query_typed_one(
                "select holder,
                        to_char(deadline at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        note
                 from leases where project_id = $1 and mold_seq = $2 and purpose = $3",
                &[
                    (&ctx.project_id, Type::INT4),
                    (&id.seq(), Type::INT8),
                    (&purpose, Type::TEXT),
                ],
            )?;
            return Err(StoreError::LeaseHeld {
                holder: held.get(0),
                deadline: held.get(1),
                note: held.get(2),
            });
        };
        let token: String = row.get(0);
        txn.query_typed(
            "insert into lease_tokens (token, project_id, mold_seq, purpose)
             values ($1::text::uuid, $2, $3, $4)",
            &[
                (&token, Type::TEXT),
                (&ctx.project_id, Type::INT4),
                (&id.seq(), Type::INT8),
                (&purpose, Type::TEXT),
            ],
        )?;
        let deadline = start_claimed_lease_ttl(&mut txn, &mut ctx, &token)?;
        append_event(
            &mut txn,
            &mut ctx,
            LEASE_CLAIM_EVENT,
            Some(id.seq()),
            &json!({
                "mold": id.to_string(), "purpose": purpose,
                "claimed_revision": claimed_revision,
                "ttl_seconds": ttl_seconds, "deadline": deadline,
            }),
            &actor,
        )?;
        let result = LeaseClaimResult {
            token,
            id: id.to_string(),
            purpose: purpose.to_string(),
            claimed_revision,
            ttl_seconds,
            deadline,
            live: true,
            reused: false,
            note: note.map(str::to_string),
        };
        idempotency_store(&mut txn, &ctx, idempotency_key, &fingerprint, &result)?;
        txn.commit()?;
        Ok(result)
    }

    /// Atomically claim the next available unleased mold matching optional
    /// type and state filters, using `FOR UPDATE SKIP LOCKED`, as exposed by
    /// `molds lease claim-next`.
    #[allow(clippy::too_many_arguments)]
    pub fn lease_claim_next(
        &mut self,
        project: &str,
        purpose: Option<&str>,
        mold_type: Option<&str>,
        state: Option<&str>,
        ttl_seconds: LeaseTtl,
        note: Option<&LeaseNote>,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<LeaseClaimNextResult> {
        let purpose = purpose.unwrap_or(LeasePurpose::DEFAULT);
        LeasePurpose::parse(purpose)?;
        if let Some(mold_type) = mold_type {
            TypeName::parse(mold_type)?;
        }
        if let Some(state) = state {
            StateName::parse(state)?;
        }
        let note = note.map(LeaseNote::as_str);
        let actor = self.actor.clone();
        let (mut txn, mut ctx) = begin_write_shared!(self, project);
        ctx.lock_idempotency_key(&mut txn, idempotency_key)?;
        let mut request = json!({
            "project": project,
            "purpose": purpose,
            "ttl_seconds": ttl_seconds,
            "actor": actor,
        });
        if let Some(mold_type) = mold_type {
            request["type"] = json!(mold_type);
        }
        if let Some(state) = state {
            request["state"] = json!(state);
        }
        if let Some(note) = note {
            request["note"] = json!(note);
        }
        let fingerprint = idempotency_fingerprint("lease_claim_next", &request);
        if let Some(mut result) =
            idempotency_replay::<LeaseClaimResult>(&mut txn, &ctx, idempotency_key, &fingerprint)?
        {
            result.live = txn
                .query_typed_one(
                    "select exists(select 1 from leases
                      where token = $1::text::uuid and deadline > clock_timestamp())",
                    &[(&result.token, Type::TEXT)],
                )?
                .get(0);
            txn.commit()?;
            return Ok(LeaseClaimNextResult {
                claim: Some(result),
            });
        }
        ctx.refuse_archived()?;
        if let Some(mold_type) = mold_type {
            let exists: bool = txn
                .query_typed_one(
                    "select exists(select 1 from types where project_id = $1 and name = $2)",
                    &[(&ctx.project_id, Type::INT4), (&mold_type, Type::TEXT)],
                )?
                .get(0);
            if !exists {
                return Err(StoreError::Invalid(format!(
                    "type {mold_type:?} does not exist in project {project:?}"
                )));
            }
        }
        if let Some(state) = state {
            let exists: bool = txn
                .query_typed_one(
                    "select exists(select 1 from states
                      where project_id = $1
                        and ($2::text is null or type = $2)
                        and name = $3)",
                    &[
                        (&ctx.project_id, Type::INT4),
                        (&mold_type, Type::TEXT),
                        (&state, Type::TEXT),
                    ],
                )?
                .get(0);
            if !exists {
                let scope = match mold_type {
                    Some(mold_type) => format!("type {mold_type:?} of project {project:?}"),
                    None => format!("project {project:?}"),
                };
                return Err(StoreError::Invalid(format!(
                    "state {state:?} does not exist in {scope}"
                )));
            }
        }
        // Retry advancing past any mold whose lease changed between the
        // candidate query's snapshot and `LockRows` (e.g., a concurrent
        // `lease_claim` or `lease_beat` renewing an expiring lease).
        let mut after_seq: i64 = 0;
        let (seq, claimed_revision, row) = loop {
            let candidate = txn.query_typed_opt(
                "select m.seq, m.revision
                   from molds m
                  where m.project_id = $1
                    and not m.deleted
                    and m.seq > $5
                    and ($2::text is null or m.type = $2)
                    and ($3::text is null or m.state = $3)
                    and not exists (
                        select 1 from leases l
                         where l.project_id = m.project_id
                           and l.mold_seq = m.seq
                           and l.purpose = $4
                           and l.deadline > pg_catalog.clock_timestamp()
                    )
                  order by m.seq
                  for update of m skip locked
                  limit 1",
                &[
                    (&ctx.project_id, Type::INT4),
                    (&mold_type, Type::TEXT),
                    (&state, Type::TEXT),
                    (&purpose, Type::TEXT),
                    (&after_seq, Type::INT8),
                ],
            )?;
            let Some(candidate) = candidate else {
                txn.commit()?;
                return Ok(LeaseClaimNextResult { claim: None });
            };
            let seq: i64 = candidate.get(0);
            let claimed_revision = Revision::from_i64(candidate.get(1))?;
            let claimed_revision_i64 = claimed_revision.as_i64();
            let row = txn.query_typed_opt(
                "insert into leases
                   (project_id, mold_seq, purpose, holder, note, claimed_revision, ttl_seconds,
                    deadline)
                 values ($1, $2, $3, $4, $5, $6, $7,
                         clock_timestamp() + make_interval(secs => $8))
                 on conflict (project_id, mold_seq, purpose) do update
                 set token = gen_random_uuid(), holder = excluded.holder, note = excluded.note,
                     claimed_revision = excluded.claimed_revision,
                     ttl_seconds = excluded.ttl_seconds,
                     deadline = clock_timestamp()
                                + make_interval(secs => excluded.ttl_seconds::double precision),
                     claimed_at = clock_timestamp()
                 where leases.deadline <= clock_timestamp()
                 returning token::text",
                &[
                    (&ctx.project_id, Type::INT4),
                    (&seq, Type::INT8),
                    (&purpose, Type::TEXT),
                    (&actor, Type::TEXT),
                    (&note, Type::TEXT),
                    (&claimed_revision_i64, Type::INT8),
                    (&ttl_seconds.as_i32(), Type::INT4),
                    (&f64::from(ttl_seconds.as_i32()), Type::FLOAT8),
                ],
            )?;
            if let Some(row) = row {
                break (seq, claimed_revision, row);
            }
            after_seq = seq;
        };
        let id = ctx.mold_id(seq);
        let token: String = row.get(0);
        txn.query_typed(
            "insert into lease_tokens (token, project_id, mold_seq, purpose)
             values ($1::text::uuid, $2, $3, $4)",
            &[
                (&token, Type::TEXT),
                (&ctx.project_id, Type::INT4),
                (&seq, Type::INT8),
                (&purpose, Type::TEXT),
            ],
        )?;
        let deadline = start_claimed_lease_ttl(&mut txn, &mut ctx, &token)?;
        append_event(
            &mut txn,
            &mut ctx,
            LEASE_CLAIM_EVENT,
            Some(seq),
            &json!({
                "mold": id, "purpose": purpose,
                "claimed_revision": claimed_revision,
                "ttl_seconds": ttl_seconds, "deadline": deadline,
            }),
            &actor,
        )?;
        let result = LeaseClaimResult {
            token,
            id,
            purpose: purpose.to_string(),
            claimed_revision,
            ttl_seconds,
            deadline,
            live: true,
            reused: false,
            note: note.map(str::to_string),
        };
        idempotency_store(&mut txn, &ctx, idempotency_key, &fingerprint, &result)?;
        txn.commit()?;
        Ok(LeaseClaimNextResult {
            claim: Some(result),
        })
    }

    /// Renew a lease, as exposed by `molds lease beat`.
    pub fn lease_beat(&mut self, token: &str) -> Result<LeaseBeatResult> {
        validate_lease_token(token)?;
        // A token names its project, so the profile to resolve is known only
        // from this read.
        let (mut txn, project_id) = loop {
            let (mut txn, mapping) = begin_gated_write_resolving!(self, 3, |txn| txn
                .query_typed_opt(
                    &format!(
                        "select lt.project_id, p.name, p.archived_at is not null,
                                {PROFILE_COLUMNS}
                         from lease_tokens lt join projects p on p.id = lt.project_id
                         where lt.token = $1::text::uuid"
                    ),
                    &[(&token, Type::TEXT)],
                )?
                .ok_or(StoreError::LeaseStale)?);
            let project_id: i32 = mapping.get(0);
            let initially_archived: bool = mapping.get(2);
            // Archive locks every lease row of its project before it looks for a
            // live lease. Take this lease's row lock first, so each statement
            // after it sees an archive that committed while this one waited: a
            // statement judges the rows committed before it began, and the
            // update below would otherwise keep the deadline it judged before
            // waiting.
            txn.query_typed(
                "select from leases where token = $1::text::uuid for update",
                &[(&token, Type::TEXT)],
            )?;
            let project_row = txn.query_typed_one(
                &format!(
                    "select archived_at is not null, {PROFILE_COLUMNS} from projects where id = $1"
                ),
                &[(&project_id, Type::INT4)],
            )?;
            let archived: bool = project_row.get(0);
            if archived {
                return Err(StoreError::ProjectArchived {
                    project: mapping.get(1),
                });
            }
            if initially_archived && let Some(stored) = self.profile.unresolved(&project_row, 1)? {
                // An unarchive committed while this renewal was starting, so
                // the profile was never resolved.
                txn.rollback()?;
                self.profile.resolve(stored)?;
                continue;
            }
            break (txn, project_id);
        };
        // Renewal takes no project lock and no projects row lock: the
        // projects row is a counter row that creates update before their
        // pre-write hook and every event bumps, so locking it would queue
        // renewal behind hooks and invert the lock order of claim and
        // release. Only the leases row lock above fences the renewal against
        // a concurrent reclaim, release, or archive. Runtime verification is therefore
        // a plain read: a renewal that already passed it may commit across a
        // profile activation, and the holder's next renewal then fails.
        verify_profile_runtime(&mut txn, project_id, &self.profile.runtime)?;
        let row = txn.query_typed_opt(
            "update leases
             set deadline = clock_timestamp()
                            + make_interval(secs => ttl_seconds::double precision)
             where token = $1::text::uuid and deadline > clock_timestamp()
             returning ttl_seconds,
                       to_char(deadline at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
            &[(&token, Type::TEXT)],
        )?;
        let Some(row) = row else {
            return Err(StoreError::LeaseStale);
        };
        let ttl_seconds = LeaseTtl::from_i32(row.get(0))?;
        let deadline: String = row.get(1);
        txn.commit()?;
        Ok(LeaseBeatResult {
            token: token.to_string(),
            ttl_seconds,
            deadline,
        })
    }

    /// Release a lease, as exposed by `molds lease release`.
    pub fn lease_release(
        &mut self,
        token: &str,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<LeaseReleaseResult> {
        validate_lease_token(token)?;
        let actor = self.actor.clone();
        // As in `lease_beat`: the profile to resolve is known from this read.
        let (mut txn, mut ctx, mold_seq, purpose) = loop {
            let (mut txn, mapping) = begin_gated_write_resolving!(self, 5, |txn| txn
                .query_typed_opt(
                    &format!(
                        "select lt.project_id, p.name, lt.mold_seq, lt.purpose,
                                p.archived_at is not null, {PROFILE_COLUMNS}
                         from lease_tokens lt join projects p on p.id = lt.project_id
                         where lt.token = $1::text::uuid"
                    ),
                    &[(&token, Type::TEXT)],
                )?
                .ok_or(StoreError::LeaseStale)?);
            let mold_seq: i64 = mapping.get(2);
            let purpose: String = mapping.get(3);
            let initially_archived: bool = mapping.get(4);
            let ctx = ProjectCtx::lock_shared(&mut txn, mapping.get(0), mapping.get(1))?;
            // An archived project's release runs no profile code: it replays or
            // finds no live lease. Its package may be gone.
            if !ctx.archived {
                if initially_archived {
                    // An unarchive committed while this release waited for the
                    // lock, so the profile was never resolved.
                    let row = txn.query_typed_one(
                        &format!("select {PROFILE_COLUMNS} from projects where id = $1"),
                        &[(&ctx.project_id, Type::INT4)],
                    )?;
                    if let Some(stored) = self.profile.unresolved(&row, 0)? {
                        txn.rollback()?;
                        self.profile.resolve(stored)?;
                        continue;
                    }
                }
                verify_profile_runtime(&mut txn, ctx.project_id, &self.profile.runtime)?;
            }
            break (txn, ctx, mold_seq, purpose);
        };
        let fingerprint = idempotency_fingerprint("lease_release", &json!({ "token": token }));
        ctx.lock_idempotency_key(&mut txn, idempotency_key)?;
        if let Some(result) = idempotency_replay(&mut txn, &ctx, idempotency_key, &fingerprint)? {
            txn.commit()?;
            return Ok(result);
        }
        let deleted = txn
            .query_typed_opt(
                "delete from leases
                 where token = $1::text::uuid and deadline > clock_timestamp()
                 returning 1",
                &[(&token, Type::TEXT)],
            )?
            .is_some();
        if !deleted {
            return Err(StoreError::LeaseStale);
        }
        append_event(
            &mut txn,
            &mut ctx,
            LEASE_RELEASE_EVENT,
            Some(mold_seq),
            &json!({ "purpose": purpose }),
            &actor,
        )?;
        let result = LeaseReleaseResult {
            released: true,
            reused: false,
        };
        idempotency_store(&mut txn, &ctx, idempotency_key, &fingerprint, &result)?;
        txn.commit()?;
        Ok(result)
    }
}
