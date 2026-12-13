//! The frozen Git commit wire grammar.

use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A git commit is a resolved commit containing 40 to 64 lowercase hexadecimal
/// bytes. It is not a git ref; see [`crate::git_ref::GitRef`] for `--ref` fetch
/// arguments. It is not a SHA-256 digest or an installation id. Unsupported:
/// abbreviated Git object names shorter than 40 hex bytes; hyphenated or
/// uppercase commits; sha256:-prefixed digests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommit(String);

impl GitCommit {
    /// Parses the resolved git commit grammar used by profile provenance.
    pub fn parse(value: &str) -> Result<GitCommit, GitCommitError> {
        if !(40..=64).contains(&value.len())
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(GitCommitError);
        }
        Ok(GitCommit(value.to_string()))
    }

    /// Returns the canonical lowercase hexadecimal git commit.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GitCommit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for GitCommit {
    type Err = GitCommitError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        GitCommit::parse(value)
    }
}

serde_via_parse!(GitCommit);

/// The error returned for a resolved git commit outside its wire grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("git commit must contain 40 to 64 lowercase hexadecimal bytes")]
pub struct GitCommitError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_git_commit_grammar() {
        let commit = GitCommit::parse(&"a".repeat(40)).unwrap();
        assert_eq!(commit.as_str(), "a".repeat(40));
        assert_eq!(
            "b".repeat(64).parse::<GitCommit>().unwrap().as_str(),
            "b".repeat(64)
        );

        let invalid = [
            String::new(),
            "a".repeat(39),
            "a".repeat(65),
            "A".repeat(40),
            format!("{}B", "a".repeat(39)),
            format!("{}-{}", "a".repeat(20), "a".repeat(20)),
            format!("{} ", "a".repeat(39)),
            format!("sha256:{}", "a".repeat(64)),
            "a".repeat(32),
            "bad".to_string(),
        ];
        for invalid in invalid {
            assert_eq!(
                GitCommit::parse(&invalid).unwrap_err(),
                GitCommitError,
                "{invalid}"
            );
            // Decoding must not bypass the grammar.
            assert!(
                serde_json::from_value::<GitCommit>(serde_json::Value::String(invalid)).is_err()
            );
        }
    }
}
