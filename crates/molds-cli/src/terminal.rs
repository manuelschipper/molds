//! Terminal-only output sanitization. Piped output stays byte-faithful;
//! callers apply this only when writing rendered output to a terminal.

pub fn sanitize(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\u{1b}' => consume_escape(&mut chars),
            '\u{9b}' => consume_csi(&mut chars),
            '\u{9d}' => consume_osc(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => consume_control_string(&mut chars),
            '\n' | '\t' => output.push(character),
            character if character.is_control() || is_format(character) => {}
            character => output.push(character),
        }
    }
    output
}

fn consume_escape(chars: &mut std::iter::Peekable<impl Iterator<Item = char>>) {
    match chars.next() {
        Some('[') => consume_csi(chars),
        Some(']') => consume_osc(chars),
        Some('P' | 'X' | '^' | '_') => consume_control_string(chars),
        Some(_) | None => {}
    }
}

fn consume_csi(chars: &mut std::iter::Peekable<impl Iterator<Item = char>>) {
    for character in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&character) {
            break;
        }
    }
}

fn consume_osc(chars: &mut std::iter::Peekable<impl Iterator<Item = char>>) {
    while let Some(character) = chars.next() {
        if character == '\u{7}' || character == '\u{9c}' {
            break;
        }
        if character == '\u{1b}' && chars.next_if_eq(&'\\').is_some() {
            break;
        }
    }
}

fn consume_control_string(chars: &mut std::iter::Peekable<impl Iterator<Item = char>>) {
    while let Some(character) = chars.next() {
        if character == '\u{9c}' {
            break;
        }
        if character == '\u{1b}' && chars.next_if_eq(&'\\').is_some() {
            break;
        }
    }
}

fn is_format(character: char) -> bool {
    matches!(
        character,
        '\u{00ad}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{08e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    ) || ('\u{0600}'..='\u{0605}').contains(&character)
        || ('\u{0890}'..='\u{0891}').contains(&character)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_terminal_controls_and_unicode_direction_changes() {
        let hostile = "safe\u{1b}[31mred\u{1b}[0m\u{1b}]8;;https://bad\u{7}link\u{1b}]8;;\u{7}\u{202e}txt\u{0}end\nnext\tcell";
        assert_eq!(sanitize(hostile), "saferedlinktxtend\nnext\tcell");
    }

    #[test]
    fn strips_control_strings_eight_bit_terminators_and_line_separators() {
        let hostile = concat!(
            "a",
            "\u{1b}]52;c;c2VjcmV0\u{9c}",
            "b",
            "\u{1b}P+q544e\u{1b}\\",
            "c",
            "\u{1b}_Gpayload\u{1b}\\",
            "d",
            "\u{1b}^privacy\u{1b}\\",
            "e",
            "\u{1b}Xsos\u{1b}\\",
            "f",
            "\u{90}dcs\u{9c}\u{98}sos\u{9c}\u{9e}pm\u{9c}\u{9f}apc\u{9c}",
            "g\u{2028}h\u{2029}i",
        );
        assert_eq!(sanitize(hostile), "abcdefghi");
    }
}
