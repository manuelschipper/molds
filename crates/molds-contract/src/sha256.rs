//! The frozen SHA-256 digest wire grammar.

use std::fmt::{self, Write as _};
use std::str::FromStr;
use thiserror::Error;

/// A SHA-256 digest: the complete literal `sha256:` followed by exactly 64
/// lowercase hexadecimal bytes, mirroring `result.json` `$defs/sha256`.
///
/// Revision-list `content_hash` may instead be the literal `redacted` and
/// stays a `String` on `RevisionInfo`. Git commits use
/// [`crate::git_commit::GitCommit`], and installation ids use
/// [`crate::installation_id::InstallationId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sha256Digest(String);

impl Sha256Digest {
    pub fn parse(value: &str) -> Result<Sha256Digest, Sha256DigestError> {
        let Some(hex) = value.strip_prefix("sha256:") else {
            return Err(Sha256DigestError);
        };
        if hex.len() != 64
            || !hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(Sha256DigestError);
        }
        Ok(Sha256Digest(value.to_string()))
    }

    pub fn from_sha256_bytes(bytes: [u8; 32]) -> Sha256Digest {
        let mut value = String::with_capacity(71);
        value.push_str("sha256:");
        for byte in bytes {
            write!(&mut value, "{byte:02x}").expect("writing to String cannot fail");
        }
        Sha256Digest(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The hexadecimal portion for SHA-256 digest filesystem path components.
    pub fn hex(&self) -> &str {
        &self.0["sha256:".len()..]
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Sha256Digest {
    type Err = Sha256DigestError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Sha256Digest::parse(value)
    }
}

serde_via_parse!(Sha256Digest);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("SHA-256 digest must be sha256: followed by 64 lowercase hexadecimal bytes")]
pub struct Sha256DigestError;

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_digest() -> String {
        format!("sha256:{}", "a".repeat(64))
    }

    #[test]
    fn parses_the_complete_sha256_digest_grammar() {
        let digest = Sha256Digest::parse(&valid_digest()).unwrap();
        assert_eq!(digest.as_str(), valid_digest());
        let invalid = [
            String::new(),
            "a".repeat(64),
            "sha256:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .to_string(),
            "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string(),
            format!("sha256:{}", "a".repeat(63)),
            format!("sha256:{}", "a".repeat(65)),
        ];
        for invalid in invalid {
            assert!(Sha256Digest::parse(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn formats_sha256_bytes_and_exposes_the_hex_component() {
        // Distinct bytes, half of them below 0x10, so dropped zero padding or
        // a reversed byte order changes the string.
        let digest = Sha256Digest::from_sha256_bytes(std::array::from_fn(|index| index as u8));
        let hex = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        assert_eq!(digest.as_str(), format!("sha256:{hex}"));
        assert_eq!(digest.hex(), hex);
    }

    #[test]
    fn serializes_as_a_sha256_digest_string() {
        let digest = Sha256Digest::parse(&valid_digest()).unwrap();
        let value = serde_json::to_string(&digest).unwrap();
        assert_eq!(
            serde_json::from_str::<Sha256Digest>(&value).unwrap(),
            digest
        );
    }
}
