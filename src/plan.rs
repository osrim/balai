use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::detached;
use crate::gh::PullRequest;
use crate::identity::Identity;
use crate::screen::Render;
use crate::size::Size;
use crate::style;
use crate::term::Decision;

#[derive(Debug, Default)]
pub struct Plan {
    pub to_remove: Vec<Candidate>,
    pub reviews: Vec<Review>,
    pub skipped: Vec<Skipped>,
    pub records_to_prune: Vec<StaleRecord>,
    pub skipped_checks: Vec<String>,
    pub failures: Vec<Failure>,
    /// Failed steps that each name a host instead of a path.
    pub unanswered: Vec<Unanswered>,
    /// Each repository's resolved default branch, protected even when its fetch failed.
    pub default_branches: BTreeMap<PathBuf, String>,
}

#[derive(Debug)]
pub struct Candidate {
    pub identity: Identity,
    pub size: Size,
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

/// A host that gave no answer within the deadline, and the repositories it left unchecked.
#[derive(Debug, Clone, PartialEq)]
pub struct Unanswered {
    pub step: Step,
    pub host: String,
    pub deadline: Duration,
    pub repositories: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Fetch,
    PullRequestLookup,
}

impl fmt::Display for Unanswered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let deadline = detached::seconds(self.deadline);
        let count = self.repositories.len();
        let repositories = if count == 1 {
            "1 repository"
        } else {
            &format!("{count} repositories")
        };
        match self.step {
            Step::Fetch => writeln!(
                f,
                "  {}: git fetch got no answer within {deadline}\n    {repositories} not fetched: {}",
                self.host,
                self.names()
            ),
            Step::PullRequestLookup => writeln!(
                f,
                "  pull request lookup: gh got no answer from {} within {deadline}\n    \
{repositories} not looked up: {}",
                self.host,
                self.names()
            ),
        }
    }
}

impl Unanswered {
    /// `infra`, `infra and webapp`, or `infra, webapp and 10 more`.
    fn names(&self) -> String {
        let names: Vec<_> = self
            .repositories
            .iter()
            .map(|repository| {
                repository
                    .file_name()
                    .unwrap_or(repository.as_os_str())
                    .to_string_lossy()
            })
            .collect();
        match names.as_slice() {
            [] => String::new(),
            [only] => only.to_string(),
            [first, second] => format!("{first} and {second}"),
            [first, second, rest @ ..] => format!("{first}, {second} and {} more", rest.len()),
        }
    }
}

impl Plan {
    /// Each repository with a worktree to remove or review, in plan order.
    pub fn repositories(&self) -> Vec<&Path> {
        let candidates = self.to_remove.iter();
        let reviewed = self.reviews.iter().map(|review| &review.candidate);
        let mut repositories: Vec<&Path> = Vec::new();
        for candidate in candidates.chain(reviewed) {
            let repo = &candidate.identity.repo;
            if !repositories.contains(&repo.as_path()) {
                repositories.push(repo);
            }
        }
        repositories
    }

    /// Adds everything `other` holds after what this plan holds.
    pub fn append(&mut self, other: Plan) {
        let Plan {
            to_remove,
            reviews,
            skipped,
            records_to_prune,
            skipped_checks,
            failures,
            unanswered,
            default_branches,
        } = other;
        self.to_remove.extend(to_remove);
        self.reviews.extend(reviews);
        self.skipped.extend(skipped);
        self.records_to_prune.extend(records_to_prune);
        self.skipped_checks.extend(skipped_checks);
        self.failures.extend(failures);
        self.unanswered.extend(unanswered);
        self.default_branches.extend(default_branches);
    }

    pub fn has_failed_steps(&self) -> bool {
        !(self.failures.is_empty() && self.unanswered.is_empty())
    }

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
        self.render(f, Decision::PLAIN)
    }
}

impl Render for Plan {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let heading = decision.style(style::HEADING);
        let failed = decision.style(style::FAIL_HEADING);
        if self.to_remove.is_empty() && self.reviews.is_empty() {
            writeln!(f, "No idle worktrees.")?;
        }
        if !self.to_remove.is_empty() {
            writeln!(f, "{heading}Remove:{heading:#}")?;
            for candidate in &self.to_remove {
                writeln!(
                    f,
                    "  {}  {}",
                    candidate.identity.path.display(),
                    candidate.size
                )?;
            }
            let total: Size = self.to_remove.iter().map(|c| c.size).sum();
            writeln!(f, "Total: {total}")?;
        }
        if !self.reviews.is_empty() {
            if !self.to_remove.is_empty() {
                writeln!(f)?;
            }
            writeln!(f, "{heading}Review:{heading:#}")?;
            for review in &self.reviews {
                write!(
                    f,
                    "  {}  {}  {}",
                    review.candidate.identity.path.display(),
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
            writeln!(f, "\n{heading}Skipped:{heading:#}")?;
            for skipped in &self.skipped {
                writeln!(f, "  {}: {}", skipped.path.display(), skipped.reason)?;
            }
        }
        if !self.records_to_prune.is_empty() {
            writeln!(
                f,
                "\n{heading}Worktree records to prune: {}{heading:#}",
                self.records_to_prune.len()
            )?;
            for record in &self.records_to_prune {
                writeln!(f, "  {}", record.path.display())?;
            }
        }
        if !self.skipped_checks.is_empty() {
            writeln!(f, "\n{heading}Skipped checks:{heading:#}")?;
            for check in &self.skipped_checks {
                writeln!(f, "  {check}")?;
            }
        }
        if self.has_failed_steps() {
            writeln!(f, "\n{failed}Failed:{failed:#}")?;
            for unanswered in &self.unanswered {
                write!(f, "{unanswered}")?;
            }
            for failure in &self.failures {
                writeln!(f, "  {}: {:#}", failure.path.display(), failure.error)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gh::State;
    use crate::test_support::{assert_snapshot, sgr_codes, strip, styled};

    fn candidate(path: &str, bytes: u64) -> Candidate {
        Candidate {
            identity: Identity {
                path: PathBuf::from(path),
                repo: PathBuf::from("/Users/dev/projects/app"),
                head: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
                reference: Some(b"refs/heads/feature".to_vec()),
            },
            size: Size {
                bytes,
                is_lower_bound: false,
            },
        }
    }

    fn every_section() -> Plan {
        Plan {
            to_remove: vec![
                candidate("/Users/dev/worktrees/app/landed", 12_300_000),
                candidate("/Users/dev/worktrees/app/merged", 840),
            ],
            reviews: vec![
                Review {
                    candidate: candidate("/Users/dev/worktrees/app/open", 4_500),
                    reasons: vec!["pull request is open", "has uncommitted changes"],
                    pull_request: Some(PullRequest {
                        state: State::Open,
                        head: "0123456789abcdef0123456789abcdef01234567".to_owned(),
                        url: "https://github.com/acme/app/pull/7".to_owned(),
                    }),
                    default_branch: Some("main".to_owned()),
                    github_repository: Some("acme/app".to_owned()),
                },
                Review {
                    candidate: candidate("/Users/dev/worktrees/app/local", 2_000_000_000),
                    reasons: vec!["not in the default branch"],
                    pull_request: None,
                    default_branch: Some("main".to_owned()),
                    github_repository: None,
                },
            ],
            skipped: vec![Skipped {
                path: PathBuf::from("/Users/dev/worktrees/app/locked"),
                reason: "locked, folder missing".to_owned(),
            }],
            records_to_prune: vec![StaleRecord {
                repo: PathBuf::from("/Users/dev/projects/app"),
                path: PathBuf::from("/Users/dev/worktrees/app/gone"),
            }],
            skipped_checks: vec!["gh isn't installed: 1 worktree affected".to_owned()],
            failures: vec![Failure {
                path: PathBuf::from("/Users/dev/projects/broken"),
                error: anyhow::anyhow!("not a git repository").context("git worktree list failed"),
            }],
            unanswered: Vec::new(),
            default_branches: BTreeMap::new(),
        }
    }

    #[test]
    fn every_section_renders_as_the_plain_snapshot() {
        assert_snapshot("plan-every-section.txt", &every_section().to_string());
    }

    #[test]
    fn styles_never_change_a_word() {
        let plan = every_section();

        assert_eq!(strip(&styled(&plan)), plan.to_string());
    }

    #[test]
    fn headings_are_bold_and_the_failed_heading_bold_red() {
        let styled = styled(&every_section());

        for heading in [
            "Remove:",
            "Review:",
            "Skipped:",
            "Worktree records to prune: 1",
            "Skipped checks:",
        ] {
            let bold = format!("\x1b[1m{heading}\x1b[0m\n");
            assert!(styled.contains(&bold), "{heading} not bold in {styled:?}");
        }
        assert!(
            styled.contains("\n\x1b[1m\x1b[31mFailed:\x1b[0m\n"),
            "{styled:?}"
        );
    }

    #[test]
    fn red_appears_only_with_bold_on_the_failed_heading() {
        let styled = styled(&every_section());

        let five_bold_headings = ["1", "0"].repeat(5);
        let failed_heading = ["1", "31", "0"];
        assert_eq!(
            sgr_codes(&styled),
            [&five_bold_headings[..], &failed_heading].concat()
        );
    }

    #[test]
    fn an_empty_plan_says_there_are_no_idle_worktrees() {
        assert_snapshot("plan-empty.txt", &Plan::default().to_string());
    }
}
