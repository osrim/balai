use std::fmt;
use std::mem;
use std::ops::Add;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::Result;

use super::{Detail, Target, View};
use crate::config::{Config, ScanFolder};
use crate::detached;
use crate::gh;
use crate::landed::PullRequests;
use crate::plan::{Candidate, Failed, FailedSection, Failure, Listing, Plan, Step};
use crate::progress::Progress;
use crate::prompt::{Applying, Launch, Prompt};
use crate::removal::{self, Summary};
use crate::review;
use crate::run_record::{Held, LeftBehind, Reason};
use crate::screen::Render;
use crate::size::Size;
use crate::term::Decision;
use crate::worktrees::Discovery;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The linked worktrees under the scan folders: landed ones to remove, and reviews to ask about.
pub struct Worktrees<'a> {
    scan_folders: &'a [ScanFolder],
    idle_days: u32,
    fetches: bool,
    /// Looks up pull requests with gh; without it, judges from local Git state alone.
    looks_up_pull_requests: bool,
    /// The config file balai read, which a scan folder hint names.
    config_path: &'a Path,
    home: &'a Path,
    /// Taken by the plan.
    discovery: Discovery,
    plan: Plan,
    answers: Answers,
    summary: Summary,
    /// Removes the landed worktrees and keeps every review unasked.
    unattended: bool,
}

impl<'a> Worktrees<'a> {
    pub fn new(
        config: &'a Config,
        config_path: &'a Path,
        home: &'a Path,
        discovery: Discovery,
        unattended: bool,
    ) -> Self {
        let worktrees = &config.targets.worktrees;
        let runs = !unattended || worktrees.unattended;
        Self {
            scan_folders: &config.scan_folders,
            idle_days: worktrees.idle_days,
            fetches: runs && (!unattended || worktrees.unattended_fetch),
            looks_up_pull_requests: runs,
            config_path,
            home,
            discovery,
            plan: Plan::default(),
            answers: Answers::default(),
            summary: Summary::default(),
            unattended,
        }
    }
}

impl Target for Worktrees<'_> {
    fn name(&self) -> &str {
        "worktrees"
    }

    fn in_repositories(&self) -> bool {
        true
    }

    fn plan(&mut self, progress: &dyn Progress) {
        let cutoff = SystemTime::now()
            .checked_sub(DAY * self.idle_days)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let deadline = detached::deadline();
        self.plan = crate::worktrees::plan(
            mem::take(&mut self.discovery),
            self.scan_folders,
            cutoff,
            self.home,
            self.fetches.then_some(deadline),
            self.looks_up_pull_requests
                .then_some(&mut gh::Cli { deadline } as &mut dyn PullRequests),
            progress,
        );
    }

    fn listing(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Listing {
            plan: &self.plan,
            home: self.home,
            scan_folders: self.scan_folders,
            config: self.config_path,
            idle_days: self.idle_days,
            width: view.width,
            dry_run: view.dry_run,
            detail: view.detail,
            plan_view: view.plan_view,
        })
    }

    fn dry_run_work(&self) -> Vec<String> {
        self.plan.dry_run_work(!self.unattended)
    }

    fn questions(&self) -> usize {
        let reviews = if self.unattended {
            0
        } else {
            self.plan.reviews.len()
        };
        usize::from(self.plan.remove_heading().is_some()) + reviews
    }

    fn ask(&mut self, prompt: &mut dyn Prompt, launch: &mut dyn Launch) -> Result<()> {
        self.summary = Summary::for_plan(&self.plan);
        let asked = if self.unattended {
            removal::ask(&self.plan, prompt, &mut self.summary).map(|remove_landed| Answers {
                remove_landed,
                reviews: review::Answers::default(),
            })
        } else {
            ask(&self.plan, self.home, prompt, launch, &mut self.summary)
        };
        self.answers = asked?;
        Ok(())
    }

    fn apply(&mut self, applying: &mut dyn Applying) {
        let answers = mem::take(&mut self.answers);
        remove(&self.plan, self.home, answers, applying, &mut self.summary);
    }

    fn outcome(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Outcome {
            worktrees: self,
            width: view.width,
            plan_view: view.plan_view,
            names_branches: view.detail != Detail::Short,
        })
    }

    fn planned_size(&self) -> Option<Size> {
        let plan = &self.plan;
        plan.to_remove
            .iter()
            .chain(plan.reviews.iter().map(|review| &review.candidate))
            .map(|candidate| candidate.size)
            .reduce(Add::add)
    }

    fn failures_before_removal(&self) -> Box<dyn Render + '_> {
        Box::new(PlanFailures {
            plan: &self.plan,
            asked: &self.summary.failures,
            home: self.home,
        })
    }

    fn freed(&self) -> Option<Size> {
        (self.summary.removed > 0).then_some(self.summary.freed)
    }

    fn has_failed_steps(&self) -> bool {
        self.plan.has_failed_steps() || !self.summary.failures.is_empty()
    }

    fn left_behind(&self) -> LeftBehind {
        let (plan, summary, home) = (&self.plan, &self.summary, self.home);
        let repositories = plan.repositories();
        let failed = Failed {
            unanswered: &plan.unanswered,
            default_branches: &plan.default_branches,
            failures: &plan.failures,
            then: &summary.failures,
            repositories: &repositories,
            home,
        };
        let failed_worktree = |candidate: &Candidate| {
            summary.failures.iter().any(
                |failure| matches!(&failure.step, Step::Worktree(identity) if *identity == candidate.identity),
            )
        };
        let not_removed = |candidates: &mut dyn Iterator<Item = &Candidate>, reason| -> Vec<Held> {
            candidates
                .filter(|candidate| !summary.removed_worktrees.contains(&candidate.identity.path))
                .filter(|candidate| !failed_worktree(candidate))
                .map(|candidate| {
                    Held::path(
                        self.name(),
                        &candidate.identity.path,
                        candidate.size,
                        reason,
                    )
                })
                .collect()
        };
        let held = if summary.kept_landed > 0 {
            not_removed(&mut plan.to_remove.iter(), Reason::AnsweredNo)
        } else {
            Vec::new()
        };
        let kept_review = if self.unattended {
            Reason::KeptUnattended
        } else {
            Reason::AnsweredNo
        };
        LeftBehind {
            failed_steps: failed.steps(),
            skipped_checks: plan
                .skipped_checks
                .iter()
                .map(|check| check.cause(home))
                .collect(),
            reviews: not_removed(
                &mut plan.reviews.iter().map(|review| &review.candidate),
                kept_review,
            ),
            held,
        }
    }
}

/// The answers to the landed question and to the reviews.
#[derive(Default)]
pub struct Answers {
    remove_landed: bool,
    reviews: review::Answers,
}

/// Asks the landed question, then about each review; removes nothing.
pub fn ask(
    plan: &Plan,
    home: &Path,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
    summary: &mut Summary,
) -> Result<Answers> {
    let remove_landed = removal::ask(plan, prompt, summary)?;
    let reviews = review::ask_each(plan, remove_landed, home, prompt, launch, summary)?;
    Ok(Answers {
        remove_landed,
        reviews,
    })
}

/// Removes what the answers allow: the landed worktrees, then the reviews answered Delete.
pub fn remove(
    plan: &Plan,
    home: &Path,
    answers: Answers,
    applying: &mut dyn Applying,
    summary: &mut Summary,
) {
    let removes =
        (answers.remove_landed && !plan.to_remove.is_empty()) || answers.reviews.deletes();
    let failed_before = summary.failures.len();
    if answers.remove_landed {
        removal::run(plan, home, applying, summary);
    }
    review::apply(plan, home, answers.reviews, applying, summary);
    if removes {
        let failed = summary.failures.len() - failed_before;
        applying.progress().end(summary.row(failed));
    }
}

struct PlanFailures<'a> {
    plan: &'a Plan,
    /// The reads that failed while asking, such as a review's card.
    asked: &'a [Failure],
    home: &'a Path,
}

impl Render for PlanFailures<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let plan = self.plan;
        FailedSection(Failed {
            unanswered: &plan.unanswered,
            default_branches: &plan.default_branches,
            failures: &plan.failures,
            then: self.asked,
            repositories: &plan.repositories(),
            home: self.home,
        })
        .render(f, decision)
    }
}

struct Outcome<'a> {
    worktrees: &'a Worktrees<'a>,
    width: usize,
    plan_view: bool,
    names_branches: bool,
}

impl Render for Outcome<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let Worktrees {
            plan,
            summary,
            home,
            ..
        } = self.worktrees;
        removal::Report {
            summary,
            plan: self.plan_view.then_some(plan),
            repositories: &plan.repositories(),
            home,
            width: self.width,
            names_branches: self.names_branches,
        }
        .render(f, decision)
    }
}
