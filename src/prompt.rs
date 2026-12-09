use std::fmt;
use std::process::Command;

use anyhow::{Context, Result, bail};

pub trait Prompt {
    fn show(&mut self, text: &str);
    fn confirm(&mut self, question: &str) -> Result<bool>;
    fn choose(&mut self, question: &str, choices: &[Choice]) -> Result<Choice>;
}

pub trait Launch {
    fn launch(&mut self, command: Command) -> Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Delete,
    Keep,
    OpenPullRequest,
    OpenBranch,
    OpenFolder,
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

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Choice::Delete => "Delete the worktree (keeps the branch)",
            Choice::Keep => "Keep it",
            Choice::OpenPullRequest => "Open the pull request in the browser",
            Choice::OpenBranch => "Open the branch in the browser",
            Choice::OpenFolder => "Open the folder",
        })
    }
}

impl fmt::Display for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("interrupted")
    }
}

impl std::error::Error for Interrupted {}
