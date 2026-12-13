//! Shared validation for grammar-structural strings.

use thiserror::Error;

/// Why a name, title, key, or actor label was refused. Despite living under
/// `doc`, the single-line variants also serve the non-document names that use
/// [`validate_line`]; the last three variants are document-only.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ValidationError {
    #[error("{what} must not be empty")]
    Empty { what: &'static str },
    #[error("{what} exceeds {max} bytes")]
    TooLong { what: &'static str, max: usize },
    #[error("{what} must be a single line without control characters")]
    Control { what: &'static str },
    #[error("{what} must not contain invisible or bidi format characters")]
    Invisible { what: &'static str },
    #[error("{what} must not contain comment markers (`<!--` or `-->`)")]
    Marker { what: &'static str },
    #[error("{what} must not have leading or trailing whitespace")]
    Untrimmed { what: &'static str },
    #[error("duplicate section name {name:?}")]
    DuplicateSection { name: String },
    #[error("field key {key:?} uses the reserved core. prefix")]
    Reserved { key: String },
    #[error("field key {key:?} must not contain `=`")]
    Assignment { key: String },
}

/// The single trimmed line rule shared by titles, section names, state names,
/// edge types, lease purposes, lease notes, and actor labels: nonempty, at
/// most `max` bytes, one line with no control, invisible, or bidi characters,
/// no comment markers, and no leading or trailing whitespace. `what` names the
/// value in the error.
pub(crate) fn validate_line(
    what: &'static str,
    s: &str,
    max: usize,
) -> Result<(), ValidationError> {
    if s.is_empty() {
        return Err(ValidationError::Empty { what });
    }
    if s.len() > max {
        return Err(ValidationError::TooLong { what, max });
    }
    if s.chars().any(char::is_control) {
        return Err(ValidationError::Control { what });
    }
    if s.chars().any(is_invisible_or_bidi) {
        return Err(ValidationError::Invisible { what });
    }
    if s.contains("<!--") || s.contains("-->") {
        return Err(ValidationError::Marker { what });
    }
    if s.trim() != s {
        return Err(ValidationError::Untrimmed { what });
    }
    Ok(())
}

/// Well-known invisible and direction-control characters that survive
/// `char::is_control` (category Cc only) but enable spoofed or
/// visually-identical names: soft hyphen, ALM, zero-widths, line/para
/// separators, bidi embeds/overrides/isolates, invisible operators,
/// word joiner/BOM, interlinear annotation. Pinned list, not a full
/// Unicode-category sweep — these are the spoofing class.
fn is_invisible_or_bidi(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}
