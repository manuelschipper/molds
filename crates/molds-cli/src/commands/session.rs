//! Sequential caller-owned session: no workers, queue, reconnect, or replay.
use crate::app::{Execution, execute_in_session};
use crate::args::{Cli, Command, EventsCommand, ProfileCommand, SectionCommand, parse_from};
use crate::cli_error::CliError;
use crate::commands::input::SessionStdinGuard;
use crate::config::{ConfigPaths, RuntimeConfig};
use molds_contract::session::{
    SESSION_MAX_ID_BYTES, SESSION_MAX_INPUT_BYTES, SESSION_MAX_RESPONSE_BYTES, SessionRequest,
    SessionResponse,
};
use serde_json::value::RawValue;
use std::collections::HashSet;
use std::io::{self, BufRead, Read, Write};
use std::os::fd::{FromRawFd, RawFd};

const MIB: usize = 1024 * 1024;

pub(crate) fn run(cli: Cli) -> Result<Execution, CliError> {
    if cli.project.is_some() {
        return Err(CliError::invalid(
            "session does not accept --project; select it per request",
        ));
    }
    let Command::Session(args) = &cli.command else {
        unreachable!("session::run dispatched for another command");
    };
    if let Some(fd) = args.lifetime_fd {
        watch_session_lifetime_fd(fd)?;
    }
    let paths = ConfigPaths::discover(&std::env::current_dir()?)?;
    let mut config = RuntimeConfig::load(paths)?;
    config.enable_session();
    let mut input = io::BufReader::new(io::stdin().lock());
    let mut output = io::stdout().lock();
    let mut ids = HashSet::new();
    let mut exit_code = 0;
    loop {
        let mut frame = Vec::new();
        let read = input
            .by_ref()
            .take((SESSION_MAX_INPUT_BYTES + 1) as u64)
            .read_until(b'\n', &mut frame)?;
        if read == 0 {
            break;
        }
        let mut response = if frame.len() > SESSION_MAX_INPUT_BYTES {
            session_failure(
                None,
                CliError::invalid(format!(
                    "session input exceeds {} MiB",
                    SESSION_MAX_INPUT_BYTES / MIB
                )),
                true,
            )
        } else {
            match serde_json::from_slice::<SessionRequest>(&frame) {
                Err(error) => {
                    // An id this response answers with is spent, like any
                    // other: a later frame reusing it would make two
                    // responses share one id.
                    let id = serde_json::from_slice::<serde_json::Value>(&frame)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("id")
                                .and_then(|id| id.as_str())
                                .map(str::to_string)
                        })
                        .filter(|id| !id.is_empty() && id.len() <= SESSION_MAX_ID_BYTES)
                        .filter(|id| ids.insert(id.clone()));
                    session_failure(
                        id,
                        CliError::invalid(format!("invalid session frame: {error}")),
                        false,
                    )
                }
                Ok(request) => {
                    if request.id.is_empty() || request.id.len() > SESSION_MAX_ID_BYTES {
                        session_failure(
                            None,
                            CliError::invalid(format!(
                                "session id must contain 1..{SESSION_MAX_ID_BYTES} UTF-8 bytes"
                            )),
                            false,
                        )
                    } else if !ids.insert(request.id.clone()) {
                        session_failure(
                            Some(request.id),
                            CliError::invalid("duplicate session id"),
                            false,
                        )
                    } else {
                        let id = request.id.clone();
                        let result = execute_request(request, &config);
                        if config.session_failed() {
                            let cause = result
                                .as_ref()
                                .err()
                                .map_or("", |error| error.diagnostic_message());
                            // The environment failed, not the request: a new
                            // session can retry it.
                            session_failure(
                                Some(id),
                                CliError::environment(format!(
                                    "session connection lost; if this request was a write, its outcome is uncertain; no replay was attempted. {cause}",
                                )),
                                true,
                            )
                        } else {
                            match result {
                                Ok(execution) => session_response(id, execution),
                                Err(error) => session_failure(Some(id), error, false),
                            }
                        }
                    }
                }
            }
        };
        let mut bytes = BoundedFrame(Vec::new());
        if serde_json::to_writer(&mut bytes, &response).is_err() {
            response = session_failure(response.id, response_overflow(), true);
            bytes.0.clear();
            serde_json::to_writer(&mut bytes, &response)?;
        }
        bytes.0.push(b'\n');
        // A broken output is a failure, even if the mutation committed.
        output.write_all(&bytes.0)?;
        output.flush()?;
        if response.terminal {
            exit_code = response.exit_code;
            break;
        }
    }
    Ok(Execution {
        stdout: String::new(),
        stderr: String::new(),
        exit_code,
    })
}

/// Validate `--lifetime-fd` and start the thread that ends the session when
/// its owner is gone: the descriptor reaches EOF or fails to read. Then every
/// hook and auditor still running is stopped with its process group, and the
/// process ends as SIGTERM would end it, mid-request or not; its connections
/// drop, so PostgreSQL rolls back what had not committed. The descriptor is
/// marked close-on-exec before anything is spawned, so no child keeps the
/// owner's pipe open.
fn watch_session_lifetime_fd(fd: RawFd) -> Result<(), CliError> {
    // Both would read the same requests.
    if fd == libc::STDIN_FILENO {
        return Err(CliError::invalid(
            "--lifetime-fd 0 is the session's request stream; pass another inherited descriptor",
        ));
    }
    // SAFETY: F_GETFL and F_GETFD only inspect the descriptor table, and
    // fstat writes only into `metadata`.
    let status = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    let descriptor = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    let mut metadata: libc::stat = unsafe { std::mem::zeroed() };
    if status == -1 || descriptor == -1 || unsafe { libc::fstat(fd, &mut metadata) } == -1 {
        return Err(CliError::invalid(format!(
            "--lifetime-fd {fd} is not an open file descriptor"
        )));
    }
    if status & libc::O_ACCMODE == libc::O_WRONLY
        || metadata.st_mode & libc::S_IFMT == libc::S_IFDIR
    {
        return Err(CliError::invalid(format!(
            "--lifetime-fd {fd} is not readable"
        )));
    }
    // SAFETY: F_SETFD only changes the descriptor's close-on-exec flag.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, descriptor | libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: the descriptor is open, and nothing else in this process owns
    // it: it was inherited for this purpose alone.
    let mut owner = unsafe { std::fs::File::from_raw_fd(fd) };
    std::thread::Builder::new()
        .name("session-lifetime".to_string())
        .spawn(move || {
            wait_for_lifetime_fd_end(&mut owner, fd);
            molds_store::end_process_with_profile_subprocesses();
        })?;
    Ok(())
}

/// Block until the owner's last write end closes or the descriptor fails;
/// what the owner writes is read and dropped. The caller may have shared a
/// nonblocking descriptor: its open file description, and so O_NONBLOCK,
/// belongs to the owner too and stays as it is. poll(2) then does the
/// waiting, and an empty read means nothing more than no bytes yet.
fn wait_for_lifetime_fd_end(owner: &mut std::fs::File, fd: RawFd) {
    let mut ignored = [0_u8; 512];
    loop {
        match owner.read(&mut ignored) {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut ready = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `ready` is one valid pollfd; -1 waits without limit.
                if unsafe { libc::poll(&mut ready, 1, -1) } == -1
                    && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
                {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

fn execute_request(request: SessionRequest, config: &RuntimeConfig) -> Result<Execution, CliError> {
    if config.session_failed() {
        return Err(CliError::environment(
            "session connection lost before request dispatch",
        ));
    }
    // A process argument cannot hold NUL, and neither can anything stored.
    if request.argv.iter().any(|argument| argument.contains('\0')) {
        return Err(CliError::invalid("session argv must not contain NUL"));
    }
    let mut cli = parse_from(std::iter::once("molds".to_string()).chain(request.argv))
        .map_err(|error| CliError::invalid(error.to_string().trim()))?;
    cli.json = true;
    if !cli.command.allowed_in_session() {
        return Err(CliError::invalid("unsupported session command"));
    }
    // The same file-input paths enforce each verb's content limits and parsing.
    // The private temporary file lives only for this request, never process stdin.
    let source = match &mut cli.command {
        Command::Read(args) => Some((&mut args.stdin, &mut args.file)),
        Command::Batch(args) => Some((&mut args.stdin, &mut args.file)),
        Command::Apply(args) => Some((&mut args.stdin, &mut args.file)),
        Command::Section(args) => match &mut args.command {
            SectionCommand::Set(args) => Some((&mut args.target.stdin, &mut args.target.file)),
            SectionCommand::Append(args) => Some((&mut args.target.stdin, &mut args.target.file)),
            SectionCommand::Remove(_) => None,
        },
        Command::Events(args) => match &mut args.command {
            Some(EventsCommand::Emit(args)) => Some((&mut args.stdin, &mut args.file)),
            _ => None,
        },
        Command::Profile(args) => match &mut args.command {
            ProfileCommand::Audit(args) => Some((&mut args.config.stdin, &mut args.config.file)),
            ProfileCommand::Activate(args) => Some((&mut args.config.stdin, &mut args.config.file)),
            _ => None,
        },
        _ => None,
    };
    let mut temporary = None;
    let mut stdin_guard = None;
    if let Some((stdin, file)) = source
        && *stdin
    {
        let text = request
            .stdin
            .as_deref()
            .ok_or_else(|| CliError::invalid("--stdin requires session stdin text"))?;
        // Named, so that what a killed session leaves in the temp directory
        // can be told for what it is.
        let mut input = tempfile::Builder::new()
            .prefix("molds-session-stdin-")
            .tempfile()?;
        input.write_all(text.as_bytes())?;
        *stdin = false;
        *file = Some(input.path().to_path_buf());
        stdin_guard = Some(SessionStdinGuard::new(input.path()));
        temporary = Some(input);
    } else if request.stdin.is_some() {
        return Err(CliError::invalid(
            "session stdin requires a command using --stdin",
        ));
    }
    let result = execute_in_session(cli, Some(config));
    drop(stdin_guard);
    drop(temporary);
    result
}

fn session_response(id: String, execution: Execution) -> SessionResponse {
    if execution.stdout.len() + execution.stderr.len() > SESSION_MAX_RESPONSE_BYTES {
        return session_failure(Some(id), response_overflow(), true);
    }
    // The envelope stays the command's own text: decoding it here would cap
    // its nesting and round its numbers. A command that printed anything
    // else still owes its request a frame, and that frame ends the session.
    let framed = serde_json::from_str::<Box<RawValue>>(&execution.stdout).and_then(|envelope| {
        let warnings = execution
            .stderr
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        Ok((envelope, warnings))
    });
    match framed {
        Ok((envelope, warnings)) => SessionResponse {
            id: Some(id),
            exit_code: execution.exit_code,
            envelope,
            warnings,
            terminal: false,
        },
        Err(error) => session_failure(
            Some(id),
            CliError::environment(format!(
                "session response could not be framed; write may have committed; no replay was attempted: {error}"
            )),
            true,
        ),
    }
}

/// A response over `SESSION_MAX_RESPONSE_BYTES` ends the session: the command
/// ran, so a write may have committed, but its result cannot be framed.
fn response_overflow() -> CliError {
    CliError::environment(format!(
        "session response exceeds {} MiB; write may have committed; no replay was attempted",
        SESSION_MAX_RESPONSE_BYTES / MIB
    ))
}

fn session_failure(id: Option<String>, error: CliError, terminal: bool) -> SessionResponse {
    SessionResponse {
        id,
        exit_code: error.exit.code(),
        envelope: RawValue::from_string(error.render(true).trim_end().to_string())
            .expect("error envelope serializes"),
        warnings: Vec::new(),
        terminal,
    }
}

struct BoundedFrame(Vec<u8>);
impl Write for BoundedFrame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len() + bytes.len() >= SESSION_MAX_RESPONSE_BYTES {
            return Err(io::Error::other(format!(
                "session response exceeds {} MiB",
                SESSION_MAX_RESPONSE_BYTES / MIB
            )));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use molds_contract::session::SESSION_COMMANDS;
    use std::collections::BTreeSet;

    /// One parseable invocation of every CLI command path. A new verb fails
    /// the path check until it is listed here, which forces a decision about
    /// whether sessions accept it.
    const INVOCATIONS: &[(&str, &[&str])] = &[
        ("session", &["session", "--lifetime-fd", "3"]),
        ("init", &["init"]),
        ("local backup", &["local", "backup", "molds-local.tar"]),
        ("local stop", &["local", "stop"]),
        ("local backups list", &["local", "backups", "list"]),
        (
            "local backups prune",
            &["local", "backups", "prune", "--keep", "1"],
        ),
        ("projects create", &["projects", "create", "work"]),
        ("projects archive", &["projects", "archive", "work"]),
        ("projects unarchive", &["projects", "unarchive", "work"]),
        ("projects list", &["projects", "list"]),
        (
            "profile install",
            &["profile", "install", "/profiles/sample"],
        ),
        ("profile inspect", &["profile", "inspect", "sample@1"]),
        ("profile remove", &["profile", "remove", "sample@1"]),
        ("profile show", &["profile", "show"]),
        ("profile audit", &["profile", "audit", "sample@1"]),
        ("profile activate", &["profile", "activate", "sample@1"]),
        ("create", &["create", "title"]),
        ("show", &["show", "work-1"]),
        ("list", &["list"]),
        (
            "state",
            &["state", "work-1", "open", "--base-revision", "1"],
        ),
        ("states add", &["states", "add", "open"]),
        ("states remove", &["states", "remove", "open"]),
        ("states list", &["states", "list"]),
        ("states allow", &["states", "allow", "open", "done"]),
        ("states deny", &["states", "deny", "open", "done"]),
        ("states default", &["states", "default", "open"]),
        ("states initial", &["states", "initial", "open", "on"]),
        ("states mode", &["states", "mode", "open"]),
        ("states rename", &["states", "rename", "open", "new"]),
        ("types add", &["types", "add", "epic"]),
        ("types remove", &["types", "remove", "epic"]),
        ("types list", &["types", "list"]),
        ("types default", &["types", "default", "epic"]),
        ("types rename", &["types", "rename", "epic", "initiative"]),
        ("types edges list", &["types", "edges", "list", "task"]),
        (
            "types edges allow",
            &["types", "edges", "allow", "task", "part-of", "epic"],
        ),
        (
            "types edges deny",
            &["types", "edges", "deny", "task", "part-of", "epic"],
        ),
        (
            "section set",
            &[
                "section",
                "set",
                "work-1",
                "notes",
                "--stdin",
                "--base-revision",
                "1",
            ],
        ),
        (
            "section append",
            &["section", "append", "work-1", "notes", "--stdin"],
        ),
        ("apply", &["apply", "work-1", "--stdin"]),
        ("set", &["set", "work-1", "k=1", "--base-revision", "1"]),
        ("unset", &["unset", "work-1", "k", "--base-revision", "1"]),
        (
            "section remove",
            &[
                "section",
                "remove",
                "work-1",
                "notes",
                "--base-revision",
                "1",
            ],
        ),
        ("delete", &["delete", "work-1", "--base-revision", "1"]),
        ("edge add", &["edge", "add", "work-1", "blocks", "work-2"]),
        (
            "edge remove",
            &["edge", "remove", "work-1", "blocks", "work-2"],
        ),
        (
            "lease claim",
            &["lease", "claim", "work-1", "build", "--ttl", "60"],
        ),
        (
            "lease claim-next",
            &[
                "lease",
                "claim-next",
                "build",
                "--state",
                "open",
                "--ttl",
                "60",
            ],
        ),
        ("lease beat", &["lease", "beat", "token"]),
        ("lease release", &["lease", "release", "token"]),
        ("events", &["events"]),
        ("events emit", &["events", "emit", "ext.test", "{}"]),
        ("batch", &["batch", "--stdin"]),
        ("sql", &["sql", "select 1"]),
        ("read", &["read", "--stdin"]),
        ("docs", &["docs"]),
        ("status", &["status"]),
        ("schema", &["schema"]),
        (
            "title",
            &["title", "work-1", "title", "--base-revision", "1"],
        ),
    ];

    fn command_paths(command: &clap::Command, prefix: &str, paths: &mut BTreeSet<String>) {
        for subcommand in command.get_subcommands() {
            let path = format!("{prefix}{}", subcommand.get_name());
            if !subcommand.is_subcommand_required_set() {
                paths.insert(path.clone());
            }
            command_paths(subcommand, &format!("{path} "), paths);
        }
    }

    #[test]
    fn enforced_allowlist_equals_the_published_session_commands() {
        let mut paths = BTreeSet::new();
        command_paths(&Cli::command(), "", &mut paths);
        let listed = INVOCATIONS
            .iter()
            .map(|(path, _)| path.to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(listed, paths);
        for (path, argv) in INVOCATIONS {
            let cli = parse_from(std::iter::once("molds").chain(argv.iter().copied()))
                .unwrap_or_else(|error| panic!("{path}: {error}"));
            assert_eq!(
                cli.command.allowed_in_session(),
                SESSION_COMMANDS.contains(path),
                "{path}"
            );
        }
        for argv in [
            &["molds", "events", "--follow"][..],
            &["molds", "sample-sync"],
        ] {
            assert!(
                !parse_from(argv).unwrap().command.allowed_in_session(),
                "{argv:?}"
            );
        }
    }
}
