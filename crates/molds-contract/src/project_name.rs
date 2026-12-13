//! The public project-name identity grammar.

use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A project name is the public identity used as a mold-id prefix and
/// event-cursor project. It matches `[a-z][a-z0-9]{0,15}` exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectName(String);

impl ProjectName {
    pub fn parse(value: &str) -> Result<ProjectName, ProjectNameError> {
        let valid = (1..=16).contains(&value.len())
            && value
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_lowercase())
            && value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
        if valid {
            Ok(ProjectName(value.to_string()))
        } else {
            Err(ProjectNameError(value.to_string()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProjectName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ProjectName {
    type Err = ProjectNameError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        ProjectName::parse(value)
    }
}

serde_via_parse!(ProjectName);

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("project name {0:?} must match [a-z][a-z0-9]{{0,15}}")]
pub struct ProjectNameError(String);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_project_name_grammar() {
        for value in ["a", "work", "work2", "abcdefghijklmnop"] {
            let project_name = ProjectName::parse(value).unwrap();
            assert_eq!(project_name.as_str(), value);
            assert_eq!(value.parse::<ProjectName>().unwrap(), project_name);
        }

        for value in [
            "",
            "Work",
            "1work",
            "work-1",
            "NOT_VALID",
            "work_1",
            "abcdefghijklmnopq",
        ] {
            assert!(ProjectName::parse(value).is_err(), "{value}");
            // Decoding must not bypass the grammar.
            assert!(serde_json::from_value::<ProjectName>(serde_json::json!(value)).is_err());
        }
    }
}
