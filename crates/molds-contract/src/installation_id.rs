//! The frozen installation identity wire grammar.

use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// An installation id is the immutable identity of one molds database: exactly
/// 32 lowercase hexadecimal characters. It is not a SHA-256 digest or a Git
/// commit. Unsupported: hyphenated UUID installation ids; SQL and wire form
/// never contain hyphens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallationId(String);

impl InstallationId {
    pub fn parse(value: &str) -> Result<InstallationId, InstallationIdError> {
        if value.len() != 32
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(InstallationIdError);
        }
        Ok(InstallationId(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for InstallationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for InstallationId {
    type Err = InstallationIdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        InstallationId::parse(value)
    }
}

serde_via_parse!(InstallationId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("installation id must contain exactly 32 lowercase hexadecimal characters")]
pub struct InstallationIdError;

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_installation_id() -> &'static str {
        "019c017705e77cc29ab9bd39aad01cb4"
    }

    #[test]
    fn parses_the_installation_id_grammar() {
        let installation_id = InstallationId::parse(valid_installation_id()).unwrap();
        assert_eq!(installation_id.as_str(), valid_installation_id());
        assert_eq!(
            valid_installation_id().parse::<InstallationId>().unwrap(),
            installation_id
        );
        let invalid = [
            String::new(),
            "a".repeat(31),
            "a".repeat(33),
            "019C017705E77CC29AB9BD39AAD01CB4".to_string(),
            "019c0177-05e7-7cc2-9ab9-bd39aad01cb4".to_string(),
            "sha256:019c017705e77cc29ab9bd39aad01cb4".to_string(),
            "bad".to_string(),
        ];
        for invalid in invalid {
            assert!(InstallationId::parse(&invalid).is_err(), "{invalid}");
            // Decoding must not bypass the grammar.
            assert!(
                serde_json::from_value::<InstallationId>(serde_json::Value::String(invalid))
                    .is_err()
            );
        }
    }
}
