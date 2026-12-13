//! Credential scrubbing for text that leaves a subprocess and then lands
//! somewhere durable or user-visible. Hooks and extensions hold connection
//! URLs in their environment, so a traceback or `sh -x` trace can carry a
//! role password into the event stream or an error envelope.

/// Replace the password of every `scheme://user:password@host` substring
/// with `***`. Anything without userinfo is left untouched.
pub(crate) fn redact_url_passwords(text: &str) -> String {
    let mut redacted = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].find("://") {
        let authority = cursor + offset + "://".len();
        redacted.push_str(&text[cursor..authority]);
        cursor = authority;
        // Userinfo ends at the first character that can only start the
        // path, query, or fragment, or that ends the URL entirely.
        let end = text[authority..]
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '/' | '?' | '#')
            })
            .map_or(text.len(), |stop| authority + stop);
        let userinfo = &text[authority..end];
        let Some(at) = userinfo.rfind('@') else {
            continue;
        };
        let Some(colon) = userinfo[..at].find(':') else {
            continue;
        };
        if colon + 1 == at {
            continue;
        }
        redacted.push_str(&userinfo[..=colon]);
        redacted.push_str("***");
        cursor = authority + at;
    }
    redacted.push_str(&text[cursor..]);
    redacted
}

/// The password of a connection URL in every spelling ordinary diagnostics
/// print it: decoded, as written in the URL (percent-encoded), and each of
/// those escaped the way JSON, debug formatting, or a quoted keyword DSN
/// escapes a backslash or quote. Longest first, so replacing one spelling
/// never leaves the tail of a longer one behind. Deliberate encodings such
/// as base64 are out of reach.
pub(crate) fn url_password_spellings(url: &str) -> Vec<String> {
    let decoded = url
        .parse::<postgres::Config>()
        .ok()
        .and_then(|config| String::from_utf8(config.get_password()?.to_vec()).ok());
    let written = url.split_once("://").and_then(|(_, rest)| {
        let authority = rest.split(['/', '?', '#']).next()?;
        let (userinfo, _) = authority.rsplit_once('@')?;
        Some(userinfo.split_once(':')?.1.to_string())
    });
    let mut spellings = Vec::new();
    for plain in decoded.into_iter().chain(written) {
        let json = serde_json::to_string(&plain).expect("strings serialize");
        spellings.push(json[1..json.len() - 1].to_string());
        // libpq and shell-style quoting escape only the backslash and the
        // quote character in use.
        for quote in ['\'', '"'] {
            spellings.push(
                plain
                    .replace('\\', "\\\\")
                    .replace(quote, &format!("\\{quote}")),
            );
        }
        spellings.push(plain);
    }
    spellings.retain(|spelling| !spelling.is_empty());
    spellings.sort_by(|left, right| right.len().cmp(&left.len()).then(left.cmp(right)));
    spellings.dedup();
    spellings
}

/// Scrub subprocess text before it is stored or shown: every literal
/// occurrence of a secret the caller handed that subprocess, in whatever
/// format it was printed, and then the password of any other URL.
pub(crate) fn redact_secrets(text: &str, secrets: &[String]) -> String {
    let mut redacted = text.to_string();
    for secret in secrets {
        redacted = redacted.replace(secret, "***");
    }
    redact_url_passwords(&redacted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_replaced_and_the_rest_is_preserved() {
        assert_eq!(
            redact_url_passwords(
                "psql: postgres://molds_1_ro:s3cret@127.0.0.1:5432/molds?sslmode=require failed"
            ),
            "psql: postgres://molds_1_ro:***@127.0.0.1:5432/molds?sslmode=require failed"
        );
    }

    #[test]
    fn every_url_in_a_trace_is_covered() {
        assert_eq!(
            redact_url_passwords(
                "+ psql postgresql://a:one@db/x\n+ curl https://user:two@example.com/hook\n"
            ),
            "+ psql postgresql://a:***@db/x\n+ curl https://user:***@example.com/hook\n"
        );
    }

    #[test]
    fn urls_without_a_password_are_untouched() {
        for text in [
            "https://example.com/path?to=a@b",
            "postgres://molds_1_ro@127.0.0.1/molds",
            "postgres://:@127.0.0.1/molds",
            "no url here",
        ] {
            assert_eq!(redact_url_passwords(text), text);
        }
    }
}
