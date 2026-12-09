use std::fmt;
use std::path::Path;

use anyhow::Result;

use crate::display::{self, count};
use crate::plan::{Candidate, Failure, Plan};
use crate::progress::Phase;
use crate::prompt::Prompt;
use crate::screen::Render;
use crate::size::Size;
use crate::style;
use crate::term::Decision;
use crate::worktree_removal::{self, Authorization, ChangedSincePlan, Outcome};
use crate::worktrees;

#[derive(Debug, Default)]
pub struct Summary {
    pub asked: bool,
    pub confirmed: bool,
    pub interrupted: bool,
    pub removed: usize,
    pub freed: Size,
    pub pruned: usize,
    pub failures: Vec<Failure>,
}

pub fn run(plan: &Plan, home: &Path, prompt: &mut dyn Prompt, summary: &mut Summary) -> Result<()> {
    let repositories_to_prune = plan.repositories_with_stale_records();
    if let Some(heading) = plan.remove_heading() {
        summary.asked = true;
        if prompt.confirm(&format!("{heading}?"))? {
            summary.confirmed = true;
            remove_landed(plan, home, prompt, summary);
            prune_records(&repositories_to_prune, summary);
        }
    }
    Ok(())
}

/// Removes each landed worktree in plan order, reporting each one as it starts and ends.
fn remove_landed(plan: &Plan, home: &Path, prompt: &mut dyn Prompt, summary: &mut Summary) {
    if plan.to_remove.is_empty() {
        return;
    }
    let removals = Removals::planned(plan, home);
    let on_terminal = prompt.records_to_terminal();
    prompt.start_progress(Phase::Removal {
        items: removals.items(),
    });
    for (index, candidate) in plan.to_remove.iter().enumerate() {
        let identity = &candidate.identity;
        prompt.progress().started(index);
        if !on_terminal {
            prompt.report(&format!(
                "Removing {}\n",
                display::folder(&identity.path, home)
            ));
        }
        let landed = Authorization::Landed {
            keeps_branch: plan.kept_branch(candidate).is_some(),
        };
        let outcome = worktree_removal::remove(identity, landed, home);
        prompt.progress().finished(index);
        if on_terminal || !matches!(outcome, Outcome::Removed) {
            prompt.report(&removals.ended(index, &outcome, on_terminal));
        }
        summary.record_removal(candidate, outcome);
    }
}

/// The landed removals as the record of the run names them, in columns (SPEC section 7).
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
                repository: display::escaped(&display::repository(
                    &identity.repo,
                    &repositories,
                    home,
                )),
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
            (Outcome::Removed | Outcome::RemovedWithBranchError(_), true) => writeln!(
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
            (Outcome::Removed | Outcome::RemovedWithBranchError(_), false) => {}
        }
        if let Outcome::RemovedWithBranchError(error) = self.outcome {
            let indent = if self.on_terminal { "    " } else { "  " };
            writeln!(f, "{indent}{}", first_line(error))?;
        }
        Ok(())
    }
}

/// Why a removal stopped: a checkout that changed since the plan says only what changed, since
/// the line already says the worktree stayed.
fn reason(error: &anyhow::Error) -> String {
    match error.downcast_ref::<ChangedSincePlan>() {
        Some(changed) => changed.reason().to_owned(),
        None => first_line(error),
    }
}

/// The summary's Failed section holds the whole text.
fn first_line(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    text.lines().next().unwrap_or_default().to_owned()
}

fn prune_records(repositories: &[&Path], summary: &mut Summary) {
    for repo in repositories {
        match worktrees::prune_records(repo) {
            Ok(pruned) => summary.pruned += pruned,
            Err(error) => summary.failures.push(Failure {
                path: repo.to_path_buf(),
                error,
            }),
        }
    }
}

impl Summary {
    /// Counts a removed worktree and lists each kept worktree or branch under Failed.
    /// Returns whether the worktree is gone.
    pub fn record_removal(&mut self, candidate: &Candidate, outcome: Outcome) -> bool {
        let (removed, failure) = match outcome {
            Outcome::Removed => (true, None),
            Outcome::RemovedWithBranchError(error) => {
                (true, Some(error.context("removed the worktree")))
            }
            Outcome::Kept(error) => (false, Some(error)),
        };
        if removed {
            self.removed += 1;
            self.freed = self.freed + candidate.size;
        }
        if let Some(error) = failure {
            self.failures.push(Failure {
                path: candidate.identity.path.clone(),
                error,
            });
        }
        removed
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.render(f, Decision::PLAIN)
    }
}

impl Render for Summary {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        if self.confirmed || self.removed > 0 {
            writeln!(
                f,
                "\nRemoved {}. Freed: {}",
                count(self.removed, "worktree"),
                self.freed
            )?;
        }
        if self.pruned > 0 {
            writeln!(f, "Pruned {}.", count(self.pruned, "worktree record"))?;
        }
        if self.asked && !self.confirmed && self.removed == 0 {
            writeln!(f, "\nNothing removed.")?;
        }
        if !self.failures.is_empty() {
            let failed = decision.style(style::FAIL_HEADING);
            writeln!(f, "\n{failed}Failed:{failed:#}")?;
            for failure in &self.failures {
                writeln!(f, "  {}: {:#}", failure.path.display(), failure.error)?;
            }
        }
        if self.interrupted {
            writeln!(f, "\nStopped.")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    use crate::gh::State;
    use std::time::{Duration, Instant};

    use crate::identity::Change;
    use crate::plan::{StaleRecord, Step, Unanswered};
    use crate::screen::Styled;
    use crate::test_support::{
        Fixture, GitHub, NON_UTF8_REF, Reply, STYLED, SUBMODULE, Script, assert_snapshot, commit,
        git, git_command, init_submodules, sgr_codes, strip, styled, text,
        worktree_on_non_utf8_branch,
    };

    fn finished_with_a_failure() -> Summary {
        Summary {
            asked: true,
            confirmed: true,
            interrupted: true,
            removed: 2,
            freed: Size {
                bytes: 12_300_000,
                is_lower_bound: false,
            },
            pruned: 1,
            failures: vec![Failure {
                path: PathBuf::from("/Users/dev/worktrees/app/moved"),
                error: anyhow::anyhow!("HEAD moved since the plan"),
            }],
        }
    }

    #[test]
    fn summary_styles_never_change_a_word() {
        let summary = finished_with_a_failure();
        let styled = styled(&summary);

        assert_eq!(strip(&styled), summary.to_string());
    }

    #[test]
    fn summary_failed_heading_is_bold_red_and_nothing_else_is_styled() {
        let styled = styled(&finished_with_a_failure());

        assert!(
            styled.contains("\n\x1b[1m\x1b[31mFailed:\x1b[0m\n"),
            "{styled:?}"
        );
        assert_eq!(sgr_codes(&styled), ["1", "31", "0"]);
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
        let outcomes = vec![Outcome::Removed, Outcome::Removed, moved, Outcome::Removed];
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

    /// Two landed worktrees, `failing` and `other`, where `failing` moved on since the plan.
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
                "  x failed   app  failing  HEAD moved since the plan\n".to_owned(),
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
                "  failed: HEAD moved since the plan\n".to_owned(),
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
            fs::write(fixture.repo.join(".git/BISECT_START"), "feature\n").unwrap();
            let mut script = Script::new([Reply::Yes]);
            script.on_terminal = on_terminal;

            let summary = run(&plan, &fixture.home, &mut script);

            let kept = format!(
                "kept the branch feature, used by a rebase or bisect in {}",
                fixture.repo.join(".git").display()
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
        super::run(plan, home, script, &mut summary).unwrap();
        assert!(script.is_done(), "the script has replies left");
        summary
    }

    #[test]
    fn yes_removes_each_landed_worktree_and_its_branch() {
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
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(summary.freed.bytes > 0);
        assert!(summary.to_string().contains("Freed"), "{summary}");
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
        assert!(question.contains("2 landed worktrees"), "{question}");
        assert!(question.contains(" kB"), "{question}");
        assert!(
            question.ends_with(" and prune stale records in 1 repository?"),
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

        assert_eq!(answer.questions, ["Prune stale records in 2 repositories?"]);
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
        assert!(!summary.confirmed);
        assert_eq!(summary.removed, 0);
        assert!(summary.to_string().contains("Nothing removed"), "{summary}");
    }

    #[test]
    fn asks_nothing_when_there_is_nothing_to_do() {
        let fixture = Fixture::new();
        let plan = fixture.plan();
        let mut answer = Script::new([]);

        let summary = run(&plan, &fixture.home, &mut answer);

        assert!(answer.questions.is_empty());
        assert_eq!(summary.to_string(), "");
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
        assert_eq!(summary.failures[0].path, failing);
        assert!(summary.to_string().contains("Failed"), "{summary}");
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
    }

    #[test]
    fn keeps_the_branch_the_plan_keeps_after_its_other_checkout_switched_away() {
        let fixture = Fixture::new();
        let landed = fixture.worktree("shared");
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

        assert!(!landed.exists());
        assert!(fixture.has_branch("shared"));
        assert!(summary.failures.is_empty(), "{summary}");
    }

    #[test]
    fn keeps_the_local_default_branch_that_proved_a_worktree_landed() {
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
    }

    #[test]
    fn keeps_the_default_branch_of_a_worktree_a_merged_pull_request_landed_after_a_failed_fetch() {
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
        assert!(plan.default_branches.contains_key(&fixture.repo), "{plan}");

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!trunk.exists());
        assert!(fixture.has_branch("trunk"));
        assert!(summary.failures.is_empty(), "{summary}");
        assert_eq!(plan.failures.len(), 1, "{plan}");
        let failure = format!("{:#}", plan.failures[0].error);
        assert!(
            failure.contains("can't fetch trunk from origin"),
            "{failure}"
        );
    }

    #[test]
    fn keeps_the_default_branch_of_a_worktree_a_merged_pull_request_landed_after_a_fetch_timeout() {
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
        let started = Instant::now();
        let plan = fixture.plan_within(Duration::from_secs(1), &mut github);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(plan.to_remove.len(), 1, "{plan}");

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!trunk.exists());
        assert!(fixture.has_branch("trunk"));
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(plan.failures.is_empty(), "{plan}");
        assert_eq!(
            plan.unanswered,
            [Unanswered {
                step: Step::Fetch,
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
        assert!(failure.contains("branch changed"), "{failure}");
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
    fn yes_counts_only_the_record_folders_that_git_pruned() {
        let fixture = Fixture::new();
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        fs::write(fixture.repo.join(".git/worktrees/stray"), "").unwrap();
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!fixture.records().contains(&text(&gone)));
        assert_eq!(summary.pruned, 1, "{summary}");
    }

    #[test]
    fn yes_counts_a_symlinked_record_folder_that_git_pruned() {
        let fixture = Fixture::new();
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        let linked = fixture.worktree("linked");
        let record = fixture.repo.join(".git/worktrees/linked");
        let moved = fixture.home.join("linked-record");
        fs::rename(&record, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &record).unwrap();
        fs::remove_dir_all(&linked).unwrap();
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        let records = fixture.records();
        assert!(!records.contains(&text(&gone)), "{records}");
        assert!(!records.contains(&text(&linked)), "{records}");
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
        assert_eq!(summary.failures[0].path, missing);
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
    fn shows_zero_freed_when_every_removal_fails() {
        let fixture = Fixture::new();
        let failing = fixture.worktree("failing");
        let plan = fixture.plan();
        fs::write(failing.join("notes.txt"), "new since the plan\n").unwrap();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(summary.to_string().contains("Freed: 0 B"), "{summary}");
    }

    #[test]
    fn shows_zero_freed_on_a_prune_only_run() {
        let fixture = Fixture::new();
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(summary.to_string().contains("Freed: 0 B"), "{summary}");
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
    fn deletes_a_non_utf8_landed_branch_and_its_config_without_a_failure() {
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
        assert!(failure.contains("HEAD moved"), "{failure}");
    }
}
