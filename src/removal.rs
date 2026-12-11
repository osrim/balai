use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::display::{self, count, plural};
use crate::plan::{Candidate, Failure, Plan, Review, Step};
use crate::progress::{End, Phase};
use crate::prompt::{Applying, Prompt};
use crate::screen::Render;
use crate::size::Size;
use crate::style;
use crate::target::Detail;
use crate::term::Decision;
use crate::worktree_removal::{self, Authorization, ChangedSincePlan, Outcome};
use crate::worktrees;

#[derive(Debug, Default)]
pub struct Summary {
    asked: bool,
    /// Worktrees removed, merged ones and reviews.
    removed: usize,
    /// The folders of the worktrees removed.
    removed_worktrees: Vec<PathBuf>,
    removed_reviews: usize,
    /// Merged worktrees left in place because the merged question wasn't answered yes.
    kept_merged: usize,
    kept_reviews: usize,
    /// Reviews no answer reached: kept with the rest of the queue, or after Ctrl-C.
    unreviewed: usize,
    /// The folders of the merged worktrees the Kept line counts.
    merged_left: Vec<PathBuf>,
    /// The folders of the reviews the Kept line counts.
    reviews_left: Vec<PathBuf>,
    deleted_branches: Vec<DeletedBranch>,
    freed: Size,
    pruned: usize,
    failures: Vec<Failure>,
    /// The failures recorded before any removal, which the removal row leaves out.
    failed_while_asking: usize,
}

#[derive(Debug)]
pub struct DeletedBranch {
    pub repo: PathBuf,
    pub name: String,
}

/// Asks the merged question; false when the plan has none to ask.
pub fn ask(plan: &Plan, prompt: &mut dyn Prompt, summary: &mut Summary) -> Result<bool> {
    let Some(heading) = plan.remove_heading() else {
        return Ok(false);
    };
    summary.question_asked();
    prompt.confirm(&format!("{heading}?"))
}

/// Removes the merged worktrees and prunes the stale records, as a yes to the merged question
/// allows.
pub fn run(plan: &Plan, home: &Path, applying: &mut dyn Applying, summary: &mut Summary) {
    remove_merged(plan, home, applying, summary);
    for repo in plan.repositories_with_stale_records() {
        summary.stale_records_pruned(repo, worktrees::prune_records(repo));
    }
}

/// Removes each merged worktree in plan order, reporting each one as it starts and ends.
fn remove_merged(plan: &Plan, home: &Path, applying: &mut dyn Applying, summary: &mut Summary) {
    if plan.to_remove.is_empty() {
        return;
    }
    let removals = Removals::planned(plan, home);
    let on_terminal = applying.records_to_terminal();
    let leaves_rows = applying.leaves_rows();
    applying.start_progress(Phase::Removal {
        items: removals.items(),
    });
    for (index, candidate) in plan.to_remove.iter().enumerate() {
        let identity = &candidate.identity;
        applying.progress().started(index);
        if !on_terminal {
            applying.report(&format!(
                "Removing {}\n",
                display::folder(&identity.path, home)
            ));
        }
        let merged = Authorization::Merged {
            keeps_branch: plan.kept_branch(candidate).is_some(),
        };
        let outcome = worktree_removal::remove(identity, merged, home);
        applying.progress().finished(index);
        if !leaves_rows && (on_terminal || !matches!(outcome, Outcome::Removed { .. })) {
            applying.report(&removals.ended(index, &outcome, on_terminal));
        }
        summary.merged_removal_ended(candidate, outcome);
    }
}

/// The merged removals as the record of the run names them, in columns (SPEC section 7).
struct Removals {
    rows: Vec<Row>,
    repository_width: usize,
    branch_width: usize,
    size_width: usize,
}

struct Row {
    repository: String,
    branch: String,
    size: Size,
}

impl Removals {
    fn planned(plan: &Plan, home: &Path) -> Self {
        let repositories = plan.repositories();
        let row = |candidate: &Candidate| {
            let identity = &candidate.identity;
            let branch = identity.lossy_branch();
            Row {
                repository: display::repository(&identity.repo, &repositories, home),
                branch: display::escaped(display::branch(branch.as_deref())),
                size: candidate.size,
            }
        };
        Self::new(plan.to_remove.iter().map(row).collect())
    }

    fn new(rows: Vec<Row>) -> Self {
        let widest = |width: fn(&Row) -> usize| rows.iter().map(width).max().unwrap_or(0);
        Self {
            repository_width: widest(|row| row.repository.chars().count()),
            branch_width: widest(|row| row.branch.chars().count()),
            size_width: widest(|row| row.size.to_string().chars().count()),
            rows,
        }
    }

    /// The live line's name for each removal.
    fn items(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|row| format!("{} {}", row.repository, row.branch))
            .collect()
    }

    fn ended<'a>(&'a self, index: usize, outcome: &'a Outcome, on_terminal: bool) -> Ended<'a> {
        Ended {
            removals: self,
            row: &self.rows[index],
            outcome,
            on_terminal,
        }
    }
}

/// What the record of the run says when one removal ends: on a terminal its outcome line,
/// elsewhere only what went wrong, under the `Removing <folder>` line.
struct Ended<'a> {
    removals: &'a Removals,
    row: &'a Row,
    outcome: &'a Outcome,
    on_terminal: bool,
}

impl Render for Ended<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let Removals {
            repository_width,
            branch_width,
            size_width,
            ..
        } = *self.removals;
        let Row {
            repository,
            branch,
            size,
        } = self.row;
        let (done, fail) = (decision.style(style::DONE), decision.style(style::FAIL));
        let done_mark = decision.glyph(style::DONE_MARK);
        let fail_mark = decision.glyph(style::FAIL_MARK);
        let size = size.to_string();
        match (self.outcome, self.on_terminal) {
            (Outcome::Removed { .. } | Outcome::RemovedWithBranchError(_), true) => writeln!(
                f,
                "  {done}{done_mark}{done:#} removed  {repository:<repository_width$}  \
{branch:<branch_width$}  {size:>size_width$}"
            )?,
            (Outcome::Kept(error), true) => writeln!(
                f,
                "  {fail}{fail_mark}{fail:#} failed   {repository:<repository_width$}  {branch}  {}",
                reason(error)
            )?,
            (Outcome::Kept(error), false) => writeln!(f, "  failed: {}", reason(error))?,
            (Outcome::Removed { .. } | Outcome::RemovedWithBranchError(_), false) => {}
        }
        if let Outcome::RemovedWithBranchError(error) = self.outcome {
            let indent = if self.on_terminal { "    " } else { "  " };
            writeln!(f, "{indent}{}", first_line(error))?;
        }
        Ok(())
    }
}

/// Takes one worktree the run removed or failed on off a kept list. Returns 1, or 0 for a
/// tally that never listed the worktree.
fn no_longer_kept(kept: &mut Vec<PathBuf>, worktree: &Path) -> usize {
    match kept.iter().position(|listed| listed == worktree) {
        Some(index) => {
            kept.remove(index);
            1
        }
        None => 0,
    }
}

/// Why a removal stopped: a checkout that changed since the plan says only what changed, since
/// the line already says the worktree stayed.
pub fn reason(error: &anyhow::Error) -> String {
    match error.downcast_ref::<ChangedSincePlan>() {
        Some(changed) => changed.reason().to_owned(),
        None => first_line(error),
    }
}

/// The summary's Failed section holds the whole text.
fn first_line(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    display::escaped(text.lines().next().unwrap_or_default())
}

impl Summary {
    pub fn question_asked(&mut self) {
        self.asked = true;
        debug_assert!(self.counts_each_kept_worktree());
    }

    /// Lists a review whose card or losses couldn't be read under Failed, no longer as kept.
    pub fn review_unreadable(&mut self, review: &Review, error: anyhow::Error) {
        let identity = &review.candidate.identity;
        self.unreviewed -= no_longer_kept(&mut self.reviews_left, &identity.path);
        self.failures.push(Failure {
            step: Step::Worktree(identity.clone()),
            error,
        });
        self.failed_while_asking += 1;
        debug_assert!(self.counts_each_kept_worktree());
    }

    pub fn merged_removal_ended(&mut self, merged: &Candidate, outcome: Outcome) {
        self.kept_merged -= no_longer_kept(&mut self.merged_left, &merged.identity.path);
        self.record_removal(merged, outcome);
        debug_assert!(self.counts_each_kept_worktree());
    }

    pub fn stale_records_pruned(&mut self, repository: &Path, pruned: Result<usize>) {
        match pruned {
            Ok(pruned) => self.pruned += pruned,
            Err(error) => self.failures.push(Failure {
                step: Step::Repository(repository.to_path_buf()),
                error,
            }),
        }
        debug_assert!(self.counts_each_kept_worktree());
    }

    /// Counts the reviews answered Keep as decided on.
    pub fn reviews_kept(&mut self, answered: usize) {
        self.unreviewed -= answered;
        self.kept_reviews += answered;
        debug_assert!(self.counts_each_kept_worktree());
    }

    pub fn review_deletion_ended(&mut self, review: &Review, outcome: Outcome) {
        self.unreviewed -= no_longer_kept(&mut self.reviews_left, &review.candidate.identity.path);
        if self.record_removal(&review.candidate, outcome) {
            self.removed_reviews += 1;
        }
        debug_assert!(self.counts_each_kept_worktree());
    }

    fn counts_each_kept_worktree(&self) -> bool {
        self.kept_merged == self.merged_left.len()
            && self.kept_reviews + self.unreviewed == self.reviews_left.len()
    }

    /// Counts a removed worktree and its deleted branch, and lists each kept worktree or branch
    /// under Failed. Returns whether the worktree is gone.
    fn record_removal(&mut self, candidate: &Candidate, outcome: Outcome) -> bool {
        let (removed, failure) = match outcome {
            Outcome::Removed { deleted_branch } => {
                self.deleted_branches
                    .extend(deleted_branch.map(|name| DeletedBranch {
                        repo: candidate.identity.repo.clone(),
                        name,
                    }));
                (true, None)
            }
            Outcome::RemovedWithBranchError(error) => {
                (true, Some(error.context("removed the worktree")))
            }
            Outcome::Kept(error) => (false, Some(error)),
        };
        if removed {
            self.removed += 1;
            self.removed_worktrees.push(candidate.identity.path.clone());
            self.freed = self.freed + candidate.size;
        }
        if let Some(error) = failure {
            self.failures.push(Failure {
                step: Step::Worktree(candidate.identity.clone()),
                error,
            });
        }
        removed
    }

    pub fn left_in_place(&self, worktree: &Path) -> bool {
        self.kept_worktrees().any(|kept| kept == worktree)
    }

    /// The folders of the worktrees the Kept line counts, in its order.
    fn kept_worktrees(&self) -> impl Iterator<Item = &PathBuf> {
        self.merged_left.iter().chain(&self.reviews_left)
    }

    pub fn failures(&self) -> &[Failure] {
        &self.failures
    }

    /// Worktrees removed, merged ones and reviews.
    pub fn removed(&self) -> usize {
        self.removed
    }

    pub fn freed(&self) -> Size {
        self.freed
    }
}

#[cfg(test)]
impl Summary {
    pub fn pruned(&self) -> usize {
        self.pruned
    }

    pub fn deleted_branches(&self) -> &[DeletedBranch] {
        &self.deleted_branches
    }

    pub fn kept_merged(&self) -> usize {
        self.kept_merged
    }

    pub fn kept_reviews(&self) -> usize {
        self.kept_reviews
    }

    pub fn unreviewed(&self) -> usize {
        self.unreviewed
    }

    pub fn removed_reviews(&self) -> usize {
        self.removed_reviews
    }
}

/// Test messages show the summary's data; balai prints it as a `Report`.
#[cfg(test)]
impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:#?}")
    }
}

/// The summary as balai prints it on stdout after the questions.
pub struct Report<'a> {
    pub summary: &'a Summary,
    pub repositories: &'a [&'a Path],
    pub home: &'a Path,
    pub width: usize,
    /// Short counts the deleted branches, Items names them, and Verbose also lists each
    /// removed worktree.
    pub detail: Detail,
}

impl Render for Report<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let summary = self.summary;
        if let Some(removed) = summary.removed_clauses() {
            let heading = decision.style(style::HEADING);
            let result = format!("{removed}. Freed {}.", summary.freed);
            writeln!(f)?;
            for line in display::wrap_hanging(&result, self.width, 2) {
                writeln!(f, "{heading}{line}{heading:#}")?;
            }
            if self.detail == Detail::Verbose {
                for worktree in &summary.removed_worktrees {
                    writeln!(f, "  {}", display::folder(worktree, self.home))?;
                }
            }
        } else if summary.asked {
            writeln!(f, "\nNothing removed.")?;
        }
        let branches = plural(summary.deleted_branches.len(), "branch", "branches");
        if !summary.deleted_branches.is_empty() && self.detail == Detail::Short {
            writeln!(f, "Deleted {branches}.")?;
        } else if let Some((last, others)) = summary.deleted_branches.split_last() {
            let label = format!("Deleted {branches}:");
            let item = |branch: &DeletedBranch| {
                let repository = display::repository(&branch.repo, self.repositories, self.home);
                format!("{repository} {}", display::escaped(&branch.name))
            };
            let items: Vec<String> = others
                .iter()
                .map(|branch| format!("{},", item(branch)))
                .chain([item(last)])
                .collect();
            let units = [label.as_str()]
                .into_iter()
                .chain(items.iter().map(String::as_str));
            for line in display::wrap_units(units, self.width, 2) {
                writeln!(f, "{line}")?;
            }
        }
        if summary.pruned > 0 {
            writeln!(
                f,
                "Cleaned up git's records of {}.",
                count(summary.pruned, "deleted worktree")
            )?;
        }
        let kept = summary.kept_clauses();
        for line in display::wrap_units(kept.iter().map(String::as_str), self.width, 2) {
            writeln!(f, "{line}")?;
        }
        if self.detail == Detail::Verbose {
            for worktree in summary.kept_worktrees() {
                writeln!(f, "  {}", display::folder(worktree, self.home))?;
            }
        }
        Ok(())
    }
}

impl Summary {
    /// Counts every planned worktree as kept until the run answers for it.
    pub fn for_plan(plan: &Plan) -> Self {
        Self {
            kept_merged: plan.to_remove.len(),
            unreviewed: plan.reviews.len(),
            merged_left: plan
                .to_remove
                .iter()
                .map(|candidate| candidate.identity.path.clone())
                .collect(),
            reviews_left: plan
                .reviews
                .iter()
                .map(|review| review.candidate.identity.path.clone())
                .collect(),
            ..Self::default()
        }
    }

    /// The Kept line's clauses, each a unit it may wrap between; empty when nothing was kept.
    fn kept_clauses(&self) -> Vec<String> {
        let clauses: Vec<String> = [
            (self.kept_merged, "merged worktree", ""),
            (self.kept_reviews, "worktree", " you decided on"),
            (self.unreviewed, "undecided worktree", ""),
        ]
        .into_iter()
        .filter(|(n, _, _)| *n > 0)
        .map(|(n, noun, rest)| format!("{}{rest}", count(n, noun)))
        .collect();
        let last = clauses.len().saturating_sub(1);
        clauses
            .into_iter()
            .enumerate()
            .map(|(index, clause)| {
                let lead = match index {
                    0 => "Kept ",
                    _ if index == last => "and ",
                    _ => "",
                };
                let end = if index == last {
                    "."
                } else if index + 1 < last {
                    ","
                } else {
                    ""
                };
                format!("{lead}{clause}{end}")
            })
            .collect()
    }

    /// The row a removal leaves, with the failed steps it added.
    pub fn row(&self) -> End {
        let failed = self.failures.len() - self.failed_while_asking;
        let removed = self
            .removed_clauses()
            .map(|removed| format!("{removed} · {}", self.freed));
        match (removed, failed) {
            (Some(removed), 0) => End::Done(removed),
            (Some(removed), failed) => End::Failed(format!("{removed} · {failed} failed")),
            (None, failed) => End::Failed(format!("Couldn't remove {}", count(failed, "worktree"))),
        }
    }

    /// What was removed, each kind with the verb of its outcome line; `None` when nothing was.
    fn removed_clauses(&self) -> Option<String> {
        let merged = self.removed - self.removed_reviews;
        let reviewed = format!("{} you chose", count(self.removed_reviews, "worktree"));
        match (merged, self.removed_reviews) {
            (0, 0) => None,
            (0, _) => Some(format!("Deleted {reviewed}")),
            (_, 0) => Some(format!("Removed {}", count(merged, "merged worktree"))),
            (_, _) => Some(format!(
                "Removed {} and deleted {reviewed}",
                count(merged, "merged worktree")
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    use super::*;

    use crate::gh::State;
    use std::time::Duration;

    use crate::identity::{Change, Identity};
    use crate::plan::{Call, FailedSection, Review, StaleRecord, Unanswered};
    use crate::screen::Styled;
    use crate::target::entries;
    use crate::test_support::{
        Fixture, GitHub, NON_UTF8_REF, Reply, STYLED, SUBMODULE, Script, UNICODE_PLAIN,
        assert_snapshot, commit, git, git_command, init_submodules, report, sgr_codes, strip, text,
        worktree_on_non_utf8_branch,
    };

    const QUESTION: &str = "? What should happen to this worktree?";

    fn size(bytes: u64) -> Size {
        Size {
            bytes,
            is_lower_bound: false,
        }
    }

    fn branches(names: &[(&str, &str)]) -> Vec<DeletedBranch> {
        names
            .iter()
            .map(|&(repository, name)| DeletedBranch {
                repo: PathBuf::from("/Users/dev/projects").join(repository),
                name: name.to_owned(),
            })
            .collect()
    }

    fn render(summary: &Summary, decision: Decision) -> String {
        let report = Report {
            summary,
            repositories: &[],
            home: Path::new("/Users/dev"),
            width: 80,
            detail: Detail::Items,
        };
        let failed = FailedSection(entries::failed(&[], summary.failures(), report.home));
        format!(
            "{}{}",
            Styled::new(&report, decision),
            Styled::new(&failed, decision)
        )
    }

    /// Asserts the ASCII screen, and the Unicode one where its glyphs differ, match their
    /// snapshots, and that styles never change a word.
    fn assert_screen(name: &str, answer: &str, summary: &Summary) -> String {
        let screen = |decision| format!("{QUESTION} {answer}\n{}", render(summary, decision));
        let (ascii, unicode) = (screen(Decision::PLAIN), screen(UNICODE_PLAIN));
        assert_snapshot(&format!("{name}.ascii.txt"), &ascii);
        if unicode != ascii {
            assert_snapshot(&format!("{name}.txt"), &unicode);
        }
        assert_eq!(strip(&screen(STYLED)), unicode);
        unicode
    }

    /// Screen 18: four merged worktrees and a review removed, four reviews kept.
    fn screen_18() -> Summary {
        Summary {
            asked: true,
            removed: 5,
            removed_reviews: 1,
            kept_reviews: 4,
            deleted_branches: branches(&[
                ("balai", "feat/deliver-mvp-milestone-issues"),
                ("infra", "feat/alerts-v2"),
                ("infra", "chore/bump-terraform-1.9"),
                ("webapp", "fix/login-redirect"),
            ]),
            freed: size(84_900_000),
            ..Summary::default()
        }
    }

    /// Screen 19: one of four merged worktrees kept because its HEAD moved.
    fn screen_19() -> Summary {
        Summary {
            asked: true,
            removed: 3,
            kept_reviews: 5,
            deleted_branches: branches(&[
                ("balai", "feat/deliver-mvp-milestone-issues"),
                ("infra", "feat/alerts-v2"),
                ("webapp", "fix/login-redirect"),
            ]),
            freed: size(44_600_000),
            failures: vec![Failure {
                step: Step::Worktree(Identity {
                    path: PathBuf::from("/Users/dev/worktrees/infra/t3-77ab02c4-9e1d3f6a2b8c4e01"),
                    repo: PathBuf::from("/Users/dev/projects/infra"),
                    head: None,
                    reference: Some(b"refs/heads/chore/bump-terraform-1.9".to_vec()),
                }),
                error: ChangedSincePlan(Change::Head).into(),
            }],
            ..Summary::default()
        }
    }

    #[test]
    fn renders_screen_18_the_removals_by_kind_the_deleted_branches_and_the_kept_reviews() {
        assert_screen("summary-18", "Keep it", &screen_18());
    }

    #[test]
    fn the_short_summary_counts_the_deleted_branches_without_naming_them() {
        let summary = screen_18();
        let report = Report {
            summary: &summary,
            repositories: &[],
            home: Path::new("/Users/dev"),
            width: 80,
            detail: Detail::Short,
        };

        assert_eq!(
            Styled::new(&report, Decision::PLAIN).to_string(),
            "\nRemoved 4 merged worktrees and deleted 1 worktree you chose. Freed 84.9 MB.\n\
             Deleted 4 branches.\n\
             Kept 4 worktrees you decided on.\n"
        );
    }

    #[test]
    fn renders_the_summary_part_of_screen_19_with_the_kept_worktree_under_failed() {
        assert_screen("summary-19-failed", "Keep it", &screen_19());
    }

    #[test]
    fn the_result_line_is_bold_the_failed_heading_bold_red_and_the_mark_red() {
        let styled = render(&screen_19(), STYLED);

        assert!(
            styled.starts_with("\n\x1b[1mRemoved 3 merged worktrees. Freed 44.6 MB.\x1b[0m\n"),
            "{styled:?}"
        );
        assert!(
            styled.contains("\n\x1b[1m\x1b[31mFailed\x1b[0m\n  \x1b[31m✗\x1b[0m infra "),
            "{styled:?}"
        );
        assert_eq!(sgr_codes(&styled), ["1", "0", "1", "31", "0", "31", "0"]);
    }

    #[test]
    fn a_run_that_removed_nothing_says_so() {
        let summary = Summary {
            asked: true,
            ..Summary::default()
        };

        assert_eq!(render(&summary, Decision::PLAIN), "\nNothing removed.\n");
    }

    #[test]
    fn a_lower_bound_size_frees_at_least_that_much() {
        let summary = Summary {
            asked: true,
            removed: 2,
            freed: Size {
                bytes: 24_600,
                is_lower_bound: true,
            },
            ..Summary::default()
        };

        assert_eq!(
            render(&summary, Decision::PLAIN),
            "\nRemoved 2 merged worktrees. Freed at least 24.6 kB.\n"
        );
    }

    #[test]
    fn counts_one_of_each_in_the_singular() {
        let summary = Summary {
            asked: true,
            removed: 2,
            removed_reviews: 1,
            kept_reviews: 1,
            deleted_branches: branches(&[("alpha", "feature")]),
            freed: size(2_000),
            pruned: 1,
            ..Summary::default()
        };

        assert_eq!(
            render(&summary, Decision::PLAIN),
            "\nRemoved 1 merged worktree and deleted 1 worktree you chose. Freed 2.0 kB.\n\
Deleted 1 branch: alpha feature\nCleaned up git's records of 1 deleted worktree.\nKept 1 worktree you decided on.\n"
        );
    }

    #[test]
    fn a_run_that_only_deleted_reviews_names_them_alone() {
        let summary = Summary {
            asked: true,
            removed: 2,
            removed_reviews: 2,
            freed: size(2_000),
            ..Summary::default()
        };

        assert_eq!(
            render(&summary, Decision::PLAIN),
            "\nDeleted 2 worktrees you chose. Freed 2.0 kB.\n"
        );
    }

    #[test]
    fn a_run_that_removed_nothing_still_counts_the_kept_reviews() {
        let summary = Summary {
            asked: true,
            kept_reviews: 2,
            ..Summary::default()
        };

        assert_eq!(
            render(&summary, Decision::PLAIN),
            "\nNothing removed.\nKept 2 worktrees you decided on.\n"
        );
    }

    fn kept(kept_merged: usize, kept_reviews: usize, unreviewed: usize) -> Summary {
        Summary {
            asked: true,
            kept_merged,
            kept_reviews,
            unreviewed,
            ..Summary::default()
        }
    }

    fn kept_line(summary: &Summary, width: usize) -> String {
        let report = Report {
            summary,
            repositories: &[],
            home: Path::new("/Users/dev"),
            width,
            detail: Detail::Items,
        };
        let shown = Styled::new(&report, Decision::PLAIN).to_string();
        shown
            .strip_prefix("\nNothing removed.\n")
            .unwrap_or_else(|| panic!("{shown:?}"))
            .to_owned()
    }

    #[test]
    fn the_kept_line_counts_merged_reviewed_and_unreviewed_worktrees_in_that_order() {
        for (summary, line) in [
            (
                kept(0, 3, 28),
                "Kept 3 worktrees you decided on and 28 undecided worktrees.",
            ),
            (
                kept(0, 1, 1),
                "Kept 1 worktree you decided on and 1 undecided worktree.",
            ),
            (
                kept(2, 3, 0),
                "Kept 2 merged worktrees and 3 worktrees you decided on.",
            ),
            (kept(0, 0, 3), "Kept 3 undecided worktrees."),
            (
                kept(2, 1, 2),
                "Kept 2 merged worktrees, 1 worktree you decided on and 2 undecided worktrees.",
            ),
        ] {
            assert_eq!(kept_line(&summary, 80), format!("{line}\n"));
        }
    }

    #[test]
    fn the_kept_line_breaks_only_between_clauses_with_a_hanging_indent() {
        for (summary, lines) in [
            (
                kept(0, 1, 2),
                "Kept 1 worktree you decided on\n  and 2 undecided worktrees.\n",
            ),
            (
                kept(2, 1, 2),
                "Kept 2 merged worktrees,\n  1 worktree you decided on\n  and 2 undecided worktrees.\n",
            ),
            (
                kept(120, 13, 67),
                "Kept 120 merged worktrees,\n  13 worktrees you decided on\n  and 67 undecided worktrees.\n",
            ),
        ] {
            assert_eq!(kept_line(&summary, 48), lines);
        }
    }

    #[test]
    fn the_kept_line_is_default_weight() {
        let styled = render(&kept(2, 1, 2), STYLED);

        assert!(
            styled.ends_with(
                "\nKept 2 merged worktrees, 1 worktree you decided on and 2 undecided worktrees.\n"
            ),
            "{styled:?}"
        );
    }

    #[test]
    fn no_at_the_merged_question_keeps_the_merged_worktrees() {
        let fixture = Fixture::new();
        fixture.worktree("first");
        fixture.worktree("second");
        let plan = fixture.plan();
        let mut summary = Summary::for_plan(&plan);

        answer_then_run(
            &plan,
            &fixture.home,
            &mut Script::new([Reply::No]),
            &mut summary,
        );

        assert_eq!(summary.kept_merged, 2);
        assert_eq!(
            report(&summary),
            "\nNothing removed.\nKept 2 merged worktrees.\n"
        );
    }

    #[test]
    fn yes_at_the_merged_question_keeps_no_merged_worktree() {
        let fixture = Fixture::new();
        fixture.worktree("first");
        let plan = fixture.plan();
        let mut summary = Summary::for_plan(&plan);

        answer_then_run(
            &plan,
            &fixture.home,
            &mut Script::new([Reply::Yes]),
            &mut summary,
        );

        assert_eq!(summary.kept_merged, 0);
        assert!(!report(&summary).contains("Kept"), "{}", report(&summary));
    }

    #[test]
    fn deleted_branches_wrap_between_items_never_between_a_repository_and_its_branch() {
        let summary = Summary {
            deleted_branches: branches(&[
                ("balai", "feat/deliver-mvp-milestone-issues"),
                ("infra", "feat/alerts-v2"),
                ("infra", "chore/bump-terraform-1.9"),
                ("webapp", "fix/login-redirect"),
            ]),
            removed: 4,
            ..Summary::default()
        };

        let shown = render(&summary, Decision::PLAIN);

        let lines: Vec<&str> = shown.lines().skip(2).collect();
        assert_eq!(
            lines,
            [
                "Deleted 4 branches: balai feat/deliver-mvp-milestone-issues,",
                "  infra feat/alerts-v2, infra chore/bump-terraform-1.9,",
                "  webapp fix/login-redirect",
            ]
        );
    }

    #[test]
    fn the_result_line_wraps_at_the_width_each_line_bold() {
        let summary = Summary {
            asked: true,
            removed: 3,
            removed_reviews: 1,
            freed: size(41_000),
            ..Summary::default()
        };
        let report = Report {
            summary: &summary,
            repositories: &[],
            home: Path::new("/Users/dev"),
            width: 48,
            detail: Detail::Items,
        };

        let shown = Styled::new(&report, STYLED).to_string();

        assert_eq!(
            shown,
            "\n\x1b[1mRemoved 2 merged worktrees and deleted 1\x1b[0m\n\
\x1b[1m  worktree you chose. Freed 41.0 kB.\x1b[0m\n"
        );
    }

    #[test]
    fn names_the_repository_of_each_deleted_branch_when_two_share_a_name() {
        let summary = Summary {
            asked: true,
            removed: 2,
            deleted_branches: branches(&[("alpha", "main-fix"), ("beta", "main-fix")]),
            ..Summary::default()
        };

        let shown = render(&summary, Decision::PLAIN);

        assert!(
            shown.ends_with("\nDeleted 2 branches: alpha main-fix, beta main-fix\n"),
            "{shown}"
        );
    }

    fn row(repository: &str, branch: &str, bytes: u64) -> Row {
        Row {
            repository: repository.to_owned(),
            branch: branch.to_owned(),
            size: Size {
                bytes,
                is_lower_bound: false,
            },
        }
    }

    /// The removals of screens 12 and 19, the third kept because its HEAD moved.
    fn removals_of_screen_19() -> (Removals, Vec<Outcome>) {
        let removals = Removals::new(vec![
            row("balai", "feat/deliver-mvp-milestone-issues", 2_200_000),
            row("infra", "feat/alerts-v2", 401_400),
            row("infra", "chore/bump-terraform-1.9", 319_500),
            row("webapp", "fix/login-redirect", 42_000_000),
        ]);
        let moved = Outcome::Kept(ChangedSincePlan(Change::Head).into());
        let removed = || Outcome::Removed {
            deleted_branch: None,
        };
        let outcomes = vec![removed(), removed(), moved, removed()];
        (removals, outcomes)
    }

    fn ended_lines(shown: usize, decision: Decision) -> String {
        let (removals, outcomes) = removals_of_screen_19();
        outcomes
            .iter()
            .take(shown)
            .enumerate()
            .map(|(index, outcome)| {
                Styled::new(&removals.ended(index, outcome, true), decision).to_string()
            })
            .collect()
    }

    #[test]
    fn renders_the_removal_lines_of_screens_12_and_19() {
        const NO_COLOR: Decision = Decision {
            colour: false,
            unicode: true,
        };
        for (name, shown) in [("removal-12-removing", 2), ("removal-19-failed", 4)] {
            let plain = ended_lines(shown, NO_COLOR);
            let styled = ended_lines(shown, STYLED);

            assert_snapshot(&format!("{name}.txt"), &plain);
            assert_snapshot(
                &format!("{name}.ascii.txt"),
                &ended_lines(shown, Decision::PLAIN),
            );
            assert_snapshot(&format!("{name}.ansi"), &styled);
            assert_eq!(strip(&styled), plain, "{name}");
        }
    }

    #[test]
    fn only_the_marks_of_the_removal_lines_are_styled() {
        let styled = ended_lines(4, STYLED);

        assert_eq!(
            sgr_codes(&styled),
            ["32", "0", "32", "0", "31", "0", "32", "0"]
        );
    }

    fn removing(name: &str, fixture: &Fixture) -> String {
        format!(
            "Removing {}\n",
            display::folder(&fixture.home.join("worktrees").join(name), &fixture.home)
        )
    }

    /// Two merged worktrees, `failing` and `other`, where `failing` moved on since the plan.
    fn two_removals_one_failing(on_terminal: bool) -> (Fixture, Summary, Script) {
        let fixture = Fixture::new();
        let failing = fixture.worktree("failing");
        fixture.worktree("other");
        let plan = fixture.plan();
        commit(&failing, "late.txt", "late");
        let mut script = Script::new([Reply::Yes]);
        script.on_terminal = on_terminal;

        let summary = run(&plan, &fixture.home, &mut script);

        (fixture, summary, script)
    }

    #[test]
    fn on_a_terminal_each_removal_shows_on_the_live_line_then_leaves_its_outcome_line() {
        let (fixture, summary, script) = two_removals_one_failing(true);

        let other_size = summary.freed;
        assert_eq!(
            script.events.events(),
            [
                r#"Removing worktrees ["app failing", "app other"]"#.to_owned(),
                "started 0".to_owned(),
                "finished 0".to_owned(),
                "  x failed   app  failing  new commit since balai looked\n".to_owned(),
                "started 1".to_owned(),
                "finished 1".to_owned(),
                format!("  + removed  app  other    {other_size}\n"),
            ]
        );
        assert_eq!(summary.removed, 1);
        assert_eq!(summary.failures.len(), 1, "{summary}");
        assert!(!fixture.home.join("worktrees/other").exists());
    }

    #[test]
    fn off_a_terminal_each_removal_names_its_folder_before_it_starts_and_only_failures_after() {
        let (fixture, summary, script) = two_removals_one_failing(false);

        assert_eq!(
            script.events.events(),
            [
                r#"Removing worktrees ["app failing", "app other"]"#.to_owned(),
                "started 0".to_owned(),
                removing("failing", &fixture),
                "finished 0".to_owned(),
                "  failed: new commit since balai looked\n".to_owned(),
                "started 1".to_owned(),
                removing("other", &fixture),
                "finished 1".to_owned(),
            ]
        );
        assert_eq!(summary.removed, 1);
        assert_eq!(summary.failures.len(), 1, "{summary}");
    }

    #[test]
    fn a_removed_worktree_whose_branch_was_kept_names_the_branch_and_why_under_its_line() {
        for on_terminal in [true, false] {
            let fixture = Fixture::new();
            fixture.worktree("feature");
            let plan = fixture.plan();
            let other = fixture.home.join("worktrees/other");
            git(
                &fixture.repo,
                &["worktree", "add", "-q", "--force", &text(&other), "feature"],
            );
            let mut script = Script::new([Reply::Yes]);
            script.on_terminal = on_terminal;

            let summary = run(&plan, &fixture.home, &mut script);

            let kept = format!(
                "kept the branch feature, checked out in {}",
                other.display()
            );
            let expected = if on_terminal {
                format!("  + removed  app  feature  {}\n    {kept}\n", summary.freed)
            } else {
                format!("{}  {kept}\n", removing("feature", &fixture))
            };
            assert_eq!(script.reported, expected, "on a terminal: {on_terminal}");
            assert!(fixture.has_branch("feature"));
            assert_eq!(summary.removed, 1);
            let failure = format!("{:#}", summary.failures[0].error);
            assert!(failure.contains("kept the branch feature"), "{failure}");
        }
    }

    #[test]
    fn a_failure_shows_only_its_first_line() {
        let failure = Outcome::Kept(anyhow::anyhow!("git failed: fatal: first\nhint: second"));
        let removals = Removals::new(vec![row("app", "feature", 1_200)]);

        let line = Styled::new(&removals.ended(0, &failure, true), Decision::PLAIN).to_string();
        let off = Styled::new(&removals.ended(0, &failure, false), Decision::PLAIN).to_string();

        assert_eq!(
            line,
            "  x failed   app  feature  git failed: fatal: first\n"
        );
        assert_eq!(off, "  failed: git failed: fatal: first\n");
    }

    #[test]
    fn control_characters_in_a_failure_s_first_line_are_escaped() {
        let removals = Removals::new(vec![row("app", "feature", 1_200)]);
        let error = || anyhow::anyhow!("can't find /w/a\u{1b}[2Jb\nhint: second");

        for (outcome, on_terminal, expected) in [
            (
                Outcome::Kept(error()),
                true,
                "  x failed   app  feature  can't find /w/a\\u{1b}[2Jb\n",
            ),
            (
                Outcome::Kept(error()),
                false,
                "  failed: can't find /w/a\\u{1b}[2Jb\n",
            ),
            (
                Outcome::RemovedWithBranchError(error()),
                false,
                "  can't find /w/a\\u{1b}[2Jb\n",
            ),
        ] {
            let ended = removals.ended(0, &outcome, on_terminal);

            assert_eq!(Styled::new(&ended, Decision::PLAIN).to_string(), expected);
        }
    }

    #[test]
    fn declining_reports_no_removal() {
        for on_terminal in [true, false] {
            let fixture = Fixture::new();
            fixture.worktree("feature");
            let plan = fixture.plan();
            let mut script = Script::new([Reply::No]);
            script.on_terminal = on_terminal;

            run(&plan, &fixture.home, &mut script);

            assert_eq!(script.events.events(), Vec::<String>::new());
        }
    }

    fn run(plan: &Plan, home: &Path, script: &mut Script) -> Summary {
        let mut summary = Summary::default();
        answer_then_run(plan, home, script, &mut summary);
        assert!(script.is_done(), "the script has replies left");
        summary
    }

    fn answer_then_run(plan: &Plan, home: &Path, script: &mut Script, summary: &mut Summary) {
        if super::ask(plan, script, summary).unwrap() {
            super::run(plan, home, script, summary);
        }
    }

    #[test]
    fn yes_removes_each_merged_worktree_and_its_branch() {
        let fixture = Fixture::new();
        let first = fixture.worktree("first");
        let second = fixture.worktree("second");
        let plan = fixture.plan();
        assert_eq!(plan.to_remove.len(), 2, "{plan}");

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!first.exists());
        assert!(!second.exists());
        assert!(!fixture.has_branch("first"));
        assert!(!fixture.has_branch("second"));
        assert_eq!(summary.removed, 2);
        let deleted: Vec<_> = summary
            .deleted_branches
            .iter()
            .map(|branch| (branch.repo.as_path(), branch.name.as_str()))
            .collect();
        assert_eq!(
            deleted,
            [
                (fixture.repo.as_path(), "first"),
                (fixture.repo.as_path(), "second")
            ]
        );
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(summary.freed.bytes > 0);
        assert!(report(&summary).contains("Freed"), "{summary}");
    }

    #[test]
    fn a_worktree_on_a_symbolic_branch_ref_deletes_that_ref_and_keeps_its_target() {
        let fixture = Fixture::new();
        git(&fixture.repo, &["branch", "target"]);
        git(
            &fixture.repo,
            &["symbolic-ref", "refs/heads/feature", "refs/heads/target"],
        );
        let worktree = fixture.home.join("worktrees/feature");
        git(
            &fixture.repo,
            &["worktree", "add", "-q", &text(&worktree), "feature"],
        );
        let plan = fixture.plan();
        assert_eq!(plan.to_remove.len(), 1, "{plan}");
        assert_eq!(
            plan.to_remove[0].identity.lossy_branch().as_deref(),
            Some("feature")
        );

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!worktree.exists());
        assert!(!fixture.has_branch("feature"));
        assert!(fixture.has_branch("target"));
        let deleted: Vec<_> = summary
            .deleted_branches
            .iter()
            .map(|branch| branch.name.as_str())
            .collect();
        assert_eq!(deleted, ["feature"], "{summary}");
        assert!(summary.failures.is_empty(), "{summary}");
    }

    #[test]
    fn asks_once_naming_the_worktrees_their_size_and_the_records_to_prune() {
        let fixture = Fixture::new();
        fixture.worktree("first");
        fixture.worktree("second");
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        let plan = fixture.plan();
        let mut answer = Script::new([Reply::No]);

        run(&plan, &fixture.home, &mut answer);

        assert_eq!(answer.questions.len(), 1);
        let question = &answer.questions[0];
        assert!(question.contains("2 merged worktrees"), "{question}");
        assert!(question.contains(" kB"), "{question}");
        assert!(
            question.ends_with(" and clean up git's records of deleted worktrees in 1 repository?"),
            "{question}"
        );
    }

    #[test]
    fn the_question_counts_the_repositories_whose_stale_records_git_prunes() {
        let record = |repo: &str, path: &str| StaleRecord {
            repo: PathBuf::from(repo),
            path: PathBuf::from(path),
        };
        let plan = Plan {
            records_to_prune: vec![
                record("/projects/app", "/worktrees/one"),
                record("/projects/lib", "/worktrees/two"),
                record("/projects/app", "/worktrees/three"),
            ],
            ..Plan::default()
        };

        let mut answer = Script::new([Reply::No]);

        run(&plan, Path::new("/Users/dev"), &mut answer);

        assert_eq!(
            answer.questions,
            ["Clean up git's records of deleted worktrees in 2 repositories?"]
        );
    }

    #[test]
    fn no_removes_nothing() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::No]));

        assert!(worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert!(fixture.records().contains(&text(&gone)));
        assert_eq!(summary.removed, 0);
        assert!(report(&summary).contains("Nothing removed"), "{summary}");
    }

    #[test]
    fn asks_nothing_when_there_is_nothing_to_do() {
        let fixture = Fixture::new();
        let plan = fixture.plan();
        let mut answer = Script::new([]);

        let summary = run(&plan, &fixture.home, &mut answer);

        assert!(answer.questions.is_empty());
        assert_eq!(report(&summary), "");
    }

    #[test]
    fn yes_prunes_records_whose_folders_are_gone() {
        let fixture = Fixture::new();
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!fixture.records().contains(&text(&gone)));
        assert_eq!(summary.pruned, 1);
        assert!(
            report(&summary).contains("\nCleaned up git's records of 1 deleted worktree.\n"),
            "{summary}"
        );
        assert!(
            report(&summary).starts_with(
                "\nNothing removed.\nCleaned up git's records of 1 deleted worktree.\n"
            ),
            "{summary}"
        );
    }

    #[test]
    fn a_failed_removal_is_reported_and_the_others_continue() {
        let fixture = Fixture::new();
        let failing = fixture.worktree("failing");
        let other = fixture.worktree("other");
        let plan = fixture.plan();
        fs::write(failing.join("notes.txt"), "new since the plan\n").unwrap();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(failing.exists());
        assert!(fixture.has_branch("failing"));
        assert!(!other.exists());
        assert_eq!(summary.removed, 1);
        assert_eq!(summary.failures.len(), 1, "{summary}");
        assert_eq!(summary.failures[0].step.path(), failing);
        assert!(report(&summary).contains("Failed"), "{summary}");
    }

    #[test]
    fn refuses_a_path_outside_home_at_removal_time() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let plan = fixture.plan();
        let elsewhere = tempfile::tempdir().unwrap();

        let summary = run(&plan, elsewhere.path(), &mut Script::new([Reply::Yes]));

        assert!(worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("outside your home folder"), "{failure}");
    }

    #[test]
    fn deletes_no_branch_for_a_detached_worktree() {
        let fixture = Fixture::new();
        let path = fixture.home.join("worktrees/detached");
        git(
            &fixture.repo,
            &["worktree", "add", "-q", "--detach", &text(&path)],
        );
        git(&fixture.repo, &["branch", "kept"]);
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert_eq!(summary.removed, 1, "{summary}");
        assert!(!path.exists());
        assert!(fixture.has_branch("main"));
        assert!(fixture.has_branch("kept"));
        assert!(summary.deleted_branches.is_empty(), "{summary}");
    }

    #[test]
    fn keeps_the_branch_the_plan_keeps_after_its_other_checkout_switched_away() {
        let fixture = Fixture::new();
        let merged = fixture.worktree("shared");
        let other = fixture.home.join("worktrees/other");
        git(
            &fixture.repo,
            &["worktree", "add", "-q", "--force", &text(&other), "shared"],
        );
        fs::write(other.join("notes.txt"), "work in progress\n").unwrap();
        let plan = fixture.plan();
        assert_eq!(plan.to_remove.len(), 1, "{plan}");
        assert_eq!(plan.reviews.len(), 1, "{plan}");
        git(&other, &["switch", "-q", "--detach"]);

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!merged.exists());
        assert!(fixture.has_branch("shared"));
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(summary.deleted_branches.is_empty(), "{summary}");
    }

    #[test]
    fn keeps_the_local_default_branch_that_proved_a_worktree_merged() {
        let fixture = Fixture::new();
        git(&fixture.repo, &["switch", "-q", "-c", "other"]);
        let path = fixture.home.join("worktrees/main");
        git(
            &fixture.repo,
            &["worktree", "add", "-q", &text(&path), "main"],
        );
        let plan = fixture.plan();
        assert_eq!(plan.to_remove.len(), 1, "{plan}");

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!path.exists());
        assert!(fixture.has_branch("main"));
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(summary.deleted_branches.is_empty(), "{summary}");
    }

    #[test]
    fn a_branch_checked_out_elsewhere_is_listed_under_failed_only() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let plan = fixture.plan();
        let other = fixture.home.join("worktrees/other");
        git(
            &fixture.repo,
            &["worktree", "add", "-q", "--force", &text(&other), "feature"],
        );

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed, 1, "{summary}");
        assert!(summary.deleted_branches.is_empty(), "{summary}");
        let shown = report(&summary);
        assert!(!shown.contains("Deleted"), "{shown}");
        assert!(
            shown.contains(&format!(
                "\nFailed\n  x app feature: removed the worktree: kept the branch feature, checked out in {}",
                other.display()
            )),
            "{shown}"
        );
    }

    #[test]
    fn keeps_the_default_branch_of_a_worktree_merged_by_a_pull_request_after_a_failed_fetch() {
        let fixture = Fixture::new();
        git(
            &fixture.repo,
            &["remote", "add", "origin", "git@github.com:acme/app.git"],
        );
        git(
            &fixture.repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        );
        fixture.break_origin_fetch();
        let trunk = fixture.worktree("trunk");
        let head = git(&trunk, &["rev-parse", "HEAD"]);
        let mut github = GitHub::default().with("trunk", State::Merged, head.trim());
        let plan = fixture.plan_with(&mut github);
        assert_eq!(plan.to_remove.len(), 1, "{plan}");

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!trunk.exists());
        assert!(fixture.has_branch("trunk"));
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(summary.deleted_branches.is_empty(), "{summary}");
        assert_eq!(plan.failures.len(), 1, "{plan}");
        let failure = format!("{:#}", plan.failures[0].error);
        assert!(
            failure.contains("can't fetch trunk from origin"),
            "{failure}"
        );
    }

    #[test]
    fn keeps_the_default_branch_of_a_worktree_merged_by_a_pull_request_after_a_fetch_timeout() {
        let fixture = Fixture::new();
        git(
            &fixture.repo,
            &["remote", "add", "origin", "git@github.com:acme/app.git"],
        );
        git(
            &fixture.repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        );
        fixture.hang_origin_fetch();
        let trunk = fixture.worktree("trunk");
        let head = git(&trunk, &["rev-parse", "HEAD"]);
        let mut github = GitHub::default().with("trunk", State::Merged, head.trim());
        let plan = fixture.plan_within(Duration::from_secs(1), &mut github);
        assert_eq!(plan.to_remove.len(), 1, "{plan}");

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!trunk.exists());
        assert!(fixture.has_branch("trunk"));
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(summary.deleted_branches.is_empty(), "{summary}");
        assert!(plan.failures.is_empty(), "{plan}");
        assert_eq!(
            plan.unanswered,
            [Unanswered {
                call: Call::Fetch,
                host: "github.com".to_owned(),
                deadline: Duration::from_secs(1),
                repositories: vec![fixture.repo.clone()],
            }]
        );
    }

    #[test]
    fn deletes_the_branch_config_with_the_branch() {
        let fixture = Fixture::new();
        fixture.worktree("feature");
        git(
            &fixture.repo,
            &["config", "branch.feature.remote", "origin"],
        );
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!fixture.has_branch("feature"));
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(!git(&fixture.repo, &["config", "--list"]).contains("branch.feature."));
    }

    #[test]
    fn deletes_a_branch_with_config_only_in_a_deeper_subsection() {
        let fixture = Fixture::new();
        fixture.worktree("feature");
        git(
            &fixture.repo,
            &["config", "branch.feature.followup.remote", "origin"],
        );
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!fixture.has_branch("feature"));
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(
            git(&fixture.repo, &["config", "--list"]).contains("branch.feature.followup.remote")
        );
    }

    #[test]
    fn does_not_remove_a_worktree_whose_branch_changed_since_the_plan() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let plan = fixture.plan();
        git(&worktree, &["switch", "-q", "-c", "other"]);

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("switched branch"), "{failure}");
    }

    #[test]
    fn yes_prunes_and_counts_a_record_that_went_stale_after_the_plan() {
        let fixture = Fixture::new();
        let planned = fixture.worktree("planned");
        fs::remove_dir_all(&planned).unwrap();
        let plan = fixture.plan();
        let later = fixture.worktree("later");
        fs::remove_dir_all(&later).unwrap();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        let records = fixture.records();
        assert!(!records.contains(&text(&planned)), "{records}");
        assert!(!records.contains(&text(&later)), "{records}");
        assert_eq!(summary.pruned, 2, "{summary}");
    }

    #[test]
    fn a_failed_prune_is_reported_and_the_other_repositories_are_pruned() {
        let fixture = Fixture::new();
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        let mut plan = fixture.plan();
        let missing = fixture.home.join("projects/missing");
        plan.records_to_prune.insert(
            0,
            StaleRecord {
                repo: missing.clone(),
                path: fixture.home.join("worktrees/elsewhere"),
            },
        );

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!fixture.records().contains(&text(&gone)));
        assert_eq!(summary.pruned, 1, "{summary}");
        assert_eq!(summary.failures.len(), 1, "{summary}");
        assert_eq!(summary.failures[0].step.path(), missing);
    }

    #[test]
    fn counts_zero_for_a_planned_record_whose_folder_came_back() {
        let fixture = Fixture::new();
        let back = fixture.worktree("back");
        let away = fixture.home.join("away");
        fs::rename(&back, &away).unwrap();
        let plan = fixture.plan();
        assert_eq!(plan.records_to_prune.len(), 1, "{plan}");
        fs::rename(&away, &back).unwrap();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(fixture.records().contains(&text(&back)));
        assert_eq!(summary.pruned, 0);
    }

    #[test]
    fn reports_git_refusing_a_worktree_whose_submodule_was_initialized_after_the_plan() {
        let fixture = Fixture::new();
        fixture.commit_submodule(SUBMODULE);
        let worktree = fixture.worktree("feature");
        let plan = fixture.plan();
        assert_eq!(plan.to_remove.len(), 1, "{plan}");
        init_submodules(&worktree);

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(worktree.join(SUBMODULE).join("library.txt").exists());
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("submodules"), "{failure}");
    }

    #[test]
    fn says_nothing_removed_when_every_removal_fails() {
        let fixture = Fixture::new();
        let failing = fixture.worktree("failing");
        let plan = fixture.plan();
        fs::write(failing.join("notes.txt"), "new since the plan\n").unwrap();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(
            report(&summary).starts_with("\nNothing removed.\n"),
            "{summary}"
        );
    }

    fn has_ref(repo: &Path, reference: &[u8]) -> bool {
        let status = git_command(repo, &["show-ref", "--verify", "--quiet"])
            .arg(OsStr::from_bytes(reference))
            .status()
            .unwrap();
        assert!(matches!(status.code(), Some(0 | 1)), "{status}");
        status.success()
    }

    fn config_names(repo: &Path) -> Vec<Vec<u8>> {
        git_command(repo, &["config", "--local", "--name-only", "--list", "-z"])
            .output()
            .unwrap()
            .stdout
            .split(|byte| *byte == 0)
            .map(<[u8]>::to_vec)
            .collect()
    }

    #[test]
    fn deletes_a_non_utf8_merged_branch_and_its_config_without_a_failure() {
        let Some((fixture, path)) = worktree_on_non_utf8_branch() else {
            return;
        };
        let added = git_command(&fixture.repo, &["config", "--local"])
            .arg(OsStr::from_bytes(b"branch.feature-\xff.remote"))
            .arg("origin")
            .status()
            .unwrap();
        assert!(added.success());
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!path.exists(), "{summary}");
        assert_eq!(summary.removed, 1, "{summary}");
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(!has_ref(&fixture.repo, NON_UTF8_REF));
        assert!(
            !config_names(&fixture.repo)
                .iter()
                .any(|name| name.starts_with(b"branch.feature-\xff.")),
            "the branch config survived"
        );
    }

    #[test]
    fn keeps_a_branch_whose_name_reads_like_the_deleted_non_utf8_branch() {
        let Some((fixture, path)) = worktree_on_non_utf8_branch() else {
            return;
        };
        git(&fixture.repo, &["branch", "feature-\u{fffd}"]);
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!path.exists(), "{summary}");
        assert!(fixture.has_branch("feature-\u{fffd}"), "{summary}");
        assert!(!has_ref(&fixture.repo, NON_UTF8_REF));
        assert!(summary.failures.is_empty(), "{summary}");
    }

    #[test]
    fn does_not_remove_a_worktree_whose_head_moved_since_the_plan() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let plan = fixture.plan();
        fs::write(worktree.join("work.txt"), "work\n").unwrap();
        git(&worktree, &["add", "."]);
        git(&worktree, &["commit", "-q", "-m", "work"]);

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(worktree.exists());
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("new commit since"), "{failure}");
    }

    fn planned(name: &str) -> Candidate {
        Candidate {
            identity: Identity {
                path: PathBuf::from("/Users/dev/worktrees").join(name),
                repo: PathBuf::from("/Users/dev/projects/app"),
                head: None,
                reference: None,
            },
            size: size(1_000),
        }
    }

    fn one_merged_and_reviews(reviews: &[&str]) -> Plan {
        Plan {
            to_remove: vec![planned("merged")],
            reviews: reviews
                .iter()
                .map(|name| Review {
                    candidate: planned(name),
                    reasons: Vec::new(),
                    pull_request: None,
                    unchecked_origin: None,
                    default_branch: None,
                    github_repository: None,
                })
                .collect(),
            ..Plan::default()
        }
    }

    fn removed() -> Outcome {
        Outcome::Removed {
            deleted_branch: None,
        }
    }

    fn kept_by(reason: &'static str) -> Outcome {
        Outcome::Kept(anyhow::anyhow!(reason))
    }

    /// The Kept line, and the name of each planned worktree the tally says it left in place.
    fn left(summary: &Summary, plan: &Plan) -> (String, Vec<String>) {
        let shown = report(summary);
        let line = shown.lines().find(|line| line.starts_with("Kept "));
        let in_place = plan
            .to_remove
            .iter()
            .chain(plan.reviews.iter().map(|review| &review.candidate))
            .map(|candidate| &candidate.identity.path)
            .filter(|path| summary.left_in_place(path))
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        (line.unwrap_or_default().to_owned(), in_place)
    }

    #[test]
    fn the_kept_line_counts_the_worktrees_left_in_place_after_each_event() {
        let plan = one_merged_and_reviews(&["unreadable", "kept", "deleted", "changed", "unasked"]);
        let [unreadable, _, deleted, changed, _] = &plan.reviews[..] else {
            unreachable!()
        };
        let mut summary = Summary::for_plan(&plan);
        assert_eq!(
            left(&summary, &plan),
            (
                "Kept 1 merged worktree and 5 undecided worktrees.".to_owned(),
                names(&[
                    "merged",
                    "unreadable",
                    "kept",
                    "deleted",
                    "changed",
                    "unasked"
                ])
            )
        );

        summary.question_asked();
        summary.review_unreadable(unreadable, anyhow::anyhow!("not a ref"));
        assert_eq!(
            left(&summary, &plan),
            (
                "Kept 1 merged worktree and 4 undecided worktrees.".to_owned(),
                names(&["merged", "kept", "deleted", "changed", "unasked"])
            )
        );

        summary.merged_removal_ended(&plan.to_remove[0], removed());
        assert_eq!(
            left(&summary, &plan),
            (
                "Kept 4 undecided worktrees.".to_owned(),
                names(&["kept", "deleted", "changed", "unasked"])
            )
        );

        summary.reviews_kept(1);
        assert_eq!(
            left(&summary, &plan),
            (
                "Kept 1 worktree you decided on and 3 undecided worktrees.".to_owned(),
                names(&["kept", "deleted", "changed", "unasked"])
            )
        );

        summary.review_deletion_ended(deleted, removed());
        assert_eq!(
            left(&summary, &plan),
            (
                "Kept 1 worktree you decided on and 2 undecided worktrees.".to_owned(),
                names(&["kept", "changed", "unasked"])
            )
        );

        summary.review_deletion_ended(changed, kept_by("switched branch"));
        assert_eq!(
            left(&summary, &plan),
            (
                "Kept 1 worktree you decided on and 1 undecided worktree.".to_owned(),
                names(&["kept", "unasked"])
            )
        );
        assert_eq!(
            (
                summary.kept_merged(),
                summary.kept_reviews(),
                summary.unreviewed()
            ),
            (0, 1, 1)
        );
        assert_eq!((summary.removed(), summary.removed_reviews()), (2, 1));
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    #[test]
    fn failures_keep_their_call_order_and_the_row_leaves_out_the_ones_from_asking() {
        let plan = one_merged_and_reviews(&["unreadable", "changed"]);
        let [unreadable, changed] = &plan.reviews[..] else {
            unreachable!()
        };
        let repository = Path::new("/Users/dev/projects/app");
        let mut summary = Summary::for_plan(&plan);

        summary.review_unreadable(unreadable, anyhow::anyhow!("not a ref"));
        summary.merged_removal_ended(&plan.to_remove[0], kept_by("switched branch"));
        summary.stale_records_pruned(repository, Err(anyhow::anyhow!("no such repository")));
        summary.review_deletion_ended(changed, kept_by("has new commits"));

        let failed: Vec<&Path> = summary
            .failures()
            .iter()
            .map(|failure| failure.step.path())
            .collect();
        assert_eq!(
            failed,
            [
                &unreadable.candidate.identity.path,
                &plan.to_remove[0].identity.path,
                repository,
                &changed.candidate.identity.path,
            ]
        );
        assert_eq!(
            summary.row(),
            End::Failed("Couldn't remove 3 worktrees".to_owned())
        );
    }

    #[test]
    fn a_merged_worktree_and_a_review_at_one_path_each_debit_only_their_own_count() {
        let mut plan = one_merged_and_reviews(&["merged"]);
        plan.reviews[0].candidate.identity.repo = PathBuf::from("/Users/dev/projects/api");
        let mut summary = Summary::for_plan(&plan);

        summary.merged_removal_ended(&plan.to_remove[0], removed());
        assert_eq!(
            (summary.kept_merged(), summary.unreviewed()),
            (0, 1),
            "{summary:?}"
        );

        summary.review_deletion_ended(&plan.reviews[0], kept_by("switched branch"));
        assert_eq!(
            (summary.kept_merged(), summary.unreviewed()),
            (0, 0),
            "{summary:?}"
        );
    }

    #[test]
    fn a_merged_removal_on_a_tally_that_lists_no_worktree_moves_no_kept_count() {
        let mut summary = Summary::default();

        summary.merged_removal_ended(&planned("merged"), removed());

        assert_eq!(
            (
                summary.kept_merged(),
                summary.kept_reviews(),
                summary.unreviewed()
            ),
            (0, 0, 0)
        );
        assert_eq!(summary.removed(), 1);
        assert_eq!(summary.freed(), size(1_000));
    }

    #[test]
    fn a_removed_worktree_whose_branch_was_kept_counts_as_removed_and_as_a_failure() {
        let plan = one_merged_and_reviews(&[]);
        let mut summary = Summary::for_plan(&plan);

        summary.merged_removal_ended(
            &plan.to_remove[0],
            Outcome::RemovedWithBranchError(anyhow::anyhow!("checked out elsewhere")),
        );

        assert_eq!(summary.removed(), 1);
        assert!(!summary.left_in_place(&plan.to_remove[0].identity.path));
        let failures: Vec<String> = summary
            .failures()
            .iter()
            .map(|failure| format!("{:#}", failure.error))
            .collect();
        assert_eq!(failures, ["removed the worktree: checked out elsewhere"]);
        assert_eq!(
            summary.row(),
            End::Failed("Removed 1 merged worktree · 1.0 kB · 1 failed".to_owned())
        );
    }
}
