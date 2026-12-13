use crate::cli_error::CliError;
use molds_contract::doc::DOCUMENT_MAX_BYTES;
use std::cell::RefCell;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Raw `--stdin`/`--file` input bound for `apply` (8 MiB): twice
/// `DOCUMENT_MAX_BYTES` to leave room for headers, edge lines, markers,
/// escaping, and CRLF.
pub(crate) const APPLY_INPUT_MAX_BYTES: usize = 2 * DOCUMENT_MAX_BYTES;
/// Raw `--stdin`/`--file` input bound for `section set` and `section append`
/// (8 MiB): twice `DOCUMENT_MAX_BYTES` to leave room for CRLF and blank-line
/// normalization.
pub(crate) const SECTION_INPUT_MAX_BYTES: usize = 2 * DOCUMENT_MAX_BYTES;
/// Raw `--stdin`/`--file` input bound for `batch` (16 MiB).
pub(crate) const BATCH_INPUT_MAX_BYTES: usize = 4 * DOCUMENT_MAX_BYTES;

thread_local! {
    /// Temporary file backing a `molds session` request's `--stdin` payload so
    /// diagnostics still report `--stdin` rather than the internal temp path.
    static SESSION_STDIN_PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub(crate) struct SessionStdinGuard {
    previous: Option<PathBuf>,
}

impl SessionStdinGuard {
    pub(crate) fn new(path: &Path) -> Self {
        let previous =
            SESSION_STDIN_PATH.with(|slot| slot.borrow_mut().replace(path.to_path_buf()));
        Self { previous }
    }
}

impl Drop for SessionStdinGuard {
    fn drop(&mut self) {
        SESSION_STDIN_PATH.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

/// Reads the content a command accepts through `--stdin` or `--file`.
///
/// Every failure is caller input and exits `invalid`; file failures name the
/// path. `max_bytes` is the documented byte bound, enforced before database
/// work.
pub(crate) fn read_input_bytes(
    stdin: bool,
    file: Option<&Path>,
    max_bytes: usize,
    what: &str,
) -> Result<Vec<u8>, CliError> {
    let source = input_source_label(stdin, file);
    if stdin {
        read_input_source(io::stdin().lock(), max_bytes, what, &source)
    } else {
        let path = file.expect("clap requires --stdin or --file");
        let file = fs::File::open(path).map_err(|error| {
            CliError::invalid(format!("could not read {what} from {source}: {error}"))
        })?;
        read_input_source(file, max_bytes, what, &source)
    }
}

/// Names an input source in diagnostics: `--stdin` or `--file "PATH"`.
pub(crate) fn input_source_label(stdin: bool, file: Option<&Path>) -> String {
    if stdin {
        "--stdin".to_string()
    } else {
        let path = file.expect("clap requires --stdin or --file");
        let is_session_stdin =
            SESSION_STDIN_PATH.with(|slot| slot.borrow().as_deref() == Some(path));
        if is_session_stdin {
            "--stdin".to_string()
        } else {
            format!("--file {path:?}")
        }
    }
}

/// [`read_input_bytes`] for content that must be UTF-8 text.
pub(crate) fn read_input_text(
    stdin: bool,
    file: Option<&Path>,
    max_bytes: usize,
    what: &str,
) -> Result<String, CliError> {
    String::from_utf8(read_input_bytes(stdin, file, max_bytes, what)?).map_err(|error| {
        let source = input_source_label(stdin, file);
        CliError::invalid(format!("{what} from {source} is not UTF-8: {error}"))
    })
}

/// Rejects input longer than `max_bytes`, stating the bound. `source` names
/// where the input came from, such as `--stdin` or `argument`.
pub(crate) fn reject_oversized_input(
    len: usize,
    max_bytes: usize,
    what: &str,
    source: &str,
) -> Result<(), CliError> {
    if len > max_bytes {
        let bound = if max_bytes.is_multiple_of(1024 * 1024) {
            format!("{} MiB", max_bytes / (1024 * 1024))
        } else {
            format!("{} KiB", max_bytes / 1024)
        };
        return Err(CliError::invalid(format!(
            "{what} from {source} exceeds {bound}"
        )));
    }
    Ok(())
}

fn read_input_source(
    reader: impl Read,
    max_bytes: usize,
    what: &str,
    source: &str,
) -> Result<Vec<u8>, CliError> {
    // One byte past the bound is enough to detect overflow without reading
    // an unbounded source into memory.
    let limit = max_bytes as u64 + 1;
    let mut bytes = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            CliError::invalid(format!("could not read {what} from {source}: {error}"))
        })?;
    reject_oversized_input(bytes.len(), max_bytes, what, source)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bounded_reader_stops_after_the_overflow_detection_byte() {
        let mut input = Cursor::new(vec![b' '; 1024 + 2]);
        let error = read_input_source(&mut input, 1024, "input", "--stdin").unwrap_err();
        assert!(error.render(false).contains("1 KiB"));
        assert_eq!(input.position(), 1024 + 1);

        let error = reject_oversized_input(
            APPLY_INPUT_MAX_BYTES + 1,
            APPLY_INPUT_MAX_BYTES,
            "document",
            "--stdin",
        )
        .unwrap_err();
        assert!(error.render(false).contains("8 MiB"));
    }

    #[test]
    fn session_stdin_guard_reports_stdin_instead_of_temp_path() {
        let path = Path::new("/tmp/molds-session-stdin-test");
        assert_eq!(
            input_source_label(false, Some(path)),
            format!("--file {path:?}")
        );
        {
            let _guard = SessionStdinGuard::new(path);
            assert_eq!(input_source_label(false, Some(path)), "--stdin");
        }
        assert_eq!(
            input_source_label(false, Some(path)),
            format!("--file {path:?}")
        );
    }
}
