use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;

use console::{Key, Term};
use rustix::event::{
    FdSetElement, FdSetIter, PollFd, PollFlags, Timespec, fd_set_insert, fd_set_num_elements, poll,
    select,
};
use rustix::io::Errno;
use rustix::termios::{self, OptionalActions, Termios};
use signal_hook::SigId;
use signal_hook::consts::SIGWINCH;

const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";

pub enum Event {
    Key(Key),
    Resized,
}

/// The terminal in raw mode with the cursor hidden, for as long as a screen is open, so Ctrl-C
/// arrives as a key. Dropping it shows the cursor and restores the mode.
pub struct Keys {
    saved: Termios,
    resized: UnixStream,
    on_resize: SigId,
}

impl Keys {
    pub fn open() -> io::Result<Self> {
        let saved = termios::tcgetattr(io::stdin())?;
        let mut raw = saved.clone();
        raw.make_raw();
        raw.output_modes = saved.output_modes;
        let (resized, wake) = UnixStream::pair()?;
        resized.set_nonblocking(true)?;
        let on_resize = signal_hook::low_level::pipe::register(SIGWINCH, wake)?;
        let keys = Self {
            saved,
            resized,
            on_resize,
        };
        termios::tcsetattr(io::stdin(), OptionalActions::Drain, &raw)?;
        write!(io::stderr(), "{HIDE_CURSOR}")?;
        Ok(keys)
    }

    /// Waits for a key or a resize, and reads a key only once a byte is ready: with a SIGWINCH
    /// handler installed, a resize during `console`'s read would return Ctrl-C.
    pub fn next(&mut self) -> io::Result<Event> {
        let stdin = io::stdin();
        let terminal = stdin.as_fd().as_raw_fd();
        let resized = self.resized.as_raw_fd();
        let bound = terminal.max(resized) + 1;
        loop {
            let mut ready = vec![FdSetElement::default(); fd_set_num_elements(2, bound)];
            fd_set_insert(&mut ready, terminal);
            fd_set_insert(&mut ready, resized);
            // SAFETY: stdin and the resize pipe stay open while `self` lives.
            match unsafe { select(bound, Some(&mut ready), None, None, None) } {
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
            let ready: Vec<_> = FdSetIter::new(&ready).collect();
            if ready.contains(&resized) {
                self.drain_resizes()?;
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

    fn drain_resizes(&mut self) -> io::Result<()> {
        let mut buffer = [0; 64];
        loop {
            match self.resized.read(&mut buffer) {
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
        signal_hook::low_level::unregister(self.on_resize);
        let _ = termios::tcsetattr(io::stdin(), OptionalActions::Drain, &self.saved);
        let _ = write!(io::stderr(), "{SHOW_CURSOR}");
    }
}
