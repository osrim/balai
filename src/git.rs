use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Context, Result, anyhow};

pub fn at(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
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

/// Runs a git command that answers "no" with exit code 1, such as `merge-base --is-ancestor`.
pub fn query(command: &mut Command) -> Result<Option<Vec<u8>>> {
    let output = run(command)?;
    match output.status.code() {
        Some(0) => Ok(Some(output.stdout)),
        Some(1) => Ok(None),
        _ => Err(failure(&output)),
    }
}

fn run(command: &mut Command) -> Result<Output> {
    command.output().context(NOT_RUNNING)
}

pub const NOT_RUNNING: &str = "can't run git. Is it installed?";

fn failure(output: &Output) -> anyhow::Error {
    anyhow!(
        "git failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

pub fn is_not_installed(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == ErrorKind::NotFound)
}
