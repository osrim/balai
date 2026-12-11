use std::fmt;
use std::io::{self, IsTerminal, Stderr, Stdout, Write};

use rustix::termios;

use crate::progress::{LiveLine, Phase, Progress, Silent};
use crate::run_log::RunLog;
use crate::term::{self, Decision, Env};

/// Output that writes its styles only when the decision turns colour on.
pub trait Render {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result;
}

impl<T: Render + ?Sized> Render for &T {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        (**self).render(f, decision)
    }
}

/// Output that wraps to a width, so a view can draw it again when the terminal's width changes.
pub trait Reflow {
    fn at(&self, width: usize) -> Box<dyn Render + '_>;
}

impl Reflow for String {
    fn at(&self, _: usize) -> Box<dyn Render + '_> {
        Box::new(self)
    }
}

impl Render for String {
    fn render(&self, f: &mut fmt::Formatter<'_>, _: Decision) -> fmt::Result {
        f.write_str(self)
    }
}

pub struct Styled<'a, T: ?Sized> {
    value: &'a T,
    decision: Decision,
}

impl<'a, T: Render + ?Sized> Styled<'a, T> {
    pub fn new(value: &'a T, decision: Decision) -> Self {
        Self { value, decision }
    }
}

impl<T: Render + ?Sized> fmt::Display for Styled<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.render(f, self.decision)
    }
}

pub struct Stream<W> {
    writer: W,
    decision: Decision,
    is_terminal: bool,
}

impl<W: Write> Write for Stream<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writer.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

/// stdout and stderr with their decisions, the live line while planning, and the run log that
/// takes a copy of stdout and of the error that stops the run. Switching streams flushes the one written last; any write ends
/// the live line first.
pub struct Screen<O = Stdout, E = Stderr> {
    out: Stream<O>,
    err: Stream<E>,
    live: Option<LiveLine>,
    log: Option<RunLog>,
    /// Whether progress leaves a row per phase; an unattended run's does not.
    rows: bool,
}

impl Screen {
    pub fn new(env: &Env) -> Self {
        Self {
            out: stream(io::stdout(), env),
            err: stream(io::stderr(), env),
            live: None,
            log: None,
            rows: true,
        }
    }

    /// Draws the live line of `phase` when stderr is a terminal that can move the cursor.
    pub fn start_progress(&mut self, env: &Env, phase: Phase) {
        if !draws_progress(env) {
            return;
        }
        let env = env.clone();
        let width = move || {
            let columns = termios::tcgetwinsize(io::stderr()).ok();
            env.width(columns.map(|size| size.ws_col))
        };
        let live = LiveLine::start(Box::new(io::stderr()), self.err.decision, width, phase);
        self.show_live_line(if self.rows {
            live
        } else {
            live.leaving_no_rows()
        });
    }

    /// Keeps the live line from leaving rows, for an unattended run.
    pub fn leave_no_rows(&mut self) {
        self.rows = false;
    }

    /// Whether the rows on the terminal stand for the per-item lines: on an interactive run
    /// whose record and live line both reach the terminal.
    pub fn leaves_rows(&self, env: &Env) -> bool {
        self.out.is_terminal && draws_progress(env) && self.rows
    }
}

fn draws_progress(env: &Env) -> bool {
    io::stderr().is_terminal() && env.can_move_cursor()
}

fn stream<W: IsTerminal>(writer: W, env: &Env) -> Stream<W> {
    let is_terminal = writer.is_terminal();
    Stream {
        writer,
        decision: term::decide(env, is_terminal),
        is_terminal,
    }
}

impl<O, E> Screen<O, E> {
    /// The colour decisions as (stdout, stderr), read without flushing either stream.
    pub fn decisions(&self) -> (Decision, Decision) {
        (self.out.decision, self.err.decision)
    }

    pub fn stdout_is_terminal(&self) -> bool {
        self.out.is_terminal
    }

    /// Copies every later write to stdout, and the error that stops the run, to `log`.
    pub fn log_to(&mut self, log: RunLog) {
        self.log = Some(log);
    }

    fn show_live_line(&mut self, live: LiveLine) {
        self.live = Some(live);
    }

    /// Where planning reports its phases: the live line, or nowhere.
    pub fn progress(&self) -> &dyn Progress {
        match &self.live {
            Some(live) => live,
            None => &Silent,
        }
    }
}

impl<O: Write, E: Write> Screen<O, E> {
    pub fn out(&mut self) -> io::Result<&mut Stream<O>> {
        self.live = None;
        self.err.flush()?;
        Ok(&mut self.out)
    }

    pub fn err(&mut self) -> io::Result<&mut Stream<E>> {
        self.live = None;
        self.out.flush()?;
        Ok(&mut self.err)
    }

    pub fn print(&mut self, value: &(impl Render + ?Sized)) -> io::Result<()> {
        self.copy_to_log(value);
        let out = self.out()?;
        let decision = out.decision;
        write!(out, "{}", Styled::new(value, decision))
    }

    /// Writes `value` on stdout above the live line, which stays, and flushes it.
    pub fn record(&mut self, value: &(impl Render + ?Sized)) -> io::Result<()> {
        self.copy_to_log(value);
        self.err.flush()?;
        let out = &mut self.out;
        let mut write = || {
            write!(out, "{}", Styled::new(value, out.decision))?;
            out.flush()
        };
        match &self.live {
            Some(live) => live.above(write),
            None => write(),
        }
    }

    pub fn show(&mut self, value: &(impl Render + ?Sized)) -> io::Result<()> {
        let err = self.err()?;
        let decision = err.decision;
        write!(err, "{}", Styled::new(value, decision))
    }

    /// Like `show`, but still writes when stdout can no longer be flushed, such as a closed pipe.
    pub fn show_fatal(&mut self, value: &(impl Render + ?Sized)) -> io::Result<()> {
        self.copy_to_log(value);
        self.live = None;
        let _ = self.out.flush();
        let decision = self.err.decision;
        write!(self.err, "{}", Styled::new(value, decision))
    }

    fn copy_to_log(&mut self, value: &(impl Render + ?Sized)) {
        if let Some(log) = &mut self.log {
            log.write(value);
        }
    }

    /// The failed step of a run log balai couldn't write, so far.
    pub fn log_failed_step(&self) -> Option<String> {
        self.log.as_ref()?.failed_step()
    }

    /// Ends the run log with `exit_code`, and shows a log balai couldn't write as a failed step,
    /// which turns a run that succeeded into one that failed.
    pub fn finish_log(&mut self, exit_code: u8) -> u8 {
        let Some(log) = self.log.take() else {
            return exit_code;
        };
        match log.finish(exit_code) {
            Ok(()) => exit_code,
            Err(failed) => {
                let _ = self.show_fatal(&failed);
                exit_code.max(1)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::{LiveLine, Phase};
    use crate::test_support::STYLED;
    use std::sync::{Arc, Mutex};

    type Log = Arc<Mutex<Vec<String>>>;

    /// Holds writes until a flush, then appends them to the shared log under its name.
    struct Buffered {
        name: &'static str,
        pending: Vec<u8>,
        log: Log,
    }

    impl Write for Buffered {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.pending.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if !self.pending.is_empty() {
                let text = String::from_utf8(std::mem::take(&mut self.pending)).unwrap();
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("{}: {text}", self.name));
            }
            Ok(())
        }
    }

    fn buffered(name: &'static str, log: &Log) -> Buffered {
        Buffered {
            name,
            pending: Vec::new(),
            log: Arc::clone(log),
        }
    }

    fn screen(log: &Log) -> Screen<Buffered, Buffered> {
        let stream = |name| Stream {
            writer: buffered(name, log),
            decision: Decision::PLAIN,
            is_terminal: false,
        };
        Screen {
            out: stream("out"),
            err: stream("err"),
            live: None,
            log: None,
            rows: true,
        }
    }

    /// A live line that logs each draw as `live: <bytes>`.
    fn live_line(log: &Log) -> LiveLine {
        let phase = Phase::Discovery {
            scan_folders: vec!["~/projects".to_owned()],
        };
        LiveLine::start(
            Box::new(buffered("live", log)),
            Decision::PLAIN,
            || 80,
            phase,
        )
    }

    fn without_escapes(log: &Log) -> Vec<String> {
        log.lock()
            .unwrap()
            .iter()
            .map(|entry| entry.replace(['\r'], "").replace("\x1b[K", ""))
            .filter(|entry| entry != "live: ")
            .collect()
    }

    #[test]
    fn writing_to_either_stream_clears_the_live_line_first() {
        for stream in ["out", "err"] {
            let log = Log::default();
            let mut screen = screen(&log);
            screen.show_live_line(live_line(&log));

            match stream {
                "out" => {
                    write!(screen.out().unwrap(), "plan").unwrap();
                    screen.err().unwrap();
                }
                _ => {
                    write!(screen.err().unwrap(), "error").unwrap();
                    screen.out().unwrap();
                }
            }

            let expected = match stream {
                "out" => "out: plan",
                _ => "err: error",
            };
            assert_eq!(
                without_escapes(&log),
                ["live: Finding repositories in ~/projects", expected]
            );
            assert!(log.lock().unwrap()[1].ends_with("\r\x1b[K"), "{log:?}");
        }
    }

    #[test]
    fn recording_a_line_writes_it_where_the_live_line_was_and_keeps_the_live_line() {
        let log = Log::default();
        let mut screen = screen(&log);
        screen.show_live_line(live_line(&log));

        screen
            .record(&"  + removed  app  feature  1.2 kB\n".to_owned())
            .unwrap();
        drop(screen);

        assert_eq!(
            *log.lock().unwrap(),
            [
                "live: \rFinding repositories in ~/projects\x1b[K",
                "live: \r\x1b[K",
                "out:   + removed  app  feature  1.2 kB\n",
                "live: \rFinding repositories in ~/projects\x1b[K",
                "live: \r\x1b[K",
            ]
        );
    }

    #[test]
    fn recording_without_a_live_line_writes_and_flushes_stdout() {
        let log = Log::default();
        let mut screen = screen(&log);

        screen
            .record(&"Removing ~/worktrees/feature\n".to_owned())
            .unwrap();

        assert_eq!(
            *log.lock().unwrap(),
            ["out: Removing ~/worktrees/feature\n"]
        );
    }

    #[test]
    fn dropping_the_screen_clears_the_live_line() {
        let log = Log::default();
        let mut screen = screen(&log);
        screen.show_live_line(live_line(&log));

        drop(screen);

        assert_eq!(log.lock().unwrap().last().unwrap(), "live: \r\x1b[K");
    }

    #[test]
    fn writing_to_one_stream_flushes_the_other_first() {
        let log = Log::default();
        let mut screen = screen(&log);

        write!(screen.out().unwrap(), "plan").unwrap();
        write!(screen.err().unwrap(), "question").unwrap();
        write!(screen.out().unwrap(), "summary").unwrap();
        screen.err().unwrap();

        assert_eq!(
            *log.lock().unwrap(),
            ["out: plan", "err: question", "out: summary"]
        );
    }

    struct Heading;

    impl Render for Heading {
        fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
            let style = decision.style(crate::style::HEADING);
            writeln!(f, "{style}Remove:{style:#}")
        }
    }

    #[test]
    fn print_renders_with_the_stdout_decision() {
        let log = Log::default();
        let mut screen = screen(&log);
        screen.out.decision = STYLED;

        screen.print(&Heading).unwrap();
        screen.err().unwrap();

        assert_eq!(*log.lock().unwrap(), ["out: \x1b[1mRemove:\x1b[0m\n"]);
    }
}
