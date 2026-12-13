//! Connection establishment: verified TLS, the connect timeout, TCP keepalive
//! bounds, session startup options, and the `SessionConnection` /
//! `OperationConnection` slots a caller checks a connection out of.

use crate::error::{Result, StoreError};
use molds_contract::installation_id::InstallationId;
use postgres::config::SslMode;
use postgres::{Client, Config};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;
use tokio_postgres_rustls::MakeRustlsConnect;

/// How long establishing one connection may take, from the TCP connect to the
/// end of authentication.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long an established connection survives a peer that stops
/// acknowledging TCP: the same 30 s an operation waits for a lock. These are
/// transport bounds, not statement deadlines. A server that is merely busy
/// still acknowledges, so a long statement, an idle `events --follow` wait,
/// and a write waiting on its hook are not cut. On Linux the user timeout
/// also ends a connection whose peer stops reading for that long.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
const KEEPALIVE_RETRIES: u32 = 4;
const TCP_USER_TIMEOUT: Duration = Duration::from_secs(30);

/// Connection attempts past their deadline whose peer has neither answered
/// nor closed, as (attempt, target).
static UNANSWERED: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());
/// Signalled whenever an unanswered attempt ends.
static RELEASED: Condvar = Condvar::new();
/// The most unanswered attempts one process holds. Each is a thread and a
/// socket that only its peer or the end of the process can release.
const MAX_UNANSWERED: usize = 4;
/// How long a caller waits for an unanswered attempt at its own target to end
/// before being refused.
const RELEASE_GRACE: Duration = Duration::from_millis(250);

/// Connect with verified TLS unless the URL explicitly sets `sslmode=disable`.
pub fn connect_postgres(url: &str) -> Result<Client> {
    let config: Config = url.parse()?;
    connect_config(&config)
}

/// The canonical settings molds behaves correctly under, as (name, value) in
/// PostgreSQL's configuration-file syntax. A managed role can persistently
/// change its own defaults with `ALTER ROLE ... SET`, and one holder of a
/// role's credential would otherwise break or reshape every other session of
/// that role. A direct connection pins them with startup options, which take
/// precedence over role defaults. A transaction pooler rejects those options,
/// so every transaction also sets them locally with
/// [`canonical_local_settings`]; either way molds never inherits role
/// defaults for these. Values contain no `'`.
const CANONICAL_SETTINGS: [(&str, &str); 10] = [
    ("search_path", "pg_catalog, public"),
    ("statement_timeout", "0"),
    ("lock_timeout", "0"),
    ("idle_in_transaction_session_timeout", "0"),
    ("standard_conforming_strings", "on"),
    ("TimeZone", "UTC"),
    ("DateStyle", "ISO, MDY"),
    ("IntervalStyle", "postgres"),
    ("extra_float_digits", "1"),
    ("bytea_output", "hex"),
];

/// The startup options of a direct connection: every canonical setting, plus
/// the default isolation level. That default cannot be set locally (a
/// transaction's level is fixed by the time it could run), so every molds
/// transaction also names its isolation level when it begins.
fn session_options() -> String {
    CANONICAL_SETTINGS
        .iter()
        .chain([&("default_transaction_isolation", "read committed")])
        .map(|(name, value)| format!("-c {name}={}", value.replace(' ', "\\ ")))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One statement that sets every canonical setting for the current
/// transaction only. Every store transaction runs it before anything that
/// depends on them, so a connection through a transaction pooler, which
/// carries no startup options, behaves like a direct one. A caller that needs
/// a different bound, such as a statement timeout, sets it after this.
pub(crate) fn canonical_local_settings() -> String {
    let calls = CANONICAL_SETTINGS
        .iter()
        .map(|(name, value)| format!("pg_catalog.set_config('{name}', '{value}', true)"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("select {calls}")
}

pub(crate) fn connect_config(config: &Config) -> Result<Client> {
    connect_within(config, CONNECT_TIMEOUT)
}

/// Connect, giving up when the whole establishment exceeds `timeout`.
pub(crate) fn connect_within(config: &Config, timeout: Duration) -> Result<Client> {
    let mut fallback = config.clone();
    fallback
        .connect_timeout(timeout)
        .keepalives(true)
        .keepalives_idle(KEEPALIVE_IDLE)
        .keepalives_interval(KEEPALIVE_INTERVAL)
        .keepalives_retries(KEEPALIVE_RETRIES)
        .tcp_user_timeout(TCP_USER_TIMEOUT);
    let mut enforced = fallback.clone();
    // Last value wins, so these also override options the URL carries.
    enforced.options(&match config.get_options() {
        Some(options) => format!("{options} {}", session_options()),
        None => session_options(),
    });
    // The driver's connect timeout covers each TCP attempt only. A server
    // that accepts the socket and then never answers the TLS or startup
    // exchange would hold the caller forever, so the establishment runs on
    // its own thread and the caller stops waiting at the deadline.
    //
    // The driver owns that socket and offers no way to cancel the exchange,
    // so an attempt past its deadline stays open until its peer answers or
    // closes. It is recorded as unanswered, and no further attempt at the
    // same target starts while it is: a long-lived process that keeps
    // failing to reach a silent server holds the attempts of one round, not
    // one more thread and socket per request. Other targets are unaffected
    // up to the process-wide cap.
    let target = format!("{:?} {:?}", enforced.get_hosts(), enforced.get_ports());
    {
        let unanswered = UNANSWERED.lock().expect("unanswered connection lock");
        // A peer that has just answered or closed is released as soon as its
        // attempt unwinds, so give that a moment before refusing.
        let (unanswered, _) = RELEASED
            .wait_timeout_while(unanswered, RELEASE_GRACE, |unanswered| {
                unanswered.iter().any(|(_, held)| *held == target)
            })
            .expect("unanswered connection lock");
        if unanswered.iter().any(|(_, held)| *held == target) {
            return Err(StoreError::Environment(
                "an earlier connection attempt to this database server is still unanswered; \
                 not starting another until it answers or closes, or this process restarts"
                    .to_string(),
            ));
        }
        if unanswered.len() >= MAX_UNANSWERED {
            return Err(StoreError::Environment(format!(
                "{MAX_UNANSWERED} database connection attempts are still unanswered, the most \
                 one process holds; restart this process"
            )));
        }
    }
    static NEXT_ATTEMPT: AtomicU64 = AtomicU64::new(0);
    let attempt = NEXT_ATTEMPT.fetch_add(1, Ordering::Relaxed);
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let established = establish_with_pooler_fallback(enforced, fallback);
        // Delivered under the lock, so the caller has either received this
        // or already recorded the attempt as unanswered.
        let mut unanswered = UNANSWERED.lock().expect("unanswered connection lock");
        let undelivered = sender.send(established);
        unanswered.retain(|(held, _)| *held != attempt);
        drop(unanswered);
        RELEASED.notify_all();
        // A connection nobody is waiting for any more closes here.
        drop(undelivered);
    });
    match receiver.recv_timeout(timeout) {
        Ok(established) => established,
        Err(_) => {
            let mut unanswered = UNANSWERED.lock().expect("unanswered connection lock");
            // The attempt may have finished while this caller took the lock.
            if let Ok(established) = receiver.try_recv() {
                return established;
            }
            unanswered.push((attempt, target));
            Err(StoreError::Environment(format!(
                "database connection not established within {} s",
                timeout.as_secs()
            )))
        }
    }
}

fn establish_with_pooler_fallback(enforced: Config, fallback: Config) -> Result<Client> {
    match establish(enforced) {
        Ok(client) => Ok(client),
        Err(error) if is_unsupported_startup_parameter(&error) => establish(fallback),
        Err(error) => Err(error),
    }
}

/// Transaction poolers such as PgBouncer reject startup `-c` parameters that
/// are not in `ignore_startup_parameters` with SQLSTATE `08P01` ("unsupported
/// startup parameter"). Every molds transaction also sets its canonical
/// settings locally ([`canonical_local_settings`]), so falling back to a plain
/// startup handshake is safe.
fn is_unsupported_startup_parameter(error: &StoreError) -> bool {
    match error {
        StoreError::Db(error) => {
            error.code() == Some(&postgres::error::SqlState::PROTOCOL_VIOLATION)
                && error.as_db_error().is_some_and(|db| {
                    db.message()
                        .to_ascii_lowercase()
                        .contains("startup parameter")
                })
        }
        _ => false,
    }
}

fn establish(mut config: Config) -> Result<Client> {
    if config.get_ssl_mode() == SslMode::Disable {
        return Ok(config.connect(postgres::NoTls)?);
    }
    config.ssl_mode(SslMode::Require);
    Ok(config.connect(tls_connector()?)?)
}

/// The verified-TLS connector, built once per process: loading the operating
/// system trust store costs far more than a connection (about 90 ms on macOS),
/// and a command may open several.
pub(crate) fn tls_connector() -> Result<MakeRustlsConnect> {
    // Held across the load, so threads connecting at once wait for one load
    // instead of each doing their own. A failed load stores nothing and the
    // next connection tries again.
    static CONNECTOR: Mutex<Option<MakeRustlsConnect>> = Mutex::new(None);
    let mut connector = CONNECTOR.lock().expect("TLS connector lock");
    if let Some(connector) = &*connector {
        return Ok(connector.clone());
    }
    let loaded = MakeRustlsConnect::with_native_certs()
        .map(|(connector, _load_errors)| connector)
        .map_err(|load_errors| {
            let details = load_errors
                .into_iter()
                .map(|error| error.to_string())
                .collect::<Vec<_>>()
                .join("; ");
            StoreError::TlsRoots(if details.is_empty() {
                "no certificates were found".to_string()
            } else {
                details
            })
        })?;
    Ok(connector.insert(loaded).clone())
}

/// Caller-owned slot for one authenticated connection. A failed cleanup poisons
/// the slot permanently: an uncertain operation is never reconnected or replayed.
#[derive(Default)]
pub struct SessionConnection {
    state: std::sync::Mutex<SessionConnectionState>,
}

#[derive(Default)]
struct SessionConnectionState {
    client: Option<Client>,
    failed: bool,
    borrowed: bool,
}

impl SessionConnection {
    /// A lost connection or failed reset ends the caller's session.
    pub fn failed(&self) -> bool {
        let state = self.state.lock().expect("session connection lock");
        state.failed || state.client.as_ref().is_some_and(Client::is_closed)
    }

    /// Borrow the sole connection. Neither concurrent borrowing nor reconnecting
    /// a failed slot is permitted; the caller supplies establishment and authority.
    pub fn checkout(
        self: &std::sync::Arc<Self>,
        connect: impl FnOnce() -> Result<Client>,
    ) -> Result<OperationConnection> {
        let mut state = self.state.lock().expect("session connection lock");
        if state.failed || state.client.as_ref().is_some_and(Client::is_closed) {
            return Err(StoreError::Environment(
                "session connection lost; outcome uncertain".into(),
            ));
        }
        if state.borrowed {
            return Err(StoreError::Environment(
                "session connection already in use".into(),
            ));
        }
        let client = match state.client.take() {
            Some(client) => client,
            // Establishment failure has no operation to leave uncertain. Keep
            // the slot empty so a later request can try to establish it.
            None => connect()?,
        };
        state.borrowed = true;
        Ok(OperationConnection {
            client: Some(client),
            session: Some(self.clone()),
            identity: None,
        })
    }
}

/// One operation's connection; dropping it resets session settings before reuse.
pub struct OperationConnection {
    client: Option<Client>,
    session: Option<std::sync::Arc<SessionConnection>>,
    identity: Option<(InstallationId, String)>,
}

impl From<Client> for OperationConnection {
    fn from(client: Client) -> Self {
        Self {
            client: Some(client),
            session: None,
            identity: None,
        }
    }
}

impl OperationConnection {
    /// The installation this connection reaches and the role it logged in as.
    /// Both are read from the connection itself, and the reading is kept only
    /// until the connection is next used: a check that binds an operation to
    /// an installation or a role straight after another check compares
    /// against the one reading instead of asking the database twice. Nothing
    /// outside this type can set it, and a connection checked out for a later
    /// operation is read afresh.
    pub fn identity(&mut self) -> Result<&(InstallationId, String)> {
        if self.identity.is_none() {
            self.identity = Some(crate::schema::connection_identity(self)?);
        }
        Ok(self.identity.as_ref().expect("read above"))
    }
}

impl std::ops::Deref for OperationConnection {
    type Target = Client;
    fn deref(&self) -> &Client {
        self.client.as_ref().expect("operation owns connection")
    }
}

impl std::ops::DerefMut for OperationConnection {
    fn deref_mut(&mut self) -> &mut Client {
        // Whoever gets the client can change what the connection would
        // report: an administrator's `SET SESSION AUTHORIZATION` changes its
        // login. A reading taken before that is not this connection's.
        self.identity = None;
        self.client.as_mut().expect("operation owns connection")
    }
}

impl Drop for OperationConnection {
    fn drop(&mut self) {
        if let Some(session) = &self.session {
            let mut client = self.client.take().expect("operation owns connection");
            // Transactions already finish in the store. DISCARD also removes
            // session-level settings and advisory locks set by arbitrary reads.
            // Through a transaction pooler it reaches whichever server
            // connection the pooler assigns, not necessarily the one those
            // reads ran on, so there it clears nothing they left. molds does
            // not depend on it: every transaction sets its canonical settings
            // locally and takes only transaction-scoped locks.
            let failed = client.is_closed() || client.batch_execute("DISCARD ALL").is_err();
            let mut state = session.state.lock().expect("session connection lock");
            state.borrowed = false;
            if failed {
                state.failed = true;
            } else {
                state.client = Some(client);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc::Receiver;
    use std::time::Instant;

    /// A peer that accepts and never answers. Every socket it accepts is
    /// handed to the test, which decides how long it stays open.
    fn silent_peer() -> (Config, Receiver<TcpStream>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut config = Config::new();
        config
            .host("127.0.0.1")
            .port(listener.local_addr().unwrap().port())
            .user("stall")
            .ssl_mode(SslMode::Disable);
        let (accepted, accepts) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if accepted.send(stream.unwrap()).is_err() {
                    break;
                }
            }
        });
        (config, accepts)
    }

    #[test]
    fn an_unanswered_attempt_holds_only_its_own_target_until_the_peer_lets_go() {
        let deadline = Duration::from_millis(200);
        let watchdog = Duration::from_secs(60);
        let (config, accepts) = silent_peer();
        for _ in 0..3 {
            assert!(connect_within(&config, deadline).is_err());
        }
        let held = accepts
            .recv_timeout(watchdog)
            .expect("the first attempt reaches the peer");

        let (other, other_accepts) = silent_peer();
        assert!(connect_within(&other, deadline).is_err());
        other_accepts
            .recv_timeout(watchdog)
            .expect("a different target is still attempted");

        // Once the peer lets go, the target is attempted again, and that is
        // only the second attempt ever to reach it.
        drop(held);
        let started = Instant::now();
        let _again = loop {
            assert!(connect_within(&config, deadline).is_err());
            if let Ok(stream) = accepts.recv_timeout(Duration::from_millis(50)) {
                break stream;
            }
            assert!(
                started.elapsed() < watchdog,
                "the released target was never attempted again"
            );
        };
        assert!(accepts.try_recv().is_err());
    }

    #[test]
    fn pooler_rejecting_startup_options_triggers_plain_retry() {
        use std::io::{Read, Write};

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut startup_packets = Vec::new();
            for attempt in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut len_buf = [0u8; 4];
                stream.read_exact(&mut len_buf).unwrap();
                let len = u32::from_be_bytes(len_buf) as usize;
                let mut body = vec![0u8; len.saturating_sub(4)];
                stream.read_exact(&mut body).unwrap();
                startup_packets.push(String::from_utf8_lossy(&body).into_owned());
                if attempt == 0 {
                    // PgBouncer ErrorResponse for unsupported startup parameter (SQLSTATE 08P01).
                    let payload =
                        b"SERROR\0C08P01\0Munsupported startup parameter: extra_float_digits\0\0";
                    let mut frame = vec![b'E'];
                    frame.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
                    frame.extend_from_slice(payload);
                    let _ = stream.write_all(&frame);
                } else {
                    // Reject auth cleanly after verifying fallback startup reached the server.
                    let payload = b"SERROR\0C28P01\0Mauth failed\0\0";
                    let mut frame = vec![b'E'];
                    frame.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
                    frame.extend_from_slice(payload);
                    let _ = stream.write_all(&frame);
                }
            }
            startup_packets
        });

        let mut config = Config::new();
        config
            .host("127.0.0.1")
            .port(port)
            .user("app")
            .ssl_mode(SslMode::Disable);
        let error = match connect_within(&config, Duration::from_secs(5)) {
            Ok(_) => panic!("expected auth error from mock pooler"),
            Err(error) => error,
        };
        assert!(
            error.diagnostic_message().contains("auth failed"),
            "{}",
            error.diagnostic_message()
        );
        let packets = server.join().unwrap();
        assert_eq!(packets.len(), 2);
        assert!(packets[0].contains("extra_float_digits"), "{}", packets[0]);
        assert!(!packets[1].contains("extra_float_digits"), "{}", packets[1]);
    }
}
