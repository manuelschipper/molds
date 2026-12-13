use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A project's transition mode: whether its transition allowlist and initial
/// state markers are enforced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionMode {
    /// Every move is allowed and a mold may be created in any state; stored
    /// allow rules and initial markers are kept but not enforced.
    Open,
    /// Only allowed moves are legal (an empty allowlist permits none), and a
    /// mold may be created only in an initial state.
    Restricted,
}

impl TransitionMode {
    /// Every mode's spelling, in CLI and wire order.
    pub const NAMES: [&'static str; 2] = ["open", "restricted"];

    pub fn as_str(self) -> &'static str {
        match self {
            TransitionMode::Open => "open",
            TransitionMode::Restricted => "restricted",
        }
    }
}

impl fmt::Display for TransitionMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for TransitionMode {
    type Err = TransitionModeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "open" => Ok(TransitionMode::Open),
            "restricted" => Ok(TransitionMode::Restricted),
            _ => Err(TransitionModeError(value.to_string())),
        }
    }
}

/// The error returned for a value that names no transition mode.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("transition mode {0:?} must be \"open\" or \"restricted\"")]
pub struct TransitionModeError(String);
