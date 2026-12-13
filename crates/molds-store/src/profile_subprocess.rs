//! Bounded profile subprocess execution shared by hooks and the profile
//! auditor: process group, timeout, output caps, and passing a termination
//! signal on to the group.

use crate::process_tree::{ProcessIdentity, escaped_group_descendants};
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// The most stderr, in bytes, a hook or a profile auditor may write before
/// its run fails.
pub(crate) const PROFILE_SUBPROCESS_STDERR_MAX_BYTES: u64 = 8 * 1024;

#[derive(Debug)]
pub(crate) struct ProfileSubprocessOutput {
    pub status: ExitStatus,
    pub timed_out: bool,
    pub stdout: Option<ProfileSubprocessCapture>,
    pub stderr: Option<ProfileSubprocessCapture>,
}

#[derive(Debug)]
pub(crate) struct ProfileSubprocessCapture {
    pub bytes: Vec<u8>,
    pub overflowed: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ProfileSubprocessStream {
    Stdout,
    Stderr,
}

#[derive(Debug)]
pub(crate) enum ProfileSubprocessError {
    TimeoutTooLarge,
    Spawn(io::Error),
    Control(io::Error),
    Read {
        stream: ProfileSubprocessStream,
        error: io::Error,
    },
    ReaderPanicked {
        stream: ProfileSubprocessStream,
    },
}

/// Run `command` in its own process group for at most `timeout`. `inputs`
/// owns the temporary files and directories the subprocess is given; they
/// are removed when it has ended.
///
/// The command leads a session of its own, so it cannot leave its process
/// group: `setsid` and `setpgid` both refuse a session leader. A descendant
/// can still leave; it is stopped with the group as long as its parent is
/// alive to link it to the group (`process_tree`). One whose parent already
/// ended is out of reach: the run then ends without waiting on it for more
/// than [`STOP_GRACE`] once the group is stopped, and fails if it still
/// holds the captured output open.
///
/// A termination signal sent to this process while the subprocess runs is
/// passed on to that group, and this process then ends by the same signal
/// once `inputs` are removed: stopping a writer must not leave its hook
/// running with a database URL in its environment, nor its files behind.
pub(crate) fn run_bounded_profile_subprocess(
    mut command: Command,
    timeout: Duration,
    stdout_limit: Option<u64>,
    stderr_limit: Option<u64>,
    inputs: impl Sized,
) -> Result<ProfileSubprocessOutput, ProfileSubprocessError> {
    let Some(deadline) = Instant::now().checked_add(timeout) else {
        return Err(ProfileSubprocessError::TimeoutTooLarge);
    };
    // SAFETY: `setsid` is async-signal-safe, and the closure touches nothing
    // else between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let watch = interrupt::Watch::start();
    // Asked once the watch counts this run, so a stop recorded before it
    // began, by a signal or `end_process_with_profile_subprocesses`, cannot
    // be missed: the process ends here instead of starting a subprocess it
    // would leave behind.
    if interrupt::received().is_some() {
        settle(watch, inputs);
        unreachable!("settle ends the process once a stop is recorded");
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            settle(watch, inputs);
            return Err(ProfileSubprocessError::Spawn(error));
        }
    };
    let stdout = stdout_limit.map(|limit| {
        capture_bounded(
            child
                .stdout
                .take()
                .expect("piped profile subprocess stdout"),
            limit,
        )
    });
    let stderr = stderr_limit.map(|limit| {
        capture_bounded(
            child
                .stderr
                .take()
                .expect("piped profile subprocess stderr"),
            limit,
        )
    });
    // The session leader's process group has its process ID.
    let group = child.id() as libc::pid_t;
    let exit = Exit::watch(child);

    let process = loop {
        // This process is being stopped. Once the subprocess is gone, the
        // check after this loop ends the process.
        if let Some(signal) = interrupt::received() {
            match stop_and_reap(group, &exit, signal, None) {
                Ok(status) => break Ok((status, false)),
                Err(error) => break Err(ProfileSubprocessError::Control(error)),
            }
        }
        if capture_overflowed(stdout.as_ref()) || capture_overflowed(stderr.as_ref()) {
            match stop_and_reap(group, &exit, STOP_SIGNAL, None) {
                Ok(status) => break Ok((status, false)),
                Err(error) => break Err(ProfileSubprocessError::Control(error)),
            }
        }
        // The exit ends this wait at once; a signal or an output overflow is
        // seen within the 5 ms it lasts at most.
        let remaining = deadline.saturating_duration_since(Instant::now());
        match exit.poll(remaining.min(Duration::from_millis(5))) {
            Ok(Some(status)) => {
                // The profile command is the lifetime boundary. Stop any
                // descendants that still belong to its process group, the
                // way a command out of time is stopped: one of them may be a
                // nested molds command with a hook of its own to stop.
                match stop_and_reap(group, &exit, STOP_SIGNAL, Some(status)) {
                    Ok(status) => break Ok((status, false)),
                    Err(error) => break Err(ProfileSubprocessError::Control(error)),
                }
            }
            Ok(None) => {}
            Err(error) => break Err(ProfileSubprocessError::Control(error)),
        }
        if remaining.is_zero() {
            match stop_and_reap(group, &exit, STOP_SIGNAL, None) {
                Ok(status) => break Ok((status, true)),
                Err(error) => break Err(ProfileSubprocessError::Control(error)),
            }
        }
    };

    if process.is_err() {
        // Leave nothing of the group running and holding the output open.
        kill_process_tree(group, BTreeSet::new());
    }
    // The group has ended, and with it every writer it held. Output still
    // open after this is held by a process that left the group, which
    // nothing here can stop: waiting on it would let the subprocess outlast
    // its timeout.
    let output_closes_by = Instant::now() + STOP_GRACE;
    let stdout = finish_capture(stdout, ProfileSubprocessStream::Stdout, output_closes_by);
    let stderr = finish_capture(stderr, ProfileSubprocessStream::Stderr, output_closes_by);
    settle(watch, inputs);
    let (status, timed_out) = process?;

    Ok(ProfileSubprocessOutput {
        status,
        timed_out,
        stdout: stdout?,
        stderr: stderr?,
    })
}

/// End this process as SIGTERM would, first stopping every profile
/// subprocess it runs (hooks and auditors) with its whole process group, the
/// way a SIGTERM sent to it would: each waiting loop passes the signal on to
/// its group, removes the run's files, and ends the process. With none
/// running, the process ends at once. Called from a thread other than the
/// one running the subprocess; returns only to let that loop end the process.
pub fn end_process_with_profile_subprocesses() {
    interrupt::stop_requested(libc::SIGTERM);
}

/// Remove a subprocess's `inputs` and stop watching for termination signals,
/// on every way out of a run. A signal recorded at any point while watching,
/// even as the subprocess ended or failed to start, ends this process here:
/// asked only once the watch is over, so none can be recorded and then missed.
fn settle(watch: interrupt::Watch, inputs: impl Sized) {
    drop(inputs);
    drop(watch);
    if let Some(signal) = interrupt::received() {
        interrupt::end_process(signal);
    }
}

struct Capture {
    overflowed: Arc<AtomicBool>,
    /// What the reader thread read, once the stream closed. A reader that
    /// is given up on goes on blocking until whoever holds the stream closes
    /// it, then finds no one to send to.
    captured: Receiver<io::Result<Vec<u8>>>,
}

fn capture_bounded(mut reader: impl Read + Send + 'static, limit: u64) -> Capture {
    let overflowed = Arc::new(AtomicBool::new(false));
    let reader_overflowed = Arc::clone(&overflowed);
    let (sender, captured) = mpsc::channel();
    std::thread::spawn(move || {
        let mut read_all = || {
            let limit = usize::try_from(limit).unwrap_or(usize::MAX);
            let mut captured = Vec::with_capacity(limit.min(64 * 1024));
            let mut buffer = [0_u8; 16 * 1024];
            loop {
                let read = reader.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                let remaining = limit.saturating_sub(captured.len());
                captured.extend_from_slice(&buffer[..read.min(remaining)]);
                if read > remaining {
                    reader_overflowed.store(true, Ordering::Relaxed);
                }
            }
            Ok(captured)
        };
        let _ = sender.send(read_all());
    });
    Capture {
        overflowed,
        captured,
    }
}

/// The command's exit status, which a thread of its own waits for and reaps,
/// so the waiting loop learns of the exit as it happens rather than at its
/// next look: a hook's run would otherwise end up to one look late.
struct Exit(Receiver<io::Result<ExitStatus>>);

impl Exit {
    fn watch(mut child: Child) -> Exit {
        let (sender, status) = mpsc::channel();
        std::thread::spawn(move || sender.send(child.wait()));
        Exit(status)
    }

    /// The exit status, if the command ends within `timeout`. Once it has
    /// returned a status it must not be asked again.
    fn poll(&self, timeout: Duration) -> io::Result<Option<ExitStatus>> {
        match self.0.recv_timeout(timeout) {
            Ok(status) => status.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(exit_taken()),
        }
    }

    /// The exit status, however long the command takes to end.
    fn reap(&self) -> io::Result<ExitStatus> {
        self.0.recv().map_err(|_| exit_taken())?
    }
}

fn exit_taken() -> io::Error {
    io::Error::other("the subprocess exit status was already taken")
}

/// What a subprocess that ran out of time or output is told first.
const STOP_SIGNAL: i32 = libc::SIGTERM;

/// How long a signalled process group has to end before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(1);

/// Stop the command's process group, and every process that left it by
/// `setsid` or `setpgid`, then reap the command, unless it has ended already
/// and `status` is how.
///
/// They are sent `signal` and killed only once they are all gone or
/// [`STOP_GRACE`] has passed. A hook may be waiting on a nested molds
/// command that runs a hook of its own, in a group of its own, which a kill
/// of this group would not reach. The nested command passes the signal on
/// to that group and ends, and so on down, before the kill makes it final.
fn stop_and_reap(
    group: libc::pid_t,
    exit: &Exit,
    signal: i32,
    mut status: Option<ExitStatus>,
) -> io::Result<ExitStatus> {
    let escaped = freeze_process_tree(group, BTreeSet::new());
    signal_process_tree(group, &escaped, signal);
    signal_process_tree(group, &escaped, libc::SIGCONT);
    let grace = Instant::now() + STOP_GRACE;
    // The command is reaped as soon as it ends: unreaped, it would keep the
    // group from ever looking empty.
    loop {
        if status.is_none() {
            status = exit.poll(Duration::ZERO)?;
        }
        let emptied = status.is_some() && !signal_process_tree(group, &escaped, 0);
        if emptied || Instant::now() >= grace {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    kill_process_tree(group, escaped);
    match status {
        Some(status) => Ok(status),
        None => exit.reap(),
    }
}

/// Kill the command's process group and every process that left it, those
/// in `known` and any that left it since they were found.
fn kill_process_tree(group: libc::pid_t, known: BTreeSet<ProcessIdentity>) {
    let escaped = freeze_process_tree(group, known);
    signal_process_tree(group, &escaped, libc::SIGKILL);
}

/// Stop (SIGSTOP) the command's process group and every live process that
/// descends from it outside the group, so that none can start another while
/// they are being found; returns those outside the group, as the last look
/// at the process table saw them. `known` are ones found before, followed
/// even after their parent ended.
///
/// A process table that cannot be read leaves only the group, and those
/// already found, to stop.
fn freeze_process_tree(
    group: libc::pid_t,
    mut known: BTreeSet<ProcessIdentity>,
) -> BTreeSet<ProcessIdentity> {
    // A group with no member left has no descendant to find through it.
    // Skipping the table read keeps the common end of a run cheap.
    if known.is_empty() && unsafe { libc::killpg(group, 0) } != 0 {
        return known;
    }
    loop {
        signal_process_tree(group, &known, libc::SIGSTOP);
        // Those already stopped stay in the set, to be continued and killed.
        let Ok(found) = escaped_group_descendants(group, &known) else {
            return known;
        };
        // `found` holds every live process of `known`, so nothing new
        // means every process found is stopped.
        if found.is_subset(&known) {
            return found;
        }
        known = found;
    }
}

/// Send `signal` to the command's process group and to each of `escaped`;
/// whether any of them received it. Signal 0 only asks whether any is alive.
fn signal_process_tree(
    group: libc::pid_t,
    escaped: &BTreeSet<ProcessIdentity>,
    signal: i32,
) -> bool {
    // SAFETY: kill and killpg only send a signal.
    let mut received = unsafe { libc::killpg(group, signal) } == 0;
    for process in escaped {
        received |= unsafe { libc::kill(process.pid, signal) } == 0;
    }
    received
}

/// Termination signals sent to this process while it waits on a subprocess.
mod interrupt {
    use std::sync::Once;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering::SeqCst};

    /// How many subprocesses this process is waiting on.
    static WATCHED: AtomicUsize = AtomicUsize::new(0);
    /// The signal received while one was watched; zero for none. It is never
    /// cleared: whoever reads it ends the process.
    static RECEIVED: AtomicI32 = AtomicI32::new(0);
    static INSTALL: Once = Once::new();

    /// The time during which a subprocess runs. Within it a termination
    /// signal is recorded for the waiting loop instead of ending the process.
    /// It ends when the value is dropped, on whatever path: a watch left
    /// counted would have every later signal recorded with no loop to act
    /// on it.
    pub(super) struct Watch(());

    impl Watch {
        pub(super) fn start() -> Watch {
            INSTALL.call_once(install);
            WATCHED.fetch_add(1, SeqCst);
            Watch(())
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            WATCHED.fetch_sub(1, SeqCst);
        }
    }

    /// The signal recorded during a watch, if any.
    pub(super) fn received() -> Option<i32> {
        Some(RECEIVED.load(SeqCst)).filter(|signal| *signal != 0)
    }

    fn install() {
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: `sigaction` is given valid, initialized structures, and
            // the handler only touches atomics and async-signal-safe calls.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                // A signal the process was started ignoring stays ignored,
                // as for a job a shell runs in the background.
                if libc::sigaction(signal, std::ptr::null(), &mut action) != 0
                    || action.sa_sigaction == libc::SIG_IGN
                {
                    continue;
                }
                action = std::mem::zeroed();
                action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
    }

    extern "C" fn on_signal(signal: libc::c_int) {
        if WATCHED.load(SeqCst) > 0 {
            RECEIVED.store(signal, SeqCst);
            // Still watched after the store, so whoever ends the watch, and
            // only then asks what was received, has yet to ask.
            if WATCHED.load(SeqCst) > 0 {
                return;
            }
        }
        // No subprocess to stop first: the signal does what it always did.
        // SAFETY: `signal` and `raise` are async-signal-safe.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }

    /// Record `signal` as received, outside a signal handler, so every
    /// waiting loop stops its subprocess's group and ends the process; with
    /// no subprocess watched, end the process now. Recorded before the watch
    /// count is read, so a run that starts concurrently sees the stop at its
    /// first look, before it spawns anything.
    pub(super) fn stop_requested(signal: i32) {
        RECEIVED.store(signal, SeqCst);
        if WATCHED.load(SeqCst) == 0 {
            end_process(signal);
        }
    }

    /// End this process as `signal` would have, had it not been recorded.
    pub(super) fn end_process(signal: i32) -> ! {
        // SAFETY: restores the default action and raises a signal.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
        std::process::exit(128 + signal)
    }
}

fn capture_overflowed(capture: Option<&Capture>) -> bool {
    capture.is_some_and(|capture| capture.overflowed.load(Ordering::Relaxed))
}

/// Collect a stream's capture once it closes, no later than `closes_by`.
fn finish_capture(
    capture: Option<Capture>,
    stream: ProfileSubprocessStream,
    closes_by: Instant,
) -> Result<Option<ProfileSubprocessCapture>, ProfileSubprocessError> {
    let Some(capture) = capture else {
        return Ok(None);
    };
    let bytes = match capture
        .captured
        .recv_timeout(closes_by.saturating_duration_since(Instant::now()))
    {
        Ok(read) => read.map_err(|error| ProfileSubprocessError::Read { stream, error })?,
        Err(RecvTimeoutError::Disconnected) => {
            return Err(ProfileSubprocessError::ReaderPanicked { stream });
        }
        Err(RecvTimeoutError::Timeout) => {
            return Err(ProfileSubprocessError::Control(io::Error::other(format!(
                "{} stayed open after the subprocess's process group ended: \
                 a process it started left the group",
                match stream {
                    ProfileSubprocessStream::Stdout => "stdout",
                    ProfileSubprocessStream::Stderr => "stderr",
                }
            ))));
        }
    };
    Ok(Some(ProfileSubprocessCapture {
        bytes,
        overflowed: capture.overflowed.load(Ordering::Relaxed),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    #[test]
    fn exact_capture_limit_is_valid() {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "printf 1234"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let output =
            run_bounded_profile_subprocess(command, Duration::from_secs(30), Some(4), None, ())
                .unwrap();
        let stdout = output.stdout.unwrap();

        assert!(output.status.success());
        assert!(!output.timed_out);
        assert_eq!(stdout.bytes, b"1234");
        assert!(!stdout.overflowed);
    }

    #[test]
    fn capture_overflow_is_reported_and_truncated() {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "printf 12345"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let output =
            run_bounded_profile_subprocess(command, Duration::from_secs(30), Some(4), None, ())
                .unwrap();
        let stdout = output.stdout.unwrap();

        assert_eq!(stdout.bytes, b"1234");
        assert!(stdout.overflowed);
    }

    #[test]
    fn timeout_is_reported() {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let output =
            run_bounded_profile_subprocess(command, Duration::from_millis(20), None, None, ())
                .unwrap();

        assert!(output.timed_out);
        assert!(!output.status.success());
    }

    #[test]
    fn parent_exit_terminates_the_process_group() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("escaped-child");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "(sleep 0.2; printf escaped > \"$MOLDS_TEST_MARKER\") & exit 0",
            ])
            .env("MOLDS_TEST_MARKER", &marker)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let output =
            run_bounded_profile_subprocess(command, Duration::from_secs(30), None, Some(1024), ())
                .unwrap();

        assert!(output.status.success());
        assert!(!output.timed_out);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!marker.exists(), "a subprocess descendant survived");
    }

    #[test]
    fn a_command_cannot_leave_its_process_group_to_outlast_its_timeout() {
        // It tries to join this test's process group, out of reach of a
        // signal to its own.
        let mut command = Command::new("/usr/bin/env");
        command
            .args([
                "python3",
                "-c",
                "import os, time\n\
                 try: os.setpgid(0, os.getpgid(os.getppid()))\n\
                 except OSError: pass\n\
                 time.sleep(30)",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let started = Instant::now();
        let output =
            run_bounded_profile_subprocess(command, Duration::from_millis(200), None, None, ())
                .unwrap();

        assert!(output.timed_out);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn output_held_by_a_process_that_left_the_group_fails_the_run_in_time() {
        let directory = tempfile::tempdir().unwrap();
        let pid_file = directory.path().join("escaped-pid");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "python3 -c 'import os, sys, time\n\
                 os.setsid()\n\
                 open(sys.argv[1], \"w\").write(str(os.getpid()))\n\
                 time.sleep(30)' \"$MOLDS_TEST_PID_FILE\" &\n\
                 while [ ! -s \"$MOLDS_TEST_PID_FILE\" ]; do sleep 0.01; done",
            ])
            .env("MOLDS_TEST_PID_FILE", &pid_file)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let started = Instant::now();
        let result =
            run_bounded_profile_subprocess(command, Duration::from_secs(30), None, Some(1024), ());
        let elapsed = started.elapsed();
        let escaped: libc::pid_t = std::fs::read_to_string(&pid_file).unwrap().parse().unwrap();
        unsafe { libc::kill(escaped, libc::SIGKILL) };

        assert!(matches!(result, Err(ProfileSubprocessError::Control(_))));
        assert!(elapsed < Duration::from_secs(5));
    }
}
