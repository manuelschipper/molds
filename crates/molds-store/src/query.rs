//! Bounded arbitrary reads for `sql` and grouped `read` snapshots over the
//! provisioned read-role connection.

use crate::connection::canonical_local_settings;
use crate::error::{Result, StoreError};
use crate::schema::assert_schema_current;
use molds_contract::page_limit::QueryRowLimit;
use molds_contract::read::{READ_MAX_RESPONSE_BYTES, ReadRequest};
use molds_contract::results::{
    NamedReadResult, ReadResult, SqlQueryResult, SqlTruncation, WIRE_SCHEMA_VERSION,
};
use postgres::Client;
use postgres::types::{ToSql, Type};
use serde_json::value::RawValue;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Default `sql` row cap: the most rows one statement returns unless its
/// caller sets a [`QueryRowLimit`].
pub const SQL_DEFAULT_ROW_CAP: usize = QueryRowLimit::DEFAULT.as_usize();
/// Default `sql` byte cap: the most result bytes one statement returns.
pub const SQL_DEFAULT_BYTE_CAP: usize = 256 * 1024;
/// Default `sql` statement timeout in milliseconds.
pub const SQL_DEFAULT_TIMEOUT_MS: u64 = 5_000;

/// The row cap, byte cap, and statement timeout one `sql` query runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlLimits {
    pub row_cap: usize,
    pub byte_cap: usize,
    pub timeout_ms: u64,
}

impl Default for SqlLimits {
    fn default() -> Self {
        SqlLimits {
            row_cap: SQL_DEFAULT_ROW_CAP,
            byte_cap: SQL_DEFAULT_BYTE_CAP,
            timeout_ms: SQL_DEFAULT_TIMEOUT_MS,
        }
    }
}

/// Run one read-only `sql` statement within `limits` and return its bounded
/// rows. Parameters bind as PostgreSQL text, in placeholder order.
pub fn sql_query(
    client: &mut Client,
    query: &str,
    params: &[String],
    limits: SqlLimits,
) -> Result<SqlQueryResult> {
    if query.trim().is_empty() {
        return Err(StoreError::Invalid(
            "SQL query must not be empty".to_string(),
        ));
    }
    if limits.row_cap == 0 || limits.timeout_ms == 0 {
        return Err(StoreError::Invalid(
            "SQL row cap, byte cap, and timeout must be positive".to_string(),
        ));
    }
    let rows_byte_cap = rows_byte_cap(limits.byte_cap)?;

    let mut txn = client
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::ReadCommitted)
        .read_only(true)
        .start()?;
    txn.batch_execute(&format!(
        "{};
         set local statement_timeout = '{timeout}ms'",
        canonical_local_settings(),
        timeout = limits.timeout_ms,
    ))?;
    assert_schema_current(&mut txn)?;

    let result = bounded_query(&mut txn, query, params, limits, rows_byte_cap)?;
    txn.commit()?;
    Ok(result)
}

fn bounded_query(
    txn: &mut postgres::Transaction<'_>,
    query: &str,
    params: &[String],
    limits: SqlLimits,
    rows_byte_cap: usize,
) -> Result<SqlQueryResult> {
    if query.contains('\0') {
        return Err(StoreError::Invalid("SQL must not contain NUL".to_string()));
    }
    // Parsing the input as a standalone prepared statement prevents an
    // unmatched delimiter from escaping the bounded wrapper below.
    let statement = txn.prepare(query).map_err(StoreError::from_query)?;
    // Count before supplying types: PostgreSQL otherwise also describes unused
    // supplied types as parameters, hiding extra values from this check.
    if statement.params().len() != params.len() {
        return Err(StoreError::Invalid(format!(
            "SQL expects {} bind parameters, but {} values were supplied",
            statement.params().len(),
            params.len()
        )));
    }
    // A row is one JSON object, which cannot carry two values under one name.
    let mut names = HashSet::new();
    for column in statement.columns() {
        if !names.insert(column.name()) {
            return Err(StoreError::Invalid(format!(
                "SQL result has two columns named {:?}; give each column a distinct alias",
                column.name()
            )));
        }
    }
    // Queue Close while the transaction is still open so the wrapped query
    // below flushes it before COMMIT (safe on transaction poolers).
    drop(statement);
    // A statement may end with one semicolon, which a subquery may not.
    let query = query.trim_end();
    let query = query.strip_suffix(';').unwrap_or(query);

    // The cumulative size check runs in PostgreSQL so oversized JSON is
    // replaced by NULL before it crosses the database connection. The
    // extended query protocol accepts exactly one command; the read-only
    // transaction is the second mechanical guardrail. The query sits on its
    // own lines so a trailing `--` comment cannot swallow the wrapper. Rows
    // cross as jsonb text and are never decoded here: jsonb keeps numbers
    // exact and prints each row on one line.
    let fetch_limit = limits.row_cap.saturating_add(1);
    let wrapped = format!(
        "with molds_serialized as materialized (
             select row_number() over () as molds_row_number,
                    row_to_json(molds_row)::jsonb::text as molds_json
             from (
{query}
             ) as molds_row
             limit {fetch_limit}
         ), molds_measured as (
             select molds_row_number, molds_json,
                    2 + sum(pg_catalog.octet_length(molds_json)::bigint)
                            over (order by molds_row_number rows unbounded preceding)
                      + molds_row_number - 1 as molds_cumulative_bytes
             from molds_serialized
         )
         select case
                    when molds_row_number <= {row_cap}
                     and molds_cumulative_bytes <= {rows_byte_cap}
                    then molds_json
                    else null::text
                end
         from molds_measured
         order by molds_row_number",
        row_cap = limits.row_cap,
    );
    // Sent with its parameter types, the wrapper runs without a prepare
    // round trip of its own.
    let values: Vec<(&(dyn ToSql + Sync), Type)> = params
        .iter()
        .map(|param| (param as &(dyn ToSql + Sync), Type::TEXT))
        .collect();
    let fetched = txn
        .query_typed(&wrapped, &values)
        .map_err(StoreError::from_query)?;
    let mut rows = Vec::with_capacity(fetched.len().min(limits.row_cap));
    let mut truncation = None;
    for (index, row) in fetched.into_iter().enumerate() {
        if index == limits.row_cap {
            truncation = Some(SqlTruncation::RowCap);
            break;
        }
        match row.try_get::<_, Option<String>>(0)? {
            Some(json) => rows.push(RawValue::from_string(compact_jsonb_text(&json)).map_err(
                |error| {
                    StoreError::Environment(format!(
                        "PostgreSQL returned an unreadable row: {error}"
                    ))
                },
            )?),
            None => {
                truncation = Some(SqlTruncation::ByteCap);
                break;
            }
        }
    }
    Ok(SqlQueryResult { rows, truncation })
}

/// Execute ordered reads on one read-only repeatable-read snapshot. The caller
/// supplies its verified read-role connection; errors roll back the whole group.
pub fn read_queries(client: &mut Client, request: &ReadRequest) -> Result<ReadResult> {
    request.validate().map_err(StoreError::Invalid)?;
    let deadline = Instant::now() + Duration::from_millis(SQL_DEFAULT_TIMEOUT_MS);
    let mut txn = client
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()?;
    // The canonical settings include a statement timeout of 0, so the group
    // deadline is armed after them.
    txn.batch_execute(&canonical_local_settings())?;
    read_timeout(&mut txn, deadline)?;
    assert_schema_current(&mut txn)?;
    let mut result = ReadResult {
        results: Vec::with_capacity(request.queries.len()),
    };
    let mut bytes = serde_json::to_vec(&serde_json::json!({
        "schema_version": WIRE_SCHEMA_VERSION, "result": &result
    }))
    .expect("read envelope serializes")
    .len();
    for query in &request.queries {
        let limits = SqlLimits {
            row_cap: query.limit.unwrap_or(QueryRowLimit::DEFAULT).as_usize(),
            ..SqlLimits::default()
        };
        read_timeout(&mut txn, deadline)?;
        txn.batch_execute("set local search_path = pg_catalog, public")?;
        let rows = bounded_query(
            &mut txn,
            &query.sql,
            &[],
            limits,
            rows_byte_cap(limits.byte_cap)?,
        )?;
        let named = NamedReadResult {
            name: query.name.clone(),
            rows: rows.rows,
            truncation: rows.truncation,
        };
        bytes += serde_json::to_vec(&named)
            .expect("read result serializes")
            .len()
            + usize::from(!result.results.is_empty());
        if bytes > READ_MAX_RESPONSE_BYTES {
            return Err(StoreError::Invalid(
                "read response exceeds 4 MiB; narrow projections or query names".into(),
            ));
        }
        result.results.push(named);
    }
    read_timeout(&mut txn, deadline)?;
    txn.commit()?;
    if Instant::now() >= deadline {
        return Err(StoreError::Environment(
            "read timed out at its five-second group deadline; retry; if this repeats, bound the scan with project_id".into(),
        ));
    }
    Ok(result)
}

// PostgreSQL arms statement_timeout when a statement starts, so a query that
// changes the setting cannot extend its own run. Re-arming it with the time
// left before every statement bounds the whole group without an asynchronous
// cancel request, which could arrive late and abort the rollback instead.
fn read_timeout(txn: &mut postgres::Transaction<'_>, deadline: Instant) -> Result<()> {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .as_millis();
    if remaining == 0 {
        return Err(StoreError::Environment(
            "read timed out at its five-second group deadline; retry; if this repeats, bound the scan with project_id".into(),
        ));
    }
    txn.batch_execute(&format!("set local statement_timeout = '{remaining}ms'"))?;
    Ok(())
}

fn rows_byte_cap(byte_cap: usize) -> Result<usize> {
    let empty_rows_bytes = 2;
    let envelope_bytes = [
        empty_result_bytes(None),
        empty_result_bytes(Some(SqlTruncation::RowCap)),
        empty_result_bytes(Some(SqlTruncation::ByteCap)),
    ]
    .into_iter()
    .max()
    .expect("fixed non-empty result shapes")
        - empty_rows_bytes;
    match byte_cap.checked_sub(envelope_bytes) {
        Some(rows_cap) if rows_cap >= empty_rows_bytes => Ok(rows_cap),
        _ => Err(StoreError::Invalid(
            "SQL byte cap is too small for result metadata".to_string(),
        )),
    }
}

fn empty_result_bytes(truncation: Option<SqlTruncation>) -> usize {
    serde_json::to_vec(&SqlQueryResult {
        rows: Vec::new(),
        truncation,
    })
    .expect("SQL result metadata serializes")
    .len()
}

/// PostgreSQL prints `jsonb` with a space after every `:` and `,`, while
/// molds emits compact JSON everywhere, so a row PostgreSQL rendered drops the
/// whitespace outside its strings. Nothing else changes: numbers keep every
/// digit and keys keep their order. Byte caps measured in PostgreSQL count the
/// spaced text, so they only over-estimate the compact rows.
pub(crate) fn compact_jsonb_text(text: &str) -> String {
    let mut compact = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for character in text.chars() {
        if in_string {
            compact.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
        } else if character == '"' {
            in_string = true;
            compact.push(character);
        } else if !character.is_ascii_whitespace() {
            compact.push(character);
        }
    }
    compact
}

#[cfg(test)]
mod tests {
    use super::compact_jsonb_text;

    /// Whitespace inside strings is content: dropping it, or losing track of
    /// a string at an escaped quote, would corrupt the row.
    #[test]
    fn compaction_drops_only_whitespace_outside_strings() {
        assert_eq!(
            compact_jsonb_text(r#"{"a": "x, y: \"z\" \\", "b": [1, 2.50, {"c": null}]}"#),
            r#"{"a":"x, y: \"z\" \\","b":[1,2.50,{"c":null}]}"#
        );
    }
}
