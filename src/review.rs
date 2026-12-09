use std::ffi::{OsStr, OsString};
use std::fmt::Write;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

use crate::git;
use crate::plan::{Candidate, Failure, Plan, Review};
use crate::prompt::{Choice, Launch, Prompt};
use crate::removal::{self, Summary, count};
use crate::safety;

const QUESTION: &str = "What should balai do with this worktree?";

pub fn ask_each(
    plan: &Plan,
    home: &Path,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
    summary: &mut Summary,
) -> Result<()> {
    for review in &plan.reviews {
        summary.asked = true;
        match details(review) {
            Ok(details) => prompt.show(&details),
            Err(error) => {
                summary.failures.push(Failure {
                    path: review.candidate.identity.path.clone(),
                    error,
                });
                continue;
            }
        }
        ask(review, home, prompt, launch, summary)?;
    }
    Ok(())
}

fn ask(
    review: &Review,
    home: &Path,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
    summary: &mut Summary,
) -> Result<()> {
    let choices = choices(review);
    loop {
        match prompt.choose(QUESTION, &choices)? {
            Choice::Keep => return Ok(()),
            Choice::Delete => {
                let candidate = &review.candidate;
                summary.record_removal(candidate, remove_with_changes(candidate, home));
                return Ok(());
            }
            choice => {
                if let Some(command) = opener(review, choice)
                    && let Err(error) = launch.launch(command)
                {
                    prompt.show(&format!("{error:#}\n"));
                }
            }
        }
    }
}

fn choices(review: &Review) -> Vec<Choice> {
    [
        Choice::Delete,
        Choice::Keep,
        Choice::OpenPullRequest,
        Choice::OpenBranch,
        Choice::OpenFolder,
    ]
    .into_iter()
    .filter(|choice| {
        matches!(choice, Choice::Delete | Choice::Keep) || opener(review, *choice).is_some()
    })
    .collect()
}

fn opener(review: &Review, choice: Choice) -> Option<Command> {
    match choice {
        Choice::OpenPullRequest => review
            .pull_request
            .as_ref()
            .map(|pull_request| open(pull_request.url.as_ref())),
        Choice::OpenBranch => {
            let (None, Some(repository), Some(Ok(branch))) = (
                &review.pull_request,
                &review.github_repository,
                review.candidate.identity.branch_utf8(),
            ) else {
                return None;
            };
            let mut command = Command::new("gh");
            command.args(["browse", "--repo", repository, "--branch", branch]);
            Some(command)
        }
        Choice::OpenFolder => Some(open(review.candidate.identity.path.as_ref())),
        Choice::Delete | Choice::Keep => None,
    }
}

fn open(target: &OsStr) -> Command {
    let mut command = Command::new("open");
    command.arg(target);
    command
}

fn remove_with_changes(candidate: &Candidate, home: &Path) -> Result<()> {
    let identity = &candidate.identity;
    let path = safety::removable(&identity.path, home)?;
    removal::ensure_unchanged_since_plan(&path, identity)?;
    git::output(
        git::at(&identity.repo)
            .args(["worktree", "remove", "--force"])
            .arg(&path),
    )?;
    Ok(())
}

fn details(review: &Review) -> Result<String> {
    let identity = &review.candidate.identity;
    let worktree = &identity.path;
    let mut text = format!("\n{}\n", worktree.display());
    writeln!(
        text,
        "  Branch: {}",
        identity
            .display_branch()
            .unwrap_or("none (detached HEAD)".into())
    )?;
    writeln!(text, "  Reason: {}", review.reasons.join(", "))?;
    let unborn = identity.head.is_none();
    if unborn {
        writeln!(text, "  Last commit: no commits")?;
    } else {
        writeln!(text, "  Last commit: {}", last_commit(worktree)?)?;
        if let Some(default_branch) = &review.default_branch {
            let ahead = commits(worktree, &[&format!("{default_branch}..HEAD")])?;
            writeln!(
                text,
                "  Ahead of the default branch: {}",
                count(ahead, "commit")
            )?;
        }
    }
    if let Some(pull_request) = &review.pull_request {
        writeln!(
            text,
            "  Pull request: {}, {}",
            pull_request.state, pull_request.url
        )?;
    }
    if !unborn && let Some(warning) = only_here_warning(worktree, identity.branch_bytes())? {
        writeln!(text, "  Warning: {warning}")?;
    }
    Ok(text)
}

fn last_commit(worktree: &Path) -> Result<String> {
    let output = git::output(git::at(worktree).args(["log", "-1", "--format=%cs%x00%s"]))?;
    let output = String::from_utf8_lossy(output.trim_ascii_end());
    let (date, subject) = output
        .split_once('\0')
        .context("unexpected output from git log")?;
    Ok(format!("{subject} ({date})"))
}

fn only_here_warning(worktree: &Path, branch: Option<&[u8]>) -> Result<Option<String>> {
    let exclude = branch.map(|branch| OsString::from_vec([b"--exclude=", branch].concat()));
    let mut range: Vec<&OsStr> = ["HEAD", "--not", "--remotes"].map(OsStr::new).to_vec();
    range.extend(exclude.as_deref());
    range.push(OsStr::new("--branches"));
    let n = commits(worktree, &range)?;
    Ok(match (n, branch) {
        (0, _) => None,
        (1, Some(_)) => Some("1 commit exists only in this worktree's branch".to_owned()),
        (n, Some(_)) => Some(format!("{n} commits exist only in this worktree's branch")),
        (1, None) => Some("1 commit is in no branch".to_owned()),
        (n, None) => Some(format!("{n} commits are in no branch")),
    })
}

fn commits<S: AsRef<OsStr>>(worktree: &Path, range: &[S]) -> Result<usize> {
    let output = git::output(git::at(worktree).args(["rev-list", "--count"]).args(range))?;
    String::from_utf8_lossy(output.trim_ascii_end())
        .parse()
        .context("unexpected output from git rev-list")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use crate::gh::{PullRequest, State};
    use crate::test_support::{
        Fixture, Launched, Reply, Script, commit, git, init_submodules, text,
    };

    const PULL_REQUEST_URL: &str = "https://github.com/acme/app/pull/7";

    fn feature_with_two_commits(fixture: &Fixture) -> std::path::PathBuf {
        let worktree = fixture.worktree("feature");
        commit(&worktree, "one.txt", "first change");
        commit(&worktree, "two.txt", "second change");
        worktree
    }

    fn open_pull_request() -> Option<PullRequest> {
        Some(PullRequest {
            state: State::Open,
            head: String::new(),
            url: PULL_REQUEST_URL.to_owned(),
        })
    }

    fn run(fixture: &Fixture, plan: &Plan, script: &mut Script) -> (Summary, Launched) {
        let mut launched = Launched::default();
        let summary =
            crate::remove_then_review(plan, &fixture.home, script, &mut launched).unwrap();
        assert!(script.is_done(), "the script has replies left");
        (summary, launched)
    }

    #[test]
    fn shows_the_path_branch_reason_last_commit_and_commits_ahead() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let date = git(&worktree, &["log", "-1", "--format=%cs"]);
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(shown.contains(&text(&worktree)), "{shown}");
        assert!(shown.contains("Branch: feature"), "{shown}");
        assert!(
            shown.contains("Reason: not in the default branch"),
            "{shown}"
        );
        assert!(
            shown.contains(&format!("Last commit: second change ({})", date.trim())),
            "{shown}"
        );
        assert!(
            shown.contains("Ahead of the default branch: 2 commits"),
            "{shown}"
        );
        assert!(!shown.contains("Pull request"), "{shown}");
    }

    #[test]
    fn shows_the_pull_request_state_and_url() {
        let fixture = Fixture::new();
        feature_with_two_commits(&fixture);
        let mut plan = fixture.plan();
        plan.reviews[0].pull_request = open_pull_request();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run(&fixture, &plan, &mut script);

        let expected = format!("Pull request: open, {PULL_REQUEST_URL}");
        assert!(script.shown.contains(&expected), "{}", script.shown);
    }

    #[test]
    fn warns_about_commits_that_exist_only_in_this_branch() {
        let fixture = Fixture::new();
        feature_with_two_commits(&fixture);
        let lone = fixture.worktree("lone");
        commit(&lone, "lone.txt", "lone change");
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep), Reply::Pick(Choice::Keep)]);

        run(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(
            shown.contains("Warning: 2 commits exist only in this worktree's branch"),
            "{shown}"
        );
        assert!(
            shown.contains("Warning: 1 commit exists only in this worktree's branch"),
            "{shown}"
        );
    }

    #[test]
    fn does_not_count_commits_that_another_branch_or_a_remote_has() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        git(&fixture.repo, &["branch", "copy", "feature"]);
        let pushed = fixture.worktree("pushed");
        commit(&pushed, "pushed.txt", "pushed change");
        git(
            &fixture.repo,
            &["update-ref", "refs/remotes/origin/pushed", "pushed"],
        );
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep), Reply::Pick(Choice::Keep)]);

        run(&fixture, &plan, &mut script);

        assert!(!script.shown.contains("Warning"), "{}", script.shown);
        assert!(worktree.exists());
    }

    #[test]
    fn warns_about_commits_only_in_a_branch_whose_name_is_not_utf8() {
        let fixture = Fixture::new();
        let Some(worktree) = fixture.worktree_on_non_utf8_branch() else {
            return;
        };
        commit(&worktree, "work.txt", "work");
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(
            shown.contains("Warning: 1 commit exists only in this worktree's branch"),
            "{shown}"
        );
    }

    #[test]
    fn warns_about_commits_in_no_branch_for_a_detached_worktree() {
        let fixture = Fixture::new();
        let path = fixture.home.join("worktrees/detached");
        git(
            &fixture.repo,
            &["worktree", "add", "-q", "--detach", &text(&path)],
        );
        commit(&path, "loose.txt", "loose change");
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(shown.contains("Branch: none (detached HEAD)"), "{shown}");
        assert!(
            shown.contains("Warning: 1 commit is in no branch"),
            "{shown}"
        );
    }

    fn unborn_worktree(fixture: &Fixture) -> std::path::PathBuf {
        let worktree = fixture.worktree("starter");
        git(&worktree, &["switch", "-q", "--orphan", "empty"]);
        worktree
    }

    #[test]
    fn asks_about_an_unborn_worktree_and_keep_leaves_it() {
        let fixture = Fixture::new();
        let worktree = unborn_worktree(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        let (summary, _) = run(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert_eq!(script.questions, [QUESTION], "{summary}");
        assert_eq!(
            script.offered[0],
            [Choice::Delete, Choice::Keep, Choice::OpenFolder]
        );
        assert!(shown.contains("Branch: empty"), "{shown}");
        assert!(shown.contains("Reason: no commits\n"), "{shown}");
        assert!(shown.contains("Last commit: no commits"), "{shown}");
        assert!(!shown.contains("Ahead of"), "{shown}");
        assert!(!shown.contains("Warning"), "{shown}");
        assert!(summary.failures.is_empty(), "{summary}");
        assert!(worktree.exists());
    }

    #[test]
    fn delete_removes_an_unborn_worktree_with_changes() {
        let fixture = Fixture::new();
        let worktree = unborn_worktree(&fixture);
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete)]);

        let (summary, _) = run(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(shown.contains("Reason: no commits, has changes"), "{shown}");
        assert!(shown.contains("Last commit: no commits"), "{shown}");
        assert!(summary.failures.is_empty(), "{summary}");
        assert_eq!(summary.removed, 1, "{summary}");
        assert!(!worktree.exists());
        assert!(fixture.has_branch("starter"));
    }

    #[test]
    fn delete_keeps_an_unborn_worktree_that_got_its_first_commit_while_asked() {
        let fixture = Fixture::new();
        let worktree = unborn_worktree(&fixture);
        let plan = fixture.plan();
        let mut script =
            Script::new([Reply::Pick(Choice::OpenFolder), Reply::Pick(Choice::Delete)]);
        let mut first_commit = OnLaunch(|| commit(&worktree, "first.txt", "first commit"));

        let summary =
            crate::remove_then_review(&plan, &fixture.home, &mut script, &mut first_commit)
                .unwrap();

        assert!(worktree.exists());
        assert!(fixture.has_branch("empty"));
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("HEAD moved"), "{failure}");
    }

    #[test]
    fn delete_keeps_an_unborn_worktree_switched_to_another_unborn_branch() {
        let fixture = Fixture::new();
        let worktree = unborn_worktree(&fixture);
        let plan = fixture.plan();
        git(&worktree, &["switch", "-q", "--orphan", "other"]);
        let mut script = Script::new([Reply::Pick(Choice::Delete)]);

        let (summary, _) = run(&fixture, &plan, &mut script);

        assert!(worktree.exists());
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("branch changed"), "{failure}");
    }

    #[test]
    fn keep_leaves_the_worktree_and_reports_nothing_removed() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        let (summary, launched) = run(&fixture, &plan, &mut script);

        assert!(worktree.exists());
        assert_eq!(summary.removed, 0);
        assert!(launched.commands.is_empty());
        assert!(summary.to_string().contains("Nothing removed"), "{summary}");
    }

    #[test]
    fn delete_removes_a_worktree_with_changes_and_keeps_its_branch() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete)]);

        let (summary, _) = run(&fixture, &plan, &mut script);

        assert!(!worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed, 1, "{summary}");
        assert!(summary.freed.bytes > 0);
        assert!(summary.failures.is_empty(), "{summary}");
    }

    #[test]
    fn delete_removes_a_landed_worktree_with_submodules_and_keeps_its_branch() {
        let fixture = Fixture::new();
        fixture.commit_submodule();
        let worktree = fixture.worktree("feature");
        init_submodules(&worktree);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete)]);

        let (summary, _) = run(&fixture, &plan, &mut script);

        assert!(
            script.shown.contains("Reason: has submodules"),
            "{}",
            script.shown
        );
        assert!(!worktree.exists(), "{summary}");
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed, 1, "{summary}");
        assert!(summary.failures.is_empty(), "{summary}");
    }

    struct OnLaunch<F: FnMut()>(F);

    impl<F: FnMut()> Launch for OnLaunch<F> {
        fn launch(&mut self, _: Command) -> Result<()> {
            (self.0)();
            Ok(())
        }
    }

    #[test]
    fn delete_keeps_a_worktree_whose_head_moved_while_asked() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script =
            Script::new([Reply::Pick(Choice::OpenFolder), Reply::Pick(Choice::Delete)]);
        let mut commit_detached = OnLaunch(|| {
            git(&worktree, &["switch", "-q", "--detach"]);
            commit(&worktree, "late.txt", "late change");
        });

        let summary =
            crate::remove_then_review(&plan, &fixture.home, &mut script, &mut commit_detached)
                .unwrap();

        assert!(worktree.exists());
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("HEAD moved"), "{failure}");
    }

    #[test]
    fn delete_keeps_a_worktree_whose_branch_changed_since_the_plan() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        git(&worktree, &["switch", "-q", "-c", "other"]);
        let mut script = Script::new([Reply::Pick(Choice::Delete)]);

        let (summary, _) = run(&fixture, &plan, &mut script);

        assert!(worktree.exists());
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("branch changed"), "{failure}");
    }

    #[test]
    fn delete_refuses_a_path_outside_home() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let elsewhere = tempfile::tempdir().unwrap();
        let mut script = Script::new([Reply::Pick(Choice::Delete)]);
        let mut launched = Launched::default();

        let summary =
            crate::remove_then_review(&plan, elsewhere.path(), &mut script, &mut launched).unwrap();

        assert!(worktree.exists());
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("outside your home folder"), "{failure}");
    }

    #[test]
    fn opens_the_pull_request_then_asks_about_the_same_review_again() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let mut plan = fixture.plan();
        plan.reviews[0].pull_request = open_pull_request();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenPullRequest),
            Reply::Pick(Choice::Keep),
        ]);

        let (_, launched) = run(&fixture, &plan, &mut script);

        assert_eq!(launched.commands, [["open", PULL_REQUEST_URL]]);
        assert_eq!(script.questions.len(), 2);
        assert!(worktree.exists());
    }

    #[test]
    fn opens_the_branch_on_github_when_there_is_no_pull_request() {
        let fixture = Fixture::new();
        feature_with_two_commits(&fixture);
        let mut plan = fixture.plan();
        plan.reviews[0].github_repository = Some("acme/app".to_owned());
        let mut script = Script::new([Reply::Pick(Choice::OpenBranch), Reply::Pick(Choice::Keep)]);

        let (_, launched) = run(&fixture, &plan, &mut script);

        assert_eq!(
            launched.commands,
            [["gh", "browse", "--repo", "acme/app", "--branch", "feature"]]
        );
        assert!(!script.offered[0].contains(&Choice::OpenPullRequest));
    }

    #[test]
    fn offers_no_branch_page_for_a_branch_name_that_is_not_utf8() {
        let fixture = Fixture::new();
        let Some(worktree) = fixture.worktree_on_non_utf8_branch() else {
            return;
        };
        commit(&worktree, "work.txt", "work");
        let mut plan = fixture.plan();
        plan.reviews[0].github_repository = Some("acme/app".to_owned());
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run(&fixture, &plan, &mut script);

        assert_eq!(
            script.offered[0],
            [Choice::Delete, Choice::Keep, Choice::OpenFolder]
        );
    }

    #[test]
    fn offers_no_browser_choice_without_a_github_remote() {
        let fixture = Fixture::new();
        feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run(&fixture, &plan, &mut script);

        assert_eq!(
            script.offered[0],
            [Choice::Delete, Choice::Keep, Choice::OpenFolder]
        );
    }

    #[test]
    fn opens_the_folder_then_asks_again() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script =
            Script::new([Reply::Pick(Choice::OpenFolder), Reply::Pick(Choice::Delete)]);

        let (summary, launched) = run(&fixture, &plan, &mut script);

        assert_eq!(launched.commands, [["open".to_owned(), text(&worktree)]]);
        assert_eq!(summary.removed, 1, "{summary}");
    }

    #[test]
    fn ctrl_c_stops_the_run_and_leaves_the_current_review_untouched() {
        let fixture = Fixture::new();
        let first = feature_with_two_commits(&fixture);
        let second = fixture.worktree("second");
        commit(&second, "second.txt", "second work");
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Interrupt]);

        let (summary, _) = run(&fixture, &plan, &mut script);

        assert!(summary.interrupted);
        assert_eq!(script.questions.len(), 1);
        assert!(first.exists());
        assert!(second.exists());
        assert!(summary.to_string().contains("Stopped"), "{summary}");
    }

    #[test]
    fn asks_about_reviews_after_the_landed_question_even_after_no() {
        let fixture = Fixture::new();
        let landed = fixture.worktree("landed");
        feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::No, Reply::Pick(Choice::Keep)]);

        run(&fixture, &plan, &mut script);

        assert!(script.questions[0].starts_with("Remove 1 landed worktree"));
        assert_eq!(script.questions[1], QUESTION);
        assert!(landed.exists());
    }

    #[test]
    fn ctrl_c_at_the_landed_question_removes_nothing_and_asks_no_review() {
        let fixture = Fixture::new();
        let landed = fixture.worktree("landed");
        feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Interrupt]);

        let (summary, _) = run(&fixture, &plan, &mut script);

        assert!(summary.interrupted);
        assert!(landed.exists());
        assert_eq!(script.questions.len(), 1);
    }
}
