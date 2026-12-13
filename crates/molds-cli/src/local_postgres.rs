//! Local mode: a private PostgreSQL that molds downloads, creates, and starts
//! for one OS user, so `molds init` needs no administrator URL.
//!
//! Everything lives under `~/.molds/postgres`: the pinned binaries, unpacked
//! from an archive `postgres_download.rs` fetches through the shared PostgreSQL
//! download cache, in a
//! directory named for their version, the cluster in `data`, its superuser URL
//! in the owner-only `admin-url`, and the server log. The server listens on
//! 127.0.0.1 only, on a port chosen when the cluster is created, with Unix
//! sockets disabled: a socket URL has no host, which role URL derivation needs,
//! and macOS caps socket paths at 103 bytes.

use crate::config::ConfigError;
use crate::owner_only_permissions::{set_owner_only_dir, set_owner_only_file};
use crate::postgres_download::{
    POSTGRES_DOWNLOAD_STALL_TIMEOUT, PinnedPostgresArchive, PostgresDownloadProgress,
    fetch_pinned_postgres_archive, postgres_download_cache_dir,
};
use fs2::FileExt;
use molds_contract::sha256::Sha256Digest;
use std::fs;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

/// PostgreSQL 16, the major version conformance runs, as built by zonky's
/// embedded-postgres-binaries: each build bundles the libraries it links, so
/// it needs nothing installed beyond the operating system (glibc 2.25 or newer
/// on Linux). Release binaries on Linux are static musl, so target_env is not
/// restricted here; the host OS still supplies glibc for the downloaded
/// PostgreSQL binaries. Each platform's Maven Central jar, which holds one
/// xz-compressed tar, is pinned by its SHA-256.
const VERSION: &str = "16.16.0";

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const ARCHIVE: Option<(&str, &str)> = Some((
    "darwin-arm64v8",
    "f8c8cbd962a25a15e918fe094813a9ad48e6c99e0c9e93a1cf98b986cb840dd7",
));
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const ARCHIVE: Option<(&str, &str)> = Some((
    "darwin-amd64",
    "551a49cfc9997905b271bc49e06e5e55f2874e1606d8ff88993700520addab30",
));
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const ARCHIVE: Option<(&str, &str)> = Some((
    "linux-arm64v8",
    "7cdd4ec403fda0ddfceca8862efad3b319b2e45bf7bee63235c632b8d45e3536",
));
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ARCHIVE: Option<(&str, &str)> = Some((
    "linux-amd64",
    "585c1697098e5fbc8716b26901cdb3a829e6f3be5b5efa13dfe87b7e5cc55f5b",
));
#[cfg(not(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
)))]
const ARCHIVE: Option<(&str, &str)> = None;

/// The database molds is installed into; `initdb` creates only `postgres`.
const DATABASE: &str = "molds";
const SUPERUSER: &str = "postgres";
/// `ps` flags local mode uses to inspect a recorded postmaster PID's full command line.
const PS_COMMAND_OPTIONS: &[&str] = &["-ww", "-o", "command="];

pub(crate) struct LocalPostgres {
    root: PathBuf,
}

impl LocalPostgres {
    pub(crate) fn new(config_dir: &Path) -> LocalPostgres {
        LocalPostgres {
            root: config_dir.join("postgres"),
        }
    }

    /// Whether `init` has created the cluster.
    fn exists(&self) -> bool {
        self.data().is_dir()
    }

    /// Whether `url` names this cluster: it exists and the URL targets its
    /// loopback port. A credential file naming any other database belongs to
    /// the user, and local mode neither starts a server for it nor replaces it.
    pub(crate) fn owns(&self, url: &str) -> Result<bool, ConfigError> {
        if !self.exists() {
            return Ok(false);
        }
        let port = self.port()?;
        Ok(url.parse::<postgres::Config>().is_ok_and(|config| {
            config.get_hosts() == [postgres::config::Host::Tcp("127.0.0.1".to_string())]
                && config.get_ports() == [port]
        }))
    }

    /// Install the binaries, create the cluster, and start it, as needed, and
    /// return its superuser URL.
    pub(crate) fn prepare(&self, on_progress: &mut dyn FnMut(&str)) -> Result<String, ConfigError> {
        self.prepare_with_ps(Path::new("ps"), on_progress)
    }

    fn prepare_with_ps(
        &self,
        ps_program: &Path,
        on_progress: &mut dyn FnMut(&str),
    ) -> Result<String, ConfigError> {
        check_local_ps(ps_program)?;
        fs::create_dir_all(&self.root)?;
        set_owner_only_dir(&self.root)?;
        let _lock = self.lock()?;
        self.remove_interrupted()?;
        if !self.exists() {
            self.install(on_progress)?;
            self.create(on_progress)?;
        } else {
            // Clear a stale PID from a reboot before judging whether this
            // cluster is running, so a recycled PID plus another listener on
            // the same port cannot trick `init` into connecting as superuser.
            self.clear_stale_pid_file()?;
            if !self.running()? && port_taken(self.port()?) {
                self.move_port()?;
            }
        }
        self.ensure_running_locked(on_progress)?;
        let admin_url = self.admin_url()?;
        log_slow_statements(&admin_url)?;
        Ok(admin_url)
    }

    /// Start the cluster when it is not running, such as after a reboot.
    /// Every start happens under the lock, so a command never connects to a
    /// server another command is still starting.
    pub(crate) fn ensure_running(&self) -> Result<(), ConfigError> {
        let _lock = self.lock()?;
        self.ensure_running_locked(&mut |_| {})
    }

    pub(crate) fn stop(&self) -> Result<(), ConfigError> {
        self.require_cluster()?;
        let _lock = self.lock()?;
        self.stop_locked()?;
        Ok(())
    }

    /// Keep every molds start out until the cold copy and any restart finish.
    /// The temporary file is owner-only from creation and publication cannot
    /// replace a destination another process created during the copy.
    pub(crate) fn backup(&self, destination: &Path) -> Result<bool, ConfigError> {
        self.require_cluster()?;
        let _lock = self.lock()?;
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if parent
            .canonicalize()?
            .starts_with(self.data().canonicalize()?)
        {
            return Err(ConfigError::InvalidLocalBackupDestination(
                "the backup file must be outside the PostgreSQL data directory".to_string(),
            ));
        }
        self.admin_url()?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        let was_running = self.stop_locked()?;
        let copied = (|| -> Result<(), ConfigError> {
            let mut archive = tar::Builder::new(temporary.as_file_mut());
            archive.follow_symlinks(false);
            archive.append_dir_all("data", self.data())?;
            archive.append_path_with_name(self.admin_url_file(), "admin-url")?;
            archive.finish()?;
            drop(archive);
            temporary.as_file().sync_all()?;
            Ok(())
        })();
        let restarted = if was_running {
            self.ensure_running_locked(&mut |_| {})
        } else {
            Ok(())
        };
        // Report both failures: a failed copy must never conceal a server that
        // could not be returned to its previous state.
        if let Err(error) = restarted {
            let copy_status = match &copied {
                Ok(()) => "copy completed but was not published".to_string(),
                Err(error) => format!("copy failed: {error}"),
            };
            return Err(failure(format!(
                "backup {copy_status}; restarting the local PostgreSQL failed: {error}"
            )));
        }
        copied.map_err(|error| {
            failure(format!(
                "could not write backup {}: {error}",
                destination.display()
            ))
        })?;
        temporary.persist_noclobber(destination).map_err(|error| {
            failure(format!(
                "could not publish backup {}: {}",
                destination.display(),
                error.error
            ))
        })?;
        Ok(was_running)
    }

    fn require_cluster(&self) -> Result<(), ConfigError> {
        if !self.exists() {
            return Err(failure(
                "no local cluster; `molds local` only manages PostgreSQL created by \
                 `molds init` without injected database URLs"
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn stop_locked(&self) -> Result<bool, ConfigError> {
        self.clear_stale_pid_file()?;
        let Some(pid) = self.recorded_pid() else {
            return Ok(false);
        };
        // Check the postmaster itself, not its port: it can still be alive
        // while its listener is unavailable. Never copy such a live cluster.
        // SAFETY: the PID is positive; signal 0 checks liveness only.
        if unsafe { libc::kill(pid, 0) } != 0 {
            let error = std::io::Error::last_os_error();
            return if error.raw_os_error() == Some(libc::ESRCH) {
                Ok(false)
            } else {
                Err(error.into())
            };
        }
        let process = run_ps(pid, PS_COMMAND_OPTIONS)?;
        let command = String::from_utf8_lossy(&process.stdout);
        let postgres = command
            .trim()
            .strip_suffix(&format!(" -D {}", self.data().display()))
            .map(Path::new)
            .filter(|postgres| {
                process.status.success() && postgres.file_name() == Some("postgres".as_ref())
            });
        let Some(postgres) = postgres else {
            return Err(failure(format!(
                "cannot verify the local PostgreSQL process with `ps -ww -o command= -p {pid}`. \
                 Nothing was stopped or copied."
            )));
        };
        // Stop with the binaries that started it: after a release pins a newer
        // minor version, the running server's version directory is the old one.
        self.pg_ctl_at(&postgres.with_file_name("pg_ctl"), &self.data(), "stop")?;
        Ok(true)
    }

    fn ensure_running_locked(&self, on_progress: &mut dyn FnMut(&str)) -> Result<(), ConfigError> {
        self.clear_stale_pid_file()?;
        if self.running()? {
            return Ok(());
        }
        let port = self.port()?;
        if port_taken(port) {
            return Err(failure(format!(
                "another process holds port {port} on 127.0.0.1; run `molds init` to move the \
                 local PostgreSQL to a free port"
            )));
        }
        // A molds release that pins a newer minor version installs it here,
        // not while the running server serves commands.
        self.install(on_progress)?;
        self.pg_ctl(&self.data(), "start")?;
        on_progress("Local database started");
        Ok(())
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn admin_url_file(&self) -> PathBuf {
        self.root.join("admin-url")
    }

    fn log_file(&self) -> PathBuf {
        self.root.join("postgres.log")
    }

    fn program(&self, name: &str) -> PathBuf {
        self.root.join(VERSION).join("bin").join(name)
    }

    fn lock(&self) -> Result<fs::File, ConfigError> {
        let file = fs::File::create(self.root.join("lock"))?;
        file.lock_exclusive()?;
        Ok(file)
    }

    /// The superuser URL, refused like the credential file when group or
    /// others can read it or when it is not a regular file.
    fn admin_url(&self) -> Result<String, ConfigError> {
        let url = crate::config::read_owner_only_credential_file(&self.admin_url_file())?;
        Ok(url.trim_end().to_string())
    }

    /// The postmaster PID PostgreSQL records while it runs, or left behind
    /// by a crash or reboot, plus the port on line 4 when present.
    fn recorded_pid_and_port(&self) -> Option<(libc::pid_t, Option<u16>)> {
        let contents = fs::read_to_string(self.data().join("postmaster.pid")).ok()?;
        let mut lines = contents.lines();
        let pid = lines.next()?.parse().ok().filter(|pid| *pid > 0)?;
        let port = lines.nth(2).and_then(|line| line.trim().parse().ok());
        Some((pid, port))
    }

    fn recorded_pid(&self) -> Option<libc::pid_t> {
        self.recorded_pid_and_port().map(|(pid, _)| pid)
    }

    /// Whether this cluster's own postmaster is serving its port. A listener
    /// on the port alone is not proof: another server can hold it while this
    /// one is stopped, and `init` would then write to it as superuser. While
    /// this cluster's postmaster lives, it holds the port.
    fn running(&self) -> Result<bool, ConfigError> {
        let Some((pid, recorded_port)) = self.recorded_pid_and_port() else {
            return Ok(false);
        };
        let port = self.port()?;
        if let Some(recorded_port) = recorded_port
            && recorded_port != port
        {
            return Ok(false);
        }
        // SAFETY: signal 0 only checks that the process exists and that this
        // user may signal it, as this user's postmaster must be.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        Ok(alive && TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_ok())
    }

    /// After a reboot the recorded PID can belong to an unrelated live
    /// process (or even another cluster's `postgres`), and PostgreSQL then
    /// refuses to start until the file is gone. Only a `postgres` process
    /// started with `-D <this data directory>` keeps the file; a stopped
    /// server leaves no file, and a PID `run_ps` found exited or hidden as
    /// another user's (`ESRCH` or `EPERM`) cannot be this user's postmaster.
    fn clear_stale_pid_file(&self) -> Result<(), ConfigError> {
        let Some(pid) = self.recorded_pid() else {
            return Ok(());
        };
        let output = run_ps(pid, PS_COMMAND_OPTIONS)?;
        let is_this_cluster = output.status.success() && {
            let command = String::from_utf8_lossy(&output.stdout);
            command
                .trim()
                .strip_suffix(&format!(" -D {}", self.data().display()))
                .map(Path::new)
                .is_some_and(|postgres| postgres.file_name() == Some("postgres".as_ref()))
        };
        if !is_this_cluster {
            fs::remove_file(self.data().join("postmaster.pid"))?;
        }
        Ok(())
    }

    /// Remove what an interrupted `init` left: a half-unpacked download, and
    /// a staging cluster whose server may still be running.
    fn remove_interrupted(&self) -> Result<(), ConfigError> {
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if name.starts_with("create.") {
                let data = path.join("data");
                if data.join("postmaster.pid").is_file() {
                    let _ = self.pg_ctl(&data, "stop");
                }
            } else if !name.starts_with("install.") {
                continue;
            }
            fs::remove_dir_all(&path)?;
        }
        Ok(())
    }

    /// Move the stopped cluster to a free port. The last `port` line in
    /// postgresql.conf wins; `init` then saves the app URL with the new port.
    fn move_port(&self) -> Result<(), ConfigError> {
        let port = free_port()?;
        let admin: postgres::Config = self.admin_url()?.parse()?;
        let password = String::from_utf8_lossy(admin.get_password().unwrap_or_default());
        let mut conf = fs::OpenOptions::new()
            .append(true)
            .open(self.data().join("postgresql.conf"))?;
        writeln!(conf, "port = {port}")?;
        self.write_admin_url(&password, port)
    }

    /// Replace the superuser URL atomically, owner-only from creation.
    fn write_admin_url(&self, password: &str, port: u16) -> Result<(), ConfigError> {
        let mut admin_url = tempfile::NamedTempFile::new_in(&self.root)?;
        writeln!(admin_url, "{}", url(password, port, DATABASE))?;
        admin_url
            .persist(self.admin_url_file())
            .map_err(|error| error.error)?;
        set_owner_only_file(&self.admin_url_file())?;
        Ok(())
    }

    fn port(&self) -> Result<u16, ConfigError> {
        let url = self.admin_url()?;
        let config: postgres::Config = url.parse()?;
        Ok(config.get_ports()[0])
    }

    /// Download and unpack this version's binaries unless they are present.
    fn install(&self, on_progress: &mut dyn FnMut(&str)) -> Result<(), ConfigError> {
        let installed = self.root.join(VERSION);
        if installed.join("bin").join("postgres").is_file() {
            return Ok(());
        }
        let (target, digest) = ARCHIVE.ok_or_else(|| {
            failure(
                "no PostgreSQL build is available for this platform; provide PostgreSQL and \
                 set MOLDS_ADMIN_URL (see `molds docs setup`)"
                    .to_string(),
            )
        })?;
        let archive = PinnedPostgresArchive {
            url: format!(
                "https://repo1.maven.org/maven2/io/zonky/test/postgres/\
                 embedded-postgres-binaries-{target}/{VERSION}/\
                 embedded-postgres-binaries-{target}-{VERSION}.jar"
            ),
            cache_file_name: format!(
                "embedded-postgres-binaries-{target}-{VERSION}.sha256-{digest}.jar"
            ),
            digest: Sha256Digest::parse(&format!("sha256:{digest}")).expect("pinned digest"),
        };
        let display_version = display_version();
        let jar = fetch_pinned_postgres_archive(
            &archive,
            &postgres_download_cache_dir()?,
            POSTGRES_DOWNLOAD_STALL_TIMEOUT,
            |step| match step {
                PostgresDownloadProgress::Downloading => {
                    on_progress(&format!("Downloading PostgreSQL {display_version}..."));
                }
                PostgresDownloadProgress::DownloadedAndVerified => {
                    on_progress(&format!(
                        "PostgreSQL {display_version} downloaded and verified"
                    ));
                }
                PostgresDownloadProgress::VerifiedFromCache => {
                    on_progress(&format!("PostgreSQL {display_version} verified from cache"));
                }
            },
        )?;
        let url = &archive.url;
        let unpack = |jar: &[u8], into: &Path| -> Result<(), Box<dyn std::error::Error>> {
            let mut jar = zip::ZipArchive::new(std::io::Cursor::new(jar))?;
            let txz = jar
                .file_names()
                .filter_map(Result::ok)
                .find(|name| name.ends_with(".txz"))
                .ok_or("the jar holds no .txz archive")?
                .into_owned();
            let mut tar = Vec::new();
            lzma_rs::xz_decompress(&mut std::io::BufReader::new(jar.by_name(&txz)?), &mut tar)?;
            tar::Archive::new(tar.as_slice()).unpack(into)?;
            Ok(())
        };
        let staging = tempfile::Builder::new()
            .prefix("install.")
            .tempdir_in(&self.root)?;
        let unpacked = staging.path().join("postgres");
        unpack(&jar, &unpacked)
            .map_err(|error| failure(format!("unpacking {url} failed: {error}")))?;
        fs::rename(unpacked, installed)?;
        Ok(())
    }

    /// Create the cluster in a staging directory and move it into place only
    /// once it holds the molds database, so an interrupted creation leaves
    /// nothing `exists` mistakes for a cluster, only a directory
    /// `remove_interrupted` deletes. The superuser URL is written first: a
    /// later creation overwrites it.
    fn create(&self, on_progress: &mut dyn FnMut(&str)) -> Result<(), ConfigError> {
        on_progress("Creating local PostgreSQL cluster...");
        let mut bytes = [0_u8; 24];
        getrandom::fill(&mut bytes)
            .map_err(|error| failure(format!("could not generate a password: {error}")))?;
        let password: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let password = password.as_str();
        let port = free_port()?;
        let staging = tempfile::Builder::new()
            .prefix("create.")
            .tempdir_in(&self.root)?;
        let data = staging.path().join("data");
        let password_file = staging.path().join("password");
        fs::write(&password_file, password)?;
        self.run(
            Command::new(self.program("initdb"))
                .arg("--pgdata")
                .arg(&data)
                .arg("--username")
                .arg(SUPERUSER)
                .arg("--pwfile")
                .arg(&password_file)
                .args([
                    "--auth",
                    "scram-sha-256",
                    "--encoding",
                    "UTF8",
                    "--locale",
                    "C",
                ]),
        )?;
        fs::remove_file(&password_file)?;
        let mut conf = fs::OpenOptions::new()
            .append(true)
            .open(data.join("postgresql.conf"))?;
        // `init --reset-credentials` waits out `authentication_timeout`; a
        // loopback login needs far less than the 60 s default.
        writeln!(
            conf,
            "\nlisten_addresses = '127.0.0.1'\nport = {port}\nunix_socket_directories = ''\n\
             authentication_timeout = '5s'"
        )?;
        self.pg_ctl(&data, "start")?;
        let created = molds_store::connect_postgres(&url(password, port, SUPERUSER))
            .map_err(ConfigError::from)
            .and_then(|mut client| {
                Ok(client.batch_execute(&format!("create database {DATABASE}"))?)
            });
        self.pg_ctl(&data, "stop")?;
        created.map_err(|error| {
            failure(format!("creating the {DATABASE} database failed: {error}"))
        })?;
        self.write_admin_url(password, port)?;
        fs::rename(&data, self.data())?;
        Ok(())
    }

    /// `action` is `start` or `stop`; a stop ends sessions instead of waiting
    /// for them.
    fn pg_ctl(&self, data: &Path, action: &str) -> Result<(), ConfigError> {
        self.pg_ctl_at(&self.program("pg_ctl"), data, action)
    }

    fn pg_ctl_at(&self, pg_ctl: &Path, data: &Path, action: &str) -> Result<(), ConfigError> {
        let mut command = Command::new(pg_ctl);
        command
            .arg("--pgdata")
            .arg(data)
            .arg("--log")
            .arg(self.log_file())
            .args(["--wait", action]);
        if action == "stop" {
            command.args(["--mode", "fast"]);
        }
        self.run(&mut command)
    }

    fn run(&self, command: &mut Command) -> Result<(), ConfigError> {
        let output = command.output()?;
        if output.status.success() {
            return Ok(());
        }
        // pg_ctl reports only that the server did not start; the reason, such
        // as a port another process holds, is the log's last line.
        let log = fs::read_to_string(self.log_file()).unwrap_or_default();
        Err(failure(format!(
            "{} failed: {} {}; see {}",
            Path::new(command.get_program())
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            String::from_utf8_lossy(&output.stderr).trim(),
            log.lines().last().unwrap_or_default(),
            self.log_file().display()
        )))
    }
}

fn display_version() -> &'static str {
    VERSION.strip_suffix(".0").unwrap_or(VERSION)
}

/// Verify that a working `ps` is on `PATH` before local setup downloads
/// PostgreSQL or creates a cluster. Probing this process's own live PID
/// rejects both a missing `ps` (minimal containers without `procps`) and an
/// incompatible one that does not support `-ww -o command= -p`.
fn check_local_ps(program: &Path) -> Result<(), ConfigError> {
    let pid = libc::pid_t::try_from(std::process::id()).expect("current process ID fits in pid_t");
    run_ps_with_program(program, pid, PS_COMMAND_OPTIONS)
        .map(|_| ())
        .map_err(|reason| {
            failure(format!(
                "local mode requires a working `ps` on PATH ({reason}); install `procps` on \
                 Debian/Ubuntu, or provide PostgreSQL yourself and set MOLDS_ADMIN_URL \
                 (see `molds docs setup`)"
            ))
        })
}

fn run_ps(pid: libc::pid_t, options: &[&str]) -> Result<Output, ConfigError> {
    run_ps_with_program(Path::new("ps"), pid, options).map_err(failure)
}

fn run_ps_with_program(
    program: &Path,
    pid: libc::pid_t,
    options: &[&str],
) -> Result<Output, String> {
    let invocation = || format!("`ps {} -p {pid}`", options.join(" "));
    let output = Command::new(program)
        .args(options)
        .args(["-p", &pid.to_string()])
        .output()
        .map_err(|error| format!("could not run {} from PATH: {error}", invocation()))?;
    if output.status.success() && !output.stdout.trim_ascii().is_empty() {
        return Ok(output);
    }
    // ps can return 1 with no output for a PID that exited or belongs to
    // another user and is hidden. Neither PID can be this user's postmaster.
    if output.status.code() == Some(1) && output.stdout.is_empty() && output.stderr.is_empty() {
        // SAFETY: the PID is positive and signal 0 only checks liveness.
        if unsafe { libc::kill(pid, 0) } != 0
            && matches!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH | libc::EPERM)
            )
        {
            return Ok(output);
        }
    }
    Err(format!(
        "{} did not report the process ({}). Use a compatible `ps` on PATH.",
        invocation(),
        output.status
    ))
}

/// A free loopback port below every ephemeral range (Linux starts at 32768,
/// macOS at 49152), so transient client connections cannot take it later.
fn free_port() -> Result<u16, ConfigError> {
    const FIRST: u16 = 20_000;
    const LAST: u16 = 32_767;
    let mut bytes = [0_u8; 2];
    getrandom::fill(&mut bytes)
        .map_err(|error| failure(format!("could not choose a port: {error}")))?;
    let start = u16::from_le_bytes(bytes) % (LAST - FIRST + 1);
    (0..=LAST - FIRST)
        .map(|offset| FIRST + (start + offset) % (LAST - FIRST + 1))
        .find(|&port| !port_taken(port))
        .ok_or_else(|| failure(format!("no free port between {FIRST} and {LAST}")))
}

/// Whether another socket holds `port` on 127.0.0.1. std sets SO_REUSEADDR,
/// so connections the server itself left in TIME_WAIT do not count.
fn port_taken(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err()
}

/// Log every statement that runs longer than one second to `postgres.log`, so
/// slow reads can be found and counted later. `ALTER SYSTEM` and a reload apply
/// the slow statement log to new and existing clusters alike without a restart;
/// `ALTER SYSTEM` refuses to run in the implicit transaction of a multi-statement
/// batch, so the reload is a second batch.
fn log_slow_statements(admin_url: &str) -> Result<(), ConfigError> {
    let mut client = molds_store::connect_postgres(admin_url)?;
    client.batch_execute("alter system set log_min_duration_statement = '1s'")?;
    client.batch_execute("select pg_reload_conf()")?;
    Ok(())
}

fn url(password: &str, port: u16, database: &str) -> String {
    format!("postgres://{SUPERUSER}:{password}@127.0.0.1:{port}/{database}?sslmode=disable")
}

fn failure(message: String) -> ConfigError {
    ConfigError::LocalPostgres(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_error::CliError;
    use molds_contract::exit::Exit;
    use std::os::unix::fs::PermissionsExt;

    fn write_script(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(path, permissions).unwrap();
    }

    /// Missing or incompatible `ps` must stop local setup as an `environment`
    /// failure naming `procps` and `MOLDS_ADMIN_URL` before creating the local
    /// PostgreSQL directory or downloading anything.
    #[test]
    fn local_setup_refuses_missing_or_incompatible_ps_before_downloading() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing-ps");
        let failing = temp.path().join("failing-ps");
        let silent = temp.path().join("silent-ps");
        write_script(&failing, "#!/bin/sh\nexit 1\n");
        write_script(&silent, "#!/bin/sh\nexit 0\n");

        for (label, ps_program) in [
            ("missing", missing.as_path()),
            ("failing", failing.as_path()),
            ("silent", silent.as_path()),
        ] {
            let config_dir = temp.path().join(format!("config-{label}"));
            let cluster = LocalPostgres::new(&config_dir);
            let mut progress = Vec::new();
            let error = cluster
                .prepare_with_ps(ps_program, &mut |line| progress.push(line.to_string()))
                .unwrap_err();
            let cli_error = CliError::from(error);
            assert_eq!(cli_error.exit, Exit::Environment, "{label}: {cli_error}");
            let envelope: serde_json::Value =
                serde_json::from_str(&cli_error.render(true)).unwrap();
            assert_eq!(envelope["error"], "environment", "{label}: {envelope}");
            let message = envelope["message"].as_str().unwrap();
            assert!(message.contains("procps"), "{label}: {message}");
            assert!(message.contains("MOLDS_ADMIN_URL"), "{label}: {message}");
            assert!(
                !config_dir.join("postgres").exists(),
                "{label}: local setup must not create ~/.molds/postgres before checking ps"
            );
            assert!(progress.is_empty(), "{label}: {progress:?}");
        }
    }

    #[test]
    fn prerequisite_check_accepts_host_ps() {
        check_local_ps(Path::new("ps")).unwrap();
    }
}
