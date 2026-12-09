use std::fmt;
use std::io::{self, IsTerminal, Stderr, Stdout, Write};

use crate::term::{self, Decision, Env};

/// Output that writes its styles only when the decision turns colour on.
pub trait Render {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result;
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
}

impl<W: Write> Write for Stream<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writer.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

/// stdout and stderr with their decisions; switching streams flushes the one written last.
pub struct Screen<O = Stdout, E = Stderr> {
    out: Stream<O>,
    err: Stream<E>,
}

impl Screen {
    pub fn new(env: &Env) -> Self {
        Self {
            out: stream(io::stdout(), env),
            err: stream(io::stderr(), env),
        }
    }
}

fn stream<W: IsTerminal>(writer: W, env: &Env) -> Stream<W> {
    let decision = term::decide(env, writer.is_terminal());
    Stream { writer, decision }
}

impl<O, E> Screen<O, E> {
    /// The colour decisions as (stdout, stderr), read without flushing either stream.
    pub fn decisions(&self) -> (Decision, Decision) {
        (self.out.decision, self.err.decision)
    }
}

impl<O: Write, E: Write> Screen<O, E> {
    pub fn out(&mut self) -> io::Result<&mut Stream<O>> {
        self.err.flush()?;
        Ok(&mut self.out)
    }

    pub fn err(&mut self) -> io::Result<&mut Stream<E>> {
        self.out.flush()?;
        Ok(&mut self.err)
    }

    /// Flushes both streams so a prompt that writes to the terminal itself comes after them.
    pub fn hand_over_to_prompt(&mut self) -> io::Result<()> {
        self.out.flush()?;
        self.err.flush()
    }

    pub fn print(&mut self, value: &(impl Render + ?Sized)) -> io::Result<()> {
        let out = self.out()?;
        let decision = out.decision;
        write!(out, "{}", Styled::new(value, decision))
    }

    pub fn show(&mut self, value: &(impl Render + ?Sized)) -> io::Result<()> {
        let err = self.err()?;
        let decision = err.decision;
        write!(err, "{}", Styled::new(value, decision))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::STYLED;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Holds writes until a flush, then appends them to the shared log under its name.
    struct Buffered {
        name: &'static str,
        pending: Vec<u8>,
        log: Rc<RefCell<Vec<String>>>,
    }

    impl Write for Buffered {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.pending.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if !self.pending.is_empty() {
                let text = String::from_utf8(std::mem::take(&mut self.pending)).unwrap();
                self.log.borrow_mut().push(format!("{}: {text}", self.name));
            }
            Ok(())
        }
    }

    fn screen(log: &Rc<RefCell<Vec<String>>>) -> Screen<Buffered, Buffered> {
        let stream = |name| Stream {
            writer: Buffered {
                name,
                pending: Vec::new(),
                log: Rc::clone(log),
            },
            decision: Decision::PLAIN,
        };
        Screen {
            out: stream("out"),
            err: stream("err"),
        }
    }

    #[test]
    fn writing_to_one_stream_flushes_the_other_first() {
        let log = Rc::default();
        let mut screen = screen(&log);

        write!(screen.out().unwrap(), "plan").unwrap();
        write!(screen.err().unwrap(), "question").unwrap();
        write!(screen.out().unwrap(), "summary").unwrap();
        screen.err().unwrap();

        assert_eq!(
            *log.borrow(),
            ["out: plan", "err: question", "out: summary"]
        );
    }

    #[test]
    fn reading_the_decisions_flushes_neither_stream() {
        let log = Rc::default();
        let mut screen = screen(&log);
        screen.err.decision = STYLED;

        write!(screen.out().unwrap(), "plan").unwrap();
        write!(screen.err().unwrap(), "note").unwrap();
        let decisions = screen.decisions();

        assert_eq!(decisions, (Decision::PLAIN, STYLED));
        assert_eq!(*log.borrow(), ["out: plan"]);
    }

    #[test]
    fn handing_over_to_a_prompt_flushes_both_streams() {
        let log = Rc::default();
        let mut screen = screen(&log);

        write!(screen.out().unwrap(), "plan").unwrap();
        screen.hand_over_to_prompt().unwrap();
        write!(screen.err().unwrap(), "note").unwrap();
        screen.hand_over_to_prompt().unwrap();

        assert_eq!(*log.borrow(), ["out: plan", "err: note"]);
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
        let log = Rc::default();
        let mut screen = screen(&log);
        screen.out.decision = STYLED;

        screen.print(&Heading).unwrap();
        screen.err().unwrap();

        assert_eq!(*log.borrow(), ["out: \x1b[1mRemove:\x1b[0m\n"]);
    }
}
