//! The batch create-operation alias identity grammar.

use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A batch alias is the create-operation `as` name used later as `$` plus that
/// name. It is not a mold id, project name, Git ref, trimmed-line
/// state/lease/edge name, or the `$[INDEX]` operation-index marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchAlias(String);

impl BatchAlias {
    pub fn parse(value: &str) -> Result<BatchAlias, BatchAliasError> {
        let valid = !value.is_empty()
            && value.len() <= 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
        if valid {
            Ok(BatchAlias(value.to_string()))
        } else {
            Err(BatchAliasError(value.to_string()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BatchAlias {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for BatchAlias {
    type Err = BatchAliasError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        BatchAlias::parse(value)
    }
}

serde_via_parse!(BatchAlias);

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("batch alias {0:?} must use 1-64 ASCII letters, digits, `_`, or `-`")]
pub struct BatchAliasError(String);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_batch_alias_grammar() {
        for value in ["child", "A_1-x", "_", "-", &"a".repeat(64)] {
            let alias = BatchAlias::parse(value).unwrap();
            assert_eq!(alias.as_str(), value);
            assert_eq!(value.parse::<BatchAlias>().unwrap(), alias);
        }

        for value in ["", &"a".repeat(65), "$bad", "bad alias", "child$"] {
            assert!(BatchAlias::parse(value).is_err(), "{value}");
        }
    }
}
