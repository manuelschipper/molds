//! The JSON values the molds CLI stores: mold field values and extension event
//! payloads. A stored value must read back unchanged, so a number that a
//! 64-bit reader would alter, a string PostgreSQL cannot hold, and nesting a
//! reader cannot follow are all refused when the value is written.

use serde_json::Value;
use thiserror::Error;

/// Deepest array/object nesting of a stored value. Readers wrap a value in a
/// result envelope, an event page, and a session frame before `serde_json`'s
/// 128-level recursion limit applies, so the bound leaves that headroom.
pub const JSON_VALUE_MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum JsonValueError {
    #[error("{0}")]
    Syntax(String),
    #[error(
        "number {0} would change value when stored; use an integer from \
         -9223372036854775808 to 18446744073709551615, a decimal that survives a round trip \
         through a 64-bit float, or a JSON string"
    )]
    InexactNumber(String),
    #[error("JSON value nests deeper than {JSON_VALUE_MAX_DEPTH} levels")]
    TooDeep,
    #[error("JSON strings and keys must not contain NUL (\\u0000)")]
    Nul,
}

/// Parses JSON text, refusing any number that would not keep its value.
/// The text is the only place the written number is visible, so every command
/// that decodes caller JSON holding stored values goes through here.
pub fn parse_json_value(text: &str) -> Result<Value, JsonValueError> {
    let value =
        serde_json::from_str(text).map_err(|error| JsonValueError::Syntax(error.to_string()))?;
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                index += 1;
                while bytes[index] != b'"' {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
                index += 1;
            }
            b'-' | b'0'..=b'9' => {
                let start = index;
                while index < bytes.len()
                    && matches!(bytes[index], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                {
                    index += 1;
                }
                let token = &text[start..index];
                let stored = serde_json::from_str::<serde_json::Number>(token)
                    .expect("a number token of valid JSON parses");
                if decimal(token) != decimal(&stored.to_string()) {
                    return Err(JsonValueError::InexactNumber(token.to_string()));
                }
            }
            _ => index += 1,
        }
    }
    Ok(value)
}

/// A JSON number as sign, significant digits, and power of ten, so two
/// spellings of one value compare equal. `None` is an exponent beyond `i64`.
fn decimal(number: &str) -> Option<(bool, String, i64)> {
    let (mantissa, exponent) = number.split_once(['e', 'E']).unwrap_or((number, "0"));
    let negative = mantissa.starts_with('-');
    let unsigned = mantissa.trim_start_matches('-');
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let digits = format!("{integer}{fraction}");
    let significant = digits.trim_start_matches('0').trim_end_matches('0');
    if significant.is_empty() {
        // Zero has no sign: PostgreSQL stores `-0.0` as `0.0`.
        return Some((false, String::new(), 0));
    }
    let trailing_zeros = digits.len() - digits.trim_end_matches('0').len();
    let exponent = exponent
        .parse::<i64>()
        .ok()?
        .checked_sub(fraction.len() as i64)?
        .checked_add(trailing_zeros as i64)?;
    Some((negative, significant.to_string(), exponent))
}

/// Prepares a value for storage: refuses nesting past
/// [`JSON_VALUE_MAX_DEPTH`] and NUL in any string or key, and rewrites each
/// number as the one PostgreSQL will return, so the content hash describes
/// the stored value and writing it again changes nothing.
pub fn canonicalize_json_value(value: &mut Value) -> Result<(), JsonValueError> {
    canonicalize(value, 0)
}

fn canonicalize(value: &mut Value, depth: usize) -> Result<(), JsonValueError> {
    let nested = depth + 1;
    match value {
        Value::Number(number) if number.is_f64() => {
            if let Some(read_back) = read_back_number(number) {
                *value = read_back;
            }
        }
        Value::String(text) if text.contains('\0') => return Err(JsonValueError::Nul),
        Value::Array(_) | Value::Object(_) if nested > JSON_VALUE_MAX_DEPTH => {
            return Err(JsonValueError::TooDeep);
        }
        Value::Array(items) => {
            for item in items {
                canonicalize(item, nested)?;
            }
        }
        Value::Object(entries) => {
            for (key, entry) in entries {
                if key.contains('\0') {
                    return Err(JsonValueError::Nul);
                }
                canonicalize(entry, nested)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The number a reader gets for a stored float, when it differs from the
/// float written. PostgreSQL has no negative zero, and it expands an exponent,
/// so `1e19` comes back as the integer `10000000000000000000`.
fn read_back_number(number: &serde_json::Number) -> Option<Value> {
    let float = number.as_f64()?;
    if float == 0.0 {
        return Some(Value::from(0.0));
    }
    // Only an exponent at least as long as the fraction leaves no decimal
    // point, and only a 64-bit integer is read back as an integer. Compute it
    // from the decimal text rather than casting `float`: above 2^53 `f64`
    // rounds even when its shortest decimal spelling is an exact 64-bit
    // integer (for example `1.0000000000000001e+18` is `1e18 + 100`, whereas
    // `float as u64` is `1e18 + 128`).
    exact_exponent_integer(&number.to_string())
}

/// Expands a non-zero decimal number in exponent form to an exact 64-bit JSON
/// integer when it has no fractional part and fits `u64` or `i64`.
fn exact_exponent_integer(text: &str) -> Option<Value> {
    let (mantissa, exponent) = text.split_once(['e', 'E'])?;
    let (negative, unsigned) = match mantissa.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, mantissa),
    };
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let exponent = exponent
        .strip_prefix('+')
        .unwrap_or(exponent)
        .parse::<usize>()
        .ok()?;
    let trailing_zeros = exponent.checked_sub(fraction.len())?;

    let mut magnitude: u64 = 0;
    for byte in integer.bytes().chain(fraction.bytes()) {
        let digit = u64::from(byte.checked_sub(b'0')?);
        if digit > 9 {
            return None;
        }
        magnitude = magnitude.checked_mul(10)?.checked_add(digit)?;
    }
    if magnitude == 0 {
        return None;
    }
    for _ in 0..trailing_zeros {
        magnitude = magnitude.checked_mul(10)?;
    }

    if !negative {
        Some(Value::from(magnitude))
    } else if magnitude == i64::MIN.unsigned_abs() {
        Some(Value::from(i64::MIN))
    } else {
        i64::try_from(magnitude)
            .ok()
            .map(|value| Value::from(-value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_are_accepted_only_when_they_keep_their_value() {
        for exact in [
            "0",
            "-0.0",
            "18446744073709551615",
            "-9223372036854775808",
            "0.1",
            "1.50",
            "1e2",
            "1E+2",
            "5e-324",
            "1.7976931348623157e308",
            "0e99999999999999999999",
        ] {
            let mut value = parse_json_value(exact).unwrap_or_else(|e| panic!("{exact}: {e}"));
            canonicalize_json_value(&mut value).unwrap_or_else(|e| panic!("{exact}: {e}"));
            assert_eq!(decimal(exact), decimal(&value.to_string()), "{exact}");
        }
        assert!(parse_json_value(r#"{"a":[1,"12345678901234567890123 \" 1e-400",2.5]}"#).is_ok());

        // Exponent-form integers above 2^53 (positive, negative, and 64-bit
        // edges) must store the exact decimal integer, never the rounded f64.
        for (input, expected) in [
            ("1.0000000000000001e18", "1000000000000000100"),
            ("-1.0000000000000001e18", "-1000000000000000100"),
            ("1.0000000000000002e17", "100000000000000020"),
            ("-1.0000000000000002e17", "-100000000000000020"),
            ("1.0000000000000002e16", "10000000000000002"),
            ("-1.0000000000000002e16", "-10000000000000002"),
            ("9.007199254740994e15", "9007199254740994.0"),
            ("9.223372036854775e18", "9223372036854775000"),
            ("9.223372036854776e18", "9223372036854776000"),
            ("-9.223372036854775e18", "-9223372036854775000"),
            ("-9.223372036854776e18", "-9.223372036854776e+18"),
            ("1.844674407370955e19", "18446744073709550000"),
            ("1.8446744073709552e19", "1.8446744073709552e+19"),
            ("-1e19", "-1e+19"),
        ] {
            let mut value = parse_json_value(input).unwrap_or_else(|e| panic!("{input}: {e}"));
            canonicalize_json_value(&mut value).unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(value.to_string(), expected, "{input}");
            assert_eq!(decimal(input), decimal(&value.to_string()), "{input}");
        }

        // Exact 64-bit integer boundaries of the decimal-to-integer converter.
        assert_eq!(
            exact_exponent_integer("-9.223372036854775808e+18"),
            Some(Value::from(i64::MIN))
        );
        assert_eq!(exact_exponent_integer("-9.223372036854775809e+18"), None);
        assert_eq!(
            exact_exponent_integer("1.8446744073709551615e+19"),
            Some(Value::from(u64::MAX))
        );
        assert_eq!(exact_exponent_integer("1.8446744073709551616e+19"), None);

        for altered in [
            "18446744073709551616",
            "-9223372036854775809",
            "12345678901234567890123",
            "9007199254740993.5",
            "9.007199254740993e15",
            "-9.007199254740993e15",
            "1.0000000000000001e17",
            "1.000000000000000128e18",
            "1.8446744073709551615e19",
            "-9.223372036854775808e18",
            "1e-400",
            "1e-99999999999999999999",
            "1.0000000000000001",
            r#"{"a":[1,{"b":0.1234567890123456789}]}"#,
        ] {
            assert!(
                matches!(
                    parse_json_value(altered),
                    Err(JsonValueError::InexactNumber(_))
                ),
                "{altered}"
            );
        }
    }

    #[test]
    fn storage_refuses_unreadable_values_and_keeps_numbers_as_read_back() {
        let nest = |depth: usize| {
            serde_json::from_str::<Value>(&format!("{}1{}", "[".repeat(depth), "]".repeat(depth)))
                .unwrap()
        };
        assert_eq!(
            canonicalize_json_value(&mut nest(JSON_VALUE_MAX_DEPTH)),
            Ok(())
        );
        assert_eq!(
            canonicalize_json_value(&mut nest(JSON_VALUE_MAX_DEPTH + 1)),
            Err(JsonValueError::TooDeep)
        );
        for mut nul in [json!("a\0"), json!({"k\0": 1}), json!([{"k": ["\0"]}])] {
            assert_eq!(canonicalize_json_value(&mut nul), Err(JsonValueError::Nul));
        }
        // Each number becomes the token PostgreSQL returns for it.
        let mut numbers = parse_json_value(
            r#"[-0.0, 0, -1.5, 100.0, 1e19, 1.5e16, 1.0000000000000001e18, -9.223372036854775e18, -9.223372036854776e18, 1e20, 1e-7]"#,
        )
        .unwrap();
        canonicalize_json_value(&mut numbers).unwrap();
        assert_eq!(
            numbers.to_string(),
            "[0.0,0,-1.5,100.0,10000000000000000000,15000000000000000,\
             1000000000000000100,-9223372036854775000,-9.223372036854776e+18,1e+20,1e-7]"
        );
    }
}
