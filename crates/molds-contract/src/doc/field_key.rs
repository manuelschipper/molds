use super::validate::{ValidationError, validate_line};
use std::fmt;
use std::str::FromStr;

const FIELD_KEY_MAX_BYTES: usize = 200;

/// A field key is a grammar-structural map key, not a mold title or section name,
/// capped at 200 UTF-8 bytes and marker-free. The reserved `core.` prefix is write
/// policy, not this grammar: see [`WritableFieldKey`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FieldKey(String);

impl FieldKey {
    /// Parses the field-key document grammar.
    pub fn parse(value: &str) -> Result<FieldKey, ValidationError> {
        validate_line("field key", value, FIELD_KEY_MAX_BYTES)?;
        Ok(FieldKey(value.to_string()))
    }

    /// Returns the validated field key.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for FieldKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for FieldKey {
    type Err = ValidationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        FieldKey::parse(value)
    }
}

const RESERVED_FIELD_KEY_PREFIX: &str = "core.";

/// A field key a client may write: the field-key grammar outside the reserved
/// `core.` prefix and without `=`, which `set KEY=JSON` splits on and so could
/// never address. `set`, `apply`, and batch field operations all accept only
/// this type, so both rules have one owner.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct WritableFieldKey(FieldKey);

impl WritableFieldKey {
    /// Parses a field key and rejects the reserved `core.` prefix and `=`.
    pub fn parse(value: &str) -> Result<WritableFieldKey, ValidationError> {
        let key = FieldKey::parse(value)?;
        if value.starts_with(RESERVED_FIELD_KEY_PREFIX) {
            return Err(ValidationError::Reserved {
                key: value.to_string(),
            });
        }
        if value.contains('=') {
            return Err(ValidationError::Assignment {
                key: value.to_string(),
            });
        }
        Ok(WritableFieldKey(key))
    }

    /// Returns the validated field key.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for WritableFieldKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

serde_via_parse!(WritableFieldKey);

impl FromStr for WritableFieldKey {
    type Err = ValidationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        WritableFieldKey::parse(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_key_parses_ordinary_keys() {
        for value in [
            "priority".to_string(),
            "ext.ci.attempts".to_string(),
            "état".to_string(),
            "问题".to_string(),
            "-bad".to_string(),
            "--json".to_string(),
            "core.private".to_string(),
            "x".repeat(200),
            "é".repeat(100),
        ] {
            let field_key = FieldKey::parse(&value).unwrap();
            assert_eq!(field_key.as_str(), value);
            assert_eq!(value.parse::<FieldKey>().unwrap().as_str(), value);
            assert_eq!(field_key.to_string(), value);
        }
    }

    #[test]
    fn field_key_rejects_hostile_keys_without_trimming() {
        for value in [
            String::new(),
            " padded ".to_string(),
            "two\nlines".to_string(),
            "two\tcolumns".to_string(),
            "bell\u{0007}".to_string(),
            "evil <!-- marker".to_string(),
            "evil --> marker".to_string(),
            "safe\u{202E}txt.exe".to_string(),
            "\u{FEFF}key".to_string(),
            "x".repeat(201),
            "é".repeat(101),
        ] {
            assert!(FieldKey::parse(&value).is_err(), "{value:?}");
        }
    }

    #[test]
    fn writable_field_key_reserves_the_core_prefix() {
        assert_eq!(
            WritableFieldKey::parse("priority").unwrap().as_str(),
            "priority"
        );
        assert_eq!(
            WritableFieldKey::parse("core.private"),
            Err(ValidationError::Reserved {
                key: "core.private".to_string()
            })
        );
        assert!(WritableFieldKey::parse(" padded ").is_err());
        // `set KEY=JSON` splits on the first `=`, so such a key would be
        // writable by `batch` and `apply` yet unreachable by `set`.
        assert!(matches!(
            WritableFieldKey::parse("x=y"),
            Err(ValidationError::Assignment { .. })
        ));
    }
}
