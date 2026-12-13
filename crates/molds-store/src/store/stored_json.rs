//! Stored JSON: the canonical form every field value and event payload is
//! written in, and how much JSON one statement binds.

use crate::error::{Result, StoreError};
use molds_contract::json_value::canonicalize_json_value;
use serde_json::Value;

/// The form of a caller's JSON value that is written: every field value and
/// event payload passes through here, so nothing is stored that cannot be
/// read back.
pub(super) fn storable_json(value: &Value) -> Result<Value> {
    let mut value = value.clone();
    canonicalize_json_value(&mut value).map_err(|error| StoreError::Invalid(error.to_string()))?;
    Ok(value)
}

/// How much JSON one statement of a write binds before the rest go in
/// another statement of the same transaction. A write sends all its
/// snapshots, and all its events, as arrays; values that were each fine to
/// send on their own would otherwise add up to one message, and PostgreSQL
/// refuses a message or an array near 1 GiB. [`json_weight`] counts a string
/// by its length, and JSON text is at most six times that long when every
/// byte needs escaping, so a statement stays under 400 MiB whatever it
/// carries, unless one value alone is larger.
pub(super) const STATEMENT_JSON_WEIGHT: usize = 64 * 1024 * 1024;

/// About how many bytes `value` takes as JSON text: exact for its structure
/// and its strings as written, without the escapes some of them will need.
/// Reading the lengths costs nothing next to serializing the value, which is
/// why this is not the serialized length itself.
pub(super) fn json_weight(value: &Value) -> usize {
    match value {
        Value::Null | Value::Bool(_) => 5,
        // The longest 64-bit integer or float as text.
        Value::Number(_) => 25,
        Value::String(text) => text.len() + 2,
        Value::Array(items) => {
            2 + items
                .iter()
                .map(|item| json_weight(item) + 1)
                .sum::<usize>()
        }
        Value::Object(members) => {
            2 + members
                .iter()
                .map(|(key, member)| key.len() + 4 + json_weight(member))
                .sum::<usize>()
        }
    }
}

/// Split items of the given weights into consecutive runs, in order, each
/// weighing at most `budget`. An item heavier than the budget is a run of its
/// own: it could always be sent alone.
pub(super) fn runs_within(
    weights: impl IntoIterator<Item = usize>,
    budget: usize,
) -> Vec<std::ops::Range<usize>> {
    let mut runs = Vec::new();
    let (mut start, mut end, mut weight) = (0, 0, 0);
    for item in weights {
        if end > start && weight + item > budget {
            runs.push(start..end);
            (start, weight) = (end, 0);
        }
        weight += item;
        end += 1;
    }
    if end > start {
        runs.push(start..end);
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each run becomes one statement, so an item that falls out of every
    /// run, or into two, is a snapshot or an event lost or written twice.
    #[test]
    fn runs_cover_every_item_once_in_order_within_the_budget() {
        assert_eq!(runs_within([], 6), []);
        assert_eq!(runs_within([3, 3, 1, 5, 1], 6), [0..2, 2..4, 4..5]);
        // An item over the budget travels alone, wherever it stands.
        assert_eq!(
            runs_within([7, 1, 7, 7, 1], 6),
            [0..1, 1..2, 2..3, 3..4, 4..5]
        );
    }
}
