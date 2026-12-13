use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// A list page limit is a mold count from 1 through 1000.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ListPageLimit(i64);

impl ListPageLimit {
    /// The default mold count for `molds list` pages.
    pub const DEFAULT: ListPageLimit = ListPageLimit(100);

    /// The maximum mold count for `molds list` pages.
    pub const MAX: i64 = 1000;

    /// Creates a list page limit at an integer boundary.
    pub fn from_i64(value: i64) -> Result<ListPageLimit, ListPageLimitError> {
        if !(1..=Self::MAX).contains(&value) {
            return Err(ListPageLimitError);
        }
        Ok(ListPageLimit(value))
    }

    /// Returns the mold count used at Store boundaries.
    pub fn as_i64(self) -> i64 {
        self.0
    }
}

impl fmt::Display for ListPageLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_i64().fmt(formatter)
    }
}

impl FromStr for ListPageLimit {
    type Err = ListPageLimitError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        i64::from_str(value)
            .map_err(|_| ListPageLimitError)
            .and_then(Self::from_i64)
    }
}

/// The error returned for an invalid list page limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("list limit must be an integer between 1 and 1000")]
pub struct ListPageLimitError;

/// An events page limit is an event count from 1 through 100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct EventsPageLimit(i64);

impl EventsPageLimit {
    /// The default event count for `molds events` pages.
    pub const DEFAULT: EventsPageLimit = EventsPageLimit(100);

    /// The maximum event count for `molds events` pages.
    pub const MAX: i64 = 100;

    /// Creates an events page limit at an integer boundary.
    pub fn from_i64(value: i64) -> Result<EventsPageLimit, EventsPageLimitError> {
        if !(1..=Self::MAX).contains(&value) {
            return Err(EventsPageLimitError);
        }
        Ok(EventsPageLimit(value))
    }

    /// Returns the event count used at Store boundaries.
    pub fn as_i64(self) -> i64 {
        self.0
    }
}

impl fmt::Display for EventsPageLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_i64().fmt(formatter)
    }
}

impl FromStr for EventsPageLimit {
    type Err = EventsPageLimitError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        i64::from_str(value)
            .map_err(|_| EventsPageLimitError)
            .and_then(Self::from_i64)
    }
}

/// The error returned for an invalid events page limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("events limit must be an integer between 1 and 100")]
pub struct EventsPageLimitError;

/// A query row limit is the most rows one `sql` statement or `read` query
/// returns, from 1 through 1000: the same ceiling as a list page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "i64", into = "i64")]
pub struct QueryRowLimit(i64);

impl QueryRowLimit {
    /// The default row count for `sql` and each `read` query.
    pub const DEFAULT: QueryRowLimit = QueryRowLimit(100);

    /// The maximum row count for `sql` and each `read` query.
    pub const MAX: i64 = ListPageLimit::MAX;

    /// Creates a query row limit at an integer boundary.
    pub fn from_i64(value: i64) -> Result<QueryRowLimit, QueryRowLimitError> {
        if !(1..=Self::MAX).contains(&value) {
            return Err(QueryRowLimitError);
        }
        Ok(QueryRowLimit(value))
    }

    /// Returns the row count used at Store boundaries.
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }
}

impl TryFrom<i64> for QueryRowLimit {
    type Error = QueryRowLimitError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        Self::from_i64(value)
    }
}

impl From<QueryRowLimit> for i64 {
    fn from(limit: QueryRowLimit) -> i64 {
        limit.0
    }
}

impl fmt::Display for QueryRowLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for QueryRowLimit {
    type Err = QueryRowLimitError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        i64::from_str(value)
            .map_err(|_| QueryRowLimitError)
            .and_then(Self::from_i64)
    }
}

/// The error returned for an invalid query row limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("query row limit must be an integer between 1 and 1000")]
pub struct QueryRowLimitError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_page_limit_from_i64_enforces_its_range() {
        for value in [1, 100, ListPageLimit::MAX] {
            assert_eq!(ListPageLimit::from_i64(value).unwrap().as_i64(), value);
        }
        for value in [0, ListPageLimit::MAX + 1] {
            assert!(ListPageLimit::from_i64(value).is_err());
        }
    }

    #[test]
    fn list_page_limit_from_str_and_display_use_integer_grammar() {
        for value in ["+1", "007"] {
            assert_eq!(
                value.parse::<ListPageLimit>().unwrap().to_string(),
                value.parse::<i64>().unwrap().to_string()
            );
        }
        assert!("nope".parse::<ListPageLimit>().is_err());
    }

    #[test]
    fn events_page_limit_from_i64_enforces_its_range() {
        for value in [1, 100, EventsPageLimit::MAX] {
            assert_eq!(EventsPageLimit::from_i64(value).unwrap().as_i64(), value);
        }
        for value in [0, EventsPageLimit::MAX + 1] {
            assert!(EventsPageLimit::from_i64(value).is_err());
        }
    }

    #[test]
    fn events_page_limit_from_str_and_display_use_integer_grammar() {
        for value in ["+1", "007"] {
            assert_eq!(
                value.parse::<EventsPageLimit>().unwrap().to_string(),
                value.parse::<i64>().unwrap().to_string()
            );
        }
        assert!("nope".parse::<EventsPageLimit>().is_err());
    }
}
