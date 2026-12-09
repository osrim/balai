use std::fmt;
use std::path::{Path, PathBuf};

use crate::gh::PullRequest;
use crate::size::Size;

#[derive(Debug, Default)]
pub struct Plan {
    pub to_remove: Vec<Candidate>,
    pub reviews: Vec<Review>,
    pub skipped: Vec<Skipped>,
    pub records_to_prune: Vec<StaleRecord>,
    pub skipped_checks: Vec<String>,
    pub failures: Vec<Failure>,
}

#[derive(Debug)]
pub struct Candidate {
    pub path: PathBuf,
    pub size: Size,
    pub repo: PathBuf,
    pub head: String,
    pub branch: Option<String>,
    pub reference: Option<Vec<u8>>,
    pub delete_branch: bool,
}

impl Candidate {
    /// `git worktree list` gives a checkout on a branch with no commits the all-zero HEAD.
    pub fn is_unborn(&self) -> bool {
        self.reference.is_some() && !self.head.is_empty() && self.head.bytes().all(|b| b == b'0')
    }
}

#[derive(Debug)]
pub struct Review {
    pub candidate: Candidate,
    pub reasons: Vec<&'static str>,
    pub pull_request: Option<PullRequest>,
    pub default_branch: Option<String>,
    pub github_repository: Option<String>,
}

#[derive(Debug)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug)]
pub struct StaleRecord {
    pub repo: PathBuf,
    pub path: PathBuf,
}

#[derive(Debug)]
pub struct Failure {
    pub path: PathBuf,
    pub error: anyhow::Error,
}

impl Plan {
    pub fn repositories_with_stale_records(&self) -> Vec<&Path> {
        let mut repositories: Vec<&Path> = Vec::new();
        for record in &self.records_to_prune {
            if !repositories.contains(&record.repo.as_path()) {
                repositories.push(&record.repo);
            }
        }
        repositories
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.to_remove.is_empty() && self.reviews.is_empty() {
            writeln!(f, "No idle worktrees.")?;
        }
        if !self.to_remove.is_empty() {
            writeln!(f, "Remove:")?;
            for candidate in &self.to_remove {
                writeln!(f, "  {}  {}", candidate.path.display(), candidate.size)?;
            }
            let total: Size = self.to_remove.iter().map(|c| c.size).sum();
            writeln!(f, "Total: {total}")?;
        }
        if !self.reviews.is_empty() {
            if !self.to_remove.is_empty() {
                writeln!(f)?;
            }
            writeln!(f, "Review:")?;
            for review in &self.reviews {
                write!(
                    f,
                    "  {}  {}  {}",
                    review.candidate.path.display(),
                    review.candidate.size,
                    review.reasons.join(", ")
                )?;
                match &review.pull_request {
                    Some(pull_request) => writeln!(f, "  {}", pull_request.url)?,
                    None => writeln!(f)?,
                }
            }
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
                writeln!(f, "  {}", record.path.display())?;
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
