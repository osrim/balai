use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use console::{Key, Term};
use rustix::event::{
    FdSetElement, FdSetIter, PollFd, PollFlags, Timespec, fd_set_insert, fd_set_num_elements, poll,
    select,
};
use rustix::io::Errno;
use rustix::termios::{self, OptionalActions, Termios};
use signal_hook::SigId;
use signal_hook::consts::{SIGHUP, SIGTERM, SIGWINCH};

const HIDE_CURSOR: &str = "\x1b[?25l";
const ENTER_ALTERNATE_SCREEN: &str = "\x1b[?1049h";
const LEAVE_ALTERNATE_SCREEN: &str = "\x1b[?1049l";
const SHOW_CURSOR: &str = "\x1b[?25h";
const MINIMUM_COLUMNS: u16 = 80;
const MINIMUM_ROWS: u16 = 24;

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
        let stdin = io::stdin();
        let terminal = stdin.as_fd().as_raw_fd();
        let signalled = self.signalled.as_raw_fd();
        let bound = terminal.max(signalled) + 1;
        loop {
            let mut ready = vec![FdSetElement::default(); fd_set_num_elements(2, bound)];
            fd_set_insert(&mut ready, terminal);
            fd_set_insert(&mut ready, signalled);
            // SAFETY: stdin and the signal pipe stay open while `self` lives.
            let selected = unsafe { select(bound, Some(&mut ready), None, None, None) };
            crate::detached::halt_if_interrupted();
            match selected {
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
            let ready: Vec<_> = FdSetIter::new(&ready).collect();
            if ready.contains(&signalled) {
                self.drain_signals()?;
                return Ok(Event::Resized);
            }
            if ready.contains(&terminal) {
                let key = Term::stderr().read_key_raw()?;
                if let Key::UnknownEscSeq(read) = &key {
                    finish_control_sequence(read)?;
                }
                return Ok(Event::Key(key));
            }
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

/// Moves the open screen to the alternate screen, which restoring the terminal leaves.
pub fn enter_alternate_screen() -> io::Result<()> {
    ALTERNATE.store(true, Ordering::SeqCst);
    write!(io::stderr(), "{ENTER_ALTERNATE_SCREEN}")
}

/// The terminal's size as (columns, rows), 80x24 when it can't be read.
pub fn size() -> (u16, u16) {
    termios::tcgetwinsize(io::stderr()).map_or((MINIMUM_COLUMNS, MINIMUM_ROWS), |size| {
        (size.ws_col, size.ws_row)
    })
}

/// The one row a screen shows instead of itself on a terminal smaller than 80x24: the full
/// wording where it fits, else a shorter form, cut to the width.
pub fn too_small() -> Option<String> {
    let size = termios::tcgetwinsize(io::stderr()).ok()?;
    too_small_line(size.ws_col, size.ws_row)
}

fn too_small_line(columns: u16, rows: u16) -> Option<String> {
    if columns >= MINIMUM_COLUMNS && rows >= MINIMUM_ROWS {
        return None;
    }
    let minimum = format!("{MINIMUM_COLUMNS}x{MINIMUM_ROWS}");
    let now = format!("(now {columns}x{rows}).  Q Quit");
    let full = format!("Make the window at least {minimum} {now}");
    let short = format!("Need {minimum} {now}");
    let width = usize::from(columns);
    Some(if full.len() <= width {
        full
    } else {
        short.chars().take(width).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_too_small_line_keeps_the_full_wording_where_it_fits_and_one_row_where_it_does_not() {
        let cases = [
            (
                79,
                24,
                "Make the window at least 80x24 (now 79x24).  Q Quit",
            ),
            (
                70,
                20,
                "Make the window at least 80x24 (now 70x20).  Q Quit",
            ),
            (40, 20, "Need 80x24 (now 40x20).  Q Quit"),
            (20, 20, "Need 80x24 (now 20x2"),
        ];
        for (columns, rows, line) in cases {
            assert_eq!(too_small_line(columns, rows).as_deref(), Some(line));
        }
        assert_eq!(too_small_line(80, 24), None);
    }
}
