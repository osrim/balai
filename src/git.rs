use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

pub fn at(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
    command
}

pub fn output(command: &mut Command) -> Result<Vec<u8>> {
    let output = command
        .output()
        .context("can't run git. Is it installed?")?;
    if !output.status.success() {
        bail!(
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

pub fn is_not_installed(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == ErrorKind::NotFound)
}
