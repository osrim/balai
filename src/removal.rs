use std::fmt;
use std::path::Path;

use anyhow::Result;

use crate::display::count;
use crate::plan::{Candidate, Failure, Plan};
use crate::prompt::Prompt;
use crate::screen::Render;
use crate::size::Size;
use crate::style;
use crate::term::Decision;
use crate::worktree_removal::{self, Authorization, Outcome};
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
        let identity = &candidate.identity;
        let landed = Authorization::Landed {
            default_branch: plan
                .default_branches
                .get(&identity.repo)
                .map(String::as_str),
        };
        summary.record_removal(candidate, worktree_removal::remove(identity, landed, home));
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

    use crate::plan::{StaleRecord, Step, Unanswered};
    use crate::test_support::{
        Fixture, GitHub, NON_UTF8_REF, Reply, SUBMODULE, Script, git, git_command, init_submodules,
        sgr_codes, strip, styled, text, worktree_on_non_utf8_branch,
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
