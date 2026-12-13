use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A documentation topic name is the `molds docs` topic positional, compared exactly with no
/// alias table, and is not a profile command, hook, or doc name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsTopicName(String);

impl DocsTopicName {
    /// Parses the documentation topic name grammar.
    pub fn parse(value: &str) -> Result<DocsTopicName, DocsTopicNameError> {
        if !value.is_empty()
            && value.chars().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || character == '-'
                    || character == '_'
            })
        {
            Ok(DocsTopicName(value.to_string()))
        } else {
            Err(DocsTopicNameError(value.to_string()))
        }
    }

    /// Returns the documentation topic name for exact lookup.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DocsTopicName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for DocsTopicName {
    type Err = DocsTopicNameError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        DocsTopicName::parse(value)
    }
}

/// The error returned for an invalid documentation topic name.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid documentation topic name: {0}")]
pub struct DocsTopicNameError(String);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docs_topic_name_rejects_hostile_topics() {
        for value in [
            "",
            "Foo",
            "../setup",
            "setup.md",
            "Topic Name",
            " setup",
            "setup ",
            "two\nlines",
            "two\twords",
        ] {
            assert!(DocsTopicName::parse(value).is_err(), "{value:?}");
        }
    }
}
