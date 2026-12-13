//! The pinned PostgreSQL archive local mode installs: fetched from the shared
//! PostgreSQL download cache when a verified copy is there, otherwise
//! downloaded with a stall timeout and stored in that cache.
//!
//! The cache (`MOLDS_POSTGRES_CACHE_DIR`, by default the platform cache
//! directory's `molds`) is shared by every molds home on the machine. Each
//! archive is keyed by PostgreSQL version and pinned digest, re-hashed on every
//! use, and published by rename, so a reader never sees a partial file and two
//! `init` processes downloading at once each publish a complete verified copy.
//! Unpacking stays per home, in `local_postgres.rs`.

use crate::config::ConfigError;
use directories::BaseDirs;
use molds_contract::name;
use molds_contract::sha256::Sha256Digest;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, NextTimeout, RustlsConnector,
    SocksConnector, TcpConnector, Transport,
};

/// How long a PostgreSQL download may go without receiving a byte, from the
/// request (DNS lookup, connect, TLS, and response headers included) through
/// the last body byte, before it fails. A slow link keeps making progress; a
/// dead one does not. Total download time is not capped.
pub(crate) const POSTGRES_DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// The most bytes a PostgreSQL archive may have, downloaded or cached. The
/// pinned jars are tens of megabytes; this only stops an unbounded response or
/// file from exhausting memory before the digest check rejects it.
const POSTGRES_ARCHIVE_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// One PostgreSQL archive molds pins: where to download it and the SHA-256 it
/// must have.
pub(crate) struct PinnedPostgresArchive {
    pub(crate) url: String,
    /// File name in the PostgreSQL download cache, unique per PostgreSQL
    /// version, platform, and pinned digest.
    pub(crate) cache_file_name: String,
    pub(crate) digest: Sha256Digest,
}

/// The PostgreSQL download cache directory: `MOLDS_POSTGRES_CACHE_DIR` when set
/// and non-empty, otherwise `molds` in the platform cache directory
/// (`$XDG_CACHE_HOME` or `~/.cache` on Linux, `~/Library/Caches` on macOS).
pub(crate) fn postgres_download_cache_dir() -> Result<PathBuf, ConfigError> {
    match std::env::var_os(name::MOLDS_POSTGRES_CACHE_DIR) {
        Some(directory) if !directory.is_empty() => Ok(PathBuf::from(directory)),
        _ => BaseDirs::new()
            .map(|base| base.cache_dir().join(name::NAME))
            .ok_or(ConfigError::MissingConfigDirectory),
    }
}

/// Progress milestones reported while fetching a pinned PostgreSQL archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PostgresDownloadProgress {
    /// No verified copy was in the cache; a network download is starting.
    Downloading,
    /// The archive finished downloading and matched its pinned SHA-256 digest.
    DownloadedAndVerified,
    /// An existing cached archive matched its pinned SHA-256 digest.
    VerifiedFromCache,
}

/// The archive's bytes, verified against its pinned digest: the cached copy in
/// `cache_dir` when it matches, otherwise a fresh download that then replaces
/// the cached copy. A cached file that is partial, oversized, or has another
/// digest is never returned. Reports cache hit, download start, and digest
/// verification milestones through `on_progress`.
pub(crate) fn fetch_pinned_postgres_archive(
    archive: &PinnedPostgresArchive,
    cache_dir: &Path,
    stall_timeout: Duration,
    mut on_progress: impl FnMut(PostgresDownloadProgress),
) -> Result<Vec<u8>, ConfigError> {
    let cache_file = cache_dir.join(&archive.cache_file_name);
    if let Some(bytes) = read_verified_cached_archive(&cache_file, &archive.digest)? {
        on_progress(PostgresDownloadProgress::VerifiedFromCache);
        return Ok(bytes);
    }
    on_progress(PostgresDownloadProgress::Downloading);
    let bytes = download_with_stall_timeout(&archive.url, stall_timeout)
        .map_err(|error| download_failure(&archive.url, error))?;
    let actual = archive_digest(&bytes);
    if actual != archive.digest {
        return Err(failure(format!(
            "{} has {actual}, but molds pins {}; nothing was installed",
            archive.url, archive.digest
        )));
    }
    store_cached_archive(cache_dir, &cache_file, &bytes)?;
    on_progress(PostgresDownloadProgress::DownloadedAndVerified);
    Ok(bytes)
}

fn archive_digest(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::from_sha256_bytes(Sha256::digest(bytes).into())
}

/// The cached archive's bytes when the file exists and matches `digest`.
fn read_verified_cached_archive(
    cache_file: &Path,
    digest: &Sha256Digest,
) -> Result<Option<Vec<u8>>, ConfigError> {
    let file = match fs::File::open(cache_file) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(cache_failure("could not read", cache_file, error)),
    };
    let mut bytes = Vec::new();
    file.take(POSTGRES_ARCHIVE_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| cache_failure("could not read", cache_file, error))?;
    let verified =
        bytes.len() as u64 <= POSTGRES_ARCHIVE_MAX_BYTES && archive_digest(&bytes) == *digest;
    Ok(verified.then_some(bytes))
}

/// Publish a verified archive by writing a temporary file in the cache
/// directory and renaming it over `cache_file`, so concurrent readers see the
/// previous file or the complete new one, never a partial write.
fn store_cached_archive(
    cache_dir: &Path,
    cache_file: &Path,
    bytes: &[u8],
) -> Result<(), ConfigError> {
    fs::create_dir_all(cache_dir)
        .map_err(|error| cache_failure("could not create", cache_dir, error))?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".postgres-download.")
        .suffix(".partial")
        .tempfile_in(cache_dir)
        .map_err(|error| cache_failure("could not write to", cache_dir, error))?;
    temporary
        .write_all(bytes)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|error| cache_failure("could not write to", cache_dir, error))?;
    temporary
        .persist(cache_file)
        .map_err(|error| cache_failure("could not write", cache_file, error.error))?;
    Ok(())
}

/// Why a PostgreSQL download failed, before it becomes a [`ConfigError`].
#[derive(Debug)]
enum PostgresDownloadError {
    /// Nothing moved on the connection for this long.
    Stalled(Duration),
    Failed(String),
}

/// When the download last made progress: connected, sent request bytes, or
/// received any bytes, TLS handshake and response headers included.
#[derive(Debug)]
struct DownloadActivity {
    last_progress: Mutex<Instant>,
}

impl DownloadActivity {
    fn record_progress(&self) {
        *self
            .last_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn idle_for(&self) -> Duration {
        self.last_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed()
    }
}

/// Wraps the plain or proxied socket, below TLS, so every byte the
/// connection moves records progress: the TLS handshake, the request, the
/// response headers, and the body.
#[derive(Debug)]
struct DownloadActivityConnector {
    activity: Arc<DownloadActivity>,
}

impl<In: Transport> Connector<In> for DownloadActivityConnector {
    type Out = DownloadActivityTransport;

    fn connect(
        &self,
        _: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        Ok(chained.map(|transport| {
            self.activity.record_progress();
            DownloadActivityTransport {
                inner: transport.boxed(),
                activity: Arc::clone(&self.activity),
            }
        }))
    }
}

#[derive(Debug)]
struct DownloadActivityTransport {
    inner: Box<dyn Transport>,
    activity: Arc<DownloadActivity>,
}

impl Transport for DownloadActivityTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.inner.transmit_output(amount, timeout)?;
        self.activity.record_progress();
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let received = self.inner.await_input(timeout)?;
        if received {
            self.activity.record_progress();
        }
        Ok(received)
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

/// ureq's default connector chain (SOCKS proxy, HTTP CONNECT proxy, TCP, then
/// rustls), with [`DownloadActivityConnector`] between the socket and TLS.
fn download_agent(activity: &Arc<DownloadActivity>) -> ureq::Agent {
    let connector = ()
        .chain(SocksConnector::default())
        .chain(ConnectProxyConnector::default())
        .chain(TcpConnector::default())
        .chain(DownloadActivityConnector {
            activity: Arc::clone(activity),
        })
        .chain(RustlsConnector::default());
    ureq::Agent::with_parts(
        ureq::config::Config::default(),
        connector,
        DefaultResolver::default(),
    )
}

/// What the download thread reports to the thread that waits on it.
enum DownloadOutcome {
    Bytes(Vec<u8>),
    Finished,
    Failed(String),
}

/// Download `url` whole, failing once `stall_timeout` passes with no progress
/// on the connection ([`DownloadActivity`]).
///
/// ureq's own timeouts bound phases (connect, headers, whole body), not the
/// time between reads, so a separate thread runs the request while this one
/// watches its progress. A stalled request thread is left blocked: the failed
/// command exits soon after, and its next send fails once this side returns.
fn download_with_stall_timeout(
    url: &str,
    stall_timeout: Duration,
) -> Result<Vec<u8>, PostgresDownloadError> {
    let activity = Arc::new(DownloadActivity {
        last_progress: Mutex::new(Instant::now()),
    });
    let agent = download_agent(&activity);
    let (sender, receiver) = mpsc::sync_channel(16);
    let request_url = url.to_string();
    std::thread::Builder::new()
        .name("postgres-download".to_string())
        .spawn(move || {
            let mut body = match agent.get(&request_url).call() {
                Ok(response) => response.into_body().into_reader(),
                Err(error) => {
                    let _ = sender.send(DownloadOutcome::Failed(error.to_string()));
                    return;
                }
            };
            let mut buffer = vec![0_u8; 64 * 1024];
            loop {
                let outcome = match body.read(&mut buffer) {
                    Ok(0) => DownloadOutcome::Finished,
                    Ok(read) => DownloadOutcome::Bytes(buffer[..read].to_vec()),
                    Err(error) => DownloadOutcome::Failed(error.to_string()),
                };
                let last = !matches!(outcome, DownloadOutcome::Bytes(_));
                if sender.send(outcome).is_err() || last {
                    return;
                }
            }
        })
        .map_err(|error| {
            PostgresDownloadError::Failed(format!("could not start the download: {error}"))
        })?;
    let mut archive = Vec::new();
    loop {
        let idle = activity.idle_for();
        if idle >= stall_timeout {
            return Err(PostgresDownloadError::Stalled(stall_timeout));
        }
        match receiver.recv_timeout(stall_timeout - idle) {
            Ok(DownloadOutcome::Bytes(bytes)) => {
                archive.extend_from_slice(&bytes);
                if archive.len() as u64 > POSTGRES_ARCHIVE_MAX_BYTES {
                    return Err(PostgresDownloadError::Failed(format!(
                        "the response exceeds {POSTGRES_ARCHIVE_MAX_BYTES} bytes"
                    )));
                }
            }
            Ok(DownloadOutcome::Finished) => return Ok(archive),
            Ok(DownloadOutcome::Failed(message)) => {
                return Err(PostgresDownloadError::Failed(message));
            }
            // Recheck the connection's progress, which can be more recent
            // than the last body chunk.
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(PostgresDownloadError::Failed(
                    "the download thread stopped".to_string(),
                ));
            }
        }
    }
}

fn download_failure(url: &str, error: PostgresDownloadError) -> ConfigError {
    let reason = match error {
        PostgresDownloadError::Stalled(stall_timeout) => {
            format!("nothing arrived for {stall_timeout:?}")
        }
        PostgresDownloadError::Failed(message) => message,
    };
    failure(format!(
        "downloading {url} failed: {reason}. Check the network or proxy and run \
         `molds init` again, or provide PostgreSQL yourself and set MOLDS_ADMIN_URL \
         (see `molds docs setup`)"
    ))
}

fn cache_failure(action: &str, path: &Path, error: std::io::Error) -> ConfigError {
    failure(format!(
        "{action} the PostgreSQL download cache {}: {error}; set {} to a writable directory",
        path.display(),
        name::MOLDS_POSTGRES_CACHE_DIR
    ))
}

fn failure(message: String) -> ConfigError {
    ConfigError::LocalPostgres(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::net::TcpStream;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Read one HTTP request's head, up to its blank line.
    fn read_request(stream: &mut TcpStream) {
        let mut request = Vec::new();
        let mut byte = [0_u8; 1];
        while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
            request.push(byte[0]);
        }
    }

    /// Run the download on its own thread, so a downloader that never gives up
    /// fails the test after `bound` instead of hanging it.
    fn download_within(
        url: &str,
        stall_timeout: Duration,
        bound: Duration,
    ) -> Result<Vec<u8>, PostgresDownloadError> {
        let (sender, receiver) = mpsc::channel();
        let url = url.to_string();
        std::thread::spawn(move || {
            let _ = sender.send(download_with_stall_timeout(&url, stall_timeout));
        });
        receiver
            .recv_timeout(bound)
            .expect("the download neither finished nor failed within the bound")
    }

    /// A loopback HTTP server that answers every request with `body` and
    /// counts the requests it served.
    fn serve_archive(body: &'static [u8]) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/postgres.jar", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let served = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                served.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    read_request(&mut stream);
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    stream.write_all(body).unwrap();
                });
            }
        });
        (url, requests)
    }

    fn pinned(url: String, body: &[u8]) -> PinnedPostgresArchive {
        PinnedPostgresArchive {
            url,
            cache_file_name: "postgresql-test.jar".to_string(),
            digest: archive_digest(body),
        }
    }

    const ARCHIVE: &[u8] = b"pinned PostgreSQL archive bytes";

    #[test]
    fn stalled_download_fails_within_the_stall_timeout() {
        // Accepts the connection and reads the request, then never answers:
        // the shape of the download that hung `init` for days.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/postgres.jar", listener.local_addr().unwrap());
        let (request_received, received) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            // The channel keeps the connection open while the test runs.
            request_received.send(stream).unwrap();
        });
        let stall_timeout = Duration::from_millis(300);
        let started = Instant::now();
        let result = download_within(&url, stall_timeout, Duration::from_secs(10));
        let elapsed = started.elapsed();
        let _connection = received
            .recv_timeout(Duration::from_secs(1))
            .expect("the server never received the request");
        assert!(
            matches!(result, Err(PostgresDownloadError::Stalled(_))),
            "{result:?}"
        );
        assert!(elapsed >= stall_timeout, "failed after {elapsed:?}");
    }

    #[test]
    fn slow_download_that_keeps_arriving_outlives_the_stall_timeout() {
        // Response header and body bytes arrive 150 ms apart, so the header
        // alone takes longer than the 600 ms stall timeout: slow, not stalled.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/postgres.jar", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            let mut response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                ARCHIVE.len()
            )
            .into_bytes();
            response.extend_from_slice(ARCHIVE);
            for piece in response.chunks(8) {
                stream.write_all(piece).unwrap();
                stream.flush().unwrap();
                std::thread::sleep(Duration::from_millis(150));
            }
        });
        let started = Instant::now();
        let result = download_within(&url, Duration::from_millis(600), Duration::from_secs(10));
        assert_eq!(result.unwrap(), ARCHIVE);
        assert!(started.elapsed() > Duration::from_millis(600));
    }

    #[test]
    fn cache_hit_skips_the_download_and_miss_fills_the_cache() {
        let (url, requests) = serve_archive(ARCHIVE);
        let cache = tempfile::tempdir().unwrap();
        let archive = pinned(url, ARCHIVE);

        let mut events = Vec::new();
        let downloaded = fetch_pinned_postgres_archive(
            &archive,
            cache.path(),
            Duration::from_secs(10),
            |event| events.push(event),
        );
        assert_eq!(downloaded.unwrap(), ARCHIVE);
        assert_eq!(
            events,
            [
                PostgresDownloadProgress::Downloading,
                PostgresDownloadProgress::DownloadedAndVerified,
            ]
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert_eq!(
            fs::read(cache.path().join(&archive.cache_file_name)).unwrap(),
            ARCHIVE
        );

        events.clear();
        let cached = fetch_pinned_postgres_archive(
            &archive,
            cache.path(),
            Duration::from_secs(10),
            |event| events.push(event),
        );
        assert_eq!(cached.unwrap(), ARCHIVE);
        assert_eq!(events, [PostgresDownloadProgress::VerifiedFromCache]);
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "a verified cache hit must not download"
        );
    }

    #[test]
    fn corrupt_or_partial_cached_archive_is_replaced_never_returned() {
        let (url, requests) = serve_archive(ARCHIVE);
        let cache = tempfile::tempdir().unwrap();
        let archive = pinned(url, ARCHIVE);
        let cache_file = cache.path().join(&archive.cache_file_name);
        for corrupt in [&b"tampered archive bytes!!!!!!!!!"[..], &ARCHIVE[..10]] {
            fs::write(&cache_file, corrupt).unwrap();
            let fetched = fetch_pinned_postgres_archive(
                &archive,
                cache.path(),
                Duration::from_secs(10),
                |_| {},
            );
            assert_eq!(fetched.unwrap(), ARCHIVE);
            assert_eq!(fs::read(&cache_file).unwrap(), ARCHIVE);
        }
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn download_with_another_digest_is_refused_and_not_cached() {
        let (url, _) = serve_archive(b"some other archive");
        let cache = tempfile::tempdir().unwrap();
        let archive = pinned(url, ARCHIVE);
        let error =
            fetch_pinned_postgres_archive(&archive, cache.path(), Duration::from_secs(10), |_| {})
                .unwrap_err();
        assert!(
            error.to_string().contains("nothing was installed"),
            "{error}"
        );
        assert_eq!(fs::read_dir(cache.path()).unwrap().count(), 0);
    }

    #[test]
    fn concurrent_downloads_each_succeed_and_leave_one_verified_archive() {
        let (url, _) = serve_archive(ARCHIVE);
        let cache = tempfile::tempdir().unwrap();
        let archive = Arc::new(pinned(url, ARCHIVE));
        let start = Arc::new(Barrier::new(4));
        let writers: Vec<_> = (0..4)
            .map(|_| {
                let archive = Arc::clone(&archive);
                let start = Arc::clone(&start);
                let cache = cache.path().to_path_buf();
                std::thread::spawn(move || {
                    start.wait();
                    fetch_pinned_postgres_archive(&archive, &cache, Duration::from_secs(10), |_| {})
                })
            })
            .collect();
        for writer in writers {
            assert_eq!(writer.join().unwrap().unwrap(), ARCHIVE);
        }
        let names: Vec<_> = fs::read_dir(cache.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [archive.cache_file_name.as_str()]);
        assert_eq!(
            fs::read(cache.path().join(&archive.cache_file_name)).unwrap(),
            ARCHIVE
        );
    }
}
