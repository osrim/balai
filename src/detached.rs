use std::env;
use std::ffi::c_int;
use std::fmt;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::{Errno, ioctl_fionbio};
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, setsid, waitid};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

/// How long one fetch or gh call may take (D41).
const DEADLINE: Duration = Duration::from_secs(30);
/// How long a stopped call has to end after SIGTERM.
const GRACE: Duration = Duration::from_millis(500);
/// The longest wait between checks of the deadline and of `cancelled`.
const POLL: Duration = Duration::from_millis(10);
/// The first wait for the command to exit once its pipes closed; it doubles up to `POLL`.
const EXIT_WAIT: Duration = Duration::from_micros(100);
/// The most one read takes from a pipe.
const CHUNK: usize = 8192;

const INTERRUPTS: [c_int; 3] = [SIGINT, SIGTERM, SIGHUP];

/// The signal that interrupted balai, or 0. Set by the signal handler, so the thread the
/// signal lands on knows before it runs on.
static INTERRUPTED_BY: AtomicUsize = AtomicUsize::new(0);

/// The process groups of the calls still running, ended when balai is interrupted.
static RUNNING: Mutex<Vec<Pid>> = Mutex::new(Vec::new());

/// The deadline of each call: 30 s, or `BALAI_TEST_DEADLINE` seconds in a debug build.
pub fn deadline() -> Duration {
    static DEADLINE_IN_USE: OnceLock<Duration> = OnceLock::new();
    *DEADLINE_IN_USE.get_or_init(|| {
        env::var("BALAI_TEST_DEADLINE")
            .ok()
            .filter(|_| cfg!(debug_assertions))
            .and_then(|seconds| seconds.parse().ok())
            .map_or(DEADLINE, Duration::from_secs)
    })
}

/// A call that ended without an answer within its deadline.
#[derive(Debug, Clone, PartialEq)]
pub struct NoAnswer {
    /// The host it waited for, when it has one.
    pub host: Option<String>,
    pub deadline: Duration,
}

impl fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no answer within {}", seconds(self.deadline))
    }
}

impl std::error::Error for NoAnswer {}

/// `30 s`.
pub fn seconds(duration: Duration) -> String {
    format!("{} s", duration.as_secs())
}

/// On Ctrl-C, SIGTERM or SIGHUP, restores the terminal, kills every running call, then lets the
/// signal end balai. The calls run in their own sessions, so the terminal's signals no longer
/// reach them. Watches once however often it is called.
pub fn end_calls_on_interrupt() -> io::Result<()> {
    static WATCHING: AtomicBool = AtomicBool::new(false);
    if WATCHING.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    for signal in INTERRUPTS {
        record_interrupt(signal)?;
    }
    let mut signals = Signals::new(INTERRUPTS)?;
    thread::Builder::new()
        .name("interrupt".to_owned())
        .spawn(move || {
            if let Some(signal) = signals.forever().next() {
                end_by(signal);
            }
        })?;
    // A signal that came before the listener was registered reached only the handler.
    halt_if_interrupted();
    Ok(())
}

fn record_interrupt(signal: c_int) -> io::Result<()> {
    let value = usize::try_from(signal).map_err(io::Error::other)?;
    signal_hook::flag::register_usize(signal, &INTERRUPTED_BY, value).map(drop)
}

fn interrupted_by() -> Option<c_int> {
    match INTERRUPTED_BY.load(Ordering::SeqCst) {
        0 => None,
        signal => c_int::try_from(signal).ok(),
    }
}

fn kill_all() {
    for group in running().iter() {
        let _ = kill_process_group(*group, Signal::KILL);
    }
}

/// Once balai is interrupted, kills every running call and ends balai by the signal, so
/// nothing that the signal cut short is reported.
pub fn halt_if_interrupted() {
    if let Some(signal) = interrupted_by() {
        end_by(signal);
    }
}

fn end_by(signal: c_int) {
    crate::keys::restore_terminal();
    kill_all();
    let _ = signal_hook::low_level::emulate_default_handler(signal);
}

fn running() -> MutexGuard<'static, Vec<Pid>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `command` in a new session, so it has no terminal to prompt on, with stdin closed.
/// Returns `None` when `deadline` passed or `cancelled` turned true before the command exited
/// and closed its output.
pub fn run(
    command: &mut Command,
    deadline: Duration,
    cancelled: impl Fn() -> bool,
) -> io::Result<Option<Output>> {
    let started = Instant::now();
    let mut call = Call::start(command)?;
    let mut pipes = Pipes::take(&mut call.child)?;
    if call.wait_for_end(&mut pipes, started + deadline, cancelled)? {
        let status = call.reap()?;
        let [stdout, stderr] = pipes.into_bytes();
        return Ok(Some(Output {
            status,
            stdout,
            stderr,
        }));
    }
    call.stop(&mut pipes)?;
    Ok(None)
}

/// A running command, registered until it is reaped.
struct Call {
    child: Child,
    group: Pid,
    reaped: bool,
}

impl Call {
    fn start(command: &mut Command) -> io::Result<Self> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: setsid is async-signal-safe and touches no memory of the parent.
        unsafe {
            command.pre_exec(|| setsid().map(drop).map_err(io::Error::from));
        }
        let mut running = running();
        let child = command.spawn()?;
        let group = Pid::from_child(&child);
        if interrupted_by().is_some() {
            let _ = kill_process_group(group, Signal::KILL);
        }
        running.push(group);
        Ok(Self {
            child,
            group,
            reaped: false,
        })
    }

    /// Whether the command exited, leaving it unreaped so its process group id stays reserved.
    fn has_exited(&self) -> io::Result<bool> {
        let exited = waitid(
            WaitId::Pid(self.group),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        )?;
        Ok(exited.is_some())
    }

    /// Reads the command's output until it exits and closes its pipes, `until` passes or
    /// `cancelled` turns true. Returns whether it ended.
    fn wait_for_end(
        &self,
        pipes: &mut Pipes,
        until: Instant,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<bool> {
        let mut exit_wait = EXIT_WAIT;
        loop {
            if pipes.are_closed() && self.has_exited()? {
                return Ok(true);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || cancelled() {
                return Ok(false);
            }
            if pipes.are_closed() {
                thread::sleep(exit_wait.min(left));
                exit_wait = (exit_wait * 2).min(POLL);
            } else {
                pipes.read_within(left.min(POLL))?;
            }
        }
    }

    /// SIGTERM to the group, then SIGKILL once the command ended or after the grace period,
    /// then reaps it.
    fn stop(&mut self, pipes: &mut Pipes) -> io::Result<()> {
        let _ = kill_process_group(self.group, Signal::TERM);
        self.wait_for_end(pipes, Instant::now() + GRACE, || false)?;
        let _ = kill_process_group(self.group, Signal::KILL);
        self.reap().map(drop)
    }

    fn reap(&mut self) -> io::Result<ExitStatus> {
        running().retain(|group| *group != self.group);
        self.reaped = true;
        self.child.wait()
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = kill_process_group(self.group, Signal::KILL);
            let _ = self.reap();
        }
    }
}

/// The command's stdout and stderr, read on this thread without blocking, so a full pipe
/// never blocks the command.
struct Pipes([Pipe; 2]);

impl Pipes {
    fn take(child: &mut Child) -> io::Result<Self> {
        Ok(Self([
            Pipe::new(child.stdout.take().map(OwnedFd::from))?,
            Pipe::new(child.stderr.take().map(OwnedFd::from))?,
        ]))
    }

    fn are_closed(&self) -> bool {
        self.0.iter().all(|pipe| pipe.fd.is_none())
    }

    /// Waits up to `timeout` for output on the open pipes, then reads a chunk from each.
    fn read_within(&mut self, timeout: Duration) -> io::Result<()> {
        let mut open: Vec<PollFd<'_>> = self
            .0
            .iter()
            .filter_map(|pipe| pipe.fd.as_ref())
            .map(|fd| PollFd::new(fd, PollFlags::IN))
            .collect();
        let timeout = Timespec::try_from(timeout).map_err(io::Error::other)?;
        match poll(&mut open, Some(&timeout)) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        for pipe in &mut self.0 {
            pipe.read_chunk();
        }
        Ok(())
    }

    fn into_bytes(self) -> [Vec<u8>; 2] {
        self.0.map(|pipe| pipe.bytes)
    }
}

/// One pipe, open until its end or a read error.
struct Pipe {
    fd: Option<OwnedFd>,
    bytes: Vec<u8>,
}

impl Pipe {
    fn new(fd: Option<OwnedFd>) -> io::Result<Self> {
        if let Some(fd) = &fd {
            ioctl_fionbio(fd, true)?;
        }
        Ok(Self {
            fd,
            bytes: Vec::new(),
        })
    }

    /// Reads at most one chunk, so a pipe that stays full cannot hold off the deadline or the
    /// other pipe.
    fn read_chunk(&mut self) {
        let Some(fd) = &self.fd else {
            return;
        };
        let mut chunk = [0; CHUNK];
        loop {
            match rustix::io::read(fd, &mut chunk) {
                Ok(0) => break,
                Ok(count) => return self.bytes.extend_from_slice(&chunk[..count]),
                Err(Errno::AGAIN) => return,
                Err(Errno::INTR) => {}
                // shortcut: a read error ends the pipe and keeps the bytes read so far, as
                // `read_to_end` did; the caller cannot tell it from a short answer.
                Err(_) => break,
            }
        }
        self.fd = None;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use rustix::process::{Pid, getsid};

    use super::*;

    const LONG: Duration = Duration::from_secs(20);

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    fn is_running(pid_file: &Path) -> bool {
        let pid = fs::read_to_string(pid_file).expect("the command wrote its pid");
        sh(&format!("kill -0 {}", pid.trim()))
            .output()
            .expect("kill runs")
            .status
            .success()
    }

    #[test]
    fn returns_every_byte_of_output_larger_than_a_pipe_buffer() {
        let output = run(
            &mut sh("head -c 1000000 /dev/zero; head -c 300000 /dev/zero >&2; exit 3"),
            LONG,
            || false,
        )
        .unwrap()
        .expect("an answer");

        assert_eq!(output.stdout.len(), 1_000_000);
        assert_eq!(output.stderr.len(), 300_000);
        assert_eq!(output.status.code(), Some(3));
    }

    #[test]
    fn answers_a_command_that_exits_at_once_about_as_fast_as_a_plain_spawn() {
        let timed = |call: &dyn Fn()| {
            let started = Instant::now();
            call();
            started.elapsed()
        };
        let (mut detached, mut plain) = (Duration::MAX, Duration::MAX);
        for _ in 0..10 {
            detached = detached.min(timed(&|| {
                run(&mut Command::new("/usr/bin/true"), LONG, || false)
                    .unwrap()
                    .expect("an answer");
            }));
            plain = plain.min(timed(&|| {
                Command::new("/usr/bin/true").output().unwrap();
            }));
        }

        assert!(
            detached < plain + Duration::from_millis(5),
            "detached {detached:?}, plain {plain:?}"
        );
    }

    #[test]
    fn a_pipe_full_of_output_gives_one_chunk_per_read_so_the_deadline_gets_its_turn() {
        let (reader, mut writer) = io::pipe().unwrap();
        ioctl_fionbio(&writer, true).unwrap();
        let mut written = 0;
        while let Ok(count) = io::Write::write(&mut writer, &[0; 4096]) {
            written += count;
        }
        let mut pipe = Pipe::new(Some(reader.into())).unwrap();

        pipe.read_chunk();

        assert!(written > CHUNK, "{written}");
        assert_eq!(pipe.bytes.len(), CHUNK);
        assert!(pipe.fd.is_some());
    }

    #[test]
    fn closes_stdin() {
        let output = run(&mut sh("cat; echo read"), LONG, || false)
            .unwrap()
            .expect("an answer");

        assert_eq!(output.stdout, b"read\n");
    }

    #[test]
    fn kills_the_command_and_its_descendants_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let started = Instant::now();

        let output = run(
            &mut sh(&format!("sleep 60 & echo $! > {:?}; wait", pid_file)),
            Duration::from_millis(300),
            || false,
        )
        .unwrap();

        assert!(output.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(!is_running(&pid_file));
    }

    #[test]
    fn stops_waiting_for_a_descendant_that_holds_the_pipe_open() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let started = Instant::now();

        let output = run(
            &mut sh(&format!("sleep 60 & echo $! > {:?}; exit 0", pid_file)),
            Duration::from_millis(300),
            || false,
        )
        .unwrap();

        assert!(output.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(!is_running(&pid_file));
    }

    #[test]
    fn kills_a_command_that_closed_its_output_but_runs_past_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let started = Instant::now();

        let output = run(
            &mut sh(&format!(
                "echo $$ > {:?}; exec >&- 2>&-; sleep 60",
                pid_file
            )),
            Duration::from_millis(300),
            || false,
        )
        .unwrap();

        assert!(output.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(!is_running(&pid_file));
    }

    #[test]
    fn kills_a_command_that_ignores_sigterm() {
        let started = Instant::now();

        let output = run(
            &mut sh("trap '' TERM; while :; do sleep 0.05; done"),
            Duration::from_millis(300),
            || false,
        )
        .unwrap();

        assert!(output.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn stops_a_command_when_it_is_cancelled() {
        let cancelled = AtomicBool::new(false);
        let started = Instant::now();

        let output = run(&mut sh("sleep 60"), LONG, || {
            if started.elapsed() > Duration::from_millis(200) {
                cancelled.store(true, Ordering::SeqCst);
            }
            cancelled.load(Ordering::SeqCst)
        })
        .unwrap();

        assert!(output.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn starts_the_command_as_the_leader_of_a_new_session() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let session = std::sync::Mutex::new(None);

        run(
            &mut sh(&format!(
                "echo $$ > {:?}.new; mv {0:?}.new {0:?}; sleep 60",
                pid_file
            )),
            LONG,
            || {
                let Ok(pid) = fs::read_to_string(&pid_file) else {
                    return false;
                };
                let pid = Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
                *session.lock().unwrap() = Some((pid, getsid(Some(pid)).unwrap()));
                true
            },
        )
        .unwrap();

        let (pid, session) = session.into_inner().unwrap().expect("the command started");
        assert_eq!(session, pid);
        assert_ne!(session, getsid(None).unwrap());
    }

    /// Makes the copy of the test binary play the interrupted balai.
    const INTERRUPTED_RUN: &str = "BALAI_TEST_INTERRUPTED_RUN";

    #[test]
    fn ctrl_c_before_the_listener_starts_still_ends_balai_by_sigint() {
        if env::var_os(INTERRUPTED_RUN).is_some() {
            record_interrupt(SIGINT).unwrap();
            signal_hook::low_level::raise(SIGINT).unwrap();
            end_calls_on_interrupt().unwrap();
            return;
        }
        let mut copy = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "detached::tests::ctrl_c_before_the_listener_starts_still_ends_balai_by_sigint",
            ])
            .env(INTERRUPTED_RUN, "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let interrupted = Instant::now();
        let status = loop {
            if let Some(status) = copy.try_wait().unwrap() {
                break status;
            }
            if interrupted.elapsed() > Duration::from_secs(1) {
                copy.kill().unwrap();
                panic!("still running 1 s after the interrupt");
            }
            thread::sleep(POLL);
        };

        assert_eq!(status.signal(), Some(SIGINT), "{status:?}");
    }

    #[test]
    fn reports_a_command_that_cannot_start() {
        let error = run(&mut Command::new("/nonexistent/balai-test"), LONG, || false).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
