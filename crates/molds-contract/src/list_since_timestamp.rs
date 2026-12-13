use chrono::{DateTime, TimeDelta, Timelike};
use std::str::FromStr;
use std::time::SystemTime;
use thiserror::Error;

/// A list since timestamp is an inclusive RFC 3339 filter with uppercase T,
/// required seconds, and an explicit timezone (Z or colon offset).
/// Sub-microsecond boundaries round upward to PostgreSQL microsecond precision.
/// This is not events --since / EventCursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListSinceTimestamp(SystemTime);

impl ListSinceTimestamp {
    /// Parses the list --since RFC 3339 timestamp grammar.
    pub fn parse(value: &str) -> Result<ListSinceTimestamp, ListSinceTimestampError> {
        let bytes = value.as_bytes();
        let has_seconds = bytes.get(10) == Some(&b'T')
            && bytes.get(13) == Some(&b':')
            && bytes.get(16) == Some(&b':');
        let has_utc = value.ends_with('Z');
        let has_offset = value.len() >= 6
            && matches!(bytes[value.len() - 6], b'+' | b'-')
            && bytes[value.len() - 3] == b':';
        if !has_seconds || (!has_utc && !has_offset) {
            return Err(ListSinceTimestampError);
        }
        let mut parsed =
            DateTime::parse_from_rfc3339(value).map_err(|_| ListSinceTimestampError)?;
        let has_submicrosecond_value = value.as_bytes().get(19) == Some(&b'.')
            && value.as_bytes()[20..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .skip(6)
                .any(|byte| *byte != b'0');
        if has_submicrosecond_value {
            parsed = parsed
                .with_nanosecond(parsed.nanosecond() / 1_000 * 1_000)
                .and_then(|value| value.checked_add_signed(TimeDelta::microseconds(1)))
                .ok_or(ListSinceTimestampError)?;
        }
        Ok(ListSinceTimestamp(SystemTime::from(parsed)))
    }

    /// Returns the instant used by Store list boundaries.
    pub fn as_system_time(&self) -> &SystemTime {
        &self.0
    }
}

impl FromStr for ListSinceTimestamp {
    type Err = ListSinceTimestampError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        ListSinceTimestamp::parse(value)
    }
}

/// The error returned for an invalid list --since timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("expected an RFC 3339 timestamp with an explicit timezone, e.g. 2026-08-01T10:00:00Z")]
pub struct ListSinceTimestampError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_since_timestamp_equates_timezone_offsets_as_instants() {
        assert_eq!(
            ListSinceTimestamp::parse("2026-08-01T10:00:00Z").unwrap(),
            ListSinceTimestamp::parse("2026-08-01T12:00:00+02:00").unwrap()
        );
    }

    #[test]
    fn list_since_timestamp_rounds_submicroseconds_upward() {
        let whole = ListSinceTimestamp::parse("2026-08-01T10:00:00Z").unwrap();
        let microsecond = ListSinceTimestamp::parse("2026-08-01T10:00:00.000001Z").unwrap();
        for value in [
            "2026-08-01T10:00:00.0000009Z",
            "2026-08-01T10:00:00.0000000001Z",
            "2026-08-01T10:00:00.0000010Z",
        ] {
            assert_eq!(ListSinceTimestamp::parse(value).unwrap(), microsecond);
        }
        assert!(microsecond.as_system_time() > whole.as_system_time());
    }

    #[test]
    fn list_since_timestamp_rejects_undocumented_grammar() {
        for value in [
            "2026-08-01 10:00",
            "2026-08-01 10:00:00Z",
            "2026-08-01",
            "yesterday",
            "2026-08-01t10:00:00z",
            "2026-08-01T10:00:00+0200",
            "2026-08-01T10:00:00Z trailing",
        ] {
            assert!(ListSinceTimestamp::parse(value).is_err());
        }
    }
}
