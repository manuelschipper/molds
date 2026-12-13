use crate::doc::validate_line;
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A type name is a project vocabulary value on one trimmed line, like a
/// state name. Each type owns its own states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeName(String);

impl TypeName {
    /// Parses the project type vocabulary grammar.
    pub fn parse(value: &str) -> Result<TypeName, TypeNameError> {
        if validate_line("type name", value, 200).is_err() {
            return Err(TypeNameError(value.to_string()));
        }
        Ok(TypeName(value.to_string()))
    }

    /// Returns the canonical type name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TypeName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

serde_via_parse!(TypeName);

impl FromStr for TypeName {
    type Err = TypeNameError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        TypeName::parse(value)
    }
}

/// The error returned for a type name outside the project vocabulary grammar.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "type name {0:?} must be a single trimmed line (max 200 bytes) without control, invisible, or comment-marker characters"
)]
pub struct TypeNameError(String);
