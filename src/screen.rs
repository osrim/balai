use std::fmt;
use std::io::{self, Stderr, Stdout, Write};

use anstream::stream::RawStream;
use anstream::{AutoStream, ColorChoice};

use crate::term::{self, Decision, Env};

/// Output that writes its styles only when the decision turns colour on.
pub trait Render {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result;

    fn styled(&self, decision: Decision) -> Styled<'_, Self>
    where
        Self: Sized,
    {
        Styled {
            value: self,
            decision,
        }
    }
}

pub struct Styled<'a, T> {
    value: &'a T,
    decision: Decision,
}

impl<T: Render> fmt::Display for Styled<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.render(f, self.decision)
    }
}

pub struct Stream<W> {
    writer: W,
    pub decision: Decision,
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
pub struct Screen<O = AutoStream<Stdout>, E = AutoStream<Stderr>> {
    out: Stream<O>,
    err: Stream<E>,
}

impl Screen {
    pub fn new(env: &Env) -> Self {
        Self {
            out: auto_stream(io::stdout(), env),
            err: auto_stream(io::stderr(), env),
        }
    }
}

fn auto_stream<S: RawStream>(raw: S, env: &Env) -> Stream<AutoStream<S>> {
    let decision = term::decide(env, raw.is_terminal());
    let choice = if decision.colour {
        ColorChoice::Always
    } else {
        ColorChoice::Never
    };
    Stream {
        writer: AutoStream::new(raw, choice),
        decision,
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

    pub fn print(&mut self, value: &impl Render) -> io::Result<()> {
        let out = self.out()?;
        let decision = out.decision;
        write!(out, "{}", value.styled(decision))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        screen.out.decision = Decision { colour: true };

        screen.print(&Heading).unwrap();
        screen.err().unwrap();

        assert_eq!(*log.borrow(), ["out: \x1b[1mRemove:\x1b[0m\n"]);
    }
}
