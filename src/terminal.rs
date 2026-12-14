use std::io::{self, Write};

use anyhow::{Context, bail};
use console::{Key, Term};
use rustix::termios::{self, QueueSelector};

use crate::error::Hinted;
use crate::progress::{Phase, Progress};
use crate::prompt::{Applying, Interrupted, Left};
use crate::question::{self, Field, Pressed};
use crate::screen::{Render, Screen};
use crate::term::{self, Decision};

/// A command that asks questions, and what it says when it has no terminal to ask in.
pub struct Interactive {
    command: &'static str,
    why: &'static str,
    no_terminal_hint: &'static str,
    dumb_terminal_hint: &'static str,
}

pub const CLEAN: Interactive = Interactive {
    command: "balai clean",
    why: "asks before it removes anything",
    no_terminal_hint: "run balai clean --dry-run to see what it would remove",
    dumb_terminal_hint: "run balai clean --dry-run to see what it would remove",
};

pub const HOME: Interactive = Interactive {
    command: "balai",
    why: "shows a menu",
    no_terminal_hint: "run balai --help to see the commands",
    dumb_terminal_hint: CLEAN.dumb_terminal_hint,
};

pub const SETTINGS: Interactive = Interactive {
    command: "balai settings",
    why: "asks about each setting",
    no_terminal_hint: "run balai settings in a terminal",
    dumb_terminal_hint: "run balai settings in a terminal that sets TERM",
};

pub fn require_terminal(
    has_terminal: bool,
    env: &term::Env,
    interactive: &Interactive,
) -> anyhow::Result<()> {
    let command = interactive.command;
    if !has_terminal {
        bail!(Hinted::new(
            format!("{command} {}, so run it in a terminal", interactive.why),
            interactive.no_terminal_hint,
        ));
    }
    if !env.can_move_cursor() {
        let term = if env.term_is_set() {
            "TERM=dumb"
        } else {
            "TERM is unset"
        };
        bail!(Hinted::new(
            format!("{command} needs a terminal that can move the cursor ({term})"),
            interactive.dumb_terminal_hint,
        ));
    }
    Ok(())
}
pub fn stderr_columns() -> Option<u16> {
    termios::tcgetwinsize(io::stderr())
        .ok()
        .map(|size| size.ws_col)
}
pub struct Terminal<'a> {
    pub screen: &'a mut Screen,
    pub env: &'a term::Env,
}

impl Applying for Terminal<'_> {
    fn report(&mut self, value: &dyn Render) {
        self.screen
            .record(value)
            .expect("failed printing to stdout");
    }

    fn records_to_terminal(&self) -> bool {
        self.screen.stdout_is_terminal()
    }

    fn leaves_rows(&self) -> bool {
        self.screen.leaves_rows(self.env)
    }

    fn start_progress(&mut self, phase: Phase) {
        self.screen.start_progress(self.env, phase);
    }

    fn progress(&self) -> &dyn Progress {
        self.screen.progress()
    }
}

impl Terminal<'_> {
    /// The terminal columns the questions wrap at.
    pub fn width(&self) -> usize {
        self.env.width(stderr_columns())
    }

    /// Redraws the question after each key until one answers it, then leaves the answered line.
    pub fn ask<F: Field>(&mut self, question: &str, mut field: F) -> anyhow::Result<F::Answer> {
        let decision = self.screen.decisions().1;
        self.open_frame(&field.lines(question, self.width(), Decision::PLAIN))?;
        let answer = loop {
            self.draw(&field.lines(question, self.width(), decision))?;
            match field.press(&read_key()?) {
                Pressed::Waiting => {}
                Pressed::Answered(answer) => break Ok(answer),
                Pressed::Stopped => break Err(anyhow::Error::new(Interrupted)),
                Pressed::Left => break Err(anyhow::Error::new(Left)),
            }
        };
        let label = match &answer {
            Ok(answer) => F::label(answer),
            Err(error) if error.is::<Left>() => "left".to_owned(),
            Err(_) => "stopped".to_owned(),
        };
        let lines = question::answered(question, &label, self.width(), decision);
        let err = self.screen.err()?;
        write!(err, "{RESTORE_CURSOR}{ERASE_BELOW}")?;
        for line in lines {
            writeln!(err, "{line}")?;
        }
        answer
    }

    // Reserve room below the prompt so a redraw can grow without moving the saved cursor.
    fn open_frame(&mut self, lines: &[String]) -> anyhow::Result<()> {
        termios::tcflush(io::stdin(), QueueSelector::IFlush)
            .context("can't discard the keys typed before the question")?;
        let columns = termios::tcgetwinsize(io::stderr()).map_or(0, |size| size.ws_col);
        let below = frame_rows(lines, columns) - 1;
        let err = self.screen.err()?;
        if below > 0 {
            write!(err, "{}\x1b[{below}A", "\n".repeat(below))?;
        }
        write!(err, "{SAVE_CURSOR}")?;
        err.flush()?;
        Ok(())
    }

    fn draw(&mut self, lines: &[String]) -> anyhow::Result<()> {
        let err = self.screen.err()?;
        write!(err, "{RESTORE_CURSOR}{ERASE_BELOW}{}", lines.join("\n"))?;
        err.flush()?;
        Ok(())
    }
}

fn read_key() -> anyhow::Result<Key> {
    let term = Term::stderr();
    if !term.is_term() {
        bail!("can't read a key: stderr is not a terminal");
    }
    term.read_key_raw().context("can't read a key")
}

const SAVE_CURSOR: &str = "\x1b7";
const RESTORE_CURSOR: &str = "\x1b8";
const ERASE_BELOW: &str = "\x1b[J";

fn frame_rows(lines: &[String], columns: u16) -> usize {
    let columns = if columns == 0 {
        80
    } else {
        usize::from(columns)
    };
    lines
        .iter()
        .map(|line| line.chars().count().div_ceil(columns).max(1))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::assert_error_screen;

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|&text| text.to_owned()).collect()
    }

    fn env(vars: &[(&str, &str)]) -> term::Env {
        term::Env::read(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
    }

    const XTERM: (&str, &str) = ("TERM", "xterm-256color");
    #[test]
    fn a_terminal_that_can_move_the_cursor_can_run_clean() {
        assert!(require_terminal(true, &env(&[XTERM]), &CLEAN).is_ok());
    }

    #[test]
    fn no_terminal_renders_as_screen_30() {
        let error = require_terminal(false, &env(&[XTERM]), &CLEAN).unwrap_err();

        assert_error_screen("error-30-no-terminal.txt", &error);
    }

    #[test]
    fn a_dumb_terminal_renders_as_screen_30() {
        let error = require_terminal(true, &env(&[("TERM", "dumb")]), &CLEAN).unwrap_err();

        assert_error_screen("error-30-term-dumb.txt", &error);
    }

    #[test]
    fn an_unset_or_empty_term_is_named_as_unset() {
        for vars in [&[][..], &[("TERM", "")]] {
            let error = require_terminal(true, &env(vars), &CLEAN).unwrap_err();

            assert_eq!(
                error.to_string(),
                "balai clean needs a terminal that can move the cursor (TERM is unset)"
            );
        }
    }

    #[test]
    fn a_frame_counts_one_row_per_line_that_fits() {
        assert_eq!(frame_rows(&lines(&["? Remove? (y/N) "]), 80), 1);
        assert_eq!(frame_rows(&lines(&["? Pick ", "> Keep it", ""]), 80), 3);
    }

    #[test]
    fn a_frame_counts_the_rows_of_a_wrapped_line() {
        assert_eq!(frame_rows(&lines(&[&"x".repeat(60), ""]), 60), 2);
        assert_eq!(frame_rows(&lines(&[&"x".repeat(120)]), 60), 2);
        assert_eq!(frame_rows(&lines(&[&"x".repeat(121)]), 60), 3);
    }

    #[test]
    fn a_frame_assumes_80_columns_when_the_width_is_unknown() {
        assert_eq!(frame_rows(&lines(&[&"x".repeat(81)]), 0), 2);
    }
}
