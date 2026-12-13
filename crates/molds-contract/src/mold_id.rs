//! Mold ids: the canonical `<project>-<seq>` identity of one mold.

use crate::project_name::ProjectName;
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A canonical mold id `<project>-<seq>`.
///
/// `FromStr` is the clap/text boundary. Create-operation `as` uses `BatchAlias`.
/// Private fields keep parsing as the only construction path, preserving the
/// validated project name, positive sequence, and canonical decimal spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoldId {
    project: String,
    seq: i64,
}

impl MoldId {
    pub fn parse(value: &str) -> Result<MoldId, MoldIdError> {
        let bad = || MoldIdError::BadMoldId(value.to_string());
        let (project, seq) = value.rsplit_once('-').ok_or_else(bad)?;
        ProjectName::parse(project).map_err(|_| bad())?;
        let parsed: i64 = seq.parse().map_err(|_| bad())?;
        if parsed < 1 || parsed.to_string() != seq {
            return Err(bad());
        }
        Ok(MoldId {
            project: project.to_string(),
            seq: parsed,
        })
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn seq(&self) -> i64 {
        self.seq
    }
}

impl FromStr for MoldId {
    type Err = MoldIdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl fmt::Display for MoldId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}-{}", self.project, self.seq)
    }
}

/// Why a string is not a mold id.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MoldIdError {
    #[error("bad mold id {0:?} (expected <project>-<seq>)")]
    BadMoldId(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_prints() {
        let id = MoldId::parse("work-12").unwrap();
        assert_eq!("work-12".parse::<MoldId>().unwrap(), id);
        assert_eq!(id.project(), "work");
        assert_eq!(id.seq(), 12);
        assert_eq!(id.to_string(), "work-12");
    }

    #[test]
    fn rejects_noncanonical_ids() {
        for value in [
            "",
            "work",
            "work-",
            "-1",
            "work-0",
            "work-01",
            "work-+1",
            "Work-1",
            "foo/bar-1",
            "abcdefghijklmnopq-1",
            "work-x",
        ] {
            assert!(MoldId::parse(value).is_err(), "{value}");
        }
    }
}
