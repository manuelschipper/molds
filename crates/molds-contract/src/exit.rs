//! Stable, distinct exit codes. Caller-input failures exit [`Exit::Invalid`];
//! failures of the environment molds runs in exit [`Exit::Environment`]. Numbers and slugs are wire contract: frozen once shipped.

/// Process exit codes and their stable wire slugs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Ok,
    /// The environment failed: database, connection, schema-state,
    /// hook-execution, and TLS failures. Slug `environment`.
    Environment,
    /// The caller's input is malformed or violates a rule, including CLI
    /// usage errors. Permanent: the same request cannot succeed.
    Invalid,
    /// Hook veto, or transition-rule or edge-rule denial. Permanent:
    /// retrying the same request cannot succeed.
    PolicyVeto,
    /// Pre-write phase budget exhausted. Transient: the write
    /// failed closed and may be retried.
    BudgetExceeded,
    /// Conflict family: the caller's base revision did not match the
    /// current revision.
    CasConflict,
    /// Conflict family: someone else holds the lease.
    LeaseHeld,
    /// Conflict family: the caller's own lease assertion failed.
    LeaseStale,
    /// Conflict family: same idempotency key, materially different
    /// request.
    KeyMismatch,
    /// The supplied event cursor no longer belongs to the current stream
    /// epoch. The consumer must rebuild from the returned start cursor.
    ResetRequired,
    NotFound,
    /// The selected project pins profile code/configuration that this caller
    /// did not supply exactly, so reads remain available but writes fail.
    ProfileUnavailable,
    /// The first matching rich-mold projection cannot fit in one bounded page.
    ProjectionTooLarge,
    /// The project is archived: reads work, but every write is refused until
    /// `projects unarchive`. Permanent: retrying the same request cannot succeed.
    ProjectArchived,
}

impl Exit {
    /// Every exit, in exit code order. `molds schema --json` publishes this
    /// list as `exit_codes`.
    pub const ALL: [Exit; 14] = [
        Exit::Ok,
        Exit::Environment,
        Exit::Invalid,
        Exit::PolicyVeto,
        Exit::BudgetExceeded,
        Exit::CasConflict,
        Exit::LeaseHeld,
        Exit::LeaseStale,
        Exit::KeyMismatch,
        Exit::ResetRequired,
        Exit::NotFound,
        Exit::ProfileUnavailable,
        Exit::ProjectionTooLarge,
        Exit::ProjectArchived,
    ];

    pub const fn code(self) -> i32 {
        match self {
            Exit::Ok => 0,
            Exit::Environment => 1,
            Exit::Invalid => 2,
            Exit::PolicyVeto => 10,
            Exit::BudgetExceeded => 11,
            Exit::CasConflict => 20,
            Exit::LeaseHeld => 21,
            Exit::LeaseStale => 22,
            Exit::KeyMismatch => 23,
            Exit::ResetRequired => 24,
            Exit::NotFound => 30,
            Exit::ProfileUnavailable => 31,
            Exit::ProjectionTooLarge => 32,
            Exit::ProjectArchived => 33,
        }
    }

    /// The stable slug used in JSON error payloads and docs.
    pub const fn slug(self) -> &'static str {
        match self {
            Exit::Ok => "ok",
            Exit::Environment => "environment",
            Exit::Invalid => "invalid",
            Exit::PolicyVeto => "policy_veto",
            Exit::BudgetExceeded => "budget_exceeded",
            Exit::CasConflict => "cas_conflict",
            Exit::LeaseHeld => "lease_held",
            Exit::LeaseStale => "lease_stale",
            Exit::KeyMismatch => "key_mismatch",
            Exit::ResetRequired => "reset_required",
            Exit::NotFound => "not_found",
            Exit::ProfileUnavailable => "profile_unavailable",
            Exit::ProjectionTooLarge => "projection_too_large",
            Exit::ProjectArchived => "project_archived",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_distinct() {
        let all = Exit::ALL;
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a.code(), b.code());
                assert_ne!(a.slug(), b.slug());
            }
        }
    }
}
