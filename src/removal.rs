use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use anyhow::{Result, bail};

use crate::git;
use crate::plan::{Candidate, Failure, Plan};
use crate::prompt::{Interrupted, Launch, Prompt};
use crate::review;
use crate::safety;
use crate::size::Size;

#[derive(Debug, Default)]
pub struct Summary {
    pub asked: bool,
    pub interrupted: bool,
    pub removed: usize,
    pub freed: Size,
    pub pruned: usize,
    pub failures: Vec<Failure>,
}

pub fn run(
    plan: &Plan,
    home: &Path,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
) -> Result<Summary> {
    let mut summary = Summary::default();
    match remove_then_review(plan, home, prompt, launch, &mut summary) {
        Err(error) if error.is::<Interrupted>() => summary.interrupted = true,
        result => result?,
    }
    Ok(summary)
}

fn remove_then_review(
    plan: &Plan,
    home: &Path,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
    summary: &mut Summary,
) -> Result<()> {
    if let Some(question) = question(plan) {
        summary.asked = true;
        if prompt.confirm(&question)? {
            remove_landed(plan, home, summary);
            prune_records(plan, summary);
        }
    }
    review::ask_each(plan, home, prompt, launch, summary)
}

fn remove_landed(plan: &Plan, home: &Path, summary: &mut Summary) {
    for candidate in &plan.to_remove {
        if summary.record_removal(candidate, remove_worktree(candidate, home))
            && let Some(branch) = &candidate.branch
            && let Err(error) = delete_branch_at(&candidate.repo, branch, &candidate.head)
        {
            summary.failures.push(Failure {
                path: candidate.path.clone(),
                error: error.context(format!(
                    "removed the worktree, but kept the branch {branch}"
                )),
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
        match git::output(git::at(repo).args(["worktree", "prune"])) {
            Ok(_) => {
                summary.pruned += plan
                    .records_to_prune
                    .iter()
                    .filter(|record| record.repo == repo)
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
    safety::removable(&candidate.path, home)?;
    ensure_unchanged_since_plan(&candidate.path, candidate)?;
    git::output(
        git::at(&candidate.repo)
            .args(["worktree", "remove"])
            .arg(&candidate.path),
    )?;
    Ok(())
}

pub fn ensure_unchanged_since_plan(worktree: &Path, candidate: &Candidate) -> Result<()> {
    let head = git::output(git::at(worktree).args(["rev-parse", "HEAD"]))?;
    if head.trim_ascii_end() != candidate.head.as_bytes() {
        bail!("HEAD moved since the plan, so balai kept this worktree");
    }
    let checked_out = git::query(git::at(worktree).args(["symbolic-ref", "-q", "HEAD"]))?;
    let planned = candidate
        .branch
        .as_ref()
        .map(|branch| format!("refs/heads/{branch}"));
    if checked_out.as_deref().map(<[u8]>::trim_ascii_end) != planned.as_ref().map(String::as_bytes)
    {
        bail!("the checked-out branch changed since the plan, so balai kept this worktree");
    }
    Ok(())
}

fn delete_branch_at(repo: &Path, branch: &str, head: &str) -> Result<()> {
    let reference = format!("refs/heads/{branch}");
    let tip = git::query(git::at(repo).args(["rev-parse", "--verify", "--quiet", &reference]))?;
    if tip.as_deref().map(<[u8]>::trim_ascii_end) == Some(head.as_bytes()) {
        git::output(git::at(repo).args(["branch", "-D", branch]))?;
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
        if self.removed > 0 {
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
        if self.asked && self.removed == 0 && self.pruned == 0 {
            writeln!(f, "\nNothing removed.")?;
        }
        if !self.failures.is_empty() {
            writeln!(f, "\nFailed:")?;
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
    use std::fs;

    use crate::test_support::{Fixture, Launched, Reply, Script, git, text};

    fn run(plan: &Plan, home: &Path, script: &mut Script) -> Summary {
        let summary = super::run(plan, home, script, &mut Launched::default()).unwrap();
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
        assert!(question.contains("1 worktree record"), "{question}");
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
