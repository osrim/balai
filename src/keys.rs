use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use console::{Key, Term};
use rustix::event::{
    FdSetElement, FdSetIter, PollFd, PollFlags, Timespec, fd_set_insert, fd_set_num_elements, poll,
    select,
};
use rustix::io::Errno;
use rustix::process::{Signal, kill_process_group};
use rustix::termios::{self, OptionalActions, Termios};
use signal_hook::SigId;
use signal_hook::consts::{SIGHUP, SIGTERM, SIGWINCH};

const HIDE_CURSOR: &str = "\x1b[?25l";
const ENTER_ALTERNATE_SCREEN: &str = "\x1b[?1049h";
const LEAVE_ALTERNATE_SCREEN: &str = "\x1b[?1049l";
const SHOW_CURSOR: &str = "\x1b[?25h";
/// The narrowest a screen lays out at; a narrower terminal shows the too-small line.
pub const NARROWEST: usize = 40;
/// The widest a screen lays out at, however wide the terminal.
pub const WIDEST: usize = 80;
/// Moves to the top of the screen and erases everything from there.
pub const ERASE_FROM_THE_TOP: &str = "\x1b[H\x1b[J";

/// The terminal mode a screen replaced, until the screen or a signal puts it back.
static SAVED: Mutex<Option<Termios>> = Mutex::new(None);
/// Whether a screen shows on the alternate screen, which restoring the terminal leaves.
static ALTERNATE: AtomicBool = AtomicBool::new(false);

pub enum Event {
    Key(Key),
    Resized,
}

/// The terminal in raw mode with the cursor hidden, for as long as a screen is open, so Ctrl-C
/// arrives as a key. Dropping it shows the cursor and restores the mode.
pub struct Keys {
    signalled: UnixStream,
    on_signals: Vec<SigId>,
}

impl Keys {
    pub fn open() -> io::Result<Self> {
        let saved = termios::tcgetattr(io::stdin())?;
        let mut raw = saved.clone();
        raw.make_raw();
        raw.output_modes = saved.output_modes;
        let (signalled, wake) = UnixStream::pair()?;
        signalled.set_nonblocking(true)?;
        let mut keys = Self {
            signalled,
            on_signals: Vec::new(),
        };
        for signal in [SIGWINCH, SIGTERM, SIGHUP] {
            let on_signal = signal_hook::low_level::pipe::register(signal, wake.try_clone()?)?;
            keys.on_signals.push(on_signal);
        }
        *saved_mode() = Some(saved);
        termios::tcsetattr(io::stdin(), OptionalActions::Drain, &raw)?;
        write!(io::stderr(), "{HIDE_CURSOR}")?;
        Ok(keys)
    }

    /// Waits for a key, a resize, SIGTERM or SIGHUP, and reads a key only once a byte is ready:
    /// with a SIGWINCH handler installed, a resize during `console`'s read would return Ctrl-C.
    /// A pending SIGTERM or SIGHUP ends balai before any key is read.
    pub fn next(&mut self) -> io::Result<Event> {
        loop {
            if let Some(event) = self.wait(None, None)? {
                return Ok(event);
            }
        }
    }

    /// Waits as `next` does, or until `woken` can be read or `timeout` passed: `None` then.
    pub fn next_within(
        &mut self,
        woken: BorrowedFd,
        timeout: Duration,
    ) -> io::Result<Option<Event>> {
        self.wait(Some(woken.as_raw_fd()), Some(timeout))
    }

    fn wait(
        &mut self,
        woken: Option<RawFd>,
        timeout: Option<Duration>,
    ) -> io::Result<Option<Event>> {
        let stdin = io::stdin();
        let terminal = stdin.as_fd().as_raw_fd();
        let signalled = self.signalled.as_raw_fd();
        let watched: Vec<RawFd> = [terminal, signalled].into_iter().chain(woken).collect();
        let bound = watched.iter().max().map_or(0, |fd| fd + 1);
        let timeout = timeout.map(|timeout| Timespec {
            tv_sec: timeout.as_secs().try_into().unwrap_or(i64::MAX),
            tv_nsec: timeout.subsec_nanos().into(),
        });
        loop {
            let mut ready =
                vec![FdSetElement::default(); fd_set_num_elements(watched.len(), bound)];
            for fd in &watched {
                fd_set_insert(&mut ready, *fd);
            }
            // SAFETY: stdin, the signal pipe and `woken` stay open while `self` and the caller's
            // borrow live.
            let selected = unsafe { select(bound, Some(&mut ready), None, None, timeout.as_ref()) };
            crate::detached::halt_if_interrupted();
            match selected {
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
            let ready: Vec<_> = FdSetIter::new(&ready).collect();
            if ready.contains(&signalled) {
                self.drain_signals()?;
                return Ok(Some(Event::Resized));
            }
            if ready.contains(&terminal) {
                let key = Term::stderr().read_key_raw()?;
                if let Key::UnknownEscSeq(read) = &key {
                    finish_control_sequence(read)?;
                }
                return Ok(Some(Event::Key(key)));
            }
            return Ok(None);
        }
    }

    fn drain_signals(&mut self) -> io::Result<()> {
        let mut buffer = [0; 64];
        loop {
            match self.signalled.read(&mut buffer) {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }
}

/// `console` stops after three bytes of a control sequence, so a modified key such as
/// Shift+Down (`ESC [ 1 ; 2 B`) would leave `2 B` to read as keys.
fn finish_control_sequence(read: &[char]) -> io::Result<()> {
    let is_final = |byte: char| ('@'..='~').contains(&byte);
    let unfinished =
        read.len() > 1 && read[0] == '[' && !read.last().copied().is_some_and(is_final);
    if !unfinished {
        return Ok(());
    }
    let stdin = io::stdin();
    let mut byte = [0];
    while byte_ready(&stdin)? {
        if rustix::io::read(&stdin, &mut byte)? == 0 || is_final(char::from(byte[0])) {
            break;
        }
    }
    Ok(())
}

fn byte_ready(stdin: &io::Stdin) -> io::Result<bool> {
    let mut stdin = [PollFd::new(stdin, PollFlags::IN)];
    Ok(poll(&mut stdin, Some(&Timespec::default()))? > 0)
}

impl Drop for Keys {
    fn drop(&mut self) {
        for on_signal in &self.on_signals {
            signal_hook::low_level::unregister(*on_signal);
        }
        restore_terminal();
    }
}

fn saved_mode() -> std::sync::MutexGuard<'static, Option<Termios>> {
    SAVED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Shows the cursor and restores the mode a screen replaced, once; does nothing without one.
/// A second caller waits until the first has restored it.
pub fn restore_terminal() {
    let mut saved = saved_mode();
    let Some(mode) = saved.take() else {
        return;
    };
    if ALTERNATE.swap(false, Ordering::SeqCst) {
        let _ = write!(io::stderr(), "{LEAVE_ALTERNATE_SCREEN}");
    }
    let _ = write!(io::stderr(), "{SHOW_CURSOR}");
    let _ = termios::tcsetattr(io::stdin(), OptionalActions::Drain, &mode);
}

/// Sends SIGINT to the terminal's foreground process group, as Ctrl-C does outside raw mode: it
/// ends the running `git` calls, and then balai.
pub fn interrupt() -> io::Result<()> {
    let group = termios::tcgetpgrp(io::stdin())?;
    kill_process_group(group, Signal::INT)?;
    Ok(())
}

/// Moves the open screen to the alternate screen, which restoring the terminal leaves.
pub fn enter_alternate_screen() -> io::Result<()> {
    ALTERNATE.store(true, Ordering::SeqCst);
    write!(io::stderr(), "{ENTER_ALTERNATE_SCREEN}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
}

impl Size {
    const UNKNOWN: Self = Self {
        columns: 80,
        rows: 24,
    };

    /// The terminal's size, 80x24 when it can't be read.
    pub fn read() -> Self {
        termios::tcgetwinsize(io::stderr()).map_or(Self::UNKNOWN, |size| Self {
            columns: size.ws_col,
            rows: size.ws_row,
        })
    }

    /// The columns a screen lays out at: the terminal's, within `NARROWEST` and `WIDEST`.
    pub fn layout_width(self) -> usize {
        usize::from(self.columns).clamp(NARROWEST, WIDEST)
    }

    /// The one row a screen shows instead of itself when the terminal is narrower than
    /// `NARROWEST` or has fewer rows than the screen needs at `layout_width()`: the full wording
    /// where it fits, else a shorter form, cut to the width.
    pub fn too_small(self, rows_needed: usize) -> Option<String> {
        let Self { columns, rows } = self;
        if usize::from(columns) >= NARROWEST && usize::from(rows) >= rows_needed {
            return None;
        }
        let minimum = format!("{}x{rows_needed}", self.layout_width());
        let now = format!("(now {columns}x{rows}).  Q Quit");
        let full = format!("Make the window at least {minimum} {now}");
        let short = format!("Need {minimum} {now}");
        let columns = usize::from(columns);
        Some(if full.len() <= columns {
            full
        } else {
            short.chars().take(columns).collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_too_small_line_names_the_size_the_screen_needs_in_one_row() {
        let cases = [
            (80, 8, "Make the window at least 80x9 (now 80x8).  Q Quit"),
            (120, 8, "Make the window at least 80x9 (now 120x8).  Q Quit"),
            (39, 24, "Need 40x9 (now 39x24).  Q Quit"),
            (20, 20, "Need 40x9 (now 20x20"),
        ];
        for (columns, rows, line) in cases {
            assert_eq!(Size { columns, rows }.too_small(9).as_deref(), Some(line));
        }
        let fits = Size {
            columns: 40,
            rows: 9,
        };
        assert_eq!(fits.too_small(9), None);
    }

    #[test]
    fn the_layout_width_is_the_terminals_columns_within_40_and_80() {
        let widths = [(20, 40), (40, 40), (57, 57), (80, 80), (200, 80)];
        for (columns, width) in widths {
            assert_eq!(Size { columns, rows: 24 }.layout_width(), width);
        }
    }
}
