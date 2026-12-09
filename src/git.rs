use std::ffi::OsStr;
use std::fmt;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Context, Result};

use crate::detached;

pub const DISCOVERY_OVERRIDES: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
];

pub fn at(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
    command
}

/// A git command that finds its repository from `dir` itself, whatever the environment names.
pub fn discovered_at(dir: &Path) -> Command {
    let mut command = at(dir);
    for name in DISCOVERY_OVERRIDES {
        command.env_remove(name);
    }
    command
}

pub fn output(command: &mut Command) -> Result<Vec<u8>> {
    succeeded(run(command)?)
}

/// The stdout of a git command that exited with 0, or its stderr as the error.
pub fn succeeded(output: Output) -> Result<Vec<u8>> {
    if !output.status.success() {
        return Err(failure(&output));
    }
    Ok(output.stdout)
}

pub fn commits<S: AsRef<OsStr>>(dir: &Path, range: &[S]) -> Result<usize> {
    let output = output(at(dir).args(["rev-list", "--count"]).args(range))?;
    String::from_utf8_lossy(output.trim_ascii_end())
        .parse()
        .context("unexpected output from git rev-list")
}

/// Runs a git command that answers "no" with exit code 1, such as `merge-base --is-ancestor`.
pub fn query(command: &mut Command) -> Result<Option<Vec<u8>>> {
    let output = run(command)?;
    match output.status.code() {
        Some(0) => Ok(Some(output.stdout)),
        Some(1) => Ok(None),
        _ => Err(failure(&output)),
    }
}

/// Shares balai's process group, so Ctrl-C ends git and balai together; balai then reports
/// neither the call nor what it was part of.
fn run(command: &mut Command) -> Result<Output> {
    detached::halt_if_interrupted();
    let output = command.output().context(NOT_RUNNING);
    detached::halt_if_interrupted();
    output
}

pub const NOT_RUNNING: &str = "can't run git. Is it installed?";

fn failure(output: &Output) -> anyhow::Error {
    Failed {
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    }
    .into()
}

/// A git command that exited with an error, with what git wrote to stderr.
#[derive(Debug)]
pub struct Failed {
    pub stderr: String,
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "git failed: {}", self.stderr)
    }
}

impl std::error::Error for Failed {}

pub fn is_not_installed(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == ErrorKind::NotFound)
}
