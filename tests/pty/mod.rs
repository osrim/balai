#![allow(dead_code, reason = "each test crate uses part of the harness")]

mod screen;

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::fs::{Mode, OFlags};
use rustix::io::{Errno, ioctl_fionread};
use rustix::process::{ioctl_tiocsctty, setsid};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, Termios, Winsize, tcgetattr, tcsetwinsize};

pub use screen::Screen;

const COLUMNS: u16 = 80;
const ROWS: u16 = 24;
const PATIENCE: Duration = Duration::from_secs(20);
const QUIET: Duration = Duration::from_millis(100);

/// A pseudo-terminal: give its `stdio()` to a command's streams, then `run` or `spawn` it.
pub struct Pty {
    controller: OwnedFd,
    terminal: OwnedFd,
    columns: u16,
    rows: u16,
}

impl Pty {
    pub fn open() -> Self {
        Self::with_rows(ROWS)
    }

    pub fn with_rows(rows: u16) -> Self {
        Self::with_size(COLUMNS, rows)
    }

    pub fn with_size(columns: u16, rows: u16) -> Self {
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("open a pty");
        grantpt(&controller).expect("grant the pty");
        unlockpt(&controller).expect("unlock the pty");
        let name = ptsname(&controller, Vec::new()).expect("pty name");
        let terminal = rustix::fs::open(
            name.as_c_str(),
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .expect("open the pty terminal");
        set_size(&controller, columns, rows);
        Self {
            controller,
            terminal,
            columns,
            rows,
        }
    }

    pub fn stdio(&self) -> Stdio {
        Stdio::from(self.terminal.try_clone().expect("clone the pty terminal"))
    }

    pub fn modes(&self) -> Termios {
        tcgetattr(&self.terminal).expect("read the terminal modes")
    }

    /// Runs `command` to its exit, and returns its status and every byte it wrote to the pty.
    pub fn run(self, command: Command) -> (ExitStatus, String) {
        let ended = self.spawn(command).finish();
        (ended.status, ended.output)
    }

    /// Starts `command` in a new session with the pty as its controlling terminal, as a shell
    /// would, so Ctrl-C outside raw mode is SIGINT and `/dev/tty` is the pty.
    pub fn spawn(self, mut command: Command) -> Session {
        let terminal = self.terminal.as_raw_fd();
        // SAFETY: setsid and the ioctl are async-signal-safe; `terminal` stays open until exec.
        unsafe {
            command.pre_exec(move || {
                setsid()?;
                ioctl_tiocsctty(BorrowedFd::borrow_raw(terminal))?;
                Ok(())
            });
        }
        let spawned = Instant::now();
        let child = command.spawn().expect("command starts");
        drop(command);
        let controller = File::from(self.controller);
        let output = Arc::default();
        let first_output = Arc::default();
        let reader = {
            let mut controller = controller.try_clone().expect("clone the pty controller");
            let output = Arc::clone(&output);
            let first_output = Arc::clone(&first_output);
            thread::spawn(move || read_all(&mut controller, &output, &first_output))
        };
        Session {
            child,
            controller,
            terminal: self.terminal,
            output,
            spawned,
            first_output,
            reader,
            resizes: Vec::new(),
            columns: self.columns,
            rows: self.rows,
        }
    }
}

/// A command running on a pty, read as it writes.
pub struct Session {
    child: Child,
    controller: File,
    terminal: OwnedFd,
    output: Arc<Mutex<Vec<u8>>>,
    spawned: Instant,
    first_output: Arc<OnceLock<Instant>>,
    reader: JoinHandle<()>,
    resizes: Vec<(usize, u16, u16)>,
    columns: u16,
    rows: u16,
}

pub struct Ended {
    pub status: ExitStatus,
    /// From the spawn to the first byte on the pty, `None` when nothing was written.
    pub first_output: Option<Duration>,
    /// When `finish` saw the command exit, before the pty reader drained.
    pub exited: Instant,
    pub modes: Termios,
    pub output: String,
    pub screen: Screen,
}

impl Session {
    /// Waits until the command has written `text`.
    pub fn wait_for(&self, text: &str) {
        self.wait_until(&format!("{text:?}"), || self.output().contains(text));
    }

    /// Waits until the command has written `text` and waits for a key.
    pub fn wait_for_question(&self, text: &str) {
        self.wait_for_question_again(text, 1);
    }

    /// Waits until the command has written `text` for the `times`th time and waits for a key.
    pub fn wait_for_question_again(&self, text: &str, times: usize) {
        self.wait_until(&format!("{text:?} {times} times"), || {
            self.output().matches(text).count() >= times
        });
        self.wait_for_a_key();
    }

    pub fn send(&mut self, keys: &str) {
        self.controller
            .write_all(keys.as_bytes())
            .expect("type into the pty");
    }

    /// Types `keys`, then waits until the command has read them and waits for the next key.
    pub fn press(&mut self, keys: &str) {
        self.send(keys);
        self.wait_for_a_key();
    }

    /// Resizes the pty through `TIOCSWINSZ`, which sends SIGWINCH to the command.
    pub fn set_size(&mut self, columns: u16, rows: u16) {
        self.resizes.push((self.written(), columns, rows));
        set_size(&self.controller, columns, rows);
    }

    pub fn set_columns(&mut self, columns: u16) {
        self.set_size(columns, self.rows);
    }

    pub fn signal(&self, signal: rustix::process::Signal) {
        let pid = rustix::process::Pid::from_child(&self.child);
        rustix::process::kill_process(pid, signal).expect("signal the command");
    }

    /// What the terminal shows now.
    pub fn screen(&self) -> Screen {
        screen_after(&self.output(), &self.resizes, self.columns, self.rows)
    }

    pub fn finish(mut self) -> Ended {
        let started = Instant::now();
        let (status, exited) = loop {
            if let Some(status) = self.child.try_wait().expect("check the command") {
                break (status, Instant::now());
            }
            if started.elapsed() > PATIENCE {
                self.child.kill().expect("stop the command");
                panic!("the command did not exit:\n{:?}", self.output());
            }
            thread::sleep(Duration::from_millis(10));
        };
        let modes = tcgetattr(&self.controller).expect("read the terminal modes");
        drop(self.terminal);
        self.reader.join().expect("pty reader");
        let output = String::from_utf8(self.output.lock().expect("pty output").clone())
            .expect("UTF-8 output");
        let screen = screen_after(&output, &self.resizes, self.columns, self.rows);
        Ended {
            status,
            exited,
            first_output: self
                .first_output
                .get()
                .map(|first| first.duration_since(self.spawned)),
            modes,
            output,
            screen,
        }
    }

    /// Keys sent before the command reads in raw mode can be lost: Ctrl-C would become a signal.
    fn wait_for_a_key(&self) {
        let mut written = self.written();
        let mut quiet_since = Instant::now();
        self.wait_until("the command to read a key", || {
            if self.written() != written {
                written = self.written();
                quiet_since = Instant::now();
            }
            quiet_since.elapsed() > QUIET && self.unread_input() == 0 && self.reads_raw_keys()
        });
    }

    fn reads_raw_keys(&self) -> bool {
        let modes = tcgetattr(&self.terminal).expect("read the terminal modes");
        !modes.local_modes.contains(LocalModes::ICANON)
    }

    fn unread_input(&self) -> u64 {
        ioctl_fionread(&self.terminal).expect("count unread input")
    }

    pub fn written(&self) -> usize {
        self.output.lock().expect("pty output").len()
    }

    /// What the command wrote after `written` bytes.
    pub fn output_since(&self, written: usize) -> String {
        String::from_utf8_lossy(&self.output.lock().expect("pty output")[written..]).into_owned()
    }

    fn output(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().expect("pty output")).into_owned()
    }

    fn wait_until(&self, what: &str, mut done: impl FnMut() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(
                started.elapsed() < PATIENCE,
                "waited for {what}:\n{:?}",
                self.output()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Compares `actual` with `tests/snapshots/<name>`; `UPDATE_SNAPSHOTS=1` writes it instead.
pub fn assert_snapshot(name: &str, actual: &str) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(name);
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some_and(|value| value == "1") {
        std::fs::write(&path, actual).expect("write the snapshot");
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "{}: {error}; run with UPDATE_SNAPSHOTS=1 to write it",
            path.display()
        )
    });
    assert!(
        actual == expected,
        "{} differs; run with UPDATE_SNAPSHOTS=1 to accept\n--- expected\n{expected}\n--- actual\n{actual}",
        path.display()
    );
}

fn screen_after(output: &str, resizes: &[(usize, u16, u16)], columns: u16, rows: u16) -> Screen {
    let mut screen = Screen::new(columns, rows);
    let mut fed = 0;
    for &(at, columns, rows) in resizes {
        screen.feed(&output[fed..at]);
        screen.set_size(columns, rows);
        fed = at;
    }
    screen.feed(&output[fed..]);
    screen
}

fn set_size(controller: impl AsFd, columns: u16, rows: u16) {
    let size = Winsize {
        ws_row: rows,
        ws_col: columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    tcsetwinsize(controller, size).expect("set the pty size");
}

fn read_all(controller: &mut File, output: &Mutex<Vec<u8>>, first_output: &OnceLock<Instant>) {
    let mut buffer = [0; 4096];
    loop {
        match controller.read(&mut buffer) {
            Ok(0) => break,
            Ok(length) => {
                first_output.get_or_init(Instant::now);
                output
                    .lock()
                    .expect("pty output")
                    .extend_from_slice(&buffer[..length]);
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.raw_os_error() == Some(Errno::IO.raw_os_error()) => break,
            Err(error) => panic!("read the pty: {error}"),
        }
    }
}
