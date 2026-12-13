use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A lease TTL is a duration in seconds, from 1 to [`LeaseTtl::MAX`], judged by
/// the database clock; it is not a mold revision, profile hook timeout,
/// list/event page limit, or event-cursor sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LeaseTtl(i32);

impl LeaseTtl {
    /// The default lease TTL used by `molds lease claim`.
    pub const DEFAULT: LeaseTtl = LeaseTtl(60);

    /// The longest lease TTL: 24 hours. molds does not detect a holder that
    /// died, so this bounds how long a lost token can strand a mold; a
    /// longer task renews with `lease beat`.
    pub const MAX: LeaseTtl = LeaseTtl(86_400);

    /// Creates a lease TTL from an SQL or wire integer boundary.
    pub fn from_i32(value: i32) -> Result<LeaseTtl, LeaseTtlError> {
        if !(1..=LeaseTtl::MAX.0).contains(&value) {
            return Err(LeaseTtlError);
        }
        Ok(LeaseTtl(value))
    }

    /// Returns the integer used at SQL, `f64::from`, and `json!` boundaries.
    pub fn as_i32(self) -> i32 {
        self.0
    }
}

impl fmt::Display for LeaseTtl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_i32().fmt(formatter)
    }
}

impl FromStr for LeaseTtl {
    type Err = LeaseTtlError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        i32::from_str(value)
            .map_err(|_| LeaseTtlError)
            .and_then(Self::from_i32)
    }
}

impl Serialize for LeaseTtl {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_i32(self.as_i32())
    }
}

impl<'de> Deserialize<'de> for LeaseTtl {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = i32::deserialize(deserializer)?;
        LeaseTtl::from_i32(value).map_err(de::Error::custom)
    }
}

/// The error returned for a lease TTL outside `1..=LeaseTtl::MAX` seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("lease TTL must be a whole number of seconds from 1 to 86400 (24 hours)")]
pub struct LeaseTtlError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_ttl_from_i32_accepts_only_one_second_to_a_day() {
        for value in [1, LeaseTtl::DEFAULT.as_i32(), LeaseTtl::MAX.as_i32()] {
            assert_eq!(LeaseTtl::from_i32(value).unwrap().as_i32(), value);
        }
        for value in [0, -1, LeaseTtl::MAX.as_i32() + 1, i32::MAX] {
            assert!(LeaseTtl::from_i32(value).is_err());
        }
    }

    #[test]
    fn lease_ttl_serde_uses_a_json_number() {
        let value = serde_json::to_string(&LeaseTtl::DEFAULT).unwrap();
        assert_eq!(value, "60");
        assert_eq!(
            serde_json::from_str::<LeaseTtl>(&value).unwrap(),
            LeaseTtl::DEFAULT
        );
        for value in ["0", "-1"] {
            assert!(serde_json::from_str::<LeaseTtl>(value).is_err());
        }
    }

    #[test]
    fn lease_ttl_display_and_from_str_agree_with_as_i32() {
        for value in ["+60", "60"] {
            let ttl = value.parse::<LeaseTtl>().unwrap();
            assert_eq!(ttl.to_string(), "60");
            assert_eq!(ttl.as_i32(), 60);
        }
    }
}
