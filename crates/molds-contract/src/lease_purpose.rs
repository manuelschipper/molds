use crate::doc::validate_line;
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A lease purpose is the free-form activity name in a `(mold, purpose)` claim on one
/// trimmed line, not a document-header spelling, state name, or edge type. The store
/// default when the CLI omits it is [`LeasePurpose::DEFAULT`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeasePurpose(String);

impl LeasePurpose {
    /// The default lease purpose: what a claim that names none is for.
    pub const DEFAULT: &'static str = "work";

    /// Parses the lease-purpose grammar.
    pub fn parse(value: &str) -> Result<LeasePurpose, LeasePurposeError> {
        if validate_line("lease purpose", value, 200).is_err() {
            return Err(LeasePurposeError(value.to_string()));
        }
        Ok(LeasePurpose(value.to_string()))
    }

    /// Returns the canonical lease purpose.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LeasePurpose {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for LeasePurpose {
    type Err = LeasePurposeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        LeasePurpose::parse(value)
    }
}

/// The error returned for a lease purpose outside the activity-name grammar.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "lease purpose {0:?} must be a single trimmed line (max 200 bytes) without control, invisible, or comment-marker characters"
)]
pub struct LeasePurposeError(String);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_purpose_parses_activity_names() {
        for value in [
            "work".to_string(),
            "runner.build".to_string(),
            "runner.review".to_string(),
            "interior space".to_string(),
            "état".to_string(),
            "-bad".to_string(),
            "x".repeat(200),
        ] {
            let purpose = LeasePurpose::parse(&value).unwrap();
            assert_eq!(purpose.as_str(), value);
            assert_eq!(value.parse::<LeasePurpose>().unwrap().as_str(), value);
            assert_eq!(purpose.to_string(), value);
        }
    }

    #[test]
    fn lease_purpose_rejects_untrimmed_or_control_values() {
        for value in [
            String::new(),
            " open".to_string(),
            "open ".to_string(),
            "open\nclosed".to_string(),
            "open\u{0007}".to_string(),
            "op\u{200B}en".to_string(),
            "open<!--".to_string(),
            "x".repeat(201),
        ] {
            assert!(LeasePurpose::parse(&value).is_err(), "{value:?}");
        }
    }
}
