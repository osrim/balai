use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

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
}

/// One question for all of a target's files and folders, the removals after a yes, and what
/// they removed and kept.
#[derive(Debug, Default)]
pub struct Removal {
    asked: bool,
    approved: bool,
    removed: usize,
    kept: usize,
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
    pub fn ask(
        &mut self,
        prompt: &mut dyn Prompt,
        noun: &Noun,
        entries: usize,
        total: Size,
    ) -> Result<()> {
        if entries == 0 {
            return Ok(());
        }
        self.asked = true;
        self.kept = entries;
        let question = format!("Remove {} ({total})?", noun.count(entries));
        self.approved = prompt.confirm(&question)?;
        Ok(())
    }

    /// Removes every entry when the question was answered yes.
    pub fn apply(&mut self, applying: &mut dyn Applying, batch: Batch) {
        if self.approved {
            self.kept = 0;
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
                    self.removed += 1;
                    self.freed = self.freed + size;
                }
                Ok(false) => self.kept += 1,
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
        let removed = (self.removed > 0)
            .then(|| format!("Removed {} · {}", noun.count(self.removed), self.freed));
        match (removed, self.failures.len()) {
            (Some(removed), 0) => End::Done(removed),
            (Some(removed), failed) => End::Failed(format!("{removed} · {failed} failed")),
            (None, 0) => End::Done(format!("Kept {}", noun.count(self.kept))),
            (None, failed) => End::Failed(format!("Couldn't remove {}", noun.count(failed))),
        }
    }

    pub fn has_failed_steps(&self) -> bool {
        !self.failures.is_empty()
    }

    /// The space the removals freed, `None` when they removed nothing.
    pub fn freed(&self) -> Option<Size> {
        (self.removed > 0).then_some(self.freed)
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

    /// What the run removed and kept, after the questions; with `plan_failures`, the plan's
    /// failed steps lead the Failed section.
    pub fn outcome<'a>(
        &'a self,
        noun: &'a Noun,
        plan_failures: &'a [Failure],
        home: &'a Path,
        width: usize,
    ) -> Outcome<'a> {
        Outcome {
            removal: self,
            noun,
            plan_failures,
            home,
            width,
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

pub struct Outcome<'a> {
    removal: &'a Removal,
    noun: &'a Noun,
    plan_failures: &'a [Failure],
    home: &'a Path,
    width: usize,
}

impl Render for Outcome<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let removal = self.removal;
        let failed = FailedSection(failed(self.plan_failures, &removal.failures, self.home));
        if !removal.asked {
            return failed.render(f, decision);
        }
        writeln!(f)?;
        if removal.removed > 0 {
            let heading = decision.style(style::HEADING);
            let result = format!(
                "Removed {}. Freed {}.",
                self.noun.count(removal.removed),
                removal.freed
            );
            for line in display::wrap_hanging(&result, self.width, 2) {
                writeln!(f, "{heading}{line}{heading:#}")?;
            }
        }
        if removal.kept > 0 {
            writeln!(f, "Kept {}.", self.noun.count(removal.kept))?;
        }
        if removal.removed == 0 && removal.kept == 0 {
            writeln!(f, "Nothing removed.")?;
        }
        failed.render(f, decision)
    }
}
