//! Write-time content normalization. Every section write stores the
//! normalized form; parse output is normalized by construction, so a
//! `show → apply` round-trip is byte-stable.

/// Normalize section content: CRLF/CR → LF, strip leading and trailing
/// blank (whitespace-only) lines. Marker-like lines are stored as
/// written; only the rendered document escapes them (see `escape`).
pub fn normalize_content(input: &str) -> String {
    let unified = input.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = unified.split('\n').collect();
    let Some(start) = lines.iter().position(|l| !l.trim().is_empty()) else {
        return String::new();
    };
    let end = lines.iter().rposition(|l| !l.trim().is_empty()).unwrap();
    lines[start..=end].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unifies_line_endings_and_strips_blank_edges() {
        assert_eq!(normalize_content("\r\n  \na\r\nb\n\n \n"), "a\nb");
        assert_eq!(normalize_content("   \n\t\n"), "");
        assert_eq!(normalize_content(""), "");
    }

    #[test]
    fn keeps_marker_lines_as_written() {
        let s = "text\n<!-- molds:end -->\n<!-- molds\\:end -->";
        assert_eq!(normalize_content(s), s);
    }
}
