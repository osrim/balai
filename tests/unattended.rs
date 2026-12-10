//! `balai clean --unattended`, run with no terminal, as a scheduler starts it.

mod fixture;

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Output;

use fixture::{Fixture, TEN_DAYS, age_worktree, commit, git, run, text};

/// A clone with one landed idle worktree and one idle worktree a commit ahead of main.
fn landed_and_review(fixture: &Fixture) -> (PathBuf, PathBuf) {
    let (_, repo) = fixture.cloned_repo("app", "main");
    let landed = fixture.idle_worktree(&repo, "landed");
    let review = fixture.worktree(&repo, "work");
    commit(&review, "work.txt");
    age_worktree(&review);
    (landed, review)
}

fn unattended(fixture: &Fixture, args: &[&str]) -> Output {
    let mut all = vec!["clean", "--unattended"];
    all.extend(args);
    fixture.command(&all).output().expect("balai runs")
}

#[test]
fn removes_the_landed_worktrees_and_keeps_every_review_without_a_terminal() {
    let fixture = Fixture::new();
    let (landed, review) = landed_and_review(&fixture);

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(!landed.exists(), "{stdout}");
    assert!(review.exists(), "{stdout}");
    assert!(stdout.contains("Kept 1 unreviewed worktree"), "{stdout}");
}

#[test]
fn compares_with_the_last_fetched_default_branch_and_never_fetches() {
    let fixture = Fixture::new();
    let (landed, _) = landed_and_review(&fixture);
    let repo = fixture.projects().join("app");
    run(&mut git(
        &repo,
        &["remote", "set-url", "origin", "/nowhere/app.git"],
    ));
    let log = fixture.log_git_calls();

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(!landed.exists(), "{stdout}");
    let calls = fs::read_to_string(log).expect("git call log");
    assert!(!calls.lines().any(|call| call.contains("fetch")), "{calls}");
}

fn fetching_unattended(fixture: &Fixture) {
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.worktrees]\nunattended_fetch = true\n",
        fixture.projects()
    ));
}

#[test]
fn with_unattended_fetch_compares_with_the_default_branch_it_fetched() {
    let fixture = Fixture::new();
    let (upstream, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.worktree(&repo, "work");
    commit(&worktree, "work.txt");
    age_worktree(&worktree);
    run(git(&upstream, &["pull", "-q", "--ff-only"])
        .arg(&repo)
        .arg("work"));
    fetching_unattended(&fixture);

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(!worktree.exists(), "{stdout}");
}

#[test]
fn with_unattended_fetch_the_users_ssh_command_fetches_and_a_failure_skips_the_comparison() {
    let fixture = Fixture::new();
    let (landed, _) = landed_and_review(&fixture);
    let repo = fixture.projects().join("app");
    run(&mut git(
        &repo,
        &["remote", "set-url", "origin", "git@github.com:acme/app.git"],
    ));
    let ssh_log = fixture.root.join("user-ssh.log");
    fixture.write_script(
        "user-ssh",
        &format!(
            "echo called >> {ssh_log:?}\necho 'Permission denied (publickey).' >&2\nexit 255\n"
        ),
    );
    run(git(&repo, &["config", "core.sshCommand"]).arg(fixture.root.join("bin/user-ssh")));
    fetching_unattended(&fixture);

    let output = fixture
        .command(&["clean", "--unattended"])
        .env_remove("GIT_SSH_COMMAND")
        .output()
        .expect("balai runs");

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(ssh_log.exists(), "{stdout}");
    assert!(landed.exists(), "{stdout}");
    assert!(
        stdout.contains("Permission denied (publickey)."),
        "{stdout}"
    );
}

#[test]
fn says_another_run_holds_the_lock_and_exits_0_without_removing() {
    let fixture = Fixture::new();
    let (landed, _) = landed_and_review(&fixture);
    let lock_dir = fixture.root.join("home/Library/Caches/balai");
    fs::create_dir_all(&lock_dir).expect("lock folder");
    let lock = File::create(lock_dir.join("run.lock")).expect("lock file");
    lock.try_lock().expect("hold the lock");

    let output = unattended(&fixture, &[]);

    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(
        stderr,
        "another balai run is in progress, so this unattended run removes nothing\n"
    );
    assert!(landed.exists(), "{stderr}");
}

#[test]
fn runs_only_the_targets_that_run_unattended() {
    let fixture = Fixture::new();
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n\
         [targets.kept-cache]\npaths = [\"~/kept/*\"]\nolder_than = \"1d\"\n\n\
         [targets.swept-cache]\npaths = [\"~/swept/*\"]\nolder_than = \"1d\"\nunattended = true\n",
        fixture.projects()
    ));
    let kept = fixture.home_file("kept/old.log", TEN_DAYS);
    let swept = fixture.home_file("swept/old.log", TEN_DAYS);
    let docker_log = fixture.root.join("docker.log");
    fixture.write_script("docker", &format!("echo \"$*\" >> {:?}\n", docker_log));

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(kept.exists(), "{stdout}");
    assert!(!swept.exists(), "{stdout}");
    assert!(!docker_log.exists(), "{stdout}");
}

#[test]
fn a_dry_run_prints_the_unattended_plan_and_removes_nothing() {
    let fixture = Fixture::new();
    let (landed, review) = landed_and_review(&fixture);
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n\
         [targets.kept-cache]\npaths = [\"~/kept/*\"]\nolder_than = \"1d\"\n",
        fixture.projects()
    ));
    let kept = fixture.home_file("kept/old.log", TEN_DAYS);

    let output = unattended(&fixture, &["--dry-run"]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(
        landed.exists() && review.exists() && kept.exists(),
        "{stdout}"
    );
    assert!(!stdout.contains("old.log"), "{stdout}");
    let stderr = text(&output.stderr);
    assert!(
        stderr.starts_with(
            "\nDry run, nothing removed. Run balai clean --unattended to remove 1 worktree.\n"
        ),
        "{stderr}"
    );
}

#[test]
fn reports_a_scan_folder_it_cannot_read_when_only_worktrunk_trash_runs() {
    let fixture = Fixture::new();
    let unreadable = fixture.root.join("home/locked");
    fs::create_dir_all(&unreadable).expect("scan folder");
    fixture.write_config(&format!(
        "scan_folders = [{:?}, {unreadable:?}]\n\n[targets.worktrees]\nunattended = false\n",
        fixture.projects()
    ));
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).expect("lock folder");

    let output = unattended(&fixture, &[]);

    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o755)).expect("unlock folder");
    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(stdout.contains("~/locked"), "{stdout}");
}

#[test]
fn reports_a_missing_scan_folder_when_only_worktrunk_trash_runs() {
    let fixture = Fixture::new();
    fixture.write_config(&format!(
        "scan_folders = [{:?}, {:?}]\n\n[targets.worktrees]\nunattended = false\n",
        fixture.projects(),
        fixture.root.join("home/gone")
    ));

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(stdout.contains("scan folder not found: ~/gone"), "{stdout}");
}
