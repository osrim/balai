use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::display::{self, count, join_and, plural};
use crate::git;
use crate::identity::Identity;
use crate::landed;
use crate::plan::{Candidate, Failed, Failure, Plan, Step};
use crate::prompt::Prompt;
use crate::safety;
use crate::screen::Render;
use crate::size::Size;
use crate::style;
use crate::term::Decision;
use crate::worktrees;

#[derive(Debug, Default)]
pub struct Summary {
    pub asked: bool,
    pub confirmed: bool,
    pub interrupted: bool,
    /// Worktrees removed, landed ones and reviews.
    pub removed: usize,
    pub removed_reviews: usize,
    pub kept_reviews: usize,
    pub deleted_branches: Vec<String>,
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
            remove_landed(plan, home, summary);
            prune_records(&repositories_to_prune, summary);
        }
    }
    Ok(())
}

fn remove_landed(plan: &Plan, home: &Path, summary: &mut Summary) {
    for candidate in &plan.to_remove {
        let identity = &candidate.identity;
        let default_branch = plan.default_branches.get(&identity.repo);
        if summary.record_removal(candidate, remove_worktree(identity, home))
            && let Some(branch) = identity.display_branch()
            && !landed::is_default_branch(&branch, default_branch.map(String::as_str))
            && let (Some(reference), Some(head)) = (&identity.reference, &identity.head)
        {
            match delete_branch_at(&identity.repo, reference, head) {
                Ok(()) => summary.deleted_branches.push(branch.into_owned()),
                Err(error) => summary.failures.push(Failure {
                    step: Step::Worktree(identity.clone()),
                    error: error.context("removed the worktree"),
                }),
            }
        }
    }
}

fn prune_records(repositories: &[&Path], summary: &mut Summary) {
    for repo in repositories {
        match worktrees::prune_records(repo) {
            Ok(pruned) => summary.pruned += pruned,
            Err(error) => summary.failures.push(Failure {
                step: Step::Repository(repo.to_path_buf()),
                error,
            }),
        }
    }
}

fn remove_worktree(identity: &Identity, home: &Path) -> Result<()> {
    let path = safety::removable(&identity.path, home)?;
    ensure_unchanged_since_plan(&path, identity)?;
    git::output(
        git::at(&identity.repo)
            .args(["worktree", "remove"])
            .arg(&path),
    )?;
    Ok(())
}

pub fn ensure_unchanged_since_plan(worktree: &Path, identity: &Identity) -> Result<()> {
    let head = git::query(git::at(worktree).args(["rev-parse", "--verify", "--quiet", "HEAD"]))?;
    if head.as_deref().map(<[u8]>::trim_ascii_end) != identity.head.as_deref().map(str::as_bytes) {
        bail!("HEAD moved since the plan, so it was kept");
    }
    let checked_out = git::query(git::at(worktree).args(["symbolic-ref", "-q", "HEAD"]))?;
    if checked_out.as_deref().map(<[u8]>::trim_ascii_end) != identity.reference.as_deref() {
        bail!("the checked-out branch changed since the plan, so it was kept");
    }
    Ok(())
}

fn delete_branch_at(repo: &Path, reference: &[u8], head: &str) -> Result<()> {
    let branch = reference
        .strip_prefix(b"refs/heads/")
        .context("kept a branch that isn't under refs/heads")?;
    let name = String::from_utf8_lossy(branch);
    let checked_out_in = git::output(
        git::at(repo)
            .args(["for-each-ref", "--format=%(worktreepath)"])
            .arg(OsStr::from_bytes(reference)),
    )?;
    let checked_out_in = checked_out_in.trim_ascii();
    if !checked_out_in.is_empty() {
        bail!(
            "kept the branch {name}, checked out in {}",
            String::from_utf8_lossy(checked_out_in)
        );
    }
    if let Some(admin_dir) = paused_operation_using(repo, reference, branch)
        .with_context(|| format!("kept the branch {name}"))?
    {
        bail!(
            "kept the branch {name}, used by a rebase or bisect in {}",
            admin_dir.display()
        );
    }
    git::output(
        git::at(repo)
            .args(["update-ref", "--no-deref", "-d"])
            .arg(OsStr::from_bytes(reference))
            .arg(head),
    )
    .with_context(|| format!("kept the branch {name}"))?;
    remove_branch_config(repo, branch)
        .with_context(|| format!("deleted the branch {name}, but kept its config"))
}

/// Mirrors the rebase and bisect checks behind `git branch -D` refusing a branch in use.
fn paused_operation_using(repo: &Path, reference: &[u8], branch: &[u8]) -> Result<Option<PathBuf>> {
    for admin_dir in admin_dirs(repo)? {
        if pauses_on(&admin_dir, reference, branch)? {
            return Ok(Some(admin_dir));
        }
    }
    Ok(None)
}

fn admin_dirs(repo: &Path) -> Result<Vec<PathBuf>> {
    let common_dir = worktrees::common_dir(repo)?;
    let mut admin_dirs = vec![common_dir.clone()];
    match fs::read_dir(common_dir.join("worktrees")) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    admin_dirs.push(entry.path());
                }
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(admin_dirs)
}

fn pauses_on(admin_dir: &Path, reference: &[u8], branch: &[u8]) -> Result<bool> {
    Ok(
        first_line(&admin_dir.join("rebase-merge/head-name"))?.as_deref() == Some(reference)
            || first_line(&admin_dir.join("rebase-apply/head-name"))?.as_deref() == Some(reference)
            || first_line(&admin_dir.join("BISECT_START"))?.as_deref() == Some(branch)
            || read_if_present(&admin_dir.join("rebase-merge/update-refs"))?.is_some_and(|refs| {
                refs.split(|byte| *byte == b'\n')
                    .any(|line| line == reference)
            }),
    )
}

fn first_line(path: &Path) -> Result<Option<Vec<u8>>> {
    Ok(read_if_present(path)?.map(|contents| {
        contents
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default()
            .to_vec()
    }))
}

fn read_if_present(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("can't read {}", path.display())),
    }
}

fn remove_branch_config(repo: &Path, branch: &[u8]) -> Result<()> {
    let names =
        git::output(git::at(repo).args(["config", "--local", "--name-only", "--list", "-z"]))?;
    let section = [b"branch.", branch].concat();
    if names.split(|byte| *byte == 0).any(|name| {
        name.rsplitn(2, |byte| *byte == b'.')
            .nth(1)
            .is_some_and(|name_section| name_section == section)
    }) {
        git::output(
            git::at(repo)
                .args(["config", "--local", "--remove-section"])
                .arg(OsStr::from_bytes(&section)),
        )?;
    }
    Ok(())
}

impl Summary {
    pub fn record_removal(&mut self, candidate: &Candidate, removal: Result<()>) -> bool {
        match removal {
            Ok(()) => {
                self.removed += 1;
                self.freed = self.freed + candidate.size;
                true
            }
            Err(error) => {
                self.failures.push(Failure {
                    step: Step::Worktree(candidate.identity.clone()),
                    error,
                });
                false
            }
        }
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
}

impl Render for Report<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let summary = self.summary;
        if let Some(removed) = summary.removed_clauses() {
            let heading = decision.style(style::HEADING);
            let freed = summary.freed;
            writeln!(f, "\n{heading}Removed {removed}. Freed: {freed}{heading:#}")?;
        } else if summary.asked {
            writeln!(f, "\nNothing removed.")?;
        }
        if !summary.deleted_branches.is_empty() {
            let deleted = format!(
                "Deleted {}: {}",
                plural(summary.deleted_branches.len(), "branch", "branches"),
                summary.deleted_branches.join(", ")
            );
            for line in display::wrap_hanging(&deleted, self.width, 2) {
                writeln!(f, "{line}")?;
            }
        }
        if summary.pruned > 0 {
            writeln!(f, "Pruned {}.", count(summary.pruned, "stale record"))?;
        }
        if summary.kept_reviews > 0 {
            writeln!(f, "Kept {}.", count(summary.kept_reviews, "review"))?;
        }
        if !summary.failures.is_empty() {
            writeln!(f)?;
            let failed = Failed {
                failures: &summary.failures,
                repositories: self.repositories,
                home: self.home,
            };
            failed.render(f, decision)?;
            if summary.interrupted {
                writeln!(f)?;
            }
        }
        if summary.interrupted {
            writeln!(f, "Stopped.")?;
        }
        Ok(())
    }
}

impl Summary {
    /// What was removed, by kind; `None` when nothing was and the landed question wasn't confirmed.
    fn removed_clauses(&self) -> Option<String> {
        let landed = self.removed - self.removed_reviews;
        let mut clauses = Vec::new();
        if self.confirmed || landed > 0 {
            clauses.push(count(landed, "landed worktree"));
        }
        if self.removed_reviews > 0 {
            clauses.push(count(self.removed_reviews, "review"));
        }
        (!clauses.is_empty()).then(|| join_and(&clauses))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::plan::StaleRecord;
    use crate::screen::Styled;
    use crate::test_support::{
        Fixture, NON_UTF8_REF, Reply, STYLED, SUBMODULE, Script, UNICODE_PLAIN, assert_snapshot,
        commit, git, git_command, init_submodules, report, sgr_codes, strip, text,
        worktree_on_non_utf8_branch,
    };

    const QUESTION: &str = "? What should balai do with this worktree?";

    fn size(bytes: u64) -> Size {
        Size {
            bytes,
            is_lower_bound: false,
        }
    }

    fn branches(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    fn render(summary: &Summary, decision: Decision) -> String {
        let report = Report {
            summary,
            repositories: &[],
            home: Path::new("/Users/dev"),
            width: 80,
        };
        Styled::new(&report, decision).to_string()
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

    /// Screen 18: four landed worktrees and a review removed, four reviews kept.
    fn screen_18() -> Summary {
        Summary {
            asked: true,
            confirmed: true,
            removed: 5,
            removed_reviews: 1,
            kept_reviews: 4,
            deleted_branches: branches(&[
                "feat/deliver-mvp-milestone-issues",
                "feat/alerts-v2",
                "chore/bump-terraform-1.9",
                "fix/login-redirect",
            ]),
            freed: size(84_900_000),
            ..Summary::default()
        }
    }

    /// Screen 19: one of four landed worktrees kept because its HEAD moved.
    fn screen_19() -> Summary {
        Summary {
            asked: true,
            confirmed: true,
            removed: 3,
            kept_reviews: 5,
            deleted_branches: branches(&[
                "feat/deliver-mvp-milestone-issues",
                "feat/alerts-v2",
                "fix/login-redirect",
            ]),
            freed: size(44_600_000),
            failures: vec![Failure {
                step: Step::Worktree(Identity {
                    path: PathBuf::from("/Users/dev/worktrees/infra/t3-77ab02c4-9e1d3f6a2b8c4e01"),
                    repo: PathBuf::from("/Users/dev/projects/infra"),
                    head: None,
                    reference: Some(b"refs/heads/chore/bump-terraform-1.9".to_vec()),
                }),
                error: anyhow::anyhow!("HEAD moved since the plan, so it was kept"),
            }],
            ..Summary::default()
        }
    }

    #[test]
    fn renders_screen_18_the_removals_by_kind_the_deleted_branches_and_the_kept_reviews() {
        assert_screen("summary-18", "Keep it", &screen_18());
    }

    #[test]
    fn renders_the_summary_part_of_screen_19_with_the_kept_worktree_under_failed() {
        assert_screen("summary-19-failed", "Keep it", &screen_19());
    }

    #[test]
    fn renders_screen_21_the_summary_so_far_then_stopped() {
        let summary = Summary {
            interrupted: true,
            removed: 4,
            removed_reviews: 0,
            kept_reviews: 1,
            deleted_branches: branches(&[
                "feat/deliver-mvp-milestone-issues",
                "feat/alerts-v2",
                "chore/bump-terraform-1.9",
                "fix/login-redirect",
            ]),
            freed: size(44_900_000),
            ..screen_18()
        };

        let unicode = assert_screen("summary-21-stopped", "stopped", &summary);

        assert!(
            unicode.ends_with("\nKept 1 review.\nStopped.\n"),
            "{unicode}"
        );
    }

    #[test]
    fn the_result_line_is_bold_the_failed_heading_bold_red_and_the_mark_red() {
        let styled = render(&screen_19(), STYLED);

        assert!(
            styled.starts_with("\n\x1b[1mRemoved 3 landed worktrees. Freed: 44.6 MB\x1b[0m\n"),
            "{styled:?}"
        );
        assert!(
            styled.contains("\n\x1b[1m\x1b[31mFailed\x1b[0m\n  \x1b[31m✗\x1b[0m infra "),
            "{styled:?}"
        );
        assert_eq!(sgr_codes(&styled), ["1", "0", "1", "31", "0", "31", "0"]);
    }

    #[test]
    fn a_confirmed_run_that_removes_nothing_still_says_it_freed_0_b() {
        let summary = Summary {
            asked: true,
            confirmed: true,
            ..Summary::default()
        };

        assert_eq!(
            render(&summary, Decision::PLAIN),
            "\nRemoved 0 landed worktrees. Freed: 0 B\n"
        );
    }

    #[test]
    fn counts_one_of_each_in_the_singular() {
        let summary = Summary {
            asked: true,
            confirmed: true,
            removed: 2,
            removed_reviews: 1,
            kept_reviews: 1,
            deleted_branches: branches(&["feature"]),
            freed: size(2_000),
            pruned: 1,
            ..Summary::default()
        };

        assert_eq!(
            render(&summary, Decision::PLAIN),
            "\nRemoved 1 landed worktree and 1 review. Freed: 2.0 kB\nDeleted 1 branch: feature\n\
Pruned 1 stale record.\nKept 1 review.\n"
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
            "\nRemoved 2 reviews. Freed: 2.0 kB\n"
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
            "\nNothing removed.\nKept 2 reviews.\n"
        );
    }

    #[test]
    fn stopped_follows_the_failed_section_after_a_blank_line() {
        let summary = Summary {
            interrupted: true,
            ..screen_19()
        };

        let shown = render(&summary, Decision::PLAIN);

        assert!(
            shown.ends_with("\n    ~/worktrees/infra/t3-77ab02c4-9e1d3f6a2b8c4e01\n\nStopped.\n"),
            "{shown}"
        );
    }

    #[test]
    fn deleted_branches_wrap_at_the_width_with_two_space_continuation_lines() {
        let summary = Summary {
            deleted_branches: (1..=6)
                .map(|n| format!("feature/branch-number-{n}"))
                .collect(),
            removed: 6,
            ..Summary::default()
        };
        let report = Report {
            summary: &summary,
            repositories: &[],
            home: Path::new("/Users/dev"),
            width: 60,
        };

        let shown = Styled::new(&report, Decision::PLAIN).to_string();

        let lines: Vec<&str> = shown.lines().skip(2).collect();
        assert_eq!(
            lines,
            [
                "Deleted 6 branches: feature/branch-number-1,",
                "  feature/branch-number-2, feature/branch-number-3,",
                "  feature/branch-number-4, feature/branch-number-5,",
                "  feature/branch-number-6",
            ]
        );
    }

    fn run(plan: &Plan, home: &Path, script: &mut Script) -> Summary {
        let mut summary = Summary::default();
        super::run(plan, home, script, &mut summary).unwrap();
        assert!(script.is_done(), "the script has replies left");
        summary
    }

    fn pause_rebase(worktree: &Path, args: &[&str]) {
        let stopped = git_command(
            worktree,
            &[&["rebase", "-q", "--exec", "false"], args].concat(),
        )
        .output()
        .unwrap();
        assert!(!stopped.status.success(), "the rebase did not pause");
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
        assert_eq!(summary.deleted_branches, ["first", "second"]);
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(summary.freed.bytes > 0);
        assert!(report(&summary).contains("Freed"), "{summary}");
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
            report(&summary).contains("\nPruned 1 stale record.\n"),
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
        assert!(summary.deleted_branches.is_empty(), "{summary}");
    }

    #[test]
    fn a_branch_kept_for_a_paused_bisect_is_listed_under_failed_only() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let plan = fixture.plan();
        fs::write(fixture.repo.join(".git/BISECT_START"), "feature\n").unwrap();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed, 1, "{summary}");
        assert!(summary.deleted_branches.is_empty(), "{summary}");
        let shown = report(&summary);
        assert!(!shown.contains("Deleted"), "{shown}");
        assert!(
            shown.contains(
                "\nFailed\n  x app feature: removed the worktree: kept the branch feature, used by \
a rebase or bisect in "
            ),
            "{shown}"
        );
    }

    #[test]
    fn keeps_the_resolved_default_branch_when_its_fetch_failed() {
        let fixture = Fixture::new();
        let missing = fixture.home.join("missing");
        git(&fixture.repo, &["remote", "add", "origin", &text(&missing)]);
        git(
            &fixture.repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        );
        let trunk = fixture.worktree("trunk");
        let mut plan = fixture.plan();
        assert_eq!(plan.failures.len(), 1, "{plan}");
        assert_eq!(plan.reviews.len(), 1, "{plan}");
        let review = plan.reviews.remove(0);
        assert_eq!(review.reasons, ["fetch failed"]);
        assert_eq!(review.default_branch, None);
        assert!(plan.default_branches.contains_key(&fixture.repo), "{plan}");
        // Unit tests have no gh stub, so this stands in for the merged pull request that lands it.
        plan.to_remove.push(review.candidate);

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(!trunk.exists());
        assert!(fixture.has_branch("trunk"));
        assert!(summary.failures.is_empty(), "{summary}");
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
    fn keeps_and_reports_a_branch_whose_tip_moved() {
        let fixture = Fixture::new();
        git(&fixture.repo, &["branch", "feature"]);
        let planned = git(&fixture.repo, &["rev-parse", "feature"]);
        git(
            &fixture.repo,
            &["commit", "-q", "--allow-empty", "-m", "later"],
        );
        git(&fixture.repo, &["branch", "-f", "feature", "main"]);

        let result = delete_branch_at(&fixture.repo, b"refs/heads/feature", planned.trim());

        assert!(result.is_err());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_branch_checked_out_in_another_worktree() {
        let fixture = Fixture::new();
        fixture.worktree("feature");
        let head = git(&fixture.repo, &["rev-parse", "feature"]);

        let result = delete_branch_at(&fixture.repo, b"refs/heads/feature", head.trim());

        assert!(result.is_err());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_non_utf8_branch_checked_out_in_another_worktree() {
        let Some((fixture, path)) = worktree_on_non_utf8_branch() else {
            return;
        };
        let head = git(&path, &["rev-parse", "HEAD"]);

        let result = delete_branch_at(&fixture.repo, NON_UTF8_REF, head.trim());

        assert!(result.is_err());
        assert!(has_ref(&fixture.repo, NON_UTF8_REF));
    }

    #[test]
    fn deletes_a_symbolic_ref_without_deleting_its_target() {
        let fixture = Fixture::new();
        git(
            &fixture.repo,
            &["symbolic-ref", "refs/heads/feature", "refs/heads/main"],
        );
        let head = git(&fixture.repo, &["rev-parse", "main"]);

        delete_branch_at(&fixture.repo, b"refs/heads/feature", head.trim()).unwrap();

        assert!(fixture.has_branch("main"));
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
    fn keeps_a_branch_that_a_paused_rebase_uses() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "second", "second");
        let head = git(&fixture.repo, &["rev-parse", "feature"]);
        pause_rebase(&worktree, &["HEAD~1"]);

        let result = delete_branch_at(&fixture.repo, b"refs/heads/feature", head.trim());

        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("rebase or bisect"), "{error}");
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_branch_that_a_paused_rebase_will_update() {
        let fixture = Fixture::new();
        let top = fixture.worktree("top");
        commit(&top, "second", "second");
        git(&fixture.repo, &["branch", "feature", "top"]);
        commit(&top, "third", "third");
        let head = git(&fixture.repo, &["rev-parse", "feature"]);
        pause_rebase(&top, &["--update-refs", "main"]);

        let result = delete_branch_at(&fixture.repo, b"refs/heads/feature", head.trim());

        assert!(result.is_err());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_branch_that_a_bisect_started_from() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "second", "second");
        commit(&worktree, "third", "third");
        let head = git(&fixture.repo, &["rev-parse", "feature"]);
        git(&worktree, &["bisect", "start", "HEAD", "HEAD~2"]);

        let result = delete_branch_at(&fixture.repo, b"refs/heads/feature", head.trim());

        assert!(result.is_err());
        assert!(fixture.has_branch("feature"));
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
        fixture.commit_submodule();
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

        assert!(report(&summary).contains("Freed: 0 B"), "{summary}");
    }

    #[test]
    fn shows_zero_freed_on_a_prune_only_run() {
        let fixture = Fixture::new();
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Script::new([Reply::Yes]));

        assert!(report(&summary).contains("Freed: 0 B"), "{summary}");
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
