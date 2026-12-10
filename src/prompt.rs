use std::fmt;
use std::io;
use std::process::{Command, ExitStatus};

use anyhow::Result;

use crate::progress::{Phase, Progress};
use crate::screen::Render;

pub trait Prompt {
    /// Writes part of the conversation, such as a review card, next to the questions.
    fn show(&mut self, value: &dyn Render);
    /// Writes a line to the record of the run, such as what was deleted, above any live line.
    fn report(&mut self, value: &dyn Render);
    /// Whether the record of the run goes to a terminal, which gets one outcome line per removal
    /// instead of a line before each.
    fn records_to_terminal(&self) -> bool;
    /// The terminal columns the conversation wraps its prose at.
    fn width(&self) -> usize;
    /// Names the work under way on the live line, when there is one, until the next question.
    fn start_progress(&mut self, phase: Phase);
    /// Where the work under way reports its items.
    fn progress(&self) -> &dyn Progress;
    fn confirm(&mut self, question: &str) -> Result<bool>;
    fn choose(&mut self, question: &str, choices: &[Choice]) -> Result<Choice>;
}

pub trait Launch {
    /// Runs the tool to its end with stdin closed and its output captured, off the terminal.
    fn launch(&mut self, command: Command) -> Result<(), LaunchError>;
}

/// Why a launched tool did not do its job.
#[derive(Debug)]
pub enum LaunchError {
    CantRun {
        program: String,
        error: io::Error,
    },
    Failed {
        program: String,
        status: ExitStatus,
        stderr: Vec<u8>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Keep,
    /// Keeps this worktree and the given number of reviews after it, which stay unreviewed.
    KeepWithNext(usize),
    OpenPullRequest,
    OpenBranch,
    OpenFolder,
    Delete,
}

/// The person pressed Ctrl-C at a prompt.
#[derive(Debug)]
pub struct Interrupted;

/// The person pressed `q` or Esc to leave setup.
#[derive(Debug)]
pub struct Left;

pub struct System;

impl Launch for System {
    fn launch(&mut self, mut command: Command) -> Result<(), LaunchError> {
        let program = command.get_program().to_string_lossy().into_owned();
        let output = match command.output() {
            Ok(output) => output,
            Err(error) => return Err(LaunchError::CantRun { program, error }),
        };
        if !output.status.success() {
            return Err(LaunchError::Failed {
                program,
                status: output.status,
                stderr: output.stderr,
            });
        }
        Ok(())
    }
}

impl Choice {
    /// The key that moves a list to this choice: lowercase, as a split arrow key arrives as `[` and `A` to `D`.
    pub fn letter(self) -> char {
        match self {
            Choice::Keep => 'k',
            Choice::KeepWithNext(_) => 'a',
            Choice::OpenPullRequest => 'p',
            Choice::OpenBranch => 'b',
            Choice::OpenFolder => 'f',
            Choice::Delete => 'd',
        }
    }
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Choice::Keep => f.write_str("Keep it"),
            Choice::KeepWithNext(after) => write!(f, "Keep it and the {after} after it"),
            Choice::OpenPullRequest => f.write_str("Open the pull request"),
            Choice::OpenBranch => f.write_str("Open the branch"),
            Choice::OpenFolder => f.write_str("Open the folder"),
            Choice::Delete => f.write_str("Delete the worktree..."),
        }
    }
}

impl fmt::Display for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("interrupted")
    }
}

impl std::error::Error for Interrupted {}

impl fmt::Display for Left {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("left")
    }
}

impl std::error::Error for Left {}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(script: &str) -> Result<(), LaunchError> {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        System.launch(command)
    }

    #[test]
    fn a_failed_launch_carries_what_the_tool_wrote_to_stderr_but_not_stdout() {
        let failed = launch("echo 'Opening the page'; echo 'not logged in' >&2; exit 1");

        let Err(LaunchError::Failed {
            program,
            status,
            stderr,
        }) = failed
        else {
            panic!("{failed:?}");
        };
        assert_eq!(program, "sh");
        assert_eq!(status.code(), Some(1));
        assert_eq!(stderr, b"not logged in\n");
    }

    #[test]
    fn a_tool_that_cannot_start_is_named() {
        let failed = System.launch(Command::new("balai-no-such-tool"));

        let Err(LaunchError::CantRun { program, error }) = failed else {
            panic!("{failed:?}");
        };
        assert_eq!(program, "balai-no-such-tool");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn keeping_the_rest_names_how_many_follow() {
        assert_eq!(
            Choice::KeepWithNext(28).to_string(),
            "Keep it and the 28 after it"
        );
        assert_eq!(
            Choice::KeepWithNext(1).to_string(),
            "Keep it and the 1 after it"
        );
    }
}
