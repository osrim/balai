use std::fmt;
use std::path::PathBuf;

use crate::size::Size;

#[derive(Debug, Default)]
pub struct Plan {
    pub idle_worktrees: Vec<IdleWorktree>,
    pub skipped: Vec<Skipped>,
    pub records_to_prune: Vec<PathBuf>,
    pub skipped_checks: Vec<String>,
    pub failures: Vec<Failure>,
}

#[derive(Debug)]
pub struct IdleWorktree {
    pub path: PathBuf,
    pub size: Size,
}

#[derive(Debug)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug)]
pub struct Failure {
    pub path: PathBuf,
    pub error: anyhow::Error,
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.idle_worktrees.is_empty() {
            writeln!(f, "No idle worktrees.")?;
        } else {
            writeln!(f, "Idle worktrees:")?;
            for worktree in &self.idle_worktrees {
                writeln!(f, "  {}  {}", worktree.path.display(), worktree.size)?;
            }
            let total: Size = self.idle_worktrees.iter().map(|w| w.size).sum();
            writeln!(f, "Total: {total}")?;
        }
        if !self.skipped.is_empty() {
            writeln!(f, "\nSkipped:")?;
            for skipped in &self.skipped {
                writeln!(f, "  {}: {}", skipped.path.display(), skipped.reason)?;
            }
        }
        if !self.records_to_prune.is_empty() {
            writeln!(
                f,
                "\nWorktree records to prune: {}",
                self.records_to_prune.len()
            )?;
            for record in &self.records_to_prune {
                writeln!(f, "  {}", record.display())?;
            }
        }
        if !self.skipped_checks.is_empty() {
            writeln!(f, "\nSkipped checks:")?;
            for check in &self.skipped_checks {
                writeln!(f, "  {check}")?;
            }
        }
        if !self.failures.is_empty() {
            writeln!(f, "\nFailed:")?;
            for failure in &self.failures {
                writeln!(f, "  {}: {:#}", failure.path.display(), failure.error)?;
            }
        }
        Ok(())
    }
}
