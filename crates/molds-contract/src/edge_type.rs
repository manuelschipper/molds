use crate::doc::validate_line;
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// An edge type is the free-form directed-relation vocabulary on one trimmed
/// line, not a document-header spelling, state name, or lease purpose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeType(String);

impl EdgeType {
    /// Parses the edge-type grammar.
    pub fn parse(value: &str) -> Result<EdgeType, EdgeTypeError> {
        if validate_line("edge type", value, 200).is_err() {
            return Err(EdgeTypeError);
        }
        Ok(EdgeType(value.to_string()))
    }

    /// Returns the canonical edge type.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EdgeType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

serde_via_parse!(EdgeType);

impl FromStr for EdgeType {
    type Err = EdgeTypeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        EdgeType::parse(value)
    }
}

/// The error returned for an edge type outside the directed-relation grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error(
    "edge type must be a single trimmed line (max 200 bytes) without control, invisible, or comment-marker characters"
)]
pub struct EdgeTypeError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_type_parses_directed_relations() {
        for value in [
            "blocks".to_string(),
            "part-of".to_string(),
            "parent".to_string(),
            "discovered-from".to_string(),
            "interior space".to_string(),
            "-bad".to_string(),
            "x".repeat(200),
            "état".to_string(),
        ] {
            let edge_type = EdgeType::parse(&value).unwrap();
            assert_eq!(edge_type.as_str(), value);
            assert_eq!(value.parse::<EdgeType>().unwrap().as_str(), value);
            assert_eq!(edge_type.to_string(), value);
        }
    }

    #[test]
    fn edge_type_rejects_untrimmed_or_control_values() {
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
            assert!(EdgeType::parse(&value).is_err(), "{value:?}");
        }
    }
}
