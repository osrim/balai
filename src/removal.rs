use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::git;
use crate::plan::{Candidate, Failure, Plan};
use crate::safety;
use crate::size::Size;
use crate::worktrees;

pub trait Confirm {
    fn confirm(&mut self, question: &str) -> Result<bool>;
}

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Confirmation {
    #[default]
    NotAsked,
    Declined,
    Confirmed,
}

#[derive(Debug, Default)]
pub struct Summary {
    pub confirmation: Confirmation,
    pub removed: usize,
    pub freed: Size,
    pub pruned: usize,
    pub failures: Vec<Failure>,
}

pub fn run(plan: &Plan, home: &Path, confirm: &mut dyn Confirm) -> Result<Summary> {
    let Some(question) = question(plan) else {
        return Ok(Summary::default());
    };
    if !confirm.confirm(&question)? {
        return Ok(Summary {
            confirmation: Confirmation::Declined,
            ..Summary::default()
        });
    }
    let mut summary = Summary {
        confirmation: Confirmation::Confirmed,
        ..Summary::default()
    };
    remove_landed(plan, home, &mut summary);
    prune_records(plan, &mut summary);
    Ok(summary)
}

fn remove_landed(plan: &Plan, home: &Path, summary: &mut Summary) {
    for candidate in &plan.to_remove {
        if let Err(error) = remove_worktree(candidate, home) {
            summary.failures.push(Failure {
                path: candidate.path.clone(),
                error,
            });
            continue;
        }
        summary.removed += 1;
        summary.freed = summary.freed + candidate.size;
        if candidate.delete_branch
            && let Some(branch) = &candidate.branch
            && let Err(error) = delete_branch_at(&candidate.repo, branch, &candidate.head)
        {
            summary.failures.push(Failure {
                path: candidate.path.clone(),
                error: error.context("removed the worktree"),
            });
        }
    }
}

fn prune_records(plan: &Plan, summary: &mut Summary) {
    let repos: BTreeSet<&Path> = plan
        .records_to_prune
        .iter()
        .map(|record| record.repo.as_path())
        .collect();
    for repo in repos {
        let remaining = git::output(git::at(repo).args(["worktree", "prune"]))
            .and_then(|_| worktrees::recorded_paths(repo));
        match remaining {
            Ok(remaining) => {
                summary.pruned += plan
                    .records_to_prune
                    .iter()
                    .filter(|record| record.repo == repo && !remaining.contains(&record.path))
                    .count();
            }
            Err(error) => summary.failures.push(Failure {
                path: repo.to_owned(),
                error,
            }),
        }
    }
}

fn question(plan: &Plan) -> Option<String> {
    let total: Size = plan.to_remove.iter().map(|candidate| candidate.size).sum();
    let remove = format!(
        "{} ({total})",
        count(plan.to_remove.len(), "landed worktree")
    );
    let prune = count(plan.records_to_prune.len(), "worktree record");
    match (plan.to_remove.is_empty(), plan.records_to_prune.is_empty()) {
        (true, true) => None,
        (false, true) => Some(format!("Remove {remove}?")),
        (true, false) => Some(format!("Prune {prune}?")),
        (false, false) => Some(format!("Remove {remove} and prune {prune}?")),
    }
}

fn remove_worktree(candidate: &Candidate, home: &Path) -> Result<()> {
    let path = safety::removable(&candidate.path, home)?;
    let head = git::output(git::at(&path).args(["rev-parse", "HEAD"]))?;
    if head.trim_ascii_end() != candidate.head.as_bytes() {
        bail!("HEAD moved since the plan, so balai kept this worktree");
    }
    let checked_out = git::query(git::at(&path).args(["symbolic-ref", "-q", "HEAD"]))?;
    let planned = candidate
        .branch
        .as_ref()
        .map(|branch| format!("refs/heads/{branch}"));
    if checked_out.as_deref().map(<[u8]>::trim_ascii_end) != planned.as_ref().map(String::as_bytes)
    {
        bail!("the checked-out branch changed since the plan, so balai kept this worktree");
    }
    git::output(
        git::at(&candidate.repo)
            .args(["worktree", "remove"])
            .arg(&path),
    )?;
    Ok(())
}

fn delete_branch_at(repo: &Path, branch: &str, head: &str) -> Result<()> {
    let reference = format!("refs/heads/{branch}");
    let checked_out_in =
        git::output(git::at(repo).args(["for-each-ref", "--format=%(worktreepath)", &reference]))?;
    let checked_out_in = checked_out_in.trim_ascii();
    if !checked_out_in.is_empty() {
        bail!(
            "kept the branch {branch}, checked out in {}",
            String::from_utf8_lossy(checked_out_in)
        );
    }
    if let Some(admin_dir) =
        paused_operation_using(repo, branch).with_context(|| format!("kept the branch {branch}"))?
    {
        bail!(
            "kept the branch {branch}, used by a rebase or bisect in {}",
            admin_dir.display()
        );
    }
    git::output(git::at(repo).args(["update-ref", "--no-deref", "-d", &reference, head]))
        .with_context(|| format!("kept the branch {branch}"))?;
    remove_branch_config(repo, branch)
        .with_context(|| format!("deleted the branch {branch}, but kept its config"))
}

/// Mirrors the rebase and bisect checks behind `git branch -D` refusing a branch in use.
fn paused_operation_using(repo: &Path, branch: &str) -> Result<Option<PathBuf>> {
    for admin_dir in admin_dirs(repo)? {
        if pauses_on(&admin_dir, branch)? {
            return Ok(Some(admin_dir));
        }
    }
    Ok(None)
}

fn admin_dirs(repo: &Path) -> Result<Vec<PathBuf>> {
    let common_dir = worktrees::path_from_line(&git::output(git::at(repo).args([
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
    ]))?);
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

fn pauses_on(admin_dir: &Path, branch: &str) -> Result<bool> {
    let reference = format!("refs/heads/{branch}");
    let reference = reference.as_bytes();
    Ok(
        first_line(&admin_dir.join("rebase-merge/head-name"))?.as_deref() == Some(reference)
            || first_line(&admin_dir.join("rebase-apply/head-name"))?.as_deref() == Some(reference)
            || first_line(&admin_dir.join("BISECT_START"))?.as_deref() == Some(branch.as_bytes())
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

fn remove_branch_config(repo: &Path, branch: &str) -> Result<()> {
    let names =
        git::output(git::at(repo).args(["config", "--local", "--name-only", "--list", "-z"]))?;
    let section = format!("branch.{branch}");
    if names.split(|byte| *byte == 0).any(|name| {
        name.rsplitn(2, |byte| *byte == b'.')
            .nth(1)
            .is_some_and(|name_section| name_section == section.as_bytes())
    }) {
        git::output(git::at(repo).args(["config", "--local", "--remove-section", &section]))?;
    }
    Ok(())
}

fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.confirmation {
            Confirmation::NotAsked => return Ok(()),
            Confirmation::Declined => return writeln!(f, "\nNothing removed."),
            Confirmation::Confirmed => writeln!(
                f,
                "\nRemoved {}. Freed: {}",
                count(self.removed, "worktree"),
                self.freed
            )?,
        }
        if self.pruned > 0 {
            writeln!(f, "Pruned {}.", count(self.pruned, "worktree record"))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::{Duration, SystemTime};

    use crate::worktrees;

    struct Answer {
        yes: bool,
        asked: Vec<String>,
    }

    impl Answer {
        fn yes() -> Self {
            Self {
                yes: true,
                asked: Vec::new(),
            }
        }

        fn no() -> Self {
            Self {
                yes: false,
                asked: Vec::new(),
            }
        }
    }

    impl Confirm for Answer {
        fn confirm(&mut self, question: &str) -> Result<bool> {
            self.asked.push(question.to_owned());
            Ok(self.yes)
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        repo: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().canonicalize().unwrap().join("home");
            let repo = home.join("projects/app");
            fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            fs::write(repo.join("README.md"), "hello\n").unwrap();
            git(&repo, &["add", "."]);
            git(&repo, &["commit", "-q", "-m", "first"]);
            Self {
                _dir: dir,
                home,
                repo,
            }
        }

        fn worktree(&self, name: &str) -> PathBuf {
            self.worktree_at(&self.home.join("worktrees").join(name), name)
        }

        fn worktree_at(&self, path: &Path, branch: &str) -> PathBuf {
            git(
                &self.repo,
                &["worktree", "add", "-q", "-b", branch, &text(path)],
            );
            path.to_owned()
        }

        fn plan(&self) -> Plan {
            worktrees::plan(
                &[self.home.join("projects")],
                Duration::ZERO,
                SystemTime::now() + Duration::from_secs(60),
                &self.home,
            )
        }

        fn has_branch(&self, name: &str) -> bool {
            Command::new("git")
                .arg("-C")
                .arg(&self.repo)
                .args([
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{name}"),
                ])
                .status()
                .unwrap()
                .success()
        }

        fn records(&self) -> String {
            git(&self.repo, &["worktree", "list", "--porcelain"])
        }
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = git_command(dir, args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn git_command(dir: &Path, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com");
        command
    }

    fn commit(dir: &Path, message: &str) {
        git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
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

    fn text(path: &Path) -> String {
        path.display().to_string()
    }

    #[test]
    fn yes_removes_each_landed_worktree_and_its_branch() {
        let fixture = Fixture::new();
        let first = fixture.worktree("first");
        let second = fixture.worktree("second");
        let plan = fixture.plan();
        assert_eq!(plan.to_remove.len(), 2, "{plan}");

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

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
        let mut answer = Answer::no();

        run(&plan, &fixture.home, &mut answer).unwrap();

        assert_eq!(answer.asked.len(), 1);
        let question = &answer.asked[0];
        assert!(question.contains("2 landed worktrees"), "{question}");
        assert!(question.contains(" kB"), "{question}");
        assert!(question.contains("1 worktree record"), "{question}");
    }

    #[test]
    fn no_removes_nothing() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Answer::no()).unwrap();

        assert!(worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert!(fixture.records().contains(&text(&gone)));
        assert_eq!(summary.confirmation, Confirmation::Declined);
        assert_eq!(summary.removed, 0);
        assert!(summary.to_string().contains("Nothing removed"), "{summary}");
    }

    #[test]
    fn asks_nothing_when_there_is_nothing_to_do() {
        let fixture = Fixture::new();
        let plan = fixture.plan();
        let mut answer = Answer::yes();

        let summary = run(&plan, &fixture.home, &mut answer).unwrap();

        assert!(answer.asked.is_empty());
        assert_eq!(summary.to_string(), "");
    }

    #[test]
    fn yes_prunes_records_whose_folders_are_gone() {
        let fixture = Fixture::new();
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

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

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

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

        let summary = run(&plan, elsewhere.path(), &mut Answer::yes()).unwrap();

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

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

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

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

        assert!(!path.exists());
        assert!(fixture.has_branch("main"));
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

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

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

        let result = delete_branch_at(&fixture.repo, "feature", planned.trim());

        assert!(result.is_err());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_branch_checked_out_in_another_worktree() {
        let fixture = Fixture::new();
        fixture.worktree("feature");
        let head = git(&fixture.repo, &["rev-parse", "feature"]);

        let result = delete_branch_at(&fixture.repo, "feature", head.trim());

        assert!(result.is_err());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn deletes_a_symbolic_ref_without_deleting_its_target() {
        let fixture = Fixture::new();
        git(
            &fixture.repo,
            &["symbolic-ref", "refs/heads/feature", "refs/heads/main"],
        );
        let head = git(&fixture.repo, &["rev-parse", "main"]);

        delete_branch_at(&fixture.repo, "feature", head.trim()).unwrap();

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

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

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
        commit(&worktree, "second");
        let head = git(&fixture.repo, &["rev-parse", "feature"]);
        pause_rebase(&worktree, &["HEAD~1"]);

        let result = delete_branch_at(&fixture.repo, "feature", head.trim());

        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("rebase or bisect"), "{error}");
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_branch_that_a_paused_rebase_will_update() {
        let fixture = Fixture::new();
        let top = fixture.worktree("top");
        commit(&top, "second");
        git(&fixture.repo, &["branch", "feature", "top"]);
        commit(&top, "third");
        let head = git(&fixture.repo, &["rev-parse", "feature"]);
        pause_rebase(&top, &["--update-refs", "main"]);

        let result = delete_branch_at(&fixture.repo, "feature", head.trim());

        assert!(result.is_err());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_branch_that_a_bisect_started_from() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "second");
        commit(&worktree, "third");
        let head = git(&fixture.repo, &["rev-parse", "feature"]);
        git(&worktree, &["bisect", "start", "HEAD", "HEAD~2"]);

        let result = delete_branch_at(&fixture.repo, "feature", head.trim());

        assert!(result.is_err());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn does_not_remove_a_worktree_whose_branch_changed_since_the_plan() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let plan = fixture.plan();
        git(&worktree, &["switch", "-q", "-c", "other"]);

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

        assert!(worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("branch changed"), "{failure}");
    }

    #[test]
    fn counts_only_the_records_git_pruned() {
        let fixture = Fixture::new();
        let back = fixture.worktree("back");
        let away = fixture.home.join("away");
        fs::rename(&back, &away).unwrap();
        let plan = fixture.plan();
        assert_eq!(plan.records_to_prune.len(), 1, "{plan}");
        fs::rename(&away, &back).unwrap();

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

        assert!(fixture.records().contains(&text(&back)));
        assert_eq!(summary.pruned, 0);
    }

    #[test]
    fn shows_zero_freed_when_every_removal_fails() {
        let fixture = Fixture::new();
        let failing = fixture.worktree("failing");
        let plan = fixture.plan();
        fs::write(failing.join("notes.txt"), "new since the plan\n").unwrap();

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

        assert!(summary.to_string().contains("Freed: 0 B"), "{summary}");
    }

    #[test]
    fn shows_zero_freed_on_a_prune_only_run() {
        let fixture = Fixture::new();
        let gone = fixture.worktree("gone");
        fs::remove_dir_all(&gone).unwrap();
        let plan = fixture.plan();

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

        assert!(summary.to_string().contains("Freed: 0 B"), "{summary}");
    }

    #[test]
    fn does_not_remove_a_worktree_whose_head_moved_since_the_plan() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let plan = fixture.plan();
        fs::write(worktree.join("work.txt"), "work\n").unwrap();
        git(&worktree, &["add", "."]);
        git(&worktree, &["commit", "-q", "-m", "work"]);

        let summary = run(&plan, &fixture.home, &mut Answer::yes()).unwrap();

        assert!(worktree.exists());
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("HEAD moved"), "{failure}");
    }
}
