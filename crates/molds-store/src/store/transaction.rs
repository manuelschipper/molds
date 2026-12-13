//! Transaction entry points, advisory-lock ordering, and the list of write
//! paths.
//!
//! Every write opens through [`begin_gated_write`] (write refusal inside a
//! pre-write hook, the schema gate). What a write
//! path does after that differs, and each deliberate skip is written
//! `Unsupported: <step>` so one search finds them all.
//!
//! An archived project refuses every write except `lease release` with
//! `ProjectArchived`, checked under the project lock
//! ([`ProjectCtx::refuse_archived`]) and after the path's idempotency replay,
//! so a key stored before the archive still returns its result. Such a write
//! runs no profile code, so [`begin_write!`] neither resolves nor verifies the
//! profile of an archived project, whose package may be gone.
//!
//! Every write path follows a strict total lock order to prevent deadlocks
//! under concurrent mold-scoped writes:
//!
//! 1. `PROJECT_LOCK_CLASS` (`Shared` for existing-mold writes, leases, and
//!    `api_v1.emit`; `Exclusive` for `create`, project-scoped pre-write hooks,
//!    vocabulary changes, project archive/unarchive, and profile activation).
//!    A `Shared` lock is never upgraded to `Exclusive`.
//! 2. `IDEMPOTENCY_LOCK_CLASS` (per-key advisory lock under `Shared` mode).
//! 3. `molds` row locks (`FOR UPDATE`, pre-locked in ascending `seq` order;
//!    `create` holds `Exclusive`, so the set of existing molds cannot grow
//!    during a `Shared` write).
//! 4. `blocks` inserts (in ascending hash order so concurrent writers
//!    never AB-BA deadlock on `ON CONFLICT DO NOTHING`) and `leases` row locks
//!    (`assert_lease` #2 `FOR UPDATE`, `lease_claim`, `lease_claim_next`,
//!    `lease_release`, `lease_beat`, `end_leases`).
//! 5. `EVENT_LOCK_CLASS` (exclusive late commit latch, acquired right before
//!    commit, stamping an authoritative monotonic `changed_at` under `Shared`).
//! 6. `projects(id)` row lock (`UPDATE projects SET next_mold_seq /
//!    next_event_seq / last_change_at`).
//!
//! - Document verbs and `batch` (`Store::write`, the document write kernel
//!   in `store/write.rs`): [`begin_write_mode!`] (`Shared` unless the write
//!   creates a mold or a matching pre-write hook declares `scope = "project"`);
//!   per-key idempotency lock + kernel idempotency replay; archive refusal;
//!   ascending `seq` `FOR UPDATE` pre-lock; pre-write and post-write hooks;
//!   sorted early block flush + `FOR UPDATE` lease check; late
//!   `EVENT_LOCK_CLASS` latch, then the locked lease deadline rechecked
//!   before commit.
//! - `states *` and `types *` (`vocabulary_write`): [`begin_write!`]
//!   (`Exclusive`); its own replay, archive refusal, hook, event, and receipt
//!   sequence; refused unless the default profile is active. `states rename`
//!   and `types rename` move molds with `rename_molds`
//!   (`store/mold_renames.rs`), which writes revisions and `core.state` events
//!   outside the document write kernel. Unsupported: per-mold hook operations
//!   (hooks see the one vocabulary operation). Unsupported: base revision and
//!   lease guards.
//! - `lease claim` (`lease_claim`) and `lease claim-next` (`lease_claim_next`):
//!   [`begin_write_shared!`]; per-key idempotency lock + replay; archive
//!   refusal; `molds` `FOR UPDATE` (or `FOR UPDATE SKIP LOCKED`); `leases`
//!   upsert; late `EVENT_LOCK_CLASS` latch, then the lease TTL restarted
//!   from the database clock. Unsupported: hooks.
//! - `lease release` (`lease_release`): [`begin_gated_write_resolving!`],
//!   then [`ProjectCtx::lock_shared`] and, unless archived,
//!   [`verify_profile_runtime`]; per-key idempotency lock + replay; `leases`
//!   delete; late `EVENT_LOCK_CLASS` latch. Unsupported: hooks.
//!   Unsupported: archive refusal (archive leaves no live lease, so a
//!   release there replays or fails `lease_stale`).
//! - `lease beat` (`lease_beat`): [`begin_gated_write_resolving!`], then the
//!   lease row lock, archive refusal, and [`verify_profile_runtime`] as a
//!   plain read. Unsupported: project lock. Unsupported: hooks.
//!   Unsupported: idempotency replay.
//! - Project registration (`project_register`): [`ProjectCtx::lock`]
//!   (`Exclusive`); the unique index on the project name stands in for replay;
//!   an archived name is refused. Unsupported: profile verification.
//!   Unsupported: hooks.
//! - `projects archive` and `unarchive` (`project_archive_set`):
//!   [`ProjectCtx::lock`] (`Exclusive`); its own replay. Unsupported: profile
//!   verification (it runs no profile code). Unsupported: hooks.
//! - `profile activate` (`profile_activate`): [`ProjectCtx::lock`]
//!   (`Exclusive`); its own replay; archive refusal; applies the candidate's
//!   renames with `rename_molds`; runs the profile auditor.
//!   Unsupported: profile verification (it replaces the profile).
//!   Unsupported: hooks.
//! - `events emit` (`events_emit`): `api_v1.emit` takes the `Shared` project
//!   lock, per-key `IDEMPOTENCY_LOCK_CLASS`, replays emit keys, refuses an
//!   archived project, and takes `EVENT_LOCK_CLASS` in SQL.
//!   Unsupported: profile verification. Unsupported: hooks.
//! - Post-write hook failure event (`record_hook_failure`):
//!   [`ProjectCtx::lock_shared`] + `EVENT_LOCK_CLASS`; archive refusal, so a
//!   project archived while the hook ran records no failure event.
//!   Unsupported: profile verification. Unsupported: hooks. Unsupported:
//!   idempotency replay.

use crate::connection::canonical_local_settings;
use crate::error::{Result, StoreError};
use crate::hooks::ensure_write_allowed;
use crate::profile_runtime::ProfileRuntime;
use crate::schema::{
    EVENT_LOCK_CLASS, IDEMPOTENCY_LOCK_CLASS, LOCK_WAIT_TIMEOUT_MS, PROJECT_LOCK_CLASS, enter_gate,
};
use crate::store::WriteProfile;
use crate::store::profiles::{PROFILE_COLUMNS, profile_from_row};
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::results::ProjectProfile;
use postgres::error::SqlState;
use postgres::types::Type;
use postgres::{Client, Row, Transaction};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime};

/// Whether a write holds the per-project advisory lock in shared mode
/// (concurrent with other mold-scoped writes and `api_v1.emit`) or exclusive
/// mode (project-wide hooks, vocabulary administration, archive, profile
/// activation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProjectLockMode {
    Shared,
    Exclusive,
}

/// One write's hold on its project: the project lock, the write's change
/// time, and whether the late commit latch (`EVENT_LOCK_CLASS`) is held.
pub(super) struct ProjectCtx {
    pub(super) project_id: i32,
    pub(super) project: String,
    /// The one time this write stamps on every row it changes: mold,
    /// snapshot, edge, and event. Under a shared project lock, this begins as
    /// a provisional `clock_timestamp()` reading for pre-write hooks and is
    /// refreshed authoritatively from `greatest(clock_timestamp(),
    /// last_change_at)` when [`ProjectCtx::acquire_event_latch`] runs right
    /// before commit, so committed timestamps never decrease in event order.
    pub(super) changed_at: SystemTime,
    /// Whether the project is archived, read under the project lock.
    pub(super) archived: bool,
    pub(super) lock_mode: ProjectLockMode,
    pub(super) event_latch_held: bool,
}

impl ProjectCtx {
    /// Take the exclusive project lock, see [`lock_project`], and return the
    /// context of the write that follows.
    pub(super) fn lock(
        txn: &mut Transaction<'_>,
        project_id: i32,
        project: &str,
    ) -> Result<ProjectCtx> {
        Self::lock_with_mode(txn, project_id, project, ProjectLockMode::Exclusive)
    }

    /// Take the shared project lock so mold-scoped writes run concurrently
    /// while still draining behind exclusive project-wide operations.
    pub(super) fn lock_shared(
        txn: &mut Transaction<'_>,
        project_id: i32,
        project: &str,
    ) -> Result<ProjectCtx> {
        Self::lock_with_mode(txn, project_id, project, ProjectLockMode::Shared)
    }

    pub(super) fn lock_with_mode(
        txn: &mut Transaction<'_>,
        project_id: i32,
        project: &str,
        lock_mode: ProjectLockMode,
    ) -> Result<ProjectCtx> {
        let (changed_at, archived) = lock_project(txn, project_id, lock_mode)?;
        Ok(ProjectCtx {
            project_id,
            project: project.to_string(),
            changed_at,
            archived,
            lock_mode,
            event_latch_held: false,
        })
    }

    /// Serialize concurrent retries of `key` under a shared project lock
    /// without blocking writes using any other key.
    pub(super) fn lock_idempotency_key(
        &self,
        txn: &mut Transaction<'_>,
        key: Option<&IdempotencyKey>,
    ) -> Result<()> {
        if self.lock_mode != ProjectLockMode::Shared {
            return Ok(());
        }
        let Some(key) = key else {
            return Ok(());
        };
        let hash = idempotency_lock_hash(self.project_id, key.as_str());
        txn.query_typed(
            "select pg_catalog.pg_advisory_xact_lock($1, $2)",
            &[(&IDEMPOTENCY_LOCK_CLASS, Type::INT4), (&hash, Type::INT4)],
        )
        .map_err(|error| lock_wait_expired(error, StoreError::WriteLockBusy))?;
        Ok(())
    }

    /// Acquire the late per-project commit latch (`EVENT_LOCK_CLASS`) and
    /// refresh `changed_at` to `greatest(clock_timestamp(), last_change_at)`.
    /// Must be acquired strictly after all `molds` and `leases` row locks and
    /// before any `UPDATE projects` or `INSERT INTO events`.
    pub(super) fn acquire_event_latch(&mut self, txn: &mut Transaction<'_>) -> Result<()> {
        if self.event_latch_held {
            return Ok(());
        }
        txn.query_typed(
            "select pg_catalog.pg_advisory_xact_lock($1, $2)",
            &[
                (&EVENT_LOCK_CLASS, Type::INT4),
                (&self.project_id, Type::INT4),
            ],
        )
        .map_err(|error| lock_wait_expired(error, StoreError::WriteLockBusy))?;
        // Under `Exclusive`, `lock_project` already stamped an authoritative
        // monotonic `changed_at` that no concurrent writer can advance, so
        // pre-write hooks and committed rows agree to the microsecond. Under
        // `Shared`, refresh `changed_at` now under the latch so committed
        // timestamps never decrease in event order.
        if self.lock_mode == ProjectLockMode::Shared {
            let row = txn.query_typed_one(
                "select greatest(pg_catalog.clock_timestamp(), last_change_at)
                 from projects where id = $1",
                &[(&self.project_id, Type::INT4)],
            )?;
            self.changed_at = row.get(0);
        }
        self.event_latch_held = true;
        Ok(())
    }

    /// Archive refusal: fail `ProjectArchived` when the project is archived.
    /// A write path calls this after its idempotency replay.
    pub(super) fn refuse_archived(&self) -> Result<()> {
        if self.archived {
            return Err(StoreError::ProjectArchived {
                project: self.project.clone(),
            });
        }
        Ok(())
    }

    /// The mold id `<project>-<seq>` of this project's mold `seq`.
    pub(super) fn mold_id(&self, seq: i64) -> String {
        format!("{}-{seq}", self.project)
    }
}

fn idempotency_lock_hash(project_id: i32, key: &str) -> i32 {
    let mut hasher = Sha256::new();
    hasher.update(project_id.to_be_bytes());
    hasher.update(b"\napp\n");
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    i32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
}

/// How long a write transaction may sit idle before PostgreSQL ends it and
/// frees its locks. This is what releases a writer that froze or vanished
/// while holding the project lock.
const WRITE_IDLE_TIMEOUT_MS: u64 = 30_000;

fn lock_wait_expired(error: postgres::Error, busy: StoreError) -> StoreError {
    if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) {
        busy
    } else {
        error.into()
    }
}

/// What every store transaction sets before the schema gate: the canonical
/// settings, so all private-table SQL in the transaction resolves only
/// through trusted schemas even if a connection URL supplied its own path or
/// ran through a transaction pooler, and a lock timeout, so no lock wait
/// outlasts `LOCK_WAIT_TIMEOUT_MS`.
fn gate_settings() -> String {
    format!(
        "{};
         set local lock_timeout = '{LOCK_WAIT_TIMEOUT_MS}ms'",
        canonical_local_settings()
    )
}

/// Take the per-project write lock (shared or exclusive) and return the
/// initial change time and whether the project is archived.
///
/// Both are read in a statement of their own. A statement sees the rows
/// committed before it began, so one that also waited for the lock would miss
/// what the writer it waited for has just stored.
fn lock_project(
    txn: &mut Transaction<'_>,
    project_id: i32,
    mode: ProjectLockMode,
) -> Result<(SystemTime, bool)> {
    let lock_sql = match mode {
        ProjectLockMode::Shared => "select pg_catalog.pg_advisory_xact_lock_shared($1, $2)",
        ProjectLockMode::Exclusive => "select pg_catalog.pg_advisory_xact_lock($1, $2)",
    };
    txn.query_typed(
        lock_sql,
        &[(&PROJECT_LOCK_CLASS, Type::INT4), (&project_id, Type::INT4)],
    )
    .map_err(|error| lock_wait_expired(error, StoreError::WriteLockBusy))?;
    let row = txn.query_typed_one(
        "select greatest(pg_catalog.clock_timestamp(), last_change_at), archived_at is not null
         from projects where id = $1",
        &[(&project_id, Type::INT4)],
    )?;
    Ok((row.get(0), row.get(1)))
}

/// Open a read transaction through the schema gate. The gate reads only
/// `api_v1`, so read-only callers restricted to the frozen API can use it.
pub(super) fn begin_read(client: &mut Client) -> Result<Transaction<'_>> {
    let mut txn = client.transaction()?;
    enter_gate(
        &mut txn,
        &format!(
            "set transaction isolation level read committed;
             {}",
            gate_settings()
        ),
    )?;
    Ok(txn)
}

/// Open a read-only `REPEATABLE READ` transaction through the schema gate so a
/// multi-statement read observes one consistent snapshot.
pub(super) fn begin_repeatable_read(client: &mut Client) -> Result<Transaction<'_>> {
    let mut txn = client
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()?;
    enter_gate(&mut txn, &gate_settings())?;
    Ok(txn)
}

/// Open a gated write transaction, the preamble of every write: refuse
/// writes from inside a hook, then assert the schema is current. It takes no project lock and verifies no profile;
/// [`begin_write!`] adds both.
pub(super) fn begin_gated_write(client: &mut Client) -> Result<Transaction<'_>> {
    ensure_write_allowed()?;
    let mut txn = client.transaction()?;
    // Read-write and read-committed explicitly: a role's own defaults must not
    // decide them, even across a transaction pooler.
    enter_gate(
        &mut txn,
        &format!(
            "set transaction isolation level read committed, read write;
             {};
             set local idle_in_transaction_session_timeout = '{WRITE_IDLE_TIMEOUT_MS}ms'",
            gate_settings()
        ),
    )?;
    Ok(txn)
}

/// Extend the write idle timeout (`idle_in_transaction_session_timeout`)
/// around a phase in which this write transaction waits on a subprocess
/// limited to `budget`: the ordinary bound plus that budget, so a caller that
/// stops mid-phase still releases its locks. A zero budget restores the
/// ordinary bound.
pub(super) fn extend_write_idle_timeout(txn: &mut Transaction<'_>, budget: Duration) -> Result<()> {
    // PostgreSQL stores the setting as a 32-bit count of milliseconds.
    let milliseconds = budget
        .as_millis()
        .saturating_add(u128::from(WRITE_IDLE_TIMEOUT_MS))
        .min(i32::MAX as u128);
    txn.batch_execute(&format!(
        "set local idle_in_transaction_session_timeout = '{milliseconds}ms'"
    ))?;
    Ok(())
}

/// What [`try_begin_write`] found.
pub(super) enum WriteOpening<'a> {
    /// The write transaction, holding the project lock.
    Open(Transaction<'a>, ProjectCtx),
    /// The project has this profile active and the store has yet to resolve
    /// its runtime. No transaction is open.
    Unresolved(ProjectProfile),
    /// The project was unarchived while waiting for a shared lock and now
    /// requires an exclusive lock. The caller retries without upgrading in place.
    Retry,
}

/// Open a write transaction: schema gate, look up the project and its active
/// profile, take the per-project lock in the mode returned by `lock_mode`
/// (evaluated against the resolved `ProfileRuntime` before locking).
pub(super) fn try_begin_write<'a>(
    client: &'a mut Client,
    project: &str,
    profile: &WriteProfile,
    lock_mode: impl Fn(&ProfileRuntime) -> ProjectLockMode,
) -> Result<WriteOpening<'a>> {
    let mut txn = begin_gated_write(client)?;
    let row = txn
        .query_typed_opt(
            &format!(
                "select id, archived_at is not null, {PROFILE_COLUMNS} from projects where name = $1"
            ),
            &[(&project, Type::TEXT)],
        )?
        .ok_or_else(|| StoreError::NotFound(format!("project {project:?}")))?;
    // An archived project's write is replayed or refused and needs no runtime.
    let archived: bool = row.get(1);
    if !archived && let Some(stored) = profile.unresolved(&row, 2)? {
        txn.rollback()?;
        return Ok(WriteOpening::Unresolved(stored));
    }
    let mode = if archived {
        ProjectLockMode::Shared
    } else {
        lock_mode(&profile.runtime)
    };
    let ctx = ProjectCtx::lock_with_mode(&mut txn, row.get(0), project, mode)?;
    if !ctx.archived {
        if archived {
            // An unarchive committed while this write waited for the lock, so
            // the profile was never resolved.
            let row = txn.query_typed_one(
                &format!("select {PROFILE_COLUMNS} from projects where id = $1"),
                &[(&ctx.project_id, Type::INT4)],
            )?;
            if let Some(stored) = profile.unresolved(&row, 0)? {
                txn.rollback()?;
                return Ok(WriteOpening::Unresolved(stored));
            }
            if lock_mode(&profile.runtime) == ProjectLockMode::Exclusive
                && mode == ProjectLockMode::Shared
            {
                // Never upgrade Shared -> Exclusive in place; re-open cleanly
                // once the unarchived state is visible.
                txn.rollback()?;
                return Ok(WriteOpening::Retry);
            }
        }
        verify_profile_runtime(&mut txn, ctx.project_id, &profile.runtime)?;
    }
    Ok(WriteOpening::Open(txn, ctx))
}

/// Open a write transaction on `$store` for the project `$project` with an
/// exclusive project lock (used by project-wide vocabulary writes).
macro_rules! begin_write {
    ($store:expr, $project:expr) => {
        $crate::store::transaction::begin_write_mode!($store, $project, |_| {
            $crate::store::transaction::ProjectLockMode::Exclusive
        })
    };
}
pub(super) use begin_write;

/// Open a write transaction on `$store` for `$project` with a shared project
/// lock (used by hook-free writes such as leases).
macro_rules! begin_write_shared {
    ($store:expr, $project:expr) => {
        $crate::store::transaction::begin_write_mode!($store, $project, |_| {
            $crate::store::transaction::ProjectLockMode::Shared
        })
    };
}
pub(super) use begin_write_shared;

/// Open a write transaction on `$store` for `$project`, choosing shared vs
/// exclusive project lock mode from the resolved [`ProfileRuntime`].
macro_rules! begin_write_mode {
    ($store:expr, $project:expr, $lock_mode:expr) => {
        loop {
            let opening = $crate::store::transaction::try_begin_write(
                &mut $store.connection,
                $project,
                &$store.profile,
                $lock_mode,
            )?;
            match opening {
                $crate::store::transaction::WriteOpening::Open(txn, ctx) => break (txn, ctx),
                $crate::store::transaction::WriteOpening::Unresolved(stored) => {
                    $store.profile.resolve(stored)?
                }
                $crate::store::transaction::WriteOpening::Retry => {}
            }
        }
    };
}
pub(super) use begin_write_mode;

/// Open a gated write transaction on `$store` for a project the write learns
/// only from the row `$read` returns, as a lease token names its project, and
/// evaluate to the transaction and that row. `$read` runs in the transaction
/// bound to `$txn`, and its row holds whether the project is archived
/// (`archived_at is not null`) at `$profile_offset - 1` and
/// [`PROFILE_COLUMNS`] from `$profile_offset`. As in [`begin_write!`], a
/// profile the store holds no runtime for is resolved with no transaction
/// open, and the write then opens again; an archived project's is not
/// resolved. This takes no project lock and verifies no profile: the caller
/// does both, or says why not.
macro_rules! begin_gated_write_resolving {
    ($store:expr, $profile_offset:expr, |$txn:ident| $read:expr) => {
        loop {
            let mut $txn = $crate::store::transaction::begin_gated_write(&mut $store.connection)?;
            let row = $read;
            if row.get::<_, bool>($profile_offset - 1) {
                break ($txn, row);
            }
            match $store.profile.unresolved(&row, $profile_offset)? {
                None => break ($txn, row),
                Some(stored) => {
                    $txn.rollback()?;
                    $store.profile.resolve(stored)?;
                }
            }
        }
    };
}
pub(super) use begin_gated_write_resolving;

impl WriteProfile {
    /// The profile a project row stores, when this store resolves runtimes
    /// and holds none for it yet. `row` holds [`PROFILE_COLUMNS`] from
    /// `offset`. The caller must end its transaction before it calls
    /// [`WriteProfile::resolve`]; see [`begin_write!`].
    pub(super) fn unresolved(&self, row: &Row, offset: usize) -> Result<Option<ProjectProfile>> {
        if self.resolver.is_some() && stored_profile_differs(row, offset, &self.runtime)? {
            return Ok(Some(profile_from_row(row, offset)?));
        }
        Ok(None)
    }

    /// Have the resolver build the runtime for `stored`. It is asked once: a
    /// project whose profile changes after that fails the write under the
    /// lock, as it does for a store given its runtime up front.
    pub(super) fn resolve(&mut self, stored: ProjectProfile) -> Result<()> {
        let mut resolve = self.resolver.take().expect("only an unresolved profile");
        self.runtime = resolve(stored)?;
        Ok(())
    }
}

/// Whether the profile a project row stores is anything but the one `runtime`
/// was built and verified for. `row` holds [`PROFILE_COLUMNS`] from `offset`.
fn stored_profile_differs(row: &Row, offset: usize, runtime: &ProfileRuntime) -> Result<bool> {
    let name: &str = row.get(offset);
    let version: &str = row.get(offset + 1);
    let digest: &str = row.get(offset + 2);
    let config: serde_json::Value = row.try_get(offset + 3)?;
    let budgets: serde_json::Value = row.try_get(offset + 4)?;
    let supplied_budgets =
        serde_json::to_value(runtime.hook_budgets()).expect("profile hook budgets serialize");
    Ok(
        (name != molds_contract::profiles::DEFAULT_PROFILE_NAME && !runtime.is_verified())
            || name != runtime.pin().name
            || version != runtime.pin().version
            || digest != runtime.pin().digest.as_str()
            || config != *runtime.config()
            || budgets != supplied_budgets,
    )
}

/// Profile verification: fail `ProfileUnavailable` unless the project's stored
/// profile is the one `runtime` was built and verified for.
pub(super) fn verify_profile_runtime(
    txn: &mut Transaction<'_>,
    project_id: i32,
    runtime: &ProfileRuntime,
) -> Result<()> {
    let row = txn.query_typed_one(
        &format!("select {PROFILE_COLUMNS} from projects where id = $1"),
        &[(&project_id, Type::INT4)],
    )?;
    if stored_profile_differs(&row, 0, runtime)? {
        let (name, version, digest): (&str, &str, &str) = (row.get(0), row.get(1), row.get(2));
        return Err(StoreError::ProfileUnavailable {
            expected: format!("{name}@{version} ({digest})"),
            supplied: format!(
                "{}@{} ({})",
                runtime.pin().name,
                runtime.pin().version,
                runtime.pin().digest
            ),
        });
    }
    Ok(())
}
