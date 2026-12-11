use std::fmt;
use std::mem;
use std::ops::Add;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::Result;

use super::{Target, View};
use crate::config::{Config, ScanFolder};
use crate::detached;
use crate::gh;
use crate::plan::{Listing, Plan};
use crate::progress::Progress;
use crate::prompt::{Interrupted, Launch, Prompt};
use crate::removal::{self, Summary};
use crate::review;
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
        Self {
            scan_folders: &config.scan_folders,
            idle_days: config.targets.worktrees.idle_days,
            fetches: !unattended || config.targets.worktrees.unattended_fetch,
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
            &mut gh::Cli { deadline },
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
            verbose: view.verbose,
        })
    }

    fn dry_run_work(&self) -> Vec<String> {
        self.plan.dry_run_work(!self.unattended)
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
        match asked {
            Ok(answers) => {
                self.answers = answers;
                Ok(())
            }
            Err(error) => {
                self.summary.interrupted = error.is::<Interrupted>();
                Err(error)
            }
        }
    }

    fn apply(&mut self, prompt: &mut dyn Prompt) {
        let answers = mem::take(&mut self.answers);
        remove(&self.plan, self.home, answers, prompt, &mut self.summary);
    }

    fn outcome(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Outcome {
            worktrees: self,
            width: view.width,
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

    fn freed(&self) -> Option<Size> {
        (self.summary.removed > 0).then_some(self.summary.freed)
    }

    fn has_failed_steps(&self) -> bool {
        self.plan.has_failed_steps() || !self.summary.failures.is_empty()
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
    prompt: &mut dyn Prompt,
    summary: &mut Summary,
) {
    if answers.remove_landed {
        removal::run(plan, home, prompt, summary);
    }
    review::apply(plan, home, answers.reviews, prompt, summary);
}

struct Outcome<'a> {
    worktrees: &'a Worktrees<'a>,
    width: usize,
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
            repositories: &plan.repositories(),
            home,
            width: self.width,
        }
        .render(f, decision)
    }
}
