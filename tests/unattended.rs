//! `balai clean --unattended`, run with no terminal, as a scheduler starts it.

mod fixture;

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Output;

use fixture::{Fixture, TEN_DAYS, age_worktree, commit, events, git, peak, run, text, trash_entry};

/// A clone with one merged idle worktree and one idle worktree a commit ahead of main.
fn merged_and_review(fixture: &Fixture) -> (PathBuf, PathBuf) {
    let (_, repo) = fixture.cloned_repo("app", "main");
    let merged = fixture.idle_worktree(&repo, "merged");
    let review = fixture.worktree(&repo, "work");
    commit(&review, "work.txt");
    age_worktree(&review);
    (merged, review)
}

fn unattended(fixture: &Fixture, args: &[&str]) -> Output {
    let mut all = vec!["clean", "--unattended"];
    all.extend(args);
    fixture.command(&all).output().expect("balai runs")
}

#[test]
fn removes_the_merged_worktrees_and_keeps_every_review_without_a_terminal() {
    let fixture = Fixture::new();
    let (merged, review) = merged_and_review(&fixture);

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(!merged.exists(), "{stdout}");
    assert!(review.exists(), "{stdout}");
    assert!(stdout.contains("\n  - Kept 1 undecided\n"), "{stdout}");
}

#[test]
fn keeps_every_review_with_the_second_delete_question_off() {
    let fixture = Fixture::new();
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.worktrees]\nconfirm_delete = false\n",
        fixture.projects()
    ));
    let (_, review) = merged_and_review(&fixture);

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(review.exists(), "{stdout}");
    assert!(stdout.contains("\n  - Kept 1 undecided\n"), "{stdout}");
}

#[test]
fn compares_with_the_last_fetched_default_branch_and_never_fetches() {
    let fixture = Fixture::new();
    let (merged, _) = merged_and_review(&fixture);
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
    assert!(!merged.exists(), "{stdout}");
    let calls = fs::read_to_string(log).expect("git call log");
    assert!(!calls.lines().any(|call| call.contains("fetch")), "{calls}");
}

#[test]
fn proves_merged_without_merge_base_a_worktree_at_the_last_fetched_default_branch() {
    let fixture = Fixture::new();
    let (merged, review) = merged_and_review(&fixture);
    let log = fixture.log_git_calls();

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(!merged.exists(), "{stdout}");
    assert!(review.exists(), "{stdout}");
    let calls = fs::read_to_string(log).expect("git call log");
    let merge_base_in = |worktree: &PathBuf| {
        calls.lines().any(|call| {
            call.starts_with(&format!("-C {} ", worktree.display()))
                && call.contains(" merge-base ")
        })
    };
    assert!(!merge_base_in(&merged), "{calls}");
    assert!(merge_base_in(&review), "{calls}");
}

#[test]
fn keeps_worktrees_whose_commit_is_merged_only_through_a_replace_ref() {
    let fixture = Fixture::new();
    let (upstream, repo) = fixture.cloned_repo("app", "main");
    commit(&upstream, "next.txt");
    run(&mut git(&repo, &["fetch", "-q"]));
    let grafted = fixture.worktree(&repo, "a-grafted");
    commit(&grafted, "work.txt");
    let unreplaced = fixture.worktree(&repo, "b-unreplaced");
    run(&mut git(
        &unreplaced,
        &["reset", "-q", "--hard", "a-grafted"],
    ));
    run(&mut git(
        &repo,
        &[
            "replace",
            "--graft",
            "origin/main",
            "origin/main^",
            "a-grafted",
        ],
    ));
    run(&mut git(
        &repo,
        &["config", "extensions.worktreeConfig", "true"],
    ));
    run(&mut git(
        &unreplaced,
        &["config", "--worktree", "core.useReplaceRefs", "false"],
    ));
    age_worktree(&grafted);
    age_worktree(&unreplaced);

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(grafted.exists(), "{stdout}");
    assert!(unreplaced.exists(), "{stdout}");
    for branch in ["a-grafted", "b-unreplaced"] {
        run(&mut git(
            &repo,
            &["show-ref", "--verify", &format!("refs/heads/{branch}")],
        ));
    }
}

#[test]
fn reads_the_last_fetched_default_branches_of_several_repositories_at_once() {
    let fixture = Fixture::new();
    let worktrees: Vec<PathBuf> = ["alpha", "beta", "gamma"]
        .iter()
        .map(|name| {
            let (_, repo) = fixture.cloned_repo(name, "main");
            fixture.idle_worktree(&repo, &format!("{name}-merged"))
        })
        .collect();
    let reads = fixture.trace_git("for-each-ref", "0.3");

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    for worktree in &worktrees {
        assert!(!worktree.exists(), "{stdout}");
    }
    let reads = events(&reads);
    assert_eq!(peak(&reads), 3, "{reads:?}");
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
    let (merged, _) = merged_and_review(&fixture);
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
    assert!(merged.exists(), "{stdout}");
    assert!(
        stdout.contains("Permission denied (publickey)."),
        "{stdout}"
    );
}

#[test]
fn says_another_run_holds_the_lock_and_exits_0_without_removing() {
    let fixture = Fixture::new();
    let (merged, _) = merged_and_review(&fixture);
    let lock_dir = fixture.root.join("home/Library/Caches/balai");
    fs::create_dir_all(&lock_dir).expect("lock folder");
    let lock = File::create(lock_dir.join("run.lock")).expect("lock file");
    lock.try_lock().expect("hold the lock");

    let output = unattended(&fixture, &[]);

    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(
        stderr,
        "balai is already running, so this automatic run removes nothing\n"
    );
    assert!(merged.exists(), "{stderr}");
    assert!(!fixture.run_record().exists(), "{stderr}");
}

#[test]
fn a_finished_run_replaces_the_run_record_marked_unattended_with_why_it_held_each_candidate() {
    let fixture = Fixture::new();
    let (merged, review) = merged_and_review(&fixture);
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n\
         [targets.kept-cache]\npaths = [\"~/kept/*\"]\nolder_than = \"1d\"\n",
        fixture.projects()
    ));
    let kept = fixture.home_file("kept/old.log", TEN_DAYS);
    let path = fixture.run_record();
    fs::create_dir_all(path.parent().expect("a folder above")).expect("record folder");
    fs::write(&path, "an earlier record\n").expect("earlier record");

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(!merged.exists() && kept.exists(), "{stdout}");
    let record = fixture.read_run_record();
    assert_eq!(record["run"].as_str(), Some("unattended"), "{record}");
    assert!(record["at"].as_datetime().is_some(), "{record}");
    assert!(
        record["freed"]["bytes"]
            .as_integer()
            .is_some_and(|bytes| bytes > 0),
        "{record}"
    );
    assert_eq!(record["failed_steps"].as_array(), Some(&vec![]), "{record}");
    let reviews = record["reviews"].as_array().expect("reviews");
    assert_eq!(reviews.len(), 1, "{record}");
    assert_eq!(
        reviews[0]["candidate"].as_str(),
        review.to_str(),
        "{record}"
    );
    assert_eq!(
        reviews[0]["reason"].as_str(),
        Some("kept-unattended"),
        "{record}"
    );
    let held = record["held"].as_array().expect("held candidates");
    assert_eq!(held.len(), 1, "{record}");
    assert_eq!(held[0]["target"].as_str(), Some("kept-cache"), "{record}");
    assert_eq!(held[0]["candidate"].as_str(), kept.to_str(), "{record}");
    assert_eq!(
        held[0]["reason"].as_str(),
        Some("not-unattended"),
        "{record}"
    );
}

#[test]
fn holds_the_worktrees_when_they_dont_run_unattended() {
    let fixture = Fixture::new();
    let (merged, review) = merged_and_review(&fixture);
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.worktrees]\nunattended = false\n",
        fixture.projects()
    ));

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(merged.exists() && review.exists(), "{stdout}");
    let record = fixture.read_run_record();
    let reason = |held: &toml::Value| {
        (
            held["candidate"].as_str().map(str::to_owned),
            held["reason"].as_str().map(str::to_owned),
        )
    };
    let not_unattended = |path: &PathBuf| {
        (
            path.to_str().map(str::to_owned),
            Some("not-unattended".to_owned()),
        )
    };
    let reviews: Vec<_> = record["reviews"]
        .as_array()
        .expect("reviews")
        .iter()
        .map(reason)
        .collect();
    let held: Vec<_> = record["held"]
        .as_array()
        .expect("held")
        .iter()
        .map(reason)
        .collect();
    assert_eq!(reviews, [not_unattended(&review)], "{record}");
    assert_eq!(held, [not_unattended(&merged)], "{record}");
}

#[test]
fn holds_the_worktrees_without_fetching_when_they_dont_run_unattended() {
    let fixture = Fixture::new();
    let (merged, _) = merged_and_review(&fixture);
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n\
         [targets.worktrees]\nunattended = false\nunattended_fetch = true\n",
        fixture.projects()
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
    assert!(merged.exists(), "{stdout}");
    let calls = fs::read_to_string(log).expect("git call log");
    assert!(!calls.lines().any(|call| call.contains("fetch")), "{calls}");
}

#[test]
fn holds_the_worktrees_without_running_gh_when_they_dont_run_unattended() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let review = fixture.worktree(&repo, "work");
    commit(&review, "work.txt");
    age_worktree(&review);
    fixture.gh(true, &[]);
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.worktrees]\nunattended = false\n",
        fixture.projects()
    ));

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(!fixture.gh_log().exists(), "{stdout}");
    let record = fixture.read_run_record();
    let reviews = record["reviews"].as_array().expect("reviews");
    assert_eq!(reviews.len(), 1, "{record}");
}

#[test]
fn holds_a_command_target_without_a_dry_run_and_starts_no_program() {
    let fixture = Fixture::new();
    fixture.write_script("tool", "touch \"$HOME/ran\"\n");
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n\
         [targets.tool-clean]\ncommand = [\"tool\", \"clean\"]\nrequires = \"tool\"\n\n\
         [targets.probed-clean]\ncommand = [\"tool\"]\nrequires = \"tool\"\ndry_run = [\"tool\"]\n",
        fixture.projects()
    ));

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(!fixture.root.join("home/ran").exists(), "{stdout}");
    let record = fixture.read_run_record();
    let held = record["held"].as_array().expect("held candidates");
    assert_eq!(held.len(), 1, "{record}");
    assert_eq!(held[0]["target"].as_str(), Some("tool-clean"), "{record}");
    assert_eq!(
        held[0]["candidate"].as_str(),
        Some("tool clean"),
        "{record}"
    );
    assert_eq!(
        held[0]["reason"].as_str(),
        Some("not-unattended"),
        "{record}"
    );
}

#[test]
fn records_a_failed_step_as_an_interactive_run_does() {
    let fixture = Fixture::new();
    let app = fixture.repo("app");
    let trash = trash_entry(&app, "gone-1733000000", TEN_DAYS);

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(trash.exists(), "{stdout}");
    let record = fixture.read_run_record();
    let failed_steps = record["failed_steps"].as_array().expect("failed steps");
    assert_eq!(failed_steps.len(), 1, "{record}");
    assert!(
        failed_steps[0]
            .as_str()
            .is_some_and(|step| step.contains("won't remove a path outside your home folder")),
        "{record}"
    );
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
    let (merged, review) = merged_and_review(&fixture);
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
        merged.exists() && review.exists() && kept.exists(),
        "{stdout}"
    );
    assert!(!stdout.contains("old.log"), "{stdout}");
    assert!(stdout.contains("\n  + Would remove 1 merged  "), "{stdout}");
    let stderr = text(&output.stderr);
    assert!(!stderr.contains("Dry run complete"), "{stderr}");
}

fn run_log(fixture: &Fixture) -> PathBuf {
    fixture.root.join("home/Library/Logs/balai/balai.log")
}

/// The header that starts each run's block: `=== <UTC time> unattended run, balai <version>`.
fn is_header(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("=== ") else {
        return false;
    };
    let (time, rest) = rest.split_at(rest.find(' ').unwrap_or(0));
    time.len() == "2026-12-10T12:00:03Z".len()
        && time.ends_with('Z')
        && rest.starts_with(&format!(
            " unattended run, balai {}",
            env!("CARGO_PKG_VERSION")
        ))
}

#[test]
fn logs_the_header_the_plan_the_outcome_and_the_exit_code_without_colour() {
    let fixture = Fixture::new();
    merged_and_review(&fixture);

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let log = fs::read_to_string(run_log(&fixture)).expect("the log");
    let (header, rest) = log.split_once('\n').expect("a header line");
    assert!(is_header(header), "{log}");
    assert_eq!(rest, format!("{stdout}exit code 0\n"));
    assert!(!log.contains('\x1b'), "{log:?}");
}

#[test]
fn logs_a_held_lock_as_one_line() {
    let fixture = Fixture::new();
    let lock_dir = fixture.root.join("home/Library/Caches/balai");
    fs::create_dir_all(&lock_dir).expect("lock folder");
    let lock = File::create(lock_dir.join("run.lock")).expect("lock file");
    lock.try_lock().expect("hold the lock");

    let output = unattended(&fixture, &[]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let log = fs::read_to_string(run_log(&fixture)).expect("the log");
    let (header, held) = log
        .strip_suffix('\n')
        .and_then(|line| line.split_once(": "))
        .expect("one line");
    assert!(is_header(header), "{log}");
    assert_eq!(
        held,
        "balai is already running, so this automatic run removes nothing"
    );
}

#[test]
fn a_dry_run_and_an_interactive_run_log_nothing() {
    let fixture = Fixture::new();
    merged_and_review(&fixture);

    for args in [
        &["clean", "--unattended", "--dry-run"][..],
        &["clean", "--dry-run"],
        &["clean"],
    ] {
        fixture.command(args).output().expect("balai runs");

        assert!(!run_log(&fixture).exists(), "{args:?}");
    }
}

#[test]
fn a_log_it_cant_write_is_a_failed_step_and_the_run_continues() {
    let fixture = Fixture::new();
    let (merged, _) = merged_and_review(&fixture);
    let logs = fixture.root.join("home/Library/Logs");
    fs::create_dir_all(&logs).expect("logs folder");
    fs::write(logs.join("balai"), "").expect("a file where the folder goes");

    let output = unattended(&fixture, &[]);

    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(!merged.exists(), "{stderr}");
    assert!(
        stderr.ends_with(
            "\nFailed\n  x can't write the log ~/Library/Logs/balai/balai.log: \
             File exists (os error 17)\n"
        ),
        "{stderr}"
    );
    let record = fixture.read_run_record();
    assert_eq!(
        record["failed_steps"].as_array(),
        Some(&vec![toml::Value::from(
            "can't write the log ~/Library/Logs/balai/balai.log: File exists (os error 17)"
        )]),
        "{record}"
    );
}

#[test]
fn keeps_the_last_30_runs() {
    let fixture = Fixture::new();
    let log = run_log(&fixture);
    fs::create_dir_all(log.parent().expect("logs folder")).expect("logs folder");
    let old_runs: String = (1..=30)
        .map(|run| format!("=== 2026-01-01T00:00:{run:02}Z unattended run, balai 0.1.0\nrun {run}\nexit code 0\n"))
        .collect();
    fs::write(&log, old_runs).expect("30 old runs");

    let output = unattended(&fixture, &[]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let log = fs::read_to_string(log).expect("the log");
    let headers: Vec<&str> = log
        .lines()
        .filter(|line| line.starts_with("=== "))
        .collect();
    assert_eq!(headers.len(), 30, "{log}");
    assert!(
        log.starts_with("=== 2026-01-01T00:00:02Z unattended run, balai 0.1.0\nrun 2\n"),
        "{log}"
    );
    assert!(is_header(headers[29]), "{log}");
}

#[test]
fn logs_the_config_error_that_stops_a_run() {
    let fixture = Fixture::new();
    fixture.write_config("scan_folders = \n");

    let output = unattended(&fixture, &[]);

    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let log = fs::read_to_string(run_log(&fixture)).expect("the log");
    let (header, rest) = log.split_once('\n').expect("a header line");
    assert!(is_header(header), "{log}");
    assert_eq!(rest, format!("{stderr}exit code 1\n"));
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
    assert!(stdout.contains("folder not found: ~/gone"), "{stdout}");
}

#[test]
fn reports_a_scan_folder_it_cannot_read_when_only_git_tmp_runs() {
    let fixture = Fixture::new();
    let unreadable = fixture.root.join("home/locked");
    fs::create_dir_all(&unreadable).expect("scan folder");
    fixture.write_config(&format!(
        "scan_folders = [{:?}, {unreadable:?}]\n\n[targets.worktrees]\nunattended = false\n\n\
         [targets.worktrunk-trash]\nenabled = false\n",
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
fn reports_a_missing_scan_folder_when_only_git_tmp_runs() {
    let fixture = Fixture::new();
    fixture.write_config(&format!(
        "scan_folders = [{:?}, {:?}]\n\n[targets.worktrees]\nunattended = false\n\n\
         [targets.worktrunk-trash]\nenabled = false\n",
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
    assert!(stdout.contains("folder not found: ~/gone"), "{stdout}");
}

#[test]
fn keeps_a_merged_worktree_outside_every_scan_folder() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let under = fixture.idle_worktree(&repo, "under");
    fs::rename(&under, code.join("under")).expect("move under the scan folder");
    run(git(&repo, &["worktree", "repair"]).arg(code.join("under")));
    age_worktree(&code.join("under"));
    let outside = fixture.root.join("home/elsewhere/outside");
    run(git(&repo, &["worktree", "add", "-q", "-b", "outside"]).arg(&outside));
    age_worktree(&outside);

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        text(&output.stderr)
    );
    assert!(!code.join("under").exists(), "{stdout}");
    assert!(outside.exists(), "{stdout}");
    assert!(stdout.contains("\n  - Kept 1 undecided\n"), "{stdout}");
}

#[test]
fn lists_every_worktree_path_and_deleted_branch_for_the_log() {
    let fixture = Fixture::new();
    merged_and_review(&fixture);
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n\
         [targets.swept-cache]\npaths = [\"~/swept/*\"]\nolder_than = \"1d\"\nunattended = true\n",
        fixture.projects()
    ));
    fixture.home_file("swept/old.log", TEN_DAYS);

    let output = unattended(&fixture, &[]);

    let stdout = text(&output.stdout);
    for item in [
        "\n    app  merged  ",
        "not merged  app  work  ",
        "\n    ~/swept/old.log  ",
        "\n  + Deleted 1 branch\n    app merged\n",
    ] {
        assert!(stdout.contains(item), "{item:?} not in:\n{stdout}");
    }
}
