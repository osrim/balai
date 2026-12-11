use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::{Action, Heading, Section, Verb};
use crate::display::{self, plural};
use crate::plan::{Failed, FailedSection, Failure, Step};
use crate::progress::{End, Phase};
use crate::prompt::{Applying, Prompt};
use crate::run_record::{Held, LeftBehind, Reason};
use crate::safety::{self, Tmp};
use crate::screen::Render;
use crate::size::Size;
use crate::style;
use crate::term::Decision;

/// How a target counts the files and folders it removes, such as "2 Worktrunk trash entries".
pub struct Noun {
    pub one: String,
    pub many: String,
}

impl Noun {
    /// The noun of the built-in target `name`.
    pub fn of(name: &str) -> Self {
        let label = super::label(name).expect("a built-in target has a label");
        Self {
            one: label.one.to_owned(),
            many: label.many.to_owned(),
        }
    }

    pub fn count(&self, n: usize) -> String {
        plural(n, &self.one, &self.many)
    }

    /// The heading of the section that removes `n` of them, which weigh `total`.
    pub fn removal(&self, n: usize, total: Size) -> Heading {
        Heading::Action(Action {
            verb: Verb::Remove,
            object: self.count(n),
            size: Some(total.to_string()),
            more: Vec::new(),
        })
    }
}

/// One question for all of a target's files and folders, the removals after a yes, and what
/// they removed and kept.
#[derive(Debug, Default)]
pub struct Removal {
    asked: bool,
    approved: bool,
    removed: Vec<PathBuf>,
    kept: Vec<PathBuf>,
    freed: Size,
    failures: Vec<Failure>,
}

/// What one run of the removals works through.
pub struct Batch<'a> {
    pub entries: Vec<(&'a Path, Size)>,
    pub noun: &'a Noun,
    /// How the live line names each entry while it goes.
    pub activity: &'static str,
    pub items: Vec<String>,
    pub home: &'a Path,
    /// Set for a path target, which may remove the current user's entries in it.
    pub tmp: Option<&'a Tmp>,
    /// Checks an entry again right before it goes: false keeps it, an error fails it.
    pub recheck: &'a dyn Fn(&Path) -> Result<bool>,
}

impl Removal {
    /// Asks once to remove the `entries`, which weigh `total`; asks nothing without entries.
    pub fn ask<'p>(
        &mut self,
        prompt: &mut dyn Prompt,
        noun: &Noun,
        entries: impl Iterator<Item = &'p Path>,
        total: Size,
    ) -> Result<()> {
        self.kept = entries.map(Path::to_owned).collect();
        if self.kept.is_empty() {
            return Ok(());
        }
        self.asked = true;
        let question = format!("Remove {} ({total})?", noun.count(self.kept.len()));
        self.approved = prompt.confirm(&question)?;
        Ok(())
    }

    /// Removes every entry when the question was answered yes.
    pub fn apply(&mut self, applying: &mut dyn Applying, batch: Batch) {
        if self.approved {
            self.kept.clear();
            self.remove_each(applying, batch);
        }
    }

    fn remove_each(&mut self, applying: &mut dyn Applying, batch: Batch) {
        applying.start_progress(Phase::Counted {
            activity: batch.activity,
            items: batch.items,
        });
        for (index, (path, size)) in batch.entries.into_iter().enumerate() {
            applying.progress().started(index);
            let removed = (batch.recheck)(path).and_then(|removable| {
                if removable {
                    remove(path, batch.home, batch.tmp)?;
                }
                Ok(removable)
            });
            match removed {
                Ok(true) => {
                    self.removed.push(path.to_owned());
                    self.freed = self.freed + size;
                }
                Ok(false) => self.kept.push(path.to_owned()),
                Err(error) => self.failures.push(Failure {
                    step: Step::Path(path.to_owned()),
                    error,
                }),
            }
            applying.progress().finished(index);
        }
        applying.progress().end(self.row(batch.noun));
    }

    fn row(&self, noun: &Noun) -> End {
        let removed = (!self.removed.is_empty()).then(|| {
            format!(
                "Removed {} · {}",
                noun.count(self.removed.len()),
                self.freed
            )
        });
        match (removed, self.failures.len()) {
            (Some(removed), 0) => End::Done(removed),
            (Some(removed), failed) => End::Failed(format!("{removed} · {failed} failed")),
            (None, 0) => End::Done(format!("Kept {}", noun.count(self.kept.len()))),
            (None, failed) => End::Failed(format!("Couldn't remove {}", noun.count(failed))),
        }
    }

    pub fn has_failed_steps(&self) -> bool {
        !self.failures.is_empty()
    }

    /// The space the removals freed, `None` when they removed nothing.
    pub fn freed(&self) -> Option<Size> {
        (!self.removed.is_empty()).then_some(self.freed)
    }

    /// The failed steps, the plan's `plan_failures` first, and the `entries` after a no, for
    /// the run record of `target`.
    pub fn left_behind<'a>(
        &self,
        target: &str,
        plan_failures: &[Failure],
        home: &Path,
        entries: impl Iterator<Item = (&'a Path, Size)>,
    ) -> LeftBehind {
        let declined = self.asked && !self.approved;
        LeftBehind {
            failed_steps: failed(plan_failures, &self.failures, home).steps(),
            held: entries
                .filter(|_| declined)
                .map(|(path, size)| Held::path(target, path, size, Reason::AnsweredNo))
                .collect(),
            ..LeftBehind::default()
        }
    }

    /// What the run removed and kept, after the questions, each path too when `lists_items`;
    /// with `plan_failures`, the plan's failed steps lead the Failed section.
    pub fn outcome<'a>(
        &'a self,
        noun: &'a Noun,
        plan_failures: &'a [Failure],
        home: &'a Path,
        (width, lists_items): (usize, bool),
    ) -> Outcome<'a> {
        Outcome {
            removal: self,
            noun,
            plan_failures,
            home,
            width,
            lists_items,
        }
    }
}

/// Removes the entry itself, never what a symlink entry points at.
fn remove(path: &Path, home: &Path, tmp: Option<&Tmp>) -> Result<()> {
    let path = safety::removable_entry(path, home, tmp)?;
    let metadata = fs::symlink_metadata(&path).context("can't read the entry")?;
    if metadata.is_dir() {
        fs::remove_dir_all(&path)
    } else {
        fs::remove_file(&path)
    }
    .context("can't remove the entry")
}

/// The Failed section for steps that name a path: the plan's `failures`, `then` the removal's.
pub fn failed<'a>(failures: &'a [Failure], then: &'a [Failure], home: &'a Path) -> Failed<'a> {
    Failed {
        unanswered: &[],
        default_branches: &EMPTY,
        failures,
        then,
        repositories: &[],
        home,
    }
}

static EMPTY: BTreeMap<PathBuf, String> = BTreeMap::new();

/// The plan's Failed section for `failures`; none without a failed step.
pub fn failed_section<'a>(failures: &'a [Failure], home: &'a Path) -> Option<Section<'a>> {
    (!failures.is_empty()).then(|| {
        Section::new(Heading::Plain, move |f, decision| {
            failed(failures, &[], home).render(f, decision)
        })
    })
}

pub struct Outcome<'a> {
    removal: &'a Removal,
    noun: &'a Noun,
    plan_failures: &'a [Failure],
    home: &'a Path,
    width: usize,
    lists_items: bool,
}

impl Outcome<'_> {
    fn list(&self, f: &mut fmt::Formatter<'_>, paths: &[PathBuf]) -> fmt::Result {
        if self.lists_items {
            for path in paths {
                writeln!(f, "  {}", display::folder(path, self.home))?;
            }
        }
        Ok(())
    }
}

impl Render for Outcome<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let removal = self.removal;
        let failed = FailedSection(failed(self.plan_failures, &removal.failures, self.home));
        if !removal.asked {
            return failed.render(f, decision);
        }
        writeln!(f)?;
        if !removal.removed.is_empty() {
            let heading = decision.style(style::HEADING);
            let result = format!(
                "Removed {}. Freed {}.",
                self.noun.count(removal.removed.len()),
                removal.freed
            );
            for line in display::wrap_hanging(&result, self.width, 2) {
                writeln!(f, "{heading}{line}{heading:#}")?;
            }
            self.list(f, &removal.removed)?;
        }
        if !removal.kept.is_empty() {
            writeln!(f, "Kept {}.", self.noun.count(removal.kept.len()))?;
            self.list(f, &removal.kept)?;
        }
        if removal.removed.is_empty() && removal.kept.is_empty() {
            writeln!(f, "Nothing removed.")?;
        }
        failed.render(f, decision)
    }
}
