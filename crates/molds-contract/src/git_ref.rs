use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A git ref is the `profile install --ref` fetch argument for Git --ref and is
/// not a resolved `GitCommit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRef(String);

impl GitRef {
    /// Parses the Git --ref fetch argument grammar.
    pub fn parse(value: &str) -> Result<GitRef, GitRefError> {
        if value.is_empty()
            || value.len() > 200
            || value.starts_with('-')
            || value.chars().any(char::is_control)
        {
            return Err(GitRefError);
        }
        Ok(GitRef(value.to_string()))
    }

    /// Returns the canonical git ref fetch argument.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GitRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for GitRef {
    type Err = GitRefError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        GitRef::parse(value)
    }
}

/// The error returned for a Git --ref outside its fetch argument grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("Git --ref must be a non-option single line (max 200 bytes)")]
pub struct GitRefError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_git_ref_grammar() {
        for valid in [
            "main".to_string(),
            "refs/heads/main".to_string(),
            "v1.0.0".to_string(),
            "a".repeat(40),
            "a".repeat(200),
        ] {
            let git_ref = GitRef::parse(&valid).unwrap();
            assert_eq!(git_ref.as_str(), valid);
            assert_eq!(valid.parse::<GitRef>().unwrap().to_string(), valid);
        }

        for invalid in [
            String::new(),
            "a".repeat(201),
            "-bad".to_string(),
            "main\nnext".to_string(),
        ] {
            assert_eq!(
                GitRef::parse(&invalid).unwrap_err(),
                GitRefError,
                "{invalid:?}"
            );
        }
    }
}
