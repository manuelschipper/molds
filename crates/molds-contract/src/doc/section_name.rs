use super::validate::{ValidationError, validate_line};
use std::fmt;
use std::str::FromStr;

const SECTION_NAME_MAX_BYTES: usize = 200;

/// A section name is a validated byte string compared exactly: case-sensitive, no
/// canonicalization, no alias table. It is not a mold title or field key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionName(String);

impl SectionName {
    /// Parses the section-name document grammar.
    pub fn parse(value: &str) -> Result<SectionName, ValidationError> {
        validate_line("section name", value, SECTION_NAME_MAX_BYTES)?;
        Ok(SectionName(value.to_string()))
    }

    /// Returns the validated section name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SectionName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

serde_via_parse!(SectionName);

impl FromStr for SectionName {
    type Err = ValidationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        SectionName::parse(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_name_parses_ordinary_names() {
        for value in [
            "TL;DR".to_string(),
            "Open Questions".to_string(),
            "Notes".to_string(),
            "état".to_string(),
            "问题".to_string(),
            "-bad".to_string(),
            "--json".to_string(),
            "x".repeat(200),
            "é".repeat(100),
        ] {
            let section_name = SectionName::parse(&value).unwrap();
            assert_eq!(section_name.as_str(), value);
            assert_eq!(value.parse::<SectionName>().unwrap().as_str(), value);
            assert_eq!(section_name.to_string(), value);
        }
    }

    #[test]
    fn section_name_rejects_hostile_names_without_trimming() {
        for value in [
            String::new(),
            " padded ".to_string(),
            "two\nlines".to_string(),
            "two\tcolumns".to_string(),
            "bell\u{0007}".to_string(),
            "evil <!-- marker".to_string(),
            "evil --> marker".to_string(),
            "safe\u{202E}txt.exe".to_string(),
            "\u{FEFF}Notes".to_string(),
            "x".repeat(201),
            "é".repeat(101),
        ] {
            assert!(SectionName::parse(&value).is_err(), "{value:?}");
        }
    }
}
