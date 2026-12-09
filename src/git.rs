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
