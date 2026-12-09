use std::fmt;
use std::process::Command;

use anyhow::{Context, Result, bail};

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
    fn launch(&mut self, command: Command) -> Result<()>;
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

pub struct System;

impl Launch for System {
    fn launch(&mut self, mut command: Command) -> Result<()> {
        let program = command.get_program().to_string_lossy().into_owned();
        let status = command
            .status()
            .with_context(|| format!("can't run {program}"))?;
        if !status.success() {
            bail!("{program} failed ({status})");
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

#[cfg(test)]
mod tests {
    use super::*;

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
