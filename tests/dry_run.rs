mod fixture;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use fixture::*;

/// The lines under a section heading, up to the next blank line.
fn section<'a>(listing: &'a str, title: &str) -> &'a str {
    let is_heading = |line: &str| {
        line == title
            || line
                .strip_prefix(title)
                .and_then(|rest| rest.strip_prefix(' '))
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            || (title == "Remove" && line.starts_with("Prune stale records in "))
    };
    let mut offset = 0;
    for line in listing.split_inclusive('\n') {
        offset += line.len();
        if is_heading(line.trim_end_matches('\n')) {
            let body = &listing[offset..];
            return body.find("\n\n").map_or(body, |end| &body[..end + 1]);
        }
    }
    ""
}

/// The row of the worktree at `path` with its wrapped reason lines, or a line naming the path.
fn line_for(fixture: &Fixture, text: &str, path: &Path) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let folder = format!("      {}", fixture.shown(path));
    if let Some(index) = lines.iter().position(|line| *line == folder) {
        let start = lines[..index]
            .iter()
            .rposition(|line| line.starts_with("    ") && !line.starts_with("     "))
            .unwrap_or_else(|| panic!("no row above {folder:?} in:\n{text}"));
        return lines[start..index].join("\n");
    }
    let path = path.display().to_string();
    lines
        .iter()
        .find(|line| line.contains(&path))
        .unwrap_or_else(|| panic!("{path} missing from:\n{text}"))
        .to_string()
}

/// The lines of the Failed entry that starts with `start`, under `  x `.
fn failed_entry(listing: &str, start: &str) -> Vec<String> {
    let failed = section(listing, "Failed");
    let entry = format!("  x {start}");
    let mut lines = failed.lines().skip_while(|line| !line.starts_with(&entry));
    let first = lines
        .next()
        .unwrap_or_else(|| panic!("no Failed entry {entry:?} in:\n{listing}"));
    std::iter::once(first)
        .chain(lines.take_while(|line| line.starts_with("    ")))
        .map(str::to_owned)
        .collect()
}

/// Asserts the Failed section names the fetch of `app` with git's message on its own lines.
fn assert_failed_fetch(listing: &str) {
    let entry = failed_entry(listing, "app: ");
    assert!(
        entry[0].starts_with("  x app: can't fetch ") && entry[0].ends_with(" from origin"),
        "{listing}"
    );
    assert!(entry.len() > 2, "{listing}");
    assert!(entry[1].starts_with("    fatal: "), "{listing}");
    assert_eq!(
        entry.last().map(String::as_str),
        Some("    hint: check the URL of origin and your network, then run balai again"),
        "{listing}"
    );
}

/// The lines of the Skipped checks section.
fn skipped_checks(listing: &str) -> Vec<&str> {
    section(listing, "Skipped checks").lines().collect()
}

fn snapshot(dir: &Path, files: &mut BTreeMap<PathBuf, (u64, SystemTime)>) {
    for entry in fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("dir entry").path();
        let metadata = fs::symlink_metadata(&path).expect("metadata");
        files.insert(
            path.clone(),
            (metadata.len(), metadata.modified().expect("modified")),
        );
        if metadata.is_dir() {
            snapshot(&path, files);
        }
    }
}

#[test]
fn lists_an_idle_worktree_with_its_size_and_the_total_in_the_heading() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Remove"), &worktree);
    assert!(line.ends_with(" kB") || line.ends_with(" B"), "{listing}");
    let heading = listing.lines().next().expect("a heading");
    assert!(
        heading.starts_with("Remove 1 landed worktree (") && heading.contains(" kB)"),
        "{listing}"
    );
    assert!(!listing.contains("Total"), "{listing}");
}

#[test]
fn lists_landed_worktrees_with_submodules_git_wont_remove_as_reviews() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let library = fixture.root.join("library");
    init_repo(&library);
    let submodule = "vendor/shared library";
    add_submodule(&repo, &library, submodule);
    let embedded = "embedded";
    run(git(&repo, &["clone", "-q"]).arg(&library).arg(embedded));
    run(&mut git(&repo, &["add", embedded]));
    run(&mut git(&repo, &["commit", "-qm", "add library twice"]));

    let uninitialized = fixture.worktree(&repo, "uninitialized");
    let initialized = fixture.worktree(&repo, "initialized");
    init_submodule(&initialized, submodule);
    let populated = fixture.worktree(&repo, "populated");
    run(git(&populated, &["clone", "-q"])
        .arg(&library)
        .arg(embedded));
    for worktree in [&uninitialized, &initialized, &populated] {
        assert_eq!(head(worktree), head(&repo));
        let status = run(&mut git(
            worktree,
            &["status", "--porcelain", "--ignore-submodules=none"],
        ));
        assert!(status.is_empty(), "{status}");
        age_worktree(worktree);
    }

    let listing = fixture.listing();

    let remove = section(&listing, "Remove");
    let review = section(&listing, "Review");
    line_for(&fixture, remove, &uninitialized);
    for worktree in [&initialized, &populated] {
        assert!(!remove.contains(&fixture.shown(worktree)), "{listing}");
        assert!(
            line_for(&fixture, review, worktree).contains("has submodules"),
            "{listing}"
        );
    }
}

#[test]
fn never_lists_the_main_checkout() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    fixture.idle_worktree(&repo, "feature");
    age_worktree(&repo);

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&repo)), "{listing}");
}

#[test]
fn leaves_out_a_worktree_with_a_recent_file() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::write(worktree.join("notes.txt"), "new\n").expect("new file");

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn leaves_out_a_worktree_with_recent_git_state() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::write(git_dir(&worktree).join("HEAD"), "ref: refs/heads/feature\n").expect("touch HEAD");

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn ignores_recent_gitignored_files() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::create_dir_all(worktree.join("ignored")).expect("ignored dir");
    fs::write(worktree.join("ignored/cache.bin"), vec![0u8; 200_000]).expect("ignored file");

    let listing = fixture.listing();

    let line = line_for(&fixture, &listing, &worktree);
    assert!(
        line.contains(" kB"),
        "gitignored files count toward the size: {listing}"
    );
}

#[test]
fn lists_a_locked_worktree_as_skipped() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    run(git(&repo, &["worktree", "lock", "--reason", "on a USB drive"]).arg(&worktree));

    let listing = fixture.listing();

    let skipped = listing
        .split("Skipped")
        .nth(1)
        .unwrap_or_else(|| panic!("no skipped section in:\n{listing}"));
    assert!(skipped.contains(&fixture.shown(&worktree)), "{listing}");
    assert!(skipped.contains("locked"), "{listing}");
    assert!(section(&listing, "Remove").is_empty(), "{listing}");
}

#[test]
fn counts_records_whose_folders_are_gone_without_pruning_them() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    let record = git_dir(&worktree);
    fs::remove_dir_all(&worktree).expect("remove worktree folder");

    let listing = fixture.listing();

    assert!(
        listing.starts_with("Prune stale records in 1 repository\n  Stale records\n    app\n"),
        "{listing}"
    );
    assert!(record.exists(), "the dry run pruned the record");
}

#[test]
fn changes_nothing_on_disk() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    fixture.idle_worktree(&repo, "idle");
    fixture.worktree(&repo, "busy");
    let gone = fixture.idle_worktree(&repo, "gone");
    fs::remove_dir_all(&gone).expect("remove worktree folder");
    let mut before = BTreeMap::new();
    snapshot(&fixture.root, &mut before);

    fixture.listing();

    let mut after = BTreeMap::new();
    snapshot(&fixture.root, &mut after);
    assert_eq!(before, after);
}

#[test]
fn finds_repositories_one_level_below_each_root() {
    let fixture = Fixture::new();
    let shallow = fixture.repo("app");
    let shallow_worktree = fixture.idle_worktree(&shallow, "shallow");
    let deep = fixture.projects().join("group/lib");
    init_repo(&deep);
    let deep_worktree = fixture.idle_worktree(&deep, "deep");
    fs::create_dir_all(fixture.projects().join("not-a-repo")).expect("plain dir");

    let listing = fixture.listing();

    assert!(
        listing.contains(&fixture.shown(&shallow_worktree)),
        "{listing}"
    );
    assert!(
        !listing.contains(&fixture.shown(&deep_worktree)),
        "{listing}"
    );
}

#[test]
fn lists_each_worktree_once_when_a_root_also_holds_a_linked_worktree() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fixture.write_config(&format!(
        "roots = [{:?}, {:?}]\n",
        fixture.projects(),
        fixture.worktrees()
    ));

    let listing = fixture.listing();

    assert_eq!(
        listing.matches(&fixture.shown(&worktree)).count(),
        1,
        "{listing}"
    );
}

#[test]
fn says_what_it_looked_at_when_no_worktree_is_idle() {
    let fixture = Fixture::new();
    let app = fixture.repo("app");
    fixture.worktree(&app, "busy");
    fixture.worktree(&app, "also-busy");
    fixture.repo("lib");
    let other = fixture.root.join("home/code");
    init_repo(&other.join("tool"));
    fixture.write_config(&format!(
        "roots = [{:?}, {other:?}]\n\n[worktrees]\nidle_days = 1\n",
        fixture.projects()
    ));

    let output = fixture.dry_run();

    assert_eq!(
        text(&output.stdout),
        format!(
            "Nothing to clean. 2 worktrees in 3 repositories under {} and ~/code,\n\
none idle for 1 day.\n",
            fixture.projects().display()
        )
    );
    assert_eq!(text(&output.stderr), "");
}

#[test]
fn leaves_out_a_locked_worktree_that_is_not_idle() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktree(&repo, "feature");
    run(git(&repo, &["worktree", "lock"]).arg(&worktree));

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn lists_a_locked_worktree_whose_folder_is_gone_as_skipped() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    run(git(&repo, &["worktree", "lock"]).arg(&worktree));
    fs::remove_dir_all(&worktree).expect("remove worktree folder");

    let listing = fixture.listing();

    let skipped = listing
        .split("Skipped")
        .nth(1)
        .unwrap_or_else(|| panic!("no skipped section in:\n{listing}"));
    assert!(skipped.contains(&fixture.shown(&worktree)), "{listing}");
    assert!(skipped.contains("folder missing"), "{listing}");
    assert!(!listing.contains("Stale records"), "{listing}");
}

#[test]
fn reports_a_missing_root_as_a_skipped_check() {
    let fixture = Fixture::new();
    let missing = fixture.root.join("nowhere");
    fixture.write_config(&format!("roots = [{missing:?}]\n"));

    let listing = fixture.listing();

    assert_eq!(
        skipped_checks(&listing),
        [
            format!("  project root not found: {}", missing.display()).as_str(),
            "    hint: fix roots in ~/.config/balai/config.toml",
        ],
        "{listing}"
    );
}

#[test]
fn the_root_hint_names_the_config_under_xdg_config_home() {
    let fixture = Fixture::new();
    let config_home = fixture.root.join("home/dotfiles");
    fs::create_dir_all(config_home.join("balai")).expect("config dir");
    let missing = fixture.root.join("nowhere");
    fs::write(
        config_home.join("balai/config.toml"),
        format!("roots = [{missing:?}]\n"),
    )
    .expect("config");

    let output = fixture
        .dry_run_command()
        .env("XDG_CONFIG_HOME", &config_home)
        .output()
        .expect("balai runs");

    let listing = text(&output.stdout);
    assert!(output.status.success(), "{listing}");
    assert_eq!(
        skipped_checks(&listing)[1],
        "    hint: fix roots in ~/dotfiles/balai/config.toml",
        "{listing}"
    );
}

#[test]
fn reports_an_empty_root_next_to_a_good_one_and_exits_0() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    let empty = fixture.root.join("home/work");
    fs::create_dir_all(empty.join("not-a-repository")).expect("empty root");
    fixture.write_config(&format!("roots = [{:?}, {empty:?}]\n", fixture.projects()));

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert!(output.status.success(), "{listing}");
    line_for(&fixture, section(&listing, "Remove"), &worktree);
    assert_eq!(
        skipped_checks(&listing),
        [
            "  project root has no repositories one level down: ~/work",
            "    hint: balai looks one folder below each root",
        ],
        "{listing}"
    );
}

#[test]
fn does_not_report_a_root_that_holds_only_linked_worktrees() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fixture.write_config(&format!(
        "roots = [{:?}, {:?}]\n",
        fixture.projects(),
        fixture.worktrees()
    ));

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Remove"), &worktree);
    assert!(section(&listing, "Skipped checks").is_empty(), "{listing}");
}

#[test]
fn a_root_whose_only_child_is_a_broken_checkout_fails_instead() {
    let fixture = Fixture::new();
    let broken = fixture.projects().join("broken");
    fs::create_dir_all(&broken).expect("broken checkout");
    fs::write(broken.join(".git"), "gitdir: /nowhere\n").expect("broken .git");

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    assert!(section(&listing, "Skipped checks").is_empty(), "{listing}");
    failed_entry(&listing, "broken: ");
}

#[test]
fn reports_a_missing_git_as_a_skipped_check_with_a_hint_and_exits_0() {
    let fixture = Fixture::new();
    fixture.repo("app");
    fs::remove_file(fixture.root.join("bin/git")).expect("git off the PATH");

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert!(output.status.success(), "{listing}");
    assert_eq!(
        skipped_checks(&listing),
        [
            "  worktrees: can't find git",
            "    hint: add /usr/bin to PATH, then run balai again",
        ],
        "{listing}"
    );
}

#[test]
fn reports_a_failed_worktree_lists_the_others_and_exits_1() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let healthy = fixture.idle_worktree(&repo, "healthy");
    let broken = fixture.idle_worktree(&repo, "broken");
    fs::write(git_dir(&broken).join("index"), "not an index").expect("corrupt index");

    let output = fixture.dry_run();

    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains(&fixture.shown(&healthy)), "{stdout}");
    let entry = failed_entry(&stdout, "app broken: ");
    assert_eq!(
        entry[1],
        format!("    {}", fixture.shown(&broken)),
        "{stdout}"
    );
    assert!(entry[2].starts_with("    "), "git's message: {stdout}");
}

#[test]
fn removes_a_landed_clean_worktree() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.idle_worktree(&repo, "feature");

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Remove"), &worktree);
    assert!(section(&listing, "Review").is_empty(), "{listing}");
}

#[test]
fn reviews_a_worktree_that_is_not_in_the_default_branch() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.worktree(&repo, "feature");
    commit(&worktree, "work.txt");
    age_worktree(&worktree);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(line.contains("not in the default branch"), "{listing}");
    assert!(section(&listing, "Remove").is_empty(), "{listing}");
}

#[test]
fn reviews_a_landed_worktree_with_changes_or_untracked_files() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    run(&mut git(
        &repo,
        &["config", "status.showUntrackedFiles", "no"],
    ));
    let changed = fixture.worktree(&repo, "changed");
    fs::write(changed.join("README.md"), "changed\n").expect("change file");
    age_worktree(&changed);
    let untracked = fixture.worktree(&repo, "untracked");
    fs::write(untracked.join("notes.txt"), "new\n").expect("untracked file");
    age_worktree(&untracked);

    let listing = fixture.listing();

    let review = section(&listing, "Review");
    assert!(
        line_for(&fixture, review, &changed).ends_with("  landed, uncommitted changes"),
        "{listing}"
    );
    assert!(
        line_for(&fixture, review, &untracked).ends_with("  landed, uncommitted changes"),
        "{listing}"
    );
    assert!(section(&listing, "Remove").is_empty(), "{listing}");
}

#[test]
fn reviews_a_landed_worktree_with_a_dirty_submodule_despite_ignore_config() {
    let fixture = Fixture::new();
    let vendor = fixture.root.join("upstream/vendor");
    init_repo(&vendor);
    let repo = fixture.repo("app");
    add_submodule(&repo, &vendor, "vendor");
    run(&mut git(&repo, &["commit", "-q", "-m", "add vendor"]));
    run(&mut git(&repo, &["config", "diff.ignoreSubmodules", "all"]));
    let worktree = fixture.worktree(&repo, "feature");
    init_submodule(&worktree, "vendor");
    fs::write(worktree.join("vendor/README.md"), "changed\n").expect("change submodule");
    age_worktree(&worktree);
    age(&worktree.join("vendor"));

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(line.ends_with("  landed, uncommitted changes"), "{listing}");
    assert!(section(&listing, "Remove").is_empty(), "{listing}");
}

#[test]
fn shows_every_reason_for_a_review() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.worktree(&repo, "feature");
    commit(&worktree, "work.txt");
    fs::write(worktree.join("notes.txt"), "new\n").expect("untracked file");
    age_worktree(&worktree);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(
        line.ends_with("  not in the default branch, uncommitted changes"),
        "{listing}"
    );
}

#[test]
fn uses_the_local_default_branch_without_a_remote() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let landed = fixture.idle_worktree(&repo, "landed");
    let ahead = fixture.worktree(&repo, "ahead");
    commit(&ahead, "work.txt");
    age_worktree(&ahead);

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Remove"), &landed);
    let line = line_for(&fixture, section(&listing, "Review"), &ahead);
    assert!(line.contains("not in the default branch"), "{listing}");
}

#[test]
fn uses_the_branch_origin_head_points_at() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "trunk");
    let worktree = fixture.idle_worktree(&repo, "feature");

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Remove"), &worktree);
}

#[test]
fn reviews_worktrees_when_the_remote_has_no_default_branch() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "trunk");
    run(&mut git(
        &repo,
        &["remote", "set-head", "origin", "--delete"],
    ));
    let worktree = fixture.idle_worktree(&repo, "feature");

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(line.contains("default branch not found"), "{listing}");
}

#[test]
fn fetches_the_default_branch_before_the_check() {
    let fixture = Fixture::new();
    let (upstream, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.worktree(&repo, "feature");
    commit(&worktree, "work.txt");
    run(&mut git(&worktree, &["push", "-q", "origin", "feature"]));
    run(&mut git(
        &upstream,
        &["merge", "-q", "--ff-only", "feature"],
    ));
    age_worktree(&worktree);

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Remove"), &worktree);
}

#[test]
fn fetches_the_default_branch_when_the_fetch_refspec_tracks_another_branch() {
    let fixture = Fixture::new();
    let (upstream, repo) = fixture.cloned_repo("app", "main");
    run(&mut git(
        &repo,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/other:refs/remotes/origin/other",
        ],
    ));
    let worktree = fixture.idle_worktree(&repo, "feature");
    run(&mut git(
        &upstream,
        &["commit", "-q", "--amend", "-m", "rewritten"],
    ));

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(line.contains("not in the default branch"), "{listing}");
}

#[test]
fn a_deleted_remote_branch_alone_does_not_land_a_worktree() {
    let fixture = Fixture::new();
    let (upstream, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.worktree(&repo, "feature");
    commit(&worktree, "work.txt");
    run(&mut git(&worktree, &["push", "-q", "origin", "feature"]));
    run(&mut git(&upstream, &["branch", "-q", "-D", "feature"]));
    run(&mut git(&repo, &["fetch", "-q", "--prune", "origin"]));
    age_worktree(&worktree);

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Review"), &worktree);
}

#[test]
fn reviews_a_worktree_without_commits() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.root.join("worktrees/orphan");
    run(git(
        &repo,
        &["worktree", "add", "-q", "--orphan", "-b", "orphan"],
    )
    .arg(&worktree));
    age_worktree(&worktree);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(line.contains("no commits"), "{listing}");
}

#[test]
fn reviews_the_worktrees_of_a_repository_whose_fetch_failed_and_exits_1() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.idle_worktree(&repo, "feature");
    let missing = fixture.root.join("missing");
    run(git(&repo, &["remote", "set-url", "origin"]).arg(&missing));

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(line.contains("fetch failed"), "{listing}");
    assert!(section(&listing, "Remove").is_empty(), "{listing}");
    assert_failed_fetch(&listing);
}

#[test]
fn fetches_nothing_for_a_repository_without_idle_worktrees() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    fixture.worktree(&repo, "busy");
    let missing = fixture.root.join("missing");
    run(git(&repo, &["remote", "set-url", "origin"]).arg(&missing));

    let output = fixture.dry_run();

    assert!(output.status.success(), "{}", text(&output.stdout));
}

#[test]
fn skips_a_landed_worktree_outside_home() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let outside = fixture.root.join("elsewhere/feature");
    run(git(&repo, &["worktree", "add", "-q", "-b", "feature"]).arg(&outside));
    age_worktree(&outside);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Skipped"), &outside);
    assert!(line.contains("outside your home folder"), "{listing}");
    assert!(section(&listing, "Remove").is_empty(), "{listing}");
}

#[test]
fn works_while_a_removal_run_holds_the_lock() {
    let fixture = Fixture::new();
    let lock_dir = fixture.root.join("home/Library/Caches/balai");
    fs::create_dir_all(&lock_dir).expect("lock dir");
    let lock = File::create(lock_dir.join("run.lock")).expect("lock file");
    lock.try_lock().expect("lock");

    let output = fixture.dry_run();

    assert!(output.status.success(), "{}", text(&output.stderr));
}

fn idle_worktree_ahead(fixture: &Fixture, repo: &Path, name: &str) -> PathBuf {
    let worktree = fixture.worktree(repo, name);
    commit(&worktree, "work.txt");
    age_worktree(&worktree);
    worktree
}

const PR_URL: &str = "https://github.com/acme/app/pull/7";

#[test]
fn removes_a_worktree_whose_head_is_a_merged_pull_request() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.gh(true, &[("MERGED", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Remove"), &worktree);
    assert!(section(&listing, "Review").is_empty(), "{listing}");
}

#[test]
fn looks_up_the_pull_requests_of_the_branch_in_the_origin_repository() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.gh(true, &[]);

    fixture.listing();

    let lookup = fixture
        .gh_calls()
        .into_iter()
        .find(|call| call.starts_with("pr list"))
        .expect("a pull request lookup");
    assert!(lookup.contains("--head feature"), "{lookup}");
    assert!(lookup.contains("--repo github.com/acme/app"), "{lookup}");
    assert!(lookup.contains("--state all"), "{lookup}");
    assert!(lookup.contains("--limit 1000"), "{lookup}");
}

#[test]
fn looks_up_the_exact_branch_name_when_a_tag_shares_it() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    idle_worktree_ahead(&fixture, &repo, "release");
    run(&mut git(&repo, &["tag", "release"]));
    fixture.gh(true, &[]);

    fixture.listing();

    let lookup = fixture
        .gh_calls()
        .into_iter()
        .find(|call| call.starts_with("pr list"))
        .expect("a pull request lookup");
    assert!(lookup.contains("--head release "), "{lookup}");
}

#[test]
fn shows_the_merged_pull_request_of_a_worktree_with_changes() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fs::write(worktree.join("README.md"), "changed\n").expect("change");
    age_worktree(&worktree);
    fixture.gh(true, &[("MERGED", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(line.ends_with("  landed, uncommitted changes"), "{listing}");
    assert!(!listing.contains(PR_URL), "{listing}");
}

#[test]
fn ignores_a_merged_pull_request_whose_head_is_another_commit() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    let earlier = run(&mut git(&worktree, &["rev-parse", "HEAD~1"]));
    fixture.gh(true, &[("MERGED", earlier.trim(), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(line.contains("not in the default branch"), "{listing}");
}

#[test]
fn reviews_a_worktree_whose_pull_request_was_closed_without_merging() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.gh(true, &[("CLOSED", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(
        line.ends_with("  pull request #7 closed without merging"),
        "{listing}"
    );
    assert!(!listing.contains(PR_URL), "{listing}");
}

#[test]
fn reviews_a_worktree_whose_pull_request_is_open() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.gh(true, &[("OPEN", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(line.ends_with("  pull request #7 open"), "{listing}");
    assert!(!listing.contains(PR_URL), "{listing}");
}

#[test]
fn a_merged_pull_request_wins_over_a_closed_one_for_the_same_commit() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    let sha = head(&worktree);
    fixture.gh(
        true,
        &[
            ("CLOSED", &sha, "https://github.com/acme/app/pull/6"),
            ("MERGED", &sha, PR_URL),
        ],
    );

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Remove"), &worktree);
}

#[test]
fn reports_once_that_gh_is_not_installed_with_the_worktrees_affected() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    idle_worktree_ahead(&fixture, &repo, "one");
    idle_worktree_ahead(&fixture, &repo, "two");
    fixture.idle_worktree(&repo, "landed");

    let listing = fixture.listing();

    assert_eq!(
        skipped_checks(&listing),
        [
            "  pull request check: can't find gh",
            "    2 worktrees stay under Review",
            "    hint: install gh from https://cli.github.com or add it to PATH, then run balai again",
        ],
        "{listing}"
    );
}

#[test]
fn checks_the_gh_login_once_per_run_and_reports_it() {
    let fixture = Fixture::new();
    let app = fixture.github_repo("app");
    idle_worktree_ahead(&fixture, &app, "one");
    let lib = fixture.github_repo("lib");
    idle_worktree_ahead(&fixture, &lib, "two");
    fixture.gh(false, &[]);

    let listing = fixture.listing();

    assert_eq!(
        skipped_checks(&listing),
        [
            "  pull request check: gh can't confirm a login to github.com",
            "    2 worktrees stay under Review",
            "    hint: run gh auth login, then run balai again",
        ],
        "{listing}"
    );
    assert_eq!(
        fixture.gh_calls(),
        ["auth status --active --hostname github.com"]
    );
}

#[test]
fn reports_a_gh_too_old_for_the_active_account_check() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.write_script("gh", "echo 'unknown flag: --active' >&2\nexit 1\n");

    let listing = fixture.listing();

    assert_eq!(
        skipped_checks(&listing),
        [
            "  pull request check: gh is older than 2.57",
            "    1 worktree stays under Review",
            "    hint: update gh the way you installed it, then run balai again",
        ],
        "{listing}"
    );
}

#[test]
fn reports_a_remote_that_is_not_github_as_a_skipped_check() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.gh(true, &[]);

    let listing = fixture.listing();

    assert_eq!(
        skipped_checks(&listing),
        [
            "  pull request check: remote isn't GitHub",
            "    1 worktree stays under Review",
        ],
        "{listing}"
    );
    line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(fixture.gh_calls().is_empty(), "{:?}", fixture.gh_calls());
}

#[test]
fn does_not_check_pull_requests_without_a_remote() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    idle_worktree_ahead(&fixture, &repo, "feature");

    let listing = fixture.listing();

    assert!(section(&listing, "Skipped checks").is_empty(), "{listing}");
}

#[test]
fn does_not_ask_gh_about_a_worktree_in_the_default_branch() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = fixture.idle_worktree(&repo, "landed");
    fixture.gh(true, &[]);

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Remove"), &worktree);
    assert!(fixture.gh_calls().is_empty(), "{:?}", fixture.gh_calls());
}

#[test]
fn does_not_check_pull_requests_for_a_detached_worktree() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = fixture.worktrees().join("detached");
    run(git(&repo, &["worktree", "add", "-q", "--detach"]).arg(&worktree));
    commit(&worktree, "work.txt");
    age_worktree(&worktree);
    fixture.gh(true, &[("MERGED", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(section(&listing, "Skipped checks").is_empty(), "{listing}");
    assert!(fixture.gh_calls().is_empty(), "{:?}", fixture.gh_calls());
}

/// Returns `None` when this git can't store a non-UTF-8 ref.
fn non_utf8_worktree(fixture: &Fixture, repo: &Path) -> Option<PathBuf> {
    let migrated = git(repo, &["refs", "migrate", "--ref-format=reftable"])
        .output()
        .expect("git runs");
    if !migrated.status.success() {
        eprintln!("skipped: a non-UTF-8 ref needs the reftable backend (git 2.46 or newer)");
        return None;
    }
    let path = fixture.worktrees().join("feature");
    run(git(repo, &["worktree", "add", "-q", "-b"])
        .arg(OsStr::from_bytes(b"feature-\xff"))
        .arg(&path));
    Some(path)
}

const NON_UTF8_CHECK: [&str; 3] = [
    "  pull request check: branch name isn't valid UTF-8",
    "    1 worktree stays under Review",
    "    hint: rename the branch with git branch -m, then run balai again",
];

#[test]
fn skips_the_pull_request_check_for_a_branch_name_that_is_not_utf8() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let Some(worktree) = non_utf8_worktree(&fixture, &repo) else {
        return;
    };
    commit(&worktree, "work.txt");
    age_worktree(&worktree);
    fixture.gh(true, &[("MERGED", &head(&worktree), PR_URL)]);

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert!(output.status.success(), "{listing}");
    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(line.contains("not in the default branch"), "{listing}");
    assert_eq!(
        section(&listing, "Skipped checks")
            .lines()
            .collect::<Vec<_>>(),
        NON_UTF8_CHECK,
        "{listing}"
    );
    assert!(fixture.gh_calls().is_empty(), "{:?}", fixture.gh_calls());
}

#[test]
fn names_the_branch_not_gh_when_both_stop_the_pull_request_check() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let Some(worktree) = non_utf8_worktree(&fixture, &repo) else {
        return;
    };
    commit(&worktree, "work.txt");
    age_worktree(&worktree);

    let listing = fixture.listing();

    assert_eq!(
        section(&listing, "Skipped checks")
            .lines()
            .collect::<Vec<_>>(),
        NON_UTF8_CHECK,
        "{listing}"
    );
}

#[test]
fn removes_a_landed_worktree_on_a_non_utf8_branch_without_a_skipped_check() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let Some(worktree) = non_utf8_worktree(&fixture, &repo) else {
        return;
    };
    age_worktree(&worktree);
    fixture.gh(true, &[]);

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Remove"), &worktree);
    assert!(section(&listing, "Skipped checks").is_empty(), "{listing}");
    assert!(fixture.gh_calls().is_empty(), "{:?}", fixture.gh_calls());
}

fn break_github_fetch(repo: &Path) {
    run(&mut git(
        repo,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:acme/missing.git",
        ],
    ));
}

#[test]
fn a_merged_pull_request_lands_a_worktree_whose_fetch_failed() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    break_github_fetch(&repo);
    fixture.gh(true, &[("MERGED", &head(&worktree), PR_URL)]);

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    line_for(&fixture, section(&listing, "Remove"), &worktree);
    assert_failed_fetch(&listing);
}

#[test]
fn a_merged_pull_request_lands_a_worktree_on_the_default_branch_whose_fetch_failed() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    run(&mut git(
        &repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/trunk",
        ],
    ));
    let worktree = idle_worktree_ahead(&fixture, &repo, "trunk");
    break_github_fetch(&repo);
    fixture.gh(true, &[("MERGED", &head(&worktree), PR_URL)]);

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    line_for(&fixture, section(&listing, "Remove"), &worktree);
    assert_failed_fetch(&listing);
}

#[test]
fn keeps_the_fetch_failure_beside_an_open_pull_request() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    break_github_fetch(&repo);
    fixture.gh(true, &[("OPEN", &head(&worktree), PR_URL)]);

    let listing = text(&fixture.dry_run().stdout);

    let line = line_for(&fixture, section(&listing, "Review"), &worktree);
    assert!(
        line.ends_with("  fetch failed, pull request #7 open"),
        "{listing}"
    );
}

#[test]
fn leaves_out_a_worktree_with_a_deleted_tracked_file() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::remove_file(worktree.join("README.md")).expect("delete tracked file");

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn leaves_out_a_worktree_with_a_renamed_tracked_file() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::rename(worktree.join("README.md"), worktree.join("OLD.md")).expect("rename");

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn leaves_out_a_worktree_whose_tracked_folder_became_a_file() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktree(&repo, "feature");
    fs::create_dir(worktree.join("dir")).expect("dir");
    fs::write(worktree.join("dir/file"), "a\n").expect("tracked file");
    run(&mut git(&worktree, &["add", "dir"]));
    run(&mut git(&worktree, &["commit", "-q", "-m", "dir"]));
    age_worktree(&worktree);
    fs::remove_dir_all(worktree.join("dir")).expect("remove dir");
    fs::write(worktree.join("dir"), "now a file\n").expect("file in its place");

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn reports_a_broken_checkout_lists_the_others_and_exits_1() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    let broken = fixture.projects().join("broken");
    fs::create_dir(&broken).expect("broken dir");
    fs::write(
        broken.join(".git"),
        "gitdir: /nowhere/.git/worktrees/broken\n",
    )
    .expect(".git file");

    let output = fixture.dry_run();

    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains(&fixture.shown(&worktree)), "{stdout}");
    let failed = stdout
        .split("Failed")
        .nth(1)
        .unwrap_or_else(|| panic!("no failed section in:\n{stdout}"));
    assert!(failed.contains(&broken.display().to_string()), "{stdout}");
}

#[test]
fn ignores_a_root_that_is_itself_a_checkout() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fixture.write_config(&format!("roots = [{repo:?}]\n"));

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn reports_missing_git_as_a_skipped_check() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    fixture.idle_worktree(&repo, "feature");
    let empty_path = fixture.root.join("empty-path");
    fs::create_dir(&empty_path).expect("empty PATH dir");

    let output = fixture
        .dry_run_command()
        .env("PATH", &empty_path)
        .output()
        .expect("balai runs");

    let stdout = text(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    let skipped = stdout
        .split("Skipped checks")
        .nth(1)
        .unwrap_or_else(|| panic!("no skipped checks section in:\n{stdout}"));
    assert!(skipped.contains("git"), "{stdout}");
}

#[test]
fn leaves_out_a_worktree_whose_tracked_folder_was_deleted() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktree(&repo, "feature");
    fs::create_dir_all(worktree.join("dir/sub")).expect("dirs");
    fs::write(worktree.join("dir/sub/file"), "a\n").expect("tracked file");
    run(&mut git(&worktree, &["add", "dir"]));
    run(&mut git(&worktree, &["commit", "-q", "-m", "dir"]));
    age_worktree(&worktree);
    fs::remove_dir_all(worktree.join("dir/sub")).expect("remove sub");

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn lists_a_worktree_whose_tracked_file_was_deleted_before_the_idle_period() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktree(&repo, "feature");
    fs::remove_file(worktree.join("README.md")).expect("delete tracked file");
    age_worktree(&worktree);

    let listing = fixture.listing();

    assert!(listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn ignores_a_root_that_is_a_checkout_with_an_upper_case_git_folder() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::rename(repo.join(".git"), repo.join(".GIT")).expect("rename .git");
    fixture.write_config(&format!("roots = [{repo:?}]\n"));

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn writes_no_escape_or_carriage_return_to_files() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    fixture.idle_worktree(&repo, "landed");
    let broken = fixture.idle_worktree(&repo, "broken");
    fs::write(git_dir(&broken).join("index"), "not an index").expect("corrupt index");
    let stdout = fixture.root.join("stdout.txt");
    let stderr = fixture.root.join("stderr.txt");

    let status = fixture
        .dry_run_command()
        .env("TERM", "xterm-256color")
        .env("CLICOLOR", "1")
        .env("CI", "true")
        .stdout(File::create(&stdout).expect("stdout file"))
        .stderr(File::create(&stderr).expect("stderr file"))
        .status()
        .expect("balai runs");

    let written = fs::read_to_string(&stdout).expect("stdout")
        + &fs::read_to_string(&stderr).expect("stderr");
    assert_eq!(status.code(), Some(1), "{written}");
    assert!(
        written.starts_with("Remove 1 landed worktree (") && written.contains("\nFailed\n"),
        "{written}"
    );
    assert!(!written.contains(['\x1b', '\r']), "{written:?}");
}

#[test]
fn keeps_control_characters_in_paths_with_colour_off() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let plain = fixture.idle_worktree(&repo, "feature");
    let with_delete = fixture.worktrees().join("fea\x7fture");
    run(git(&repo, &["worktree", "add", "-q", "-b", "fea-ture"]).arg(&with_delete));
    age_worktree(&with_delete);

    let output = fixture
        .dry_run_command()
        .env("NO_COLOR", "1")
        .output()
        .expect("balai runs");

    let listing = text(&output.stdout);
    let remove = section(&listing, "Remove");
    line_for(&fixture, remove, &plain);
    line_for(&fixture, remove, &with_delete);
}

#[test]
fn groups_rows_by_repository_with_the_branch_size_and_folder() {
    let fixture = Fixture::new();
    let app = fixture.repo("app");
    let lib = fixture.repo("lib");
    fixture.idle_worktree(&app, "feature");
    fixture.idle_worktree(&lib, "fix/size");

    let listing = fixture.listing();

    let heading = listing.lines().next().expect("a heading");
    assert!(
        heading.starts_with("Remove 2 landed worktrees (")
            && heading.ends_with(") and delete 2 branches"),
        "{listing}"
    );
    let rows: Vec<&str> = section(&listing, "Remove").lines().collect();
    assert_eq!(rows.len(), 6, "{listing}");
    assert_eq!(rows[0], "  app", "{listing}");
    assert!(rows[1].starts_with("    feature   "), "{listing}");
    assert_eq!(rows[2], "      ~/worktrees/feature", "{listing}");
    assert_eq!(rows[3], "  lib", "{listing}");
    assert!(rows[4].starts_with("    fix/size  "), "{listing}");
    assert_eq!(rows[5], "      ~/worktrees/fix/size", "{listing}");
    assert_eq!(rows[1].len(), rows[4].len(), "sizes align right: {listing}");
}

#[test]
fn names_two_repositories_with_the_same_folder_name_by_their_paths() {
    let fixture = Fixture::new();
    let mine = fixture.repo("app");
    let other = fixture.root.join("other");
    let theirs = other.join("app");
    init_repo(&theirs);
    fixture.idle_worktree(&mine, "one");
    fixture.idle_worktree(&theirs, "two");
    fixture.write_config(&format!("roots = [{:?}, {other:?}]\n", fixture.projects()));

    let listing = fixture.listing();

    let lines: Vec<&str> = listing.lines().collect();
    assert!(
        lines.contains(&format!("  {}", mine.display()).as_str()),
        "{listing}"
    );
    assert!(
        lines.contains(&format!("  {}", theirs.display()).as_str()),
        "{listing}"
    );
}

#[test]
fn labels_a_detached_head_and_counts_no_branch_for_it() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktrees().join("detached");
    run(git(&repo, &["worktree", "add", "-q", "--detach"]).arg(&worktree));
    age_worktree(&worktree);

    let listing = fixture.listing();

    let row = line_for(&fixture, section(&listing, "Remove"), &worktree);
    assert!(row.starts_with("    (detached HEAD)  "), "{listing}");
    let heading = listing.lines().next().expect("a heading");
    assert!(
        heading.starts_with("Remove 1 landed worktree (") && heading.ends_with(')'),
        "{listing}"
    );
}

#[test]
fn says_a_default_branch_remove_row_keeps_its_branch_and_leaves_it_out_of_the_count() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    run(&mut git(&repo, &["switch", "-q", "-c", "other"]));
    let on_main = fixture.worktrees().join("main");
    run(git(&repo, &["worktree", "add", "-q"])
        .arg(&on_main)
        .arg("main"));
    age_worktree(&on_main);
    fixture.idle_worktree(&repo, "feature");

    let listing = fixture.listing();

    let row = line_for(&fixture, section(&listing, "Remove"), &on_main);
    assert!(
        row.starts_with("    main  ") && row.ends_with("  keeps the branch (default branch)"),
        "{listing}"
    );
    let heading = listing.lines().next().expect("a heading");
    assert!(
        heading.starts_with("Remove 2 landed worktrees (")
            && heading.ends_with(") and delete 1 branch"),
        "{listing}"
    );
}

#[test]
fn lists_stale_records_by_repository_in_the_remove_section() {
    let fixture = Fixture::new();
    let app = fixture.repo("app");
    let lib = fixture.repo("lib");
    fixture.idle_worktree(&app, "feature");
    for (repo, name) in [(&app, "gone-app"), (&lib, "gone-lib")] {
        let gone = fixture.idle_worktree(repo, name);
        fs::remove_dir_all(&gone).expect("remove worktree folder");
    }

    let listing = fixture.listing();

    let heading = listing.lines().next().expect("a heading");
    assert!(
        heading.starts_with("Remove 1 landed worktree (")
            && heading.ends_with("), delete 1 branch and prune stale records in 2 repositories"),
        "{listing}"
    );
    assert!(
        section(&listing, "Remove").ends_with(
            "  Stale records\n    app\n      ~/worktrees/gone-app\n    lib\n      ~/worktrees/gone-lib\n"
        ),
        "{listing}"
    );
}

/// What a dry run wrote on stderr, with its lines joined by spaces.
fn footer(output: &std::process::Output) -> String {
    let stderr = text(&output.stderr);
    assert!(
        stderr.lines().all(|line| line.chars().count() <= 80),
        "{stderr}"
    );
    assert!(!text(&output.stdout).contains("Dry run"), "on stdout");
    stderr.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn a_dry_run_names_every_part_the_command_would_do() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    fixture.idle_worktree(&repo, "landed");
    let gone = fixture.idle_worktree(&repo, "gone");
    fs::remove_dir_all(&gone).expect("remove worktree folder");
    let work = fixture.worktree(&repo, "work");
    commit(&work, "work.txt");
    age_worktree(&work);

    let output = fixture.dry_run();

    assert!(text(&output.stderr).starts_with('\n'), "{output:?}");
    assert_eq!(
        footer(&output),
        "Dry run: nothing removed. Run balai clean to remove 1 worktree, \
prune stale records in 1 repository and review 1."
    );
}

#[test]
fn a_dry_run_names_only_the_parts_that_apply() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    fixture.idle_worktree(&repo, "one");
    fixture.idle_worktree(&repo, "two");

    let output = fixture.dry_run();

    assert_eq!(
        footer(&output),
        "Dry run: nothing removed. Run balai clean to remove 2 worktrees."
    );
}

#[test]
fn a_dry_run_with_only_a_review_names_the_review() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let work = fixture.worktree(&repo, "work");
    commit(&work, "work.txt");
    age_worktree(&work);

    let output = fixture.dry_run();

    assert_eq!(
        footer(&output),
        "Dry run: nothing removed. Run balai clean to review 1."
    );
}
