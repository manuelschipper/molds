//! Marker escaping in the rendered document. Stored section content is
//! raw: a content line may begin with the marker introducer
//! `<!-- molds:`. Rendering escapes such a line by inserting one
//! backslash before the colon, and parsing removes one. Lines that
//! already carry backslashes there (`<!-- molds\:`, `<!-- molds\\:`, …)
//! gain one more, so the escape is injective and every content line
//! round-trips exactly.

/// The marker introducer without its colon; the backslash run sits
/// between this stem and the colon.
const MARKER_STEM: &str = "<!-- molds";

/// Escape one content line for the rendered document. Only column-0
/// lines can be markers, so only column-0 lines are touched.
pub(crate) fn escape_line(line: &str) -> String {
    match split_escapable(line) {
        Some((backslashes, rest)) => format!("{MARKER_STEM}{backslashes}\\{rest}"),
        None => line.to_string(),
    }
}

/// Undo [`escape_line`] for a parsed content line. A line with no
/// backslash before the colon is a structural marker, never content, so
/// the parser never passes one here.
pub(crate) fn unescape_line(line: &str) -> String {
    match split_escapable(line) {
        Some((backslashes, rest)) if !backslashes.is_empty() => {
            format!("{MARKER_STEM}{}{rest}", &backslashes[1..])
        }
        _ => line.to_string(),
    }
}

/// Split `<!-- molds` + backslashes + `:…` into the backslash run and
/// the remainder starting at the colon.
fn split_escapable(line: &str) -> Option<(&str, &str)> {
    let after_stem = line.strip_prefix(MARKER_STEM)?;
    let run = after_stem.len() - after_stem.trim_start_matches('\\').len();
    let (backslashes, rest) = after_stem.split_at(run);
    rest.starts_with(':').then_some((backslashes, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_adds_one_backslash_and_unescape_removes_it() {
        for (raw, escaped) in [
            ("<!-- molds:end -->", "<!-- molds\\:end -->"),
            ("<!-- molds\\:end -->", "<!-- molds\\\\:end -->"),
            ("<!-- molds\\\\:x", "<!-- molds\\\\\\:x"),
        ] {
            assert_eq!(escape_line(raw), escaped);
            assert_eq!(unescape_line(escaped), raw);
        }
    }

    #[test]
    fn leaves_other_lines_alone() {
        for line in [
            "  <!-- molds:end -->",
            "<!-- other comment -->",
            "<!-- molds\\x",
            "<!-- moldsy:",
        ] {
            assert_eq!(escape_line(line), line);
            assert_eq!(unescape_line(line), line);
        }
    }
}
