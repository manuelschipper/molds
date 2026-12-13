use crate::doc::validate_line;
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A lease note is the holder's free-form description of itself, stored with
/// the lease beside its actor label (`holder`) on one trimmed line: what is
/// working, where, and how to reach it. Claim sets it; beat and release keep
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseNote(String);

impl LeaseNote {
    /// The most bytes a lease note may hold.
    pub const MAX_BYTES: usize = 1024;

    /// Parses the lease-note grammar.
    pub fn parse(value: &str) -> Result<LeaseNote, LeaseNoteError> {
        if validate_line("lease note", value, Self::MAX_BYTES).is_err() {
            return Err(LeaseNoteError);
        }
        Ok(LeaseNote(value.to_string()))
    }

    /// Returns the canonical lease note.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LeaseNote {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for LeaseNote {
    type Err = LeaseNoteError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        LeaseNote::parse(value)
    }
}

/// The error returned for a lease note outside the trimmed line rule. It
/// does not echo the note, which may be long.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "lease note must be a single trimmed line (max 1024 bytes) without control, invisible, or comment-marker characters"
)]
pub struct LeaseNoteError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_note_accepts_one_trimmed_line_up_to_its_bound() {
        for value in [
            "builder pid 4242 on host-a".to_string(),
            "x".repeat(LeaseNote::MAX_BYTES),
        ] {
            assert_eq!(value.parse::<LeaseNote>().unwrap().as_str(), value);
        }
        for value in [
            String::new(),
            " pid 1".to_string(),
            "pid 1\nhost".to_string(),
            "x".repeat(LeaseNote::MAX_BYTES + 1),
        ] {
            assert!(LeaseNote::parse(&value).is_err(), "{value:?}");
        }
    }
}
