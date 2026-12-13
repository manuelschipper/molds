use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// An idempotency key is the caller's retry identity for one logical write. It is
/// scoped to the project and stored permanently: the same key replays the original
/// result without re-executing, and reusing it for a different request fails
/// `key_mismatch`. Any nonempty UTF-8 string of at most 1024 bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// The most UTF-8 bytes an idempotency key may hold, kept comfortably below
    /// PostgreSQL's btree index tuple limit for `idempotency_keys_pkey`.
    pub const MAX_BYTES: usize = 1024;

    /// Parses the idempotency-key grammar.
    pub fn parse(value: &str) -> Result<IdempotencyKey, IdempotencyKeyError> {
        if value.is_empty() {
            return Err(IdempotencyKeyError::Empty);
        }
        if value.len() > Self::MAX_BYTES {
            return Err(IdempotencyKeyError::TooLong(value.len()));
        }
        Ok(IdempotencyKey(value.to_string()))
    }

    /// Returns the key as supplied.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for IdempotencyKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for IdempotencyKey {
    type Err = IdempotencyKeyError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        IdempotencyKey::parse(value)
    }
}

/// The error returned for an idempotency key outside its grammar. It does not
/// echo the key, which may be long.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdempotencyKeyError {
    #[error("idempotency key must not be empty")]
    Empty,
    #[error("idempotency key must be at most {max} bytes (got {0})", max = IdempotencyKey::MAX_BYTES)]
    TooLong(usize),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Oversized keys can exceed PostgreSQL's btree index limit on
    /// `idempotency_keys_pkey` and fail as an unretryable `environment` error;
    /// the grammar must reject them as `invalid` up front by UTF-8 byte length.
    #[test]
    fn idempotency_key_enforces_nonempty_byte_bound() {
        for value in [
            "job-1".to_string(),
            "x".repeat(IdempotencyKey::MAX_BYTES),
            "🦀".repeat(IdempotencyKey::MAX_BYTES / 4),
        ] {
            let parsed = value.parse::<IdempotencyKey>().unwrap();
            assert_eq!(parsed.as_str(), value);
        }

        assert_eq!(IdempotencyKey::parse(""), Err(IdempotencyKeyError::Empty));
        let too_long_ascii = "x".repeat(IdempotencyKey::MAX_BYTES + 1);
        assert_eq!(
            IdempotencyKey::parse(&too_long_ascii),
            Err(IdempotencyKeyError::TooLong(IdempotencyKey::MAX_BYTES + 1))
        );
        let too_long_utf8 = "🦀".repeat(IdempotencyKey::MAX_BYTES / 4 + 1);
        assert_eq!(
            IdempotencyKey::parse(&too_long_utf8),
            Err(IdempotencyKeyError::TooLong(IdempotencyKey::MAX_BYTES + 4))
        );
        let oversized = "k".repeat(4096);
        assert_eq!(
            IdempotencyKey::parse(&oversized),
            Err(IdempotencyKeyError::TooLong(4096))
        );
    }
}
