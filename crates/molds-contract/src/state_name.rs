use crate::doc::validate_line;
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A state name is a project vocabulary value on one trimmed line, not a
/// document-header spelling or edge type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateName(String);

impl StateName {
    /// Parses the project state vocabulary grammar.
    pub fn parse(value: &str) -> Result<StateName, StateNameError> {
        if validate_line("state name", value, 200).is_err() {
            return Err(StateNameError(value.to_string()));
        }
        Ok(StateName(value.to_string()))
    }

    /// Returns the canonical state name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StateName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

serde_via_parse!(StateName);

impl FromStr for StateName {
    type Err = StateNameError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        StateName::parse(value)
    }
}

/// The error returned for a state name outside the project vocabulary grammar.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "state name {0:?} must be a single trimmed line (max 200 bytes) without control, invisible, or comment-marker characters"
)]
pub struct StateNameError(String);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_name_parses_project_vocabulary() {
        for value in [
            "open".to_string(),
            "closed".to_string(),
            "review".to_string(),
            "in_progress".to_string(),
            "in progress".to_string(),
            "état".to_string(),
            "-bad".to_string(),
            "x".repeat(200),
        ] {
            let state_name = StateName::parse(&value).unwrap();
            assert_eq!(state_name.as_str(), value);
            assert_eq!(value.parse::<StateName>().unwrap().as_str(), value);
            assert_eq!(state_name.to_string(), value);
        }
    }

    #[test]
    fn state_name_rejects_untrimmed_or_control_values() {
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
            assert!(StateName::parse(&value).is_err(), "{value:?}");
        }
    }
}
