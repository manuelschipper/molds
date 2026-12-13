use super::validate::{ValidationError, validate_line};
use std::fmt;
use std::str::FromStr;

const TITLE_MAX_BYTES: usize = 500;

/// A mold title is the leading H1 after the document header, capped at 500 UTF-8
/// bytes and marker-free; it is not a section name or field key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoldTitle(String);

impl MoldTitle {
    /// Parses the mold-title document grammar.
    pub fn parse(value: &str) -> Result<MoldTitle, ValidationError> {
        validate_line("title", value, TITLE_MAX_BYTES)?;
        Ok(MoldTitle(value.to_string()))
    }

    /// Returns the validated mold title.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MoldTitle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

serde_via_parse!(MoldTitle);

impl FromStr for MoldTitle {
    type Err = ValidationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        MoldTitle::parse(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mold_title_parses_ordinary_h1s() {
        for value in [
            "Investigate flaky test".to_string(),
            "état".to_string(),
            "问题".to_string(),
            "TL;DR".to_string(),
            "-bad".to_string(),
            "--json".to_string(),
            "x".repeat(500),
            "é".repeat(250),
        ] {
            let title = MoldTitle::parse(&value).unwrap();
            assert_eq!(title.as_str(), value);
            assert_eq!(value.parse::<MoldTitle>().unwrap().as_str(), value);
            assert_eq!(title.to_string(), value);
        }
    }

    #[test]
    fn mold_title_rejects_hostile_h1s_without_trimming() {
        for value in [
            String::new(),
            " padded ".to_string(),
            "two\nlines".to_string(),
            "two\tcolumns".to_string(),
            "bell\u{0007}".to_string(),
            "evil <!-- marker".to_string(),
            "evil --> marker".to_string(),
            "safe\u{202E}txt.exe".to_string(),
            "x".repeat(501),
            "é".repeat(251),
        ] {
            assert!(MoldTitle::parse(&value).is_err(), "{value:?}");
        }
    }
}
