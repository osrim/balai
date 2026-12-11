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

    fn apply(&mut self, prompt: &mut dyn Prompt, launch: &mut dyn Launch) -> Result<()> {
        self.summary = if self.unattended {
            let mut summary = Summary::for_plan(&self.plan);
            removal::run(&self.plan, self.home, prompt, &mut summary)?;
            summary
        } else {
            remove_then_review(&self.plan, self.home, prompt, launch)?
        };
        if self.summary.interrupted {
            return Err(Interrupted.into());
        }
        Ok(())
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

/// Removes the landed worktrees once the landed question is answered yes, then asks about each
/// review; Ctrl-C at a question ends the run as `interrupted`.
pub fn remove_then_review(
    plan: &Plan,
    home: &Path,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
) -> Result<Summary> {
    let mut summary = Summary::for_plan(plan);
    let answered = removal::run(plan, home, prompt, &mut summary)
        .and_then(|()| review::ask_each(plan, home, prompt, launch, &mut summary));
    match answered {
        Err(error) if error.is::<Interrupted>() => summary.interrupted = true,
        answered => answered?,
    }
    Ok(summary)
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
