use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::git;
use crate::plan::{Candidate, Failure, Plan};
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
    pub removed: usize,
    pub freed: Size,
    pub pruned: usize,
    pub failures: Vec<Failure>,
}

pub fn run(plan: &Plan, home: &Path, prompt: &mut dyn Prompt, summary: &mut Summary) -> Result<()> {
    let repositories_to_prune = plan.repositories_with_stale_records();
    if let Some(question) = question(plan, repositories_to_prune.len()) {
        summary.asked = true;
        if prompt.confirm(&question)? {
            summary.confirmed = true;
            remove_landed(plan, home, summary);
            prune_records(&repositories_to_prune, summary);
        }
    }
    Ok(())
}

fn remove_landed(plan: &Plan, home: &Path, summary: &mut Summary) {
    for candidate in &plan.to_remove {
        if summary.record_removal(candidate, remove_worktree(candidate, home))
            && candidate.delete_branch
            && let Some(reference) = &candidate.reference
            && let Err(error) = delete_branch_at(&candidate.repo, reference, &candidate.head)
        {
            summary.failures.push(Failure {
                path: candidate.path.clone(),
                error: error.context("removed the worktree"),
            });
        }
    }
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

fn question(plan: &Plan, repositories_to_prune: usize) -> Option<String> {
    let total: Size = plan.to_remove.iter().map(|candidate| candidate.size).sum();
    let remove = format!(
        "{} ({total})",
        count(plan.to_remove.len(), "landed worktree")
    );
    let prune = match repositories_to_prune {
        1 => "stale records in 1 repository".to_owned(),
        n => format!("stale records in {n} repositories"),
    };
    match (plan.to_remove.is_empty(), repositories_to_prune == 0) {
        (true, true) => None,
        (false, true) => Some(format!("Remove {remove}?")),
        (true, false) => Some(format!("Prune {prune}?")),
        (false, false) => Some(format!("Remove {remove} and prune {prune}?")),
    }
}

fn remove_worktree(candidate: &Candidate, home: &Path) -> Result<()> {
    let path = safety::removable(&candidate.path, home)?;
    ensure_unchanged_since_plan(&path, candidate)?;
    git::output(
        git::at(&candidate.repo)
            .args(["worktree", "remove"])
            .arg(&path),
    )?;
    Ok(())
}

pub fn ensure_unchanged_since_plan(worktree: &Path, candidate: &Candidate) -> Result<()> {
    let head = git::query(git::at(worktree).args(["rev-parse", "--verify", "--quiet", "HEAD"]))?;
    let same_head = match head {
        Some(head) => head.trim_ascii_end() == candidate.head.as_bytes(),
        None => candidate.is_unborn(),
    };
    if !same_head {
        bail!("HEAD moved since the plan, so balai kept this worktree");
    }
    let checked_out = git::query(git::at(worktree).args(["symbolic-ref", "-q", "HEAD"]))?;
    if checked_out.as_deref().map(<[u8]>::trim_ascii_end) != candidate.reference.as_deref() {
        bail!("the checked-out branch changed since the plan, so balai kept this worktree");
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

pub fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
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
                    path: candidate.path.clone(),
                    error,
                });
                false
            }
        }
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
            writeln!(f, "\nStopped. Everything not listed above is untouched.")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::plan::StaleRecord;
    use crate::test_support::{
        Fixture, Reply, SUBMODULE, Script, commit, git, git_command, init_submodules, sgr_codes,
        strip, text,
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
        let styled = summary.styled(Decision { colour: true }).to_string();

        assert_eq!(strip(&styled), summary.to_string());
    }

    #[test]
    fn summary_failed_heading_is_bold_red_and_nothing_else_is_styled() {
        let styled = finished_with_a_failure()
            .styled(Decision { colour: true })
            .to_string();

        assert!(
            styled.contains("\n\x1b[1m\x1b[31mFailed:\x1b[0m\n"),
            "{styled:?}"
        );
        assert_eq!(sgr_codes(&styled), ["1", "31", "0"]);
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

        assert_eq!(
            question(&plan, plan.repositories_with_stale_records().len()).as_deref(),
            Some("Prune stale records in 2 repositories?")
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
        assert!(!review.candidate.delete_branch);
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

    const NON_UTF8_REF: &[u8] = b"refs/heads/feature-\xff";

    /// Returns `None` when this git can't store a non-UTF-8 ref.
    fn worktree_on_non_utf8_branch() -> Option<(Fixture, PathBuf)> {
        let Some(fixture) = Fixture::reftable() else {
            eprintln!("skipped: a non-UTF-8 ref needs the reftable backend of git 2.46+");
            return None;
        };
        let path = fixture.home.join("worktrees/feature");
        let added = git_command(&fixture.repo, &["worktree", "add", "-q", "-b"])
            .arg(OsStr::from_bytes(b"feature-\xff"))
            .arg(&path)
            .status()
            .unwrap();
        assert!(added.success());
        Some((fixture, path))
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
