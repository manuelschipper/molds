//! One-shot read retry: a read-only command repeats its whole read on a new
//! connection after a transient connection failure, so a brief database
//! hiccup does not fail it at once.
//!
//! Unsupported: retrying writes, `status` probes, `events --follow`, and
//! requests inside `molds session`. Their callers own retry; a write's
//! outcome after a lost connection is uncertain, and only its idempotency key
//! can settle it.

use crate::cli_error::CliError;
use crate::config::RuntimeConfig;
use std::time::{Duration, Instant};

/// The longest pause before each retry of a one-shot read. Each pause is
/// jittered between half of it and all of it, so readers that failed together
/// do not reconnect together; the pauses total at most 1.4 s.
const READ_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
];

/// No retry starts later than this after the read began. A login the server
/// cancels at its 5 s authentication timeout is retried once, not three
/// times over.
const READ_RETRY_WINDOW: Duration = Duration::from_secs(6);

/// Runs a one-shot read, repeating it after a transient connection failure
/// (`StoreError::is_transient_connection_failure`). The last failure is
/// returned unchanged, with the error class and recovery text of a single
/// attempt. Inside `molds session` the read runs once.
pub(crate) fn retry_one_shot_read<T>(
    config: &RuntimeConfig,
    read: impl FnMut() -> Result<T, CliError>,
) -> Result<T, CliError> {
    if config.in_session() {
        let mut read = read;
        return read();
    }
    retry_transient_read(read)
}

fn retry_transient_read<T>(mut read: impl FnMut() -> Result<T, CliError>) -> Result<T, CliError> {
    let started = Instant::now();
    let mut delays = READ_RETRY_DELAYS.iter();
    loop {
        let error = match read() {
            Err(error) if error.is_transient_connection_failure() => error,
            result => return result,
        };
        let Some(delay) = delays.next() else {
            return Err(error);
        };
        let delay = jittered_read_retry_delay(*delay);
        // The retry starts after the pause, so the pause counts against the
        // window.
        if started.elapsed() + delay >= READ_RETRY_WINDOW {
            return Err(error);
        }
        std::thread::sleep(delay);
    }
}

/// A pause between half of `delay` and all of it.
fn jittered_read_retry_delay(delay: Duration) -> Duration {
    let half = delay / 2;
    // Without randomness the full pause still bounds the retry.
    let fraction = f64::from(getrandom::u32().unwrap_or(u32::MAX)) / f64::from(u32::MAX);
    half + half.mul_f64(fraction)
}

#[cfg(test)]
mod tests {
    use super::*;
    use molds_contract::exit::Exit;
    use std::net::TcpListener;

    /// A real refused connection: a port nothing listens on any more.
    fn refused_connection() -> CliError {
        let port = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        molds_store::connect_postgres(&format!(
            "postgres://reader:secret@127.0.0.1:{port}/molds?sslmode=disable"
        ))
        .err()
        .expect("nothing listens on a released port")
        .into()
    }

    #[test]
    fn a_read_repeats_only_transient_connection_failures_and_returns_the_last() {
        let mut attempts = 0;
        let refused = retry_transient_read(|| -> Result<(), CliError> {
            attempts += 1;
            Err(refused_connection())
        })
        .unwrap_err();
        assert_eq!(attempts, 1 + READ_RETRY_DELAYS.len());
        assert_eq!(refused.exit, Exit::Environment);
        assert!(refused.is_transient_connection_failure());

        let mut attempts = 0;
        let recovered = retry_transient_read(|| {
            attempts += 1;
            if attempts == 1 {
                Err(refused_connection())
            } else {
                Ok("read")
            }
        });
        assert_eq!(recovered.unwrap(), "read");

        let mut attempts = 0;
        let invalid = retry_transient_read(|| -> Result<(), CliError> {
            attempts += 1;
            Err(CliError::invalid("not a connection failure"))
        });
        assert!(invalid.is_err());
        assert_eq!(attempts, 1);
    }
}
