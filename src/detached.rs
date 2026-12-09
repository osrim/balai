use std::env;
use std::ffi::c_int;
use std::fmt;
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, setsid, waitid};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

/// How long one fetch or gh call may take (D41).
const DEADLINE: Duration = Duration::from_secs(30);
/// How long a stopped call has to end after SIGTERM, and then to close its pipes after SIGKILL.
const GRACE: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(10);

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

/// On Ctrl-C, SIGTERM or SIGHUP, kills every running call, then lets the signal end balai.
/// The calls run in their own sessions, so the terminal's signals no longer reach them.
pub fn end_calls_on_interrupt() -> io::Result<()> {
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
    let mut stdout = Drain::new(call.child.stdout.take());
    let mut stderr = Drain::new(call.child.stderr.take());
    loop {
        if call.has_exited()? && stdout.is_done() && stderr.is_done() {
            let status = call.reap()?;
            return Ok(Some(Output {
                status,
                stdout: stdout.into_bytes(),
                stderr: stderr.into_bytes(),
            }));
        }
        if started.elapsed() >= deadline || cancelled() {
            call.stop(|| stdout.is_done() && stderr.is_done())?;
            let until = Instant::now() + GRACE;
            stdout.wait_until(until);
            stderr.wait_until(until);
            return Ok(None);
        }
        thread::sleep(POLL);
    }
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

    /// SIGTERM to the group, then SIGKILL once the command and `closed` are done or after
    /// the grace period, then reaps it.
    fn stop(&mut self, mut closed: impl FnMut() -> bool) -> io::Result<()> {
        let _ = kill_process_group(self.group, Signal::TERM);
        let until = Instant::now() + GRACE;
        while Instant::now() < until && !(self.has_exited()? && closed()) {
            thread::sleep(POLL);
        }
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

/// Reads a pipe to its end on its own thread, so a full pipe never blocks the command.
struct Drain {
    receiver: Option<Receiver<Vec<u8>>>,
    bytes: Option<Vec<u8>>,
}

impl Drain {
    fn new(pipe: Option<impl Read + Send + 'static>) -> Self {
        let Some(mut pipe) = pipe else {
            return Self {
                receiver: None,
                bytes: Some(Vec::new()),
            };
        };
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = sender.send(bytes);
        });
        Self {
            receiver: Some(receiver),
            bytes: None,
        }
    }

    fn is_done(&mut self) -> bool {
        if self.bytes.is_none()
            && let Some(receiver) = &self.receiver
        {
            self.bytes = receiver.try_recv().ok();
        }
        self.bytes.is_some()
    }

    /// Waits for the end of the pipe until `until`; a descendant that escaped the kill keeps
    /// its reader thread until it exits.
    fn wait_until(&mut self, until: Instant) {
        if self.bytes.is_none()
            && let Some(receiver) = &self.receiver
        {
            let left = until.saturating_duration_since(Instant::now());
            self.bytes = receiver.recv_timeout(left).ok();
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        self.bytes.unwrap_or_default()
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
    fn ctrl_c_before_the_listener_starts_still_ends_balai_by_sigint_and_its_calls() {
        if let Some(dir) = env::var_os(INTERRUPTED_RUN) {
            let pid_file = Path::new(&dir).join("pid");
            let script = format!(
                "echo $$ > {:?}.new; mv {0:?}.new {0:?}; exec sleep 60",
                pid_file
            );
            thread::spawn(move || run(&mut sh(&script), LONG, || false));
            while !pid_file.exists() {
                thread::sleep(POLL);
            }
            record_interrupt(SIGINT).unwrap();
            signal_hook::low_level::raise(SIGINT).unwrap();
            end_calls_on_interrupt().unwrap();
            halt_if_interrupted();
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut copy = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "detached::tests::ctrl_c_before_the_listener_starts_still_ends_balai_by_sigint_and_its_calls",
            ])
            .env(INTERRUPTED_RUN, dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid_file = dir.path().join("pid");
        let started = Instant::now();
        while !pid_file.exists() {
            assert!(started.elapsed() < LONG, "the call didn't start");
            thread::sleep(POLL);
        }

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
        let ended = Instant::now();
        while is_running(&pid_file) {
            assert!(
                ended.elapsed() < Duration::from_secs(1),
                "the call still runs"
            );
            thread::sleep(POLL);
        }
    }

    #[test]
    fn reports_a_command_that_cannot_start() {
        let error = run(&mut Command::new("/nonexistent/balai-test"), LONG, || false).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
