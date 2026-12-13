use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A mold revision is a positive `i64` (`1..=i64::MAX`). PostgreSQL stores
/// the same value as `bigint`; it is not an event-cursor sequence (those may
/// be zero), lease TTL, schema version, or list/event limit. Unsupported:
/// zero, negative, and non-canonical document-header spellings (`+7`, `007`)
/// — document parse owns header spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Revision(i64);

impl Revision {
    /// The first revision assigned to a newly created mold.
    pub const FIRST: Revision = Revision(1);

    /// Creates a mold revision from its SQL or wire integer boundary.
    pub fn from_i64(value: i64) -> Result<Revision, RevisionError> {
        if value <= 0 {
            return Err(RevisionError);
        }
        Ok(Revision(value))
    }

    /// Returns the integer used at SQL, `json!`, and `Value::from` boundaries.
    pub fn as_i64(self) -> i64 {
        self.0
    }

    /// Returns the next mold revision.
    pub fn next(self) -> Revision {
        Revision::from_i64(self.as_i64() + 1).expect("mold revision increment remains positive")
    }

    /// Parses an integer mold revision at a text boundary.
    pub fn parse(value: &str) -> Result<Revision, RevisionError> {
        i64::from_str(value)
            .map_err(|_| RevisionError)
            .and_then(Revision::from_i64)
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_i64().fmt(formatter)
    }
}

impl FromStr for Revision {
    type Err = RevisionError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Revision::parse(value)
    }
}

impl Serialize for Revision {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_i64(self.as_i64())
    }
}

impl<'de> Deserialize<'de> for Revision {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = i64::deserialize(deserializer)?;
        Revision::from_i64(value).map_err(de::Error::custom)
    }
}

/// The error returned for a mold revision that is not positive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("revision must be greater than zero")]
pub struct RevisionError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_from_i64_accepts_only_positive_values() {
        assert_eq!(Revision::from_i64(1).unwrap().as_i64(), 1);
        assert_eq!(Revision::from_i64(i64::MAX).unwrap().as_i64(), i64::MAX);
        for value in [0, -1] {
            assert!(Revision::from_i64(value).is_err());
        }
    }

    #[test]
    fn revision_serde_uses_a_json_number() {
        let value = serde_json::to_string(&Revision::FIRST).unwrap();
        assert_eq!(value, "1");
        assert_eq!(
            serde_json::from_str::<Revision>(&value).unwrap(),
            Revision::FIRST
        );
        for value in ["0", "-1"] {
            assert!(serde_json::from_str::<Revision>(value).is_err());
        }
    }

    #[test]
    fn revision_display_and_from_str_agree_with_as_i64() {
        let revision = "7".parse::<Revision>().unwrap();
        assert_eq!(revision.to_string(), "7");
        assert_eq!(revision.as_i64(), 7);
    }
}
