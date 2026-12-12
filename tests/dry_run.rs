mod fixture;
mod pty;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use fixture::*;
use pty::assert_snapshot;

/// The first lines of every dry run's plan.
const TITLE: &str = "Clean  dry run, nothing will be removed\n";

/// The plan after its title and the blank line under it.
fn body(listing: &str) -> &str {
    listing
        .strip_prefix(TITLE)
        .and_then(|rest| rest.strip_prefix('\n'))
        .unwrap_or_else(|| panic!("no title on:\n{listing}"))
}

/// The lines under a section heading, up to the next blank line.
fn section<'a>(listing: &'a str, title: &str) -> &'a str {
    let is_heading = |line: &str| {
        let line = ["+ ", "? ", "- "]
            .iter()
            .find_map(|mark| line.strip_prefix(mark))
            .unwrap_or(line);
        line == title
            || line
                .strip_prefix(title)
                .and_then(|rest| rest.strip_prefix(' '))
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            || (title == "Remove"
                && line.starts_with("Clean up git's records of deleted worktrees in "))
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

/// The row above the worktree's folder line outside Failed, or a line naming the path.
fn line_for(fixture: &Fixture, text: &str, path: &Path) -> String {
    let lines: Vec<&str> = text.lines().take_while(|line| *line != "Failed").collect();
    let folder = fixture.shown(path);
    if let Some(index) = lines.iter().position(|line| line.trim() == folder) {
        let row = index
            .checked_sub(1)
            .unwrap_or_else(|| panic!("no row above {folder:?} in:\n{text}"));
        return lines[row].to_owned();
    }
    let path = path.display().to_string();
    lines
        .iter()
        .find(|line| line.contains(&path))
        .unwrap_or_else(|| panic!("{path} missing from:\n{text}"))
        .to_string()
}

/// The plan with each size replaced by `<size>`, two spaces before a size in a row.
fn without_sizes(plan: &str) -> String {
    let is_number =
        |word: &str| !word.is_empty() && word.chars().all(|c| c.is_ascii_digit() || c == '.');
    let after_unit = |word: &str| {
        ["kB", "MB", "GB", "B"]
            .iter()
            .find_map(|unit| word.strip_prefix(unit))
            .filter(|rest| rest.chars().all(|c| c == ')' || c == ','))
            .map(str::to_owned)
    };
    plan.lines()
        .map(|line| {
            let words: Vec<&str> = line.split(' ').collect();
            let mut kept: Vec<String> = Vec::new();
            let mut index = 0;
            while index < words.len() {
                let word = words[index];
                let rest = words.get(index + 1).and_then(|unit| after_unit(unit));
                match rest {
                    Some(rest) if is_number(word.trim_start_matches('(')) => {
                        if word.starts_with('(') {
                            kept.push(format!("(<size>{rest}"));
                        } else {
                            while kept.last().is_some_and(String::is_empty) {
                                kept.pop();
                            }
                            kept.push(String::new());
                            kept.push(format!("<size>{rest}"));
                        }
                        index += 2;
                    }
                    _ => {
                        kept.push(word.to_owned());
                        index += 1;
                    }
                }
            }
            kept.join(" ") + "\n"
        })
        .collect()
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

/// The lines of the Failed entry whose folder line names the worktree at `path`.
fn failed_worktree(fixture: &Fixture, listing: &str, path: &Path) -> Vec<String> {
    let folder = format!("    {}", fixture.shown(path));
    let failed: Vec<&str> = section(listing, "Failed").lines().collect();
    let at = failed
        .iter()
        .position(|line| *line == folder)
        .unwrap_or_else(|| panic!("no Failed entry with {folder:?} in:\n{listing}"));
    let start = failed[..at]
        .iter()
        .rposition(|line| line.starts_with("  x "))
        .unwrap_or_else(|| panic!("no entry line above {folder:?} in:\n{listing}"));
    let end = failed[at..]
        .iter()
        .position(|line| line.starts_with("  x "))
        .map_or(failed.len(), |next| at + next);
    failed[start..end]
        .iter()
        .map(|&line| line.to_owned())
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

/// The lines of the Couldn't check section.
fn skipped_checks(listing: &str) -> Vec<&str> {
    section(listing, "Couldn't check").lines().collect()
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

/// The size after the plan's first heading, such as `44.9 MB` in `+ Would remove 4 merged worktrees  44.9 MB · deletes 4 branches`.
fn first_heading_size(listing: &str) -> &str {
    let heading = body(listing).lines().next().expect("a heading");
    let (_, details) = heading.split_once("  ").expect("details after the heading");
    details.split(" · ").next().expect("a size")
}

#[test]
fn lists_an_idle_worktree_with_its_size_and_the_total_in_the_heading() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Would remove"), &worktree);
    assert!(line.ends_with(" kB") || line.ends_with(" B"), "{listing}");
    let heading = body(&listing).lines().next().expect("a heading");
    assert!(
        heading.starts_with("+ Would remove 1 merged worktree  ") && heading.contains(" kB"),
        "{listing}"
    );
    let size = first_heading_size(&listing);
    assert!(
        listing.ends_with(&format!("\n\nTotal  {size}\n")),
        "{listing}"
    );
}

#[test]
fn a_plan_with_two_measured_targets_ends_with_their_total() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    fixture.idle_worktree(&repo, "feature");
    fixture.home_file(".codex/.tmp/git-old/HEAD", FIFTEEN_DAYS);

    let listing = fixture.listing();

    assert!(
        listing.contains("\n+ Would remove 1 Codex temporary checkout  "),
        "{listing}"
    );
    let total = listing
        .strip_suffix('\n')
        .and_then(|rest| rest.rsplit_once("\n\nTotal  "))
        .map(|(_, total)| total)
        .unwrap_or_else(|| panic!("no total at the end of:\n{listing}"));
    assert!(
        total.ends_with(" kB") && !total.starts_with("at least"),
        "{listing}"
    );
}

#[test]
fn a_command_target_in_the_plan_makes_the_total_a_lower_bound() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    fixture.idle_worktree(&repo, "feature");
    fixture.write_script(
        "brew",
        "echo \"==> Would autoremove 1 unneeded formula:\"\n",
    );

    let listing = fixture.listing();

    let size = first_heading_size(&listing);
    assert!(
        listing.contains("\n+ Would run brew autoremove  size unknown until it runs\n"),
        "{listing}"
    );
    assert!(
        listing.ends_with(&format!("\n\nTotal  at least {size}\n")),
        "{listing}"
    );
}

#[test]
fn lists_merged_worktrees_with_submodules_git_wont_remove_as_reviews() {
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

    let remove = section(&listing, "Would remove");
    let review = section(&listing, "Decide on");
    line_for(&fixture, remove, &uninitialized);
    for worktree in [&initialized, &populated] {
        assert!(!remove.contains(&fixture.shown(worktree)), "{listing}");
        assert!(
            line_for(&fixture, review, worktree).contains("* submodules"),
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
fn plans_recently_used_worktrees_without_launching_git_in_them() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktrees: Vec<PathBuf> = (0..50)
        .map(|number| fixture.worktree(&repo, &format!("recent-{number}")))
        .collect();
    let log = fixture.log_git_calls();

    let listing = fixture.listing();

    assert!(
        body(&listing).starts_with("Nothing to clean. "),
        "{listing}"
    );
    let calls = fs::read_to_string(log).expect("git call log");
    for worktree in &worktrees {
        assert_eq!(calls_in(&calls, worktree), Vec::<&str>::new(), "{calls}");
    }
}

/// An idle worktree whose index git cannot read, with a recent HEAD.
fn recent_worktree_with_a_corrupt_index(fixture: &Fixture, repo: &Path) -> PathBuf {
    let worktree = fixture.idle_worktree(repo, "broken");
    let git_dir = git_dir(&worktree);
    let index = git_dir.join("index");
    fs::write(&index, "not an index").expect("corrupt index");
    age(&index);
    File::open(git_dir.join("HEAD"))
        .expect("open HEAD")
        .set_modified(SystemTime::now())
        .expect("touch HEAD");
    worktree
}

#[test]
fn leaves_out_a_recently_used_worktree_with_a_corrupt_index_without_launching_git_in_it() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = recent_worktree_with_a_corrupt_index(&fixture, &repo);
    let log = fixture.log_git_calls();

    let output = fixture.dry_run();

    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(!stdout.contains("Failed"), "{stdout}");
    assert!(!stdout.contains(&fixture.shown(&worktree)), "{stdout}");
    let calls = fs::read_to_string(log).expect("git call log");
    assert_eq!(calls_in(&calls, &worktree), Vec::<&str>::new(), "{calls}");
}

#[test]
fn fails_a_worktree_whose_git_state_cannot_be_read() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    let logs = git_dir(&worktree).join("logs");
    fs::set_permissions(&logs, fs::Permissions::from_mode(0o000)).expect("lock logs");

    let output = fixture.dry_run();

    fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).expect("unlock logs");
    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    failed_worktree(&fixture, &stdout, &worktree);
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
fn measures_a_deep_folder_exactly_under_a_low_open_file_limit() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    let deepest: PathBuf = ["ignored"]
        .into_iter()
        .chain(["d"; 300])
        .fold(worktree.clone(), |path, name| path.join(name));
    fs::create_dir_all(&deepest).expect("deep folders");

    let output = under_a_low_open_file_limit(fixture.dry_run_command())
        .output()
        .expect("balai runs");

    assert!(output.status.success(), "{}", text(&output.stderr));
    let listing = text(&output.stdout);
    assert!(
        !line_for(&fixture, &listing, &worktree).contains("at least"),
        "{listing}"
    );
}

/// `command` run with at most 256 open files, the macOS default.
fn under_a_low_open_file_limit(command: Command) -> Command {
    let mut limited = Command::new("/bin/sh");
    limited
        .args(["-c", "ulimit -n 256 && exec \"$@\"", "sh"])
        .arg(command.get_program())
        .args(command.get_args());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => limited.env(name, value),
            None => limited.env_remove(name),
        };
    }
    limited
}

#[test]
fn lists_a_locked_worktree_as_skipped() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    run(git(&repo, &["worktree", "lock", "--reason", "on a USB drive"]).arg(&worktree));

    let listing = fixture.listing();

    let skipped = listing
        .split("- Leave ")
        .nth(1)
        .unwrap_or_else(|| panic!("no skipped section in:\n{listing}"));
    assert!(skipped.contains(&fixture.shown(&worktree)), "{listing}");
    assert!(skipped.contains("locked"), "{listing}");
    assert!(section(&listing, "Would remove").is_empty(), "{listing}");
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
        body(&listing)
            .starts_with("+ Would clean up git's records of deleted worktrees in 1 repository\n  Records of deleted worktrees\n    app\n"),
        "{listing}"
    );
    assert!(record.exists(), "the dry run pruned the record");
}

#[test]
fn changes_nothing_on_disk_but_what_the_fetch_brings() {
    let fixture = Fixture::new();
    let (_, app) = fixture.cloned_repo("app", "main");
    let (lib_upstream, lib) = fixture.cloned_repo("lib", "main");
    let dep = fixture.root.join("upstream/dep");
    init_repo(&dep);
    add_submodule(&lib_upstream, &dep, "dep");
    run(&mut git(&lib_upstream, &["commit", "-q", "-m", "dep"]));
    run(&mut git(&lib, &["pull", "-q"]));
    init_submodule(&lib, "dep");
    for (repo, idle) in [(&app, "app-idle"), (&lib, "lib-idle")] {
        run(&mut git(repo, &["fetch", "-q"]));
        fixture.idle_worktree(repo, idle);
    }
    fixture.worktree(&app, "busy");
    let gone = fixture.idle_worktree(&app, "gone");
    fs::remove_dir_all(&gone).expect("remove worktree folder");
    commit(&dep, "new.txt");
    run(&mut git(&lib_upstream.join("dep"), &["pull", "-q"]));
    commit(&lib_upstream, "new.txt");
    let mut before = BTreeMap::new();
    snapshot(&fixture.root, &mut before);

    fixture.listing();

    let mut after = BTreeMap::new();
    snapshot(&fixture.root, &mut after);
    let removed: Vec<&PathBuf> = before
        .keys()
        .filter(|path| !after.contains_key(*path))
        .collect();
    assert!(removed.is_empty(), "{removed:?}");
    let lib_git = lib.join(".git");
    let fetched = [
        lib_git.join("FETCH_HEAD"),
        lib_git.join("refs/remotes/origin/main"),
        lib_git.join("logs/refs/remotes/origin/main"),
    ];
    let unexpected: Vec<&PathBuf> = after
        .iter()
        .filter(|(path, file)| before.get(*path) != Some(file))
        .map(|(path, _)| path)
        .filter(|path| {
            let added = !before.contains_key(*path);
            let is_folder = path.is_dir();
            !(*path == &app.join(".git/FETCH_HEAD")
                || fetched.contains(path)
                || fetched
                    .iter()
                    .any(|file| file.starts_with(path) && is_folder)
                || (path.starts_with(lib_git.join("objects")) && (added || is_folder)))
        })
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");
    assert_eq!(
        run(&mut git(&lib, &["rev-parse", "refs/remotes/origin/main"])),
        run(&mut git(&lib_upstream, &["rev-parse", "HEAD"]))
    );
}

#[test]
fn finds_repositories_one_level_below_each_scan_folder() {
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
fn lists_each_worktree_once_when_a_scan_folder_also_holds_a_linked_worktree() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fixture.write_config(&format!(
        "scan_folders = [{:?}, {:?}]\n",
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

/// The repository of each row of an untagged plan section, once per run of rows.
fn repository_labels(section: &str) -> Vec<&str> {
    let mut labels: Vec<&str> = section
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter(|row| !row.starts_with([' ', '~', '/']) && row.contains("  "))
        .filter_map(|row| row.split("  ").next())
        .collect();
    labels.dedup();
    labels
}

#[test]
fn plans_a_repository_under_its_main_checkout_when_a_linked_worktree_sorts_first() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let main = code.join("b-main");
    init_repo(&main);
    let feature = idle_worktree_at(&main, &code.join("a-feature"), "a-feature");
    let log = fixture.log_git_calls();

    let listing = fixture.listing();

    let remove = section(&listing, "Would remove");
    line_for(&fixture, remove, &feature);
    assert_eq!(repository_labels(remove), ["b-main"], "{listing}");
    let calls = fs::read_to_string(log).expect("git call log");
    assert!(
        calls_in(&calls, &main).contains(&"worktree list --porcelain -z"),
        "{calls}"
    );
    assert!(
        !calls_in(&calls, &feature).contains(&"worktree list --porcelain -z"),
        "{calls}"
    );
}

#[test]
fn lists_no_worktrees_of_a_repository_without_linked_worktrees() {
    let fixture = Fixture::new();
    let alone = fixture.repo("alone");
    let repo = fixture.repo("app");
    fixture.idle_worktree(&repo, "feature");
    let log = fixture.log_git_calls();

    fixture.listing();

    let calls = fs::read_to_string(log).expect("git call log");
    assert_eq!(
        calls_in(&calls, &alone),
        ["rev-parse --path-format=absolute --git-common-dir"],
        "{calls}"
    );
    assert!(
        calls_in(&calls, &repo).contains(&"worktree list --porcelain -z"),
        "{calls}"
    );
}

#[test]
fn resolves_the_folders_under_a_scan_folder_at_once_and_keeps_their_sorted_order() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let main = code.join("c-main");
    init_repo(&main);
    let feature = idle_worktree_at(&main, &code.join("a-feature"), "a-feature");
    let broken = code.join("b-broken");
    fs::create_dir_all(&broken).expect("broken checkout");
    fs::write(broken.join(".git"), "gitdir: /nowhere\n").expect("broken .git");
    let other = code.join("b-other");
    init_repo(&other);
    let other_feature = idle_worktree_at(&other, &code.join("b-other-feature"), "b-other-feature");
    let resolutions = fixture.trace_git("--git-common-dir", "0.3");

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    let remove = section(&listing, "Would remove");
    assert_eq!(
        repository_labels(remove),
        ["c-main", "b-other"],
        "{listing}"
    );
    line_for(&fixture, remove, &feature);
    line_for(&fixture, remove, &other_feature);
    failed_entry(&listing, "b-broken: ");
    let resolutions = events(&resolutions);
    assert_eq!(resolutions.len(), 10, "{resolutions:?}");
    assert_eq!(peak(&resolutions), 5, "{resolutions:?}");
}

#[test]
fn plans_the_worktrees_of_a_bare_repository_under_its_folder_when_a_linked_worktree_sorts_first() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let source = fixture.root.join("source");
    init_repo(&source);
    let bare = code.join("app.git");
    run(&mut git(
        &code,
        &["init", "-q", "--bare", "-b", "main", "app.git"],
    ));
    run(git(&source, &["push", "-q"]).arg(&bare).arg("main"));
    let feature = idle_worktree_at(&bare, &code.join("a-feature"), "a-feature");

    let listing = fixture.listing();

    let remove = section(&listing, "Would remove");
    line_for(&fixture, remove, &feature);
    assert_eq!(repository_labels(remove), ["app.git"], "{listing}");
}

#[test]
fn plans_the_worktrees_under_the_scan_folders_of_a_main_checkout_outside_them() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let main = fixture.projects().join("app");
    init_repo(&main);
    let feature = idle_worktree_at(&main, &code.join("feature"), "feature");

    let listing = fixture.listing();

    let remove = section(&listing, "Would remove");
    line_for(&fixture, remove, &feature);
    assert_eq!(repository_labels(remove), ["app"], "{listing}");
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
        "scan_folders = [{:?}, {other:?}]\n\n[targets.worktrees]\nidle_days = 1\n",
        fixture.projects()
    ));

    let output = fixture.dry_run();

    assert_eq!(
        text(&output.stdout),
        format!(
            "{TITLE}\n\
Nothing to clean. 2 worktrees in 3 repositories under {} and ~/code,\n\
all used in the last 1 day.\n",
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
        .split("- Leave ")
        .nth(1)
        .unwrap_or_else(|| panic!("no skipped section in:\n{listing}"));
    assert!(skipped.contains(&fixture.shown(&worktree)), "{listing}");
    assert!(skipped.contains("folder missing"), "{listing}");
    assert!(
        !listing.contains("Records of deleted worktrees"),
        "{listing}"
    );
}

#[test]
fn reports_a_missing_scan_folder_as_a_skipped_check() {
    let fixture = Fixture::new();
    let missing = fixture.root.join("nowhere");
    fixture.write_config(&format!("scan_folders = [{missing:?}]\n"));

    let listing = fixture.listing();

    assert_eq!(
        skipped_checks(&listing),
        [
            format!("  folder not found: {}", missing.display()).as_str(),
            "    hint: fix scan_folders in ~/.config/balai/config.toml",
        ],
        "{listing}"
    );
}

#[test]
fn the_scan_folder_hint_names_the_config_under_xdg_config_home() {
    let fixture = Fixture::new();
    let config_home = fixture.root.join("home/dotfiles");
    fs::create_dir_all(config_home.join("balai")).expect("config dir");
    let missing = fixture.root.join("nowhere");
    fs::write(
        config_home.join("balai/config.toml"),
        format!("scan_folders = [{missing:?}]\n"),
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
        "    hint: fix scan_folders in ~/dotfiles/balai/config.toml",
        "{listing}"
    );
}

#[test]
fn reports_an_empty_scan_folder_next_to_a_good_one_and_exits_0() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    let empty = fixture.root.join("home/work");
    fs::create_dir_all(empty.join("not-a-repository")).expect("empty scan folder");
    fixture.write_config(&format!(
        "scan_folders = [{:?}, {empty:?}]\n",
        fixture.projects()
    ));

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert!(output.status.success(), "{listing}");
    line_for(&fixture, section(&listing, "Would remove"), &worktree);
    assert_eq!(
        skipped_checks(&listing),
        [
            "  no repositories 1 level down: ~/work",
            "    hint: if repositories sit deeper, set a depth for it in the config",
        ],
        "{listing}"
    );
}

#[test]
fn a_scan_folder_without_repositories_says_so_in_the_headline_and_exits_0() {
    let fixture = Fixture::new();
    let empty = fixture.root.join("home/empty");
    fs::create_dir_all(empty.join("not-a-repository")).expect("empty scan folder");
    fixture.write_config(&format!("scan_folders = [{empty:?}]\n"));

    let output = fixture.dry_run();

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "Clean  dry run, nothing will be removed\n\
         \n\
         No repositories found. Run balai setup to choose where to look.\n\
         \n\
         Couldn't check\n  \
         no repositories 1 level down: ~/empty\n    \
         hint: if repositories sit deeper, set a depth for it in the config\n"
    );
    assert_eq!(text(&output.stderr), "");
}

#[test]
fn does_not_report_a_scan_folder_that_holds_only_linked_worktrees() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fixture.write_config(&format!(
        "scan_folders = [{:?}, {:?}]\n",
        fixture.projects(),
        fixture.worktrees()
    ));

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Would remove"), &worktree);
    assert!(section(&listing, "Couldn't check").is_empty(), "{listing}");
}

/// A repository at `relative` under the home folder, with an idle worktree `name` in `~/worktrees`.
fn nested_repo_with_idle_worktree(fixture: &Fixture, relative: &str, name: &str) -> PathBuf {
    let repo = fixture.root.join("home").join(relative);
    init_repo(&repo);
    idle_worktree_at(&repo, &fixture.worktrees().join(name), name)
}

#[test]
fn finds_repositories_as_deep_as_the_scan_folder_depth() {
    let fixture = Fixture::new();
    let two = nested_repo_with_idle_worktree(&fixture, "deep/acme/app", "two");
    let four = nested_repo_with_idle_worktree(&fixture, "ghq/github.com/acme/infra/api", "four");
    fixture.write_config(
        "scan_folders = [{ path = \"~/deep\", depth = 2 }, { path = \"~/ghq\", depth = 4 }]\n",
    );

    let listing = fixture.listing();

    let remove = section(&listing, "Would remove");
    line_for(&fixture, remove, &two);
    line_for(&fixture, remove, &four);
    assert!(section(&listing, "Couldn't check").is_empty(), "{listing}");
}

#[test]
fn never_looks_inside_a_repository_it_found() {
    let fixture = Fixture::new();
    nested_repo_with_idle_worktree(&fixture, "deep/outer", "outer-feature");
    let inner =
        nested_repo_with_idle_worktree(&fixture, "deep/outer/vendor/inner", "inner-feature");
    fixture.write_config("scan_folders = [{ path = \"~/deep\", depth = 3 }]\n");

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&inner)), "{listing}");
}

#[test]
fn counts_a_repository_two_scan_folders_find_once() {
    let fixture = Fixture::new();
    let worktree = nested_repo_with_idle_worktree(&fixture, "deep/acme/app", "feature");
    fixture.write_config(
        "scan_folders = [{ path = \"~/deep\", depth = 2 }, \"~/deep/acme\", { path = \"~/deep\", depth = 3 }]\n",
    );

    let listing = fixture.listing();

    assert_eq!(
        listing.matches(&fixture.shown(&worktree)).count(),
        1,
        "{listing}"
    );
}

#[test]
fn repo_selects_a_repository_found_deep_under_a_scan_folder() {
    let fixture = Fixture::new();
    let worktree = nested_repo_with_idle_worktree(&fixture, "deep/acme/app", "feature");
    let other = nested_repo_with_idle_worktree(&fixture, "deep/acme/infra", "other");
    fixture.write_config("scan_folders = [{ path = \"~/deep\", depth = 2 }]\n");

    let output = dry_run_with(&fixture, &["--repo", "app"]);

    let listing = text(&output.stdout);
    assert!(output.status.success(), "{}", text(&output.stderr));
    line_for(&fixture, section(&listing, "Would remove"), &worktree);
    assert!(!listing.contains(&fixture.shown(&other)), "{listing}");
}

#[test]
fn reports_a_deep_scan_folder_without_repositories_at_any_level() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.root.join("home/deep/acme/not-a-repository"))
        .expect("empty scan folder");
    fixture.write_config("scan_folders = [{ path = \"~/deep\", depth = 2 }]\n");

    let listing = fixture.listing();

    assert_eq!(
        skipped_checks(&listing),
        [
            "  no repositories 2 levels down: ~/deep",
            "    hint: if repositories sit deeper, raise its depth in the config",
        ],
        "{listing}"
    );
}

#[test]
fn reports_a_missing_deep_scan_folder_as_not_found() {
    let fixture = Fixture::new();
    fixture.write_config("scan_folders = [{ path = \"~/nowhere\", depth = 3 }]\n");

    let listing = fixture.listing();

    assert_eq!(
        skipped_checks(&listing),
        [
            "  folder not found: ~/nowhere",
            "    hint: fix scan_folders in ~/.config/balai/config.toml",
        ],
        "{listing}"
    );
}

#[test]
fn a_scan_folder_whose_only_child_is_a_broken_checkout_fails_instead() {
    let fixture = Fixture::new();
    let broken = fixture.projects().join("broken");
    fs::create_dir_all(&broken).expect("broken checkout");
    fs::write(broken.join(".git"), "gitdir: /nowhere\n").expect("broken .git");

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    assert!(section(&listing, "Couldn't check").is_empty(), "{listing}");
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
    let index = git_dir(&broken).join("index");
    fs::write(&index, "not an index").expect("corrupt index");
    age(&index);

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
fn removes_a_merged_clean_worktree() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.idle_worktree(&repo, "feature");

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Would remove"), &worktree);
    assert!(section(&listing, "Decide on").is_empty(), "{listing}");
}

#[test]
fn reviews_a_worktree_that_is_not_in_the_default_branch() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.worktree(&repo, "feature");
    commit(&worktree, "work.txt");
    age_worktree(&worktree);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Decide on"), &worktree);
    assert!(line.contains("o not merged"), "{listing}");
    assert!(section(&listing, "Would remove").is_empty(), "{listing}");
}

#[test]
fn reviews_a_merged_worktree_with_changes_or_untracked_files() {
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

    let review = section(&listing, "Decide on");
    for worktree in [&changed, &untracked] {
        let line = line_for(&fixture, review, worktree);
        assert!(
            line.contains("* uncommitted") && line.ends_with("  merged"),
            "{listing}"
        );
    }
    assert!(section(&listing, "Would remove").is_empty(), "{listing}");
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
    let line = line_for(&fixture, section(&listing, "Decide on"), &worktree);
    assert!(line.contains("fetch failed"), "{listing}");
    assert!(section(&listing, "Would remove").is_empty(), "{listing}");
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
fn fetches_the_first_repository_alone_then_eight_at_once_and_calls_gh_one_at_a_time() {
    let fixture = Fixture::new();
    for index in 0..10 {
        let repo = fixture.github_repo(&format!("app{index}"));
        idle_worktree_ahead(&fixture, &repo, &format!("feature{index}"));
    }
    let fetches = fixture.trace_git("fetch", "0.5");
    let gh_calls = fixture.trace_gh();

    let output = fixture.dry_run();

    assert!(output.status.success(), "{}", text(&output.stderr));
    let fetches = events(&fetches);
    assert_eq!(
        fetches
            .iter()
            .filter(|event| event.starts_with("start"))
            .count(),
        10
    );
    assert_eq!(fetches[..2], ["start", "end"], "the first fetch ran alone");
    assert_eq!(peak(&fetches), 8, "{fetches:?}");
    let gh_calls = events(&gh_calls);
    assert_eq!(peak(&gh_calls), 1, "{gh_calls:?}");
    let count = |call: &str| gh_calls.iter().filter(|event| *event == call).count();
    assert_eq!(count("start auth status"), 1, "{gh_calls:?}");
    assert_eq!(count("start api graphql"), 10, "{gh_calls:?}");
}

#[test]
fn plans_failed_fetches_and_every_kind_of_worktree_with_reviews_by_risk() {
    let fixture = Fixture::new();
    let missing = fixture.root.join("missing");
    let (_, alpha) = fixture.cloned_repo("alpha", "main");
    fixture.idle_worktree(&alpha, "alpha-idle");
    run(git(&alpha, &["remote", "set-url", "origin"]).arg(&missing));
    let (_, bravo) = fixture.cloned_repo("bravo", "main");
    fixture.idle_worktree(&bravo, "bravo-merged");
    let dirty = fixture.worktree(&bravo, "bravo-dirty");
    fs::write(dirty.join("notes.txt"), "draft\n").expect("untracked file");
    age_worktree(&dirty);
    let locked = fixture.idle_worktree(&bravo, "bravo-locked");
    run(git(&bravo, &["worktree", "lock"]).arg(&locked));
    fixture.worktree(&bravo, "bravo-recent");
    let stale = fixture.idle_worktree(&bravo, "bravo-stale");
    fs::remove_dir_all(&stale).expect("remove worktree folder");
    let (_, charlie) = fixture.cloned_repo("charlie", "main");
    fixture.idle_worktree(&charlie, "charlie-idle");
    run(git(&charlie, &["remote", "set-url", "origin"]).arg(&missing));
    let (_, delta) = fixture.cloned_repo("delta", "main");
    idle_worktree_ahead(&fixture, &delta, "delta-ahead");

    let output = fixture.dry_run();

    let listing = text(&output.stdout).replace(&fixture.root.display().to_string(), "<root>");
    assert_eq!(output.status.code(), Some(1), "{listing}");
    let (plan, failed) = listing
        .split_once("\n\nFailed\n")
        .unwrap_or_else(|| panic!("no failed section in:\n{listing}"));
    assert_eq!(
        without_sizes(body(plan)),
        "\
+ Would remove 1 merged worktree
 <size> · and its branch · tidies git's records in 1 repository
  bravo  bravo-merged  <size>
  ~/worktrees/bravo-merged
  Records of deleted worktrees
    bravo
      ~/worktrees/bravo-stale

? Decide on 4 worktrees  <size>
  * uncommitted   bravo    bravo-dirty  <size>  merged
                  ~/worktrees/bravo-dirty
  o not merged    delta    delta-ahead  <size>  no PR check, local remote
                  ~/worktrees/delta-ahead
  x fetch failed  alpha    alpha-idle  <size>  no PR check, local remote
                  ~/worktrees/alpha-idle
  x fetch failed  charlie  charlie-idle  <size>  no PR check, local remote
                  ~/worktrees/charlie-idle

- Leave 1 worktree alone
  bravo  bravo-locked  locked
  ~/worktrees/bravo-locked

Not shown: 1 used in the last 3 days
"
    );
    let failures: Vec<&str> = failed
        .lines()
        .filter(|line| line.starts_with("  x "))
        .collect();
    assert_eq!(
        failures,
        [
            "  x alpha: can't fetch main from origin",
            "  x charlie: can't fetch main from origin",
        ]
    );
}

#[test]
fn skips_a_merged_worktree_outside_home() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let outside = fixture.root.join("elsewhere/feature");
    run(git(&repo, &["worktree", "add", "-q", "-b", "feature"]).arg(&outside));
    age_worktree(&outside);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Leave"), &outside);
    assert!(line.contains("outside your home folder"), "{listing}");
    assert!(section(&listing, "Would remove").is_empty(), "{listing}");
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
    fixture.gh(true, &[("feature", "MERGED", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Would remove"), &worktree);
    assert!(section(&listing, "Decide on").is_empty(), "{listing}");
}

impl Fixture {
    fn pull_request_lookups(&self) -> Vec<String> {
        self.gh_calls()
            .into_iter()
            .filter(|call| call.starts_with("api graphql"))
            .collect()
    }
}

#[test]
fn looks_up_every_branch_of_the_origin_repository_in_one_call() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let feature = idle_worktree_ahead(&fixture, &repo, "feature");
    let other = idle_worktree_ahead(&fixture, &repo, "other");
    run(&mut git(&repo, &["tag", "feature"]));
    fixture.gh(true, &[]);

    let listing = fixture.listing();

    for worktree in [&feature, &other] {
        let line = line_for(&fixture, section(&listing, "Decide on"), worktree);
        assert!(line.contains("o not merged"), "{listing}");
    }
    let lookups = fixture.pull_request_lookups();
    assert_eq!(lookups.len(), 1, "{lookups:?}");
    let lookup = &lookups[0];
    assert!(
        lookup.starts_with("api graphql --hostname github.com -f owner=acme -f name=app "),
        "{lookup}"
    );
    assert!(lookup.contains("-f b0=feature -f b1=other "), "{lookup}");
    assert!(lookup.contains("-f query=query("), "{lookup}");
    assert!(!lookup.contains("-F "), "{lookup}");
}

#[test]
fn matches_pull_requests_to_branch_names_gh_could_read_as_files_numbers_or_fields() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let names = ["@file", "123", "true", "a=b"];
    let worktrees: Vec<PathBuf> = names
        .iter()
        .map(|name| idle_worktree_ahead(&fixture, &repo, name))
        .collect();
    let heads: Vec<String> = worktrees.iter().map(|worktree| head(worktree)).collect();
    let pull_requests: Vec<(&str, &str, &str, &str)> = names
        .iter()
        .zip(&heads)
        .map(|(name, head)| (*name, "MERGED", head.as_str(), PR_URL))
        .collect();
    fixture.gh(true, &pull_requests);

    let listing = fixture.listing();

    for worktree in &worktrees {
        line_for(&fixture, section(&listing, "Would remove"), worktree);
    }
    let lookups = fixture.pull_request_lookups();
    assert_eq!(lookups.len(), 1, "{lookups:?}");
    assert_eq!(
        lookups[0].matches(" -f b").count(),
        names.len(),
        "{lookups:?}"
    );
    for name in names {
        assert!(lookups[0].contains(&format!("={name} -f ")), "{lookups:?}");
    }
}

#[test]
fn fails_the_worktrees_of_a_gh_call_that_prints_a_merged_pull_request_and_exits_1() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    let answer = format!(
        "{}\necho 'gh: Something went wrong' >&2\nexit 1",
        fixture.gh_answer()
    );
    fixture.gh_with_answer(
        true,
        &[("feature", "MERGED", &head(&worktree), PR_URL)],
        &answer,
    );

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    assert!(section(&listing, "Would remove").is_empty(), "{listing}");
    let entry = failed_worktree(&fixture, &listing, &worktree);
    assert!(entry[0].ends_with(" feature: gh failed"), "{listing}");
    assert_eq!(entry[2], "    gh: Something went wrong", "{listing}");
}

#[test]
fn fails_the_worktrees_of_a_gh_answer_without_its_last_page() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    let answer = format!("printf 'b0\\tMERGED\\t{}\\t{PR_URL}\\n'", head(&worktree));
    fixture.gh_with_answer(true, &[], &answer);

    let output = fixture.dry_run();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    assert!(section(&listing, "Would remove").is_empty(), "{listing}");
    failed_worktree(&fixture, &listing, &worktree);
}

#[test]
fn reports_once_that_gh_is_not_installed_with_the_worktrees_affected() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    idle_worktree_ahead(&fixture, &repo, "one");
    idle_worktree_ahead(&fixture, &repo, "two");
    fixture.idle_worktree(&repo, "merged");

    let listing = fixture.listing();

    assert_eq!(
        skipped_checks(&listing),
        [
            "  pull requests: gh isn't installed",
            "    2 worktrees wait for your decision",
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
            "  pull requests: gh isn't logged in to github.com",
            "    2 worktrees wait for your decision",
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
fn reviews_an_idle_worktree_whose_tracked_folder_became_a_file() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktree(&repo, "feature");
    fs::create_dir(worktree.join("dir")).expect("dir");
    fs::write(worktree.join("dir/file"), "a\n").expect("tracked file");
    run(&mut git(&worktree, &["add", "dir"]));
    run(&mut git(&worktree, &["commit", "-q", "-m", "dir"]));
    fs::remove_dir_all(worktree.join("dir")).expect("remove dir");
    fs::write(worktree.join("dir"), "now a file\n").expect("file in its place");
    age_worktree(&worktree);

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Decide on"), &worktree);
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
fn ignores_a_scan_folder_that_is_itself_a_checkout() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fixture.write_config(&format!("scan_folders = [{repo:?}]\n"));

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");

    fs::rename(repo.join(".git"), repo.join(".GIT")).expect("rename .git");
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
        .split("Couldn't check")
        .nth(1)
        .unwrap_or_else(|| panic!("no skipped checks section in:\n{stdout}"));
    assert!(skipped.contains("git"), "{stdout}");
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
fn writes_no_escape_or_carriage_return_to_files() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    fixture.idle_worktree(&repo, "merged");
    let broken = fixture.idle_worktree(&repo, "broken");
    let index = git_dir(&broken).join("index");
    fs::write(&index, "not an index").expect("corrupt index");
    age(&index);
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
        written.starts_with(TITLE)
            && written.contains("\n+ Would remove 1 merged worktree  ")
            && written.contains("\nFailed\n"),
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
    let remove = section(&listing, "Would remove");
    line_for(&fixture, remove, &plain);
    line_for(&fixture, remove, &with_delete);
}

#[test]
fn lists_each_row_with_its_repository_branch_size_and_folder() {
    let fixture = Fixture::new();
    let app = fixture.repo("app");
    let lib = fixture.repo("lib");
    fixture.idle_worktree(&app, "feature");
    fixture.idle_worktree(&lib, "fix/size");

    let listing = fixture.listing();

    let heading = body(&listing).lines().next().expect("a heading");
    assert!(
        heading.starts_with("+ Would remove 2 merged worktrees  ")
            && heading.ends_with(" · and their 2 branches"),
        "{listing}"
    );
    let rows: Vec<&str> = section(&listing, "Would remove").lines().collect();
    assert_eq!(rows.len(), 4, "{listing}");
    assert!(rows[0].starts_with("  app  feature   "), "{listing}");
    assert_eq!(rows[1], "  ~/worktrees/feature", "{listing}");
    assert!(rows[2].starts_with("  lib  fix/size  "), "{listing}");
    assert_eq!(rows[3], "  ~/worktrees/fix/size", "{listing}");
    assert_eq!(rows[0].len(), rows[2].len(), "sizes align right: {listing}");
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
    fixture.write_config(&format!(
        "scan_folders = [{:?}, {other:?}]\n",
        fixture.projects()
    ));

    let listing = fixture.listing();

    for repo in [&mine, &theirs] {
        assert!(
            listing.contains(&format!("\n  {}  ", repo.display())),
            "{listing}"
        );
    }
}

#[test]
fn labels_a_detached_head_and_counts_no_branch_for_it() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktrees().join("detached");
    run(git(&repo, &["worktree", "add", "-q", "--detach"]).arg(&worktree));
    age_worktree(&worktree);

    let listing = fixture.listing();

    let row = line_for(&fixture, section(&listing, "Would remove"), &worktree);
    assert!(row.starts_with("  app  (detached HEAD)  "), "{listing}");
    let heading = body(&listing).lines().next().expect("a heading");
    assert!(
        heading.starts_with("+ Would remove 1 merged worktree  ") && !heading.contains("branch"),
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

    let row = line_for(&fixture, section(&listing, "Would remove"), &on_main);
    assert!(
        row.starts_with("  app  main ") && row.ends_with("  keeps the branch (default branch)"),
        "{listing}"
    );
    let heading = body(&listing).lines().next().expect("a heading");
    assert!(
        heading.starts_with("+ Would remove 2 merged worktrees  ")
            && heading.ends_with(" · and 1 of their branches"),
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

    assert_eq!(
        body(&listing).lines().next(),
        Some("+ Would remove 1 merged worktree"),
        "{listing}"
    );
    let remove = section(&listing, "Would remove");
    assert!(
        remove.lines().next().is_some_and(|details| details
            .ends_with(" · and its branch · tidies git's records in 2 repositories")),
        "{listing}"
    );
    assert!(
        remove.ends_with(
            "  Records of deleted worktrees\n    app\n      ~/worktrees/gone-app\n    lib\n      ~/worktrees/gone-lib\n"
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
    fixture.idle_worktree(&repo, "merged");
    let gone = fixture.idle_worktree(&repo, "gone");
    fs::remove_dir_all(&gone).expect("remove worktree folder");
    let work = fixture.worktree(&repo, "work");
    commit(&work, "work.txt");
    age_worktree(&work);

    let output = fixture.dry_run();

    assert!(text(&output.stderr).starts_with('\n'), "{output:?}");
    assert_eq!(
        footer(&output),
        "Dry run complete, nothing removed. Run balai clean to remove 1 worktree, \
clean up git's records of deleted worktrees in 1 repository and decide on 1."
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
        "Dry run complete, nothing removed. Run balai clean to remove 2 worktrees."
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
        "Dry run complete, nothing removed. Run balai clean to decide on 1 worktree."
    );
}

fn calls_in<'a>(calls: &'a str, dir: &Path) -> Vec<&'a str> {
    let prefix = format!("-C {} ", dir.display());
    calls
        .lines()
        .filter_map(|line| line.strip_prefix(&prefix))
        .collect()
}

#[test]
fn plans_with_one_remote_probe_and_at_most_four_git_calls_per_idle_worktree() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktrees: Vec<PathBuf> = ["one", "two", "three"]
        .iter()
        .map(|name| fixture.idle_worktree(&repo, name))
        .collect();
    let log = fixture.log_git_calls();

    let listing = fixture.listing();

    for worktree in &worktrees {
        line_for(&fixture, section(&listing, "Would remove"), worktree);
    }
    let calls = fs::read_to_string(log).expect("git call log");
    let repository_calls = calls_in(&calls, &repo);
    assert_eq!(
        repository_calls
            .iter()
            .filter(|args| **args == "remote")
            .count(),
        1,
        "{calls}"
    );
    assert!(repository_calls.len() <= 6, "{calls}");
    for worktree in &worktrees {
        assert!(calls_in(&calls, worktree).len() <= 4, "{calls}");
    }
}

#[test]
fn asks_git_once_whether_a_commit_is_merged_for_the_worktrees_that_share_it() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktrees: Vec<PathBuf> = ["one", "two", "three"]
        .iter()
        .map(|name| fixture.idle_worktree(&repo, name))
        .collect();
    let ahead = fixture.worktree(&repo, "ahead");
    commit(&ahead, "work.txt");
    age_worktree(&ahead);
    let log = fixture.log_git_calls();

    let listing = fixture.listing();

    for worktree in &worktrees {
        line_for(&fixture, section(&listing, "Would remove"), worktree);
    }
    line_for(&fixture, section(&listing, "Decide on"), &ahead);
    let calls = fs::read_to_string(log).expect("git call log");
    let merge_bases = calls
        .lines()
        .filter(|call| call.contains(" merge-base "))
        .count();
    assert_eq!(merge_bases, 2, "{calls}");
}

#[test]
fn reviews_a_worktree_with_untracked_files_without_asking_git_status() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let untracked = fixture.worktree(&repo, "untracked");
    fs::write(untracked.join("notes.txt"), "new\n").expect("untracked file");
    age_worktree(&untracked);
    let log = fixture.log_git_calls();

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Decide on"), &untracked);
    assert!(line.contains("* uncommitted"), "{listing}");
    let calls = fs::read_to_string(log).expect("git call log");
    assert!(
        !calls_in(&calls, &untracked)
            .iter()
            .any(|call| call.contains(" status ")),
        "{calls}"
    );
}

/// A worktree whose files are old and whose git state is new, as after checking out an old commit.
fn recently_used_worktree(fixture: &Fixture, repo: &Path, name: &str) -> PathBuf {
    let worktree = fixture.worktree(repo, name);
    age_files_in(&worktree);
    age(&worktree);
    worktree
}

#[test]
fn reads_a_gitfile_with_crlf_line_endings_as_git_does() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = recently_used_worktree(&fixture, &repo, "feature");
    let target = git_dir(&worktree);
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\r\n", target.display()),
    )
    .expect("crlf gitfile");
    assert_eq!(git_dir(&worktree), target);

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn reads_a_relative_gitfile_as_git_does() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = recently_used_worktree(&fixture, &repo, "feature");
    let target = git_dir(&worktree);
    fs::write(
        worktree.join(".git"),
        "gitdir: ../../../projects/app/.git/worktrees/feature\n",
    )
    .expect("relative gitfile");
    assert_eq!(git_dir(&worktree), target);

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&worktree)), "{listing}");
}

#[test]
fn reads_the_gitfile_of_a_moved_and_repaired_worktree() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktree(&repo, "feature");
    let moved = fixture.worktrees().join("moved");
    fs::rename(&worktree, &moved).expect("move worktree");
    run(git(&repo, &["worktree", "repair"]).arg(&moved));
    age_files_in(&moved);
    age(&moved);

    let listing = fixture.listing();

    assert!(!listing.contains(&fixture.shown(&moved)), "{listing}");
}

#[test]
fn reads_each_worktree_own_git_state_when_the_environment_sets_git_dir() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");

    let output = fixture
        .dry_run_command()
        .env("GIT_DIR", repo.join(".git"))
        .output()
        .expect("balai runs");

    let stdout = text(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains(&fixture.shown(&worktree)), "{stdout}");
}

#[test]
fn plans_the_branch_a_worktree_head_names_when_the_environment_sets_git_dir() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    run(&mut git(&repo, &["branch", "target"]));
    run(&mut git(
        &repo,
        &["symbolic-ref", "refs/heads/feature", "refs/heads/target"],
    ));
    let worktree = fixture.worktrees().join("feature");
    run(git(&repo, &["worktree", "add", "-q"])
        .arg(&worktree)
        .arg("feature"));
    age_worktree(&worktree);
    age_worktree(&repo);

    let output = fixture
        .dry_run_command()
        .env("GIT_DIR", repo.join(".git"))
        .output()
        .expect("balai runs");

    let stdout = text(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    let lines: Vec<&str> = stdout.lines().collect();
    let shown = fixture.shown(&worktree);
    let path_line = lines
        .iter()
        .position(|line| line.ends_with(&shown))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(lines[path_line - 1].contains("app  feature"), "{stdout}");
}

fn touch(path: &Path) {
    File::open(path)
        .expect("open to touch")
        .set_modified(SystemTime::now())
        .expect("set modified");
}

#[test]
fn lists_idle_sparse_checkouts_by_the_files_they_checked_out() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    fs::create_dir(repo.join("docs")).expect("docs dir");
    commit(&repo, "docs/guide.md");
    let sparse = fixture.worktree(&repo, "sparse");
    run(&mut git(
        &sparse,
        &["sparse-checkout", "set", "--cone", "src"],
    ));
    let sparse_index = fixture.worktree(&repo, "sparse-index");
    run(&mut git(
        &sparse_index,
        &["sparse-checkout", "set", "--cone", "--sparse-index", "src"],
    ));
    for worktree in [&sparse, &sparse_index] {
        assert!(!worktree.join("docs").exists());
        age_worktree(worktree);
        touch(worktree);
    }

    let listing = fixture.listing();

    let remove = section(&listing, "Would remove");
    line_for(&fixture, remove, &sparse);
    line_for(&fixture, remove, &sparse_index);
}

#[test]
fn lists_an_idle_worktree_whose_skip_worktree_file_is_missing() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktree(&repo, "feature");
    run(&mut git(
        &worktree,
        &["update-index", "--skip-worktree", "README.md"],
    ));
    fs::remove_file(worktree.join("README.md")).expect("delete skip-worktree file");
    age_worktree(&worktree);
    touch(&worktree);

    let listing = fixture.listing();

    line_for(&fixture, section(&listing, "Would remove"), &worktree);
}

/// The deadline of every fetch and gh call in these tests, in seconds.
const TEST_DEADLINE: &str = "1";

impl Fixture {
    /// A GitHub repository whose origin is on `host` instead.
    fn repo_on_host(&self, name: &str, host: &str) -> PathBuf {
        let repo = self.github_repo(name);
        let url = format!("git@{host}:acme/{name}.git");
        run(&mut git(&repo, &["remote", "set-url", "origin", &url]));
        repo
    }

    /// An ssh that logs `<host> <pid>` to the returned log, then hangs for hosts matching
    /// `hanging` and fails at once for repositories matching `refused`.
    fn ssh_hanging_for(&self, hanging: &str, refused: &str) -> PathBuf {
        let log = self.root.join("ssh.log");
        self.write_script(
            "ssh",
            &format!(
                "echo \"$1 $$ $GIT_TERMINAL_PROMPT\" >> \"{log}\"\n\
case $1 in {hanging}) exec /bin/sleep 60 ;; esac\n\
case $2 in {refused}) echo 'Permission denied (publickey).' >&2; exit 255 ;; esac\n\
repo=${{2#*/}}\nexec git upload-pack \"{upstream}/${{repo%.git\\'}}\"\n",
                log = log.display(),
                upstream = self.root.join("upstream").display(),
            ),
        );
        log
    }

    /// A logged-in gh that logs `<command> <pid> <GH_PROMPT_DISABLED>`, then hangs on
    /// `hanging` (`auth`, `api` or none) and finds no pull request.
    fn gh_hanging_on(&self, hanging: &str) -> PathBuf {
        let log = self.root.join("gh-calls.log");
        self.write_script(
            "gh",
            &format!(
                "echo \"$1 $$ $GH_PROMPT_DISABLED\" >> \"{log}\"\n\
[ \"$1\" = '{hanging}' ] && exec /bin/sleep 60\n\
[ \"$1\" = auth ] && exit 0\n\
{answer}\n",
                log = log.display(),
                answer = self.gh_answer(),
            ),
        );
        log
    }

    fn dry_run_with_test_deadline(&self) -> Output {
        self.dry_run_command()
            .env("BALAI_TEST_DEADLINE", TEST_DEADLINE)
            .output()
            .expect("balai runs")
    }
}

/// The pids of the logged calls, each line `<what> <pid> ...`.
fn logged_pids(log: &Path) -> Vec<String> {
    events(log)
        .iter()
        .filter_map(|line| line.split(' ').nth(1).map(str::to_owned))
        .collect()
}

#[test]
fn bounds_fetches_and_gh_calls_that_never_answer() {
    let fixture = Fixture::new();
    let first = fixture.github_repo("app");
    let first_worktree = idle_worktree_ahead(&fixture, &first, "feature");
    let second = fixture.repo_on_host("lib", "gitlab.example");
    let second_worktree = idle_worktree_ahead(&fixture, &second, "feature-lib");
    let fetches = fixture.ssh_hanging_for("*", "none");
    let gh_calls = fixture.gh_hanging_on("auth");

    let output = fixture.dry_run_with_test_deadline();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    for worktree in [&first_worktree, &second_worktree] {
        let line = line_for(&fixture, section(&listing, "Decide on"), worktree);
        assert!(line.contains("x fetch failed"), "{listing}");
    }
    assert_eq!(
        section(&listing, "Failed").trim_end(),
        format!(
            "  x github.com: git fetch got no answer within 1 s\n    1 repository not fetched: app\n    \
hint: check your network, or run git -C {} fetch origin main\n  \
x gitlab.example: git fetch got no answer within 1 s\n    1 repository not fetched: lib\n    \
hint: check your network, or run git -C {} fetch origin main",
            first.display(),
            second.display()
        )
    );
    assert_eq!(
        section(&listing, "Couldn't check"),
        "  pull requests: gh auth status got no answer within 1 s\n    \
1 worktree waits for your decision\n    hint: run gh auth status, then run balai again\n"
    );
    assert!(
        line_for(&fixture, &listing, &second_worktree).ends_with("  no PR check on gitlab.example"),
        "{listing}"
    );
    let mut pids = logged_pids(&fetches);
    pids.extend(logged_pids(&gh_calls));
    assert_eq!(pids.len(), 3, "{pids:?}");
    assert_all_ended(&pids);
}

#[test]
fn skips_the_other_fetches_to_a_host_after_its_first_timeout() {
    let fixture = Fixture::new();
    for index in 0..3 {
        let repo = fixture.github_repo(&format!("app{index}"));
        idle_worktree_ahead(&fixture, &repo, &format!("feature{index}"));
    }
    let fetches = fixture.ssh_hanging_for("*@github.com", "none");
    fixture.gh(true, &[]);

    let output = fixture.dry_run_with_test_deadline();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    assert_eq!(events(&fetches).len(), 1, "{:?}", events(&fetches));
    assert_eq!(
        section(&listing, "Failed").trim_end(),
        format!(
            "  x github.com: git fetch got no answer within 1 s\n    \
3 repositories not fetched: app0, app1 and 1 more\n    \
hint: check your network, or run git -C {} fetch origin main",
            fixture.projects().join("app0").display()
        )
    );
    assert_eq!(
        section(&listing, "Decide on")
            .matches("fetch failed")
            .count(),
        3
    );
    assert_all_ended(&logged_pids(&fetches));
}

#[test]
fn a_fetch_that_fails_at_once_does_not_skip_its_host() {
    let fixture = Fixture::new();
    let refused = fixture.github_repo("app0");
    idle_worktree_ahead(&fixture, &refused, "feature0");
    let fetched = fixture.github_repo("app1");
    let merged = fixture.idle_worktree(&fetched, "merged");
    let fetches = fixture.ssh_hanging_for("none", "*app0*");
    fixture.gh(true, &[]);

    let output = fixture.dry_run_with_test_deadline();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    assert_eq!(events(&fetches).len(), 2, "{:?}", events(&fetches));
    line_for(&fixture, section(&listing, "Would remove"), &merged);
    let entry = failed_entry(&listing, "app0: ");
    assert_eq!(
        entry[0], "  x app0: can't fetch main from origin",
        "{listing}"
    );
    assert!(
        entry.contains(&"    Permission denied (publickey).".to_owned()),
        "{listing}"
    );
}

#[test]
fn fails_the_repositories_not_looked_up_after_a_pull_request_lookup_timeout() {
    let fixture = Fixture::new();
    let mut worktrees = Vec::new();
    for index in 0..2 {
        let repo = fixture.github_repo(&format!("app{index}"));
        worktrees.push(idle_worktree_ahead(
            &fixture,
            &repo,
            &format!("feature{index}"),
        ));
    }
    let gh_calls = fixture.gh_hanging_on("api");

    let output = fixture.dry_run_with_test_deadline();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    let calls = events(&gh_calls);
    assert_eq!(
        calls.iter().filter(|call| call.starts_with("api ")).count(),
        1,
        "{calls:?}"
    );
    for worktree in &worktrees {
        let line = line_for(&fixture, section(&listing, "Decide on"), worktree);
        assert!(line.contains("o not merged"), "{listing}");
    }
    assert_eq!(
        section(&listing, "Failed").trim_end(),
        "  x pull request lookup: gh got no answer from github.com within 1 s\n    \
2 repositories not looked up: app0 and app1\n    \
hint: run gh pr list in one of them, then run balai again"
    );
    assert_all_ended(&logged_pids(&gh_calls));
}

#[test]
fn runs_fetches_and_gh_calls_that_cannot_prompt() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    idle_worktree_ahead(&fixture, &repo, "feature");
    let fetches = fixture.ssh_hanging_for("none", "none");
    let gh_calls = fixture.gh_hanging_on("none");

    let output = fixture.dry_run();

    assert!(output.status.success(), "{}", text(&output.stderr));
    let fetches = events(&fetches);
    assert!(
        fetches.iter().all(|line| line.ends_with(" 0")),
        "{fetches:?}"
    );
    let calls = events(&gh_calls);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls.iter().all(|line| line.ends_with(" 1")), "{calls:?}");
}

#[test]
fn leaves_fetch_head_as_it_was_after_a_fetch_timeout() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    idle_worktree_ahead(&fixture, &repo, "feature");
    let fetch_head = repo.join(".git/FETCH_HEAD");
    fs::write(&fetch_head, "earlier fetch\n").expect("FETCH_HEAD");
    fixture.ssh_hanging_for("*", "none");
    fixture.gh(true, &[]);

    let output = fixture.dry_run_with_test_deadline();

    assert_eq!(output.status.code(), Some(1), "{}", text(&output.stdout));
    assert_eq!(
        fs::read_to_string(&fetch_head).expect("FETCH_HEAD"),
        "earlier fetch\n"
    );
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

    let line = line_for(&fixture, section(&listing, "Decide on"), &worktree);
    assert!(
        line.contains("* uncommitted") && line.contains("  not merged"),
        "{listing}"
    );
}

#[test]
fn shows_the_merged_pull_request_of_a_worktree_with_changes() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fs::write(worktree.join("README.md"), "changed\n").expect("change");
    age_worktree(&worktree);
    fixture.gh(true, &[("feature", "MERGED", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Decide on"), &worktree);
    assert!(
        line.contains("* uncommitted") && line.ends_with("  merged · PR #7 merged"),
        "{listing}"
    );
    assert!(!listing.contains(PR_URL), "{listing}");
}

#[test]
fn reviews_a_worktree_whose_pull_request_was_closed_without_merging() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.gh(true, &[("feature", "CLOSED", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Decide on"), &worktree);
    assert!(
        line.contains("x PR closed") && line.ends_with("  #7"),
        "{listing}"
    );
    assert!(!listing.contains(PR_URL), "{listing}");
}

#[test]
fn reviews_a_worktree_whose_pull_request_is_open() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.gh(true, &[("feature", "OPEN", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Decide on"), &worktree);
    assert!(
        line.contains("> PR open") && line.ends_with("  #7"),
        "{listing}"
    );
    assert!(!listing.contains(PR_URL), "{listing}");
}

#[test]
fn keeps_the_fetch_failure_beside_an_open_pull_request() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    run(&mut git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:acme/missing.git",
        ],
    ));
    fixture.gh(true, &[("feature", "OPEN", &head(&worktree), PR_URL)]);

    let listing = text(&fixture.dry_run().stdout);

    let line = line_for(&fixture, section(&listing, "Decide on"), &worktree);
    assert!(
        line.contains("x fetch failed") && line.ends_with("  PR #7 open"),
        "{listing}"
    );
}

/// Cloned repositories under the scan folder, each with one merged idle worktree named after it.
fn merged_in_each(fixture: &Fixture, names: &[&str]) -> Vec<PathBuf> {
    names
        .iter()
        .map(|name| {
            let (_, repo) = fixture.cloned_repo(name, "main");
            fixture.idle_worktree(&repo, &format!("{name}-merged"));
            repo
        })
        .collect()
}

fn dry_run_with(fixture: &Fixture, args: &[&str]) -> Output {
    let mut command = fixture.dry_run_command();
    command.args(args).env("COLUMNS", "200");
    command.output().expect("balai runs")
}

#[test]
fn repo_by_name_limits_the_plan_and_the_fetches_to_the_repositories_named() {
    let fixture = Fixture::new();
    let repos = merged_in_each(&fixture, &["alpha", "infra", "webapp"]);
    let log = fixture.log_git_calls();

    let output = dry_run_with(&fixture, &["--repo", "webapp", "--repo", "infra"]);

    let stdout = text(&output.stdout);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.starts_with(&format!(
            "{TITLE}Only 2 of 3 repositories: infra, webapp\n\n+ Would remove 2 merged worktrees  "
        )),
        "{stdout}"
    );
    assert!(!stdout.contains("alpha"), "{stdout}");
    assert_eq!(
        stderr,
        "\nDry run complete, nothing removed. Run balai clean --repo webapp --repo infra to remove 2 worktrees.\n"
    );
    let calls = fs::read_to_string(log).expect("git call log");
    assert_eq!(
        calls_in(&calls, &repos[0]),
        ["rev-parse --path-format=absolute --git-common-dir"],
        "{calls}"
    );
    for repo in &repos[1..] {
        assert!(
            calls_in(&calls, repo)
                .iter()
                .any(|call| call.starts_with("fetch ")),
            "{calls}"
        );
    }
}

#[test]
fn repo_by_path_selects_the_main_checkout_it_resolves_to() {
    let fixture = Fixture::new();
    merged_in_each(&fixture, &["infra", "webapp"]);
    let link = fixture.root.join("home/link");
    std::os::unix::fs::symlink(fixture.projects().join("webapp"), &link).expect("symlink");

    for (folder, value) in [
        (fixture.root.clone(), link.display().to_string()),
        (fixture.projects(), "./webapp".to_owned()),
        (fixture.projects().join("webapp"), ".".to_owned()),
    ] {
        let mut command = fixture.dry_run_command();
        command.args(["--repo", &value]).current_dir(&folder);
        let output = command.output().expect("balai runs");

        let stdout = text(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{value}: {stdout}");
        assert!(
            stdout.starts_with(&format!("{TITLE}Only 1 of 2 repositories: webapp\n\n")),
            "{value}: {stdout}"
        );
        assert!(!stdout.contains("infra"), "{value}: {stdout}");
    }
}

#[test]
fn repo_names_one_repository_once_however_often_it_is_given() {
    let fixture = Fixture::new();
    let repos = merged_in_each(&fixture, &["infra", "webapp"]);
    let path = repos[1].display().to_string();

    let output = dry_run_with(&fixture, &["--repo", "webapp", "--repo", &path]);

    let stdout = text(&output.stdout);
    assert!(
        stdout.starts_with(&format!("{TITLE}Only 1 of 2 repositories: webapp\n\n")),
        "{stdout}"
    );
}

#[test]
fn a_repo_value_that_matches_nothing_stops_before_any_fetch_with_exit_2() {
    let fixture = Fixture::new();
    merged_in_each(&fixture, &["alpha", "infra", "webapp"]);
    let log = fixture.log_git_calls();
    let scan_folder = fixture.shown(&fixture.projects());

    for (args, error) in [
        (
            &["--repo", "webap", "--repo", "infar"][..],
            "error: no repository matches webap and infar",
        ),
        (
            &["--repo", "webapp", "--repo", "Infra"],
            "error: no repository matches Infra",
        ),
    ] {
        let output = dry_run_with(&fixture, args);

        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(text(&output.stdout), "", "{args:?}");
        assert_eq!(
            text(&output.stderr),
            format!("{error}\nhint: balai found these under {scan_folder}: alpha, infra, webapp\n"),
            "{args:?}"
        );
    }
    let calls = fs::read_to_string(log).expect("git call log");
    assert!(!calls.contains("fetch"), "{calls}");
    assert!(!calls.contains("worktree list"), "{calls}");
}

#[test]
fn the_no_match_hint_wraps_at_the_width_with_a_hanging_indent() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    for name in [
        "alpha", "beta", "gamma", "delta", "epsilon", "infra", "webapp",
    ] {
        init_repo(&code.join(name));
    }

    let output = fixture
        .dry_run_command()
        .args(["--repo", "webap"])
        .env("COLUMNS", "48")
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        text(&output.stderr),
        "error: no repository matches webap\n\
         hint: balai found these under ~/code: alpha,\n  \
         beta, delta, epsilon, gamma, infra, webapp\n"
    );
}

#[test]
fn a_repo_value_with_no_repository_found_points_to_where_balai_looks() {
    let fixture = Fixture::new();

    let output = dry_run_with(&fixture, &["--repo", "webapp"]);

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        text(&output.stderr),
        "error: no repository matches webapp\nhint: balai looks below each scan folder, up to its depth\n"
    );
}

#[test]
fn a_limited_run_with_nothing_to_clean_names_its_repositories() {
    let fixture = Fixture::new();
    for name in ["alpha", "infra", "webapp"] {
        let repo = fixture.repo(name);
        fixture.worktree(&repo, &format!("{name}-recent"));
    }

    for (args, expected) in [
        (
            &["--repo", "webapp"][..],
            "Nothing to clean in webapp. 1 worktree, all used in the last 3 days.\n",
        ),
        (
            &["--repo", "webapp", "--repo", "infra"],
            "Nothing to clean in infra and webapp. 2 worktrees, all used in the last 3 days.\n",
        ),
    ] {
        let output = dry_run_with(&fixture, args);

        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert_eq!(
            text(&output.stdout),
            format!(
                "{TITLE}\n{expected}\nNot run with --repo: Codex temporary checkouts, T3 Code logs, \
old temporary files, Homebrew packages nothing needs, unused mise tool versions and \
stopped containers and unused images.\n"
            ),
            "{args:?}"
        );
        assert_eq!(text(&output.stderr), "", "{args:?}");
    }
}

const A_DAY_AND_AN_HOUR: Duration = Duration::from_secs(25 * 60 * 60);
const AN_HOUR: Duration = Duration::from_secs(60 * 60);

#[test]
fn lists_worktrunk_trash_older_than_a_day_in_its_own_section() {
    let fixture = Fixture::new();
    let app = fixture.repo("app");
    trash_entry(&app, "feature-1733000000", A_DAY_AND_AN_HOUR);
    trash_entry(&app, "fresh-1733090000", AN_HOUR);
    let infra = fixture.repo("infra");
    trash_entry(&infra, "spike-1732000000", A_DAY_AND_AN_HOUR);

    let output = fixture
        .command(&["clean", "--dry-run", "--verbose"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert_eq!(
        without_sizes(section(&stdout, "Would remove")),
        "  app    feature-1733000000  <size>\n  infra  spike-1732000000  <size>\n",
        "{stdout}"
    );
    assert!(!stdout.contains("fresh"), "{stdout}");
    let stderr = text(&output.stderr);
    assert!(
        stderr
            .replace('\n', " ")
            .contains("Run balai clean to remove 2 worktrees in Worktrunk's trash."),
        "{stderr}"
    );
}

#[test]
fn without_trash_the_dry_run_has_no_trash_section() {
    let fixture = Fixture::new();
    fixture.repo("app");

    let stdout = fixture.listing();

    assert!(!stdout.contains("Worktrunk"), "{stdout}");
}

#[test]
fn enabled_false_turns_the_worktrunk_trash_target_off() {
    let fixture = Fixture::new();
    let app = fixture.repo("app");
    trash_entry(&app, "feature-1733000000", A_DAY_AND_AN_HOUR);
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.worktrunk-trash]\nenabled = false\n",
        fixture.projects()
    ));

    let output = fixture
        .command(&["clean", "--dry-run"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(
        !text(&output.stdout).contains("Worktrunk"),
        "{}",
        text(&output.stdout)
    );
    assert_eq!(text(&output.stderr), "");
}

#[test]
fn an_unknown_key_in_a_target_table_stops_with_an_error_that_names_it() {
    let fixture = Fixture::new();
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.worktrunk-trash]\nenable = false\n",
        fixture.projects()
    ));

    let output = fixture
        .command(&["clean", "--dry-run"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(stderr.contains("unknown field `enable`"), "{stderr}");
}

#[test]
fn repo_limits_the_worktrunk_trash_to_the_repositories_it_names() {
    let fixture = Fixture::new();
    for name in ["app", "infra"] {
        let repo = fixture.repo(name);
        trash_entry(&repo, &format!("{name}-1733000000"), A_DAY_AND_AN_HOUR);
    }

    let output = dry_run_with(&fixture, &["--repo", "app"]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert_eq!(
        without_sizes(section(&stdout, "Would remove")),
        "  app  app-1733000000  <size>\n",
        "{stdout}"
    );
    assert!(!stdout.contains("infra-1733000000"), "{stdout}");
}

const FIFTEEN_DAYS: Duration = Duration::from_secs(15 * 24 * 60 * 60);

#[test]
fn lists_git_temporary_files_per_repository_after_the_worktrunk_trash() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let app = code.join("app");
    init_repo(&app);
    trash_entry(&app, "feature-1733000000", A_DAY_AND_AN_HOUR);
    git_tmp_file(&app, "objects/pack/tmp_pack_a1", FIFTEEN_DAYS);
    git_tmp_file(&app, "objects/3f/tmp_obj_b2", FIFTEEN_DAYS);
    git_tmp_file(&app, "objects/pack/tmp_pack_fresh", AN_HOUR);
    let infra = code.join("infra");
    init_repo(&infra);
    git_tmp_file(&infra, "objects/tmp_objdir-incoming-c3", FIFTEEN_DAYS);

    let output = dry_run_with(&fixture, &[]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = without_sizes(&text(&output.stdout));
    assert!(
        stdout.contains(
            "  app  feature-1733000000  <size>\n\n\
             + Would remove 3 leftover git fetch files  <size>\n  \
             app    2 files  <size>\n  \
             infra  1 file  <size>\n"
        ),
        "{stdout}"
    );
    let stderr = text(&output.stderr);
    assert!(stderr.contains("3 leftover git fetch files"), "{stderr}");
}

#[test]
fn repo_limits_the_git_temporary_files_to_the_repositories_it_names() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    for name in ["app", "infra"] {
        init_repo(&code.join(name));
        git_tmp_file(&code.join(name), "objects/pack/tmp_pack_a1", FIFTEEN_DAYS);
    }

    let output = dry_run_with(&fixture, &["--repo", "app"]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert_eq!(
        without_sizes(section(&stdout, "Would remove")),
        "  app  1 file  <size>\n",
        "{stdout}"
    );
}

#[test]
fn lists_each_built_in_path_target_in_its_own_section() {
    let fixture = Fixture::new();
    fixture.home_file(".codex/.tmp/git-old/HEAD", FIFTEEN_DAYS);
    fixture.home_file(".codex/.tmp/git-new/HEAD", AN_HOUR);
    fixture.home_file(".codex/.tmp/plugins/x", FIFTEEN_DAYS);
    fixture.home_file(".t3/userdata/logs/server.trace.ndjson.1", FIFTEEN_DAYS);
    fixture.home_file(".t3/userdata/logs/server.trace.ndjson", AN_HOUR);
    fixture.home_file(".t3/userdata/logs/provider/events.old.log", FIFTEEN_DAYS);
    fixture.home_file(".t3/userdata/logs/provider/events.new.log", AN_HOUR);
    fixture.home_file(".t3/userdata/logs/terminals/.keep", FIFTEEN_DAYS);
    fixture.home_file(".t3/userdata/logs/terminals/terminal_a.log", FIFTEEN_DAYS);
    fixture.home_file(".t3/userdata/logs/provider.old/.keep", FIFTEEN_DAYS);
    fixture.home_file(".t3/userdata/logs/provider.old/events.log", FIFTEEN_DAYS);

    let output = fixture
        .command(&["clean", "--dry-run", "--verbose"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = without_sizes(&text(&output.stdout));
    assert!(
        stdout.contains(
            "\n+ Would remove 1 Codex temporary checkout  <size>\n  ~/.codex/.tmp/git-old  <size>\n\n"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "\n+ Would remove 4 T3 Code logs  <size>\n  \
             ~/.t3/userdata/logs/provider/events.old.log  <size>\n  \
             ~/.t3/userdata/logs/provider.old/events.log  <size>\n  \
             ~/.t3/userdata/logs/server.trace.ndjson.1  <size>\n  \
             ~/.t3/userdata/logs/terminals/terminal_a.log  <size>\n"
        ),
        "{stdout}"
    );
    let stderr = text(&output.stderr).replace('\n', " ");
    assert!(
        stderr.contains(
            "Run balai clean to remove 1 Codex temporary checkout and remove 4 T3 Code logs."
        ),
        "{stderr}"
    );
}

#[test]
fn plans_every_deep_path_match_under_a_low_open_file_limit() {
    let fixture = Fixture::new();
    let deep = ["d"; 60].join("/");
    for index in 0..8 {
        fixture.home_file(
            &format!(".codex/.tmp/git-{index}/{deep}/HEAD"),
            FIFTEEN_DAYS,
        );
        fixture.tmp_file(&format!("pytest-{index}/{deep}/out.txt"), FIFTEEN_DAYS);
    }

    let output = under_a_low_open_file_limit(fixture.dry_run_command())
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = without_sizes(&text(&output.stdout));
    assert!(
        stdout.contains("+ Would remove 8 Codex temporary checkouts  <size>\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("+ Would remove 8 old temporary files  <size>\n"),
        "{stdout}"
    );
}

#[test]
fn the_tmp_target_lists_old_entries_after_the_other_built_in_path_targets() {
    let fixture = Fixture::new();
    let a_day = Duration::from_secs(25 * 60 * 60);
    fixture.home_file(".codex/.tmp/git-old/HEAD", FIFTEEN_DAYS);
    fixture.tmp_file("pytest-of-someone/old.txt", a_day);
    fixture.tmp_file("fresh/new.txt", AN_HOUR);
    fixture.tmp_file("claude-501/project/old-session/out.txt", a_day);
    fixture.tmp_file("claude-501/project/new-session/out.txt", AN_HOUR);
    let tmp = fixture.tmp();

    let output = fixture
        .command(&["clean", "--dry-run", "--verbose"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = without_sizes(&text(&output.stdout));
    assert!(
        stdout.contains(&format!(
            "\n+ Would remove 1 Codex temporary checkout  <size>\n  ~/.codex/.tmp/git-old  <size>\n\n\
             + Would remove 2 old temporary files  <size>\n  \
             {tmp}/claude-501/project/old-session  <size>\n  \
             {tmp}/pytest-of-someone  <size>\n",
            tmp = tmp.display()
        )),
        "{stdout}"
    );
}

#[test]
fn a_path_target_from_the_config_has_its_own_section() {
    let fixture = Fixture::new();
    fixture.home_file("build/old.log", Duration::from_secs(2 * 24 * 60 * 60));
    fixture.home_file("build/new.log", AN_HOUR);
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.build-logs]\npaths = [\"~/build/*.log\"]\n\
         older_than = \"1d\"\n",
        fixture.projects()
    ));

    let output = fixture
        .command(&["clean", "--dry-run", "--verbose"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert_eq!(
        without_sizes(section(&stdout, "Would remove")),
        "  ~/build/old.log  <size>\n",
        "{stdout}"
    );
    assert!(
        stdout.contains("+ Would remove 1 build-logs path  "),
        "{stdout}"
    );
}

#[test]
fn a_path_target_match_outside_the_home_folder_is_skipped_in_the_plan() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("elsewhere");
    fs::create_dir_all(outside.join(".tmp/git-old")).expect("outside checkout");
    std::os::unix::fs::symlink(&outside, fixture.root.join("home/.codex")).expect("link");

    let output = fixture
        .command(&["clean", "--dry-run", "--verbose"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.contains(
            "\n- Leave 1 Codex temporary checkout alone\n  \
             ~/.codex/.tmp/git-old  won't remove a path outside your home folder\n"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("Remove"), "{stdout}");
}

#[test]
fn repo_leaves_out_the_path_targets_and_names_them() {
    let fixture = Fixture::new();
    fixture.repo("app");
    fixture.home_file(".codex/.tmp/git-old/HEAD", FIFTEEN_DAYS);

    let output = dry_run_with(&fixture, &["--repo", "app"]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(!stdout.contains("git-old"), "{stdout}");
    assert!(
        stdout.ends_with(
            "\nNot run with --repo: Codex temporary checkouts, T3 Code logs, old temporary files, \
             Homebrew packages nothing needs, unused mise tool versions and stopped containers \
             and unused images.\n"
        ),
        "{stdout}"
    );
}

#[test]
fn a_path_target_without_older_than_stops_with_an_error_that_names_it() {
    let fixture = Fixture::new();
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.build-logs]\npaths = [\"~/build/*.log\"]\n",
        fixture.projects()
    ));

    let output = fixture
        .command(&["clean", "--dry-run"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains("[targets.build-logs] has no older_than"),
        "{stderr}"
    );
}

#[test]
fn a_built_in_command_target_shows_its_dry_run_in_its_own_section() {
    let fixture = Fixture::new();
    fixture.write_script(
        "brew",
        "echo \"==> Would autoremove 1 unneeded formula:\"\necho \"brew $*\"\n",
    );

    let output = fixture
        .command(&["clean", "--dry-run", "--verbose"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.ends_with(
            "\n+ Would run brew autoremove  size unknown until it runs\n  \
             ==> Would autoremove 1 unneeded formula:\n  \
             brew autoremove --dry-run\n\nTotal  at least 0 B\n"
        ),
        "{stdout}"
    );
    let stderr = text(&output.stderr).replace('\n', " ");
    assert!(
        stderr.contains("Run balai clean to run brew autoremove."),
        "{stderr}"
    );
}

#[test]
fn a_command_target_whose_program_is_not_installed_is_a_skipped_check() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.root.join("bin/mise")).expect("no mise");

    let output = fixture
        .command(&["clean", "--dry-run"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.ends_with(
            "\nCouldn't check\n  mise prune --yes: mise isn't installed\n    \
             hint: install mise or add it to PATH, or set enabled = false in \
             [targets.mise-prune]\n"
        ),
        "{stdout}"
    );
}

#[test]
fn the_container_target_lists_what_each_runtime_would_prune() {
    let fixture = Fixture::new();
    fixture.write_script(
        "docker",
        "case \"$*\" in\n\
         'container ls --all'*) printf 'c1\\t2020-01-01 10:00:00 +0100 CET\\told-web-1\\n' ;;\n\
         'image ls'*) printf 'sha256:aaa\\t2020-01-01 10:00:00 +0100 CET\\tredis:7.0\\n' ;;\n\
         esac\n",
    );

    let output = fixture
        .command(&["clean", "--dry-run", "--verbose"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.ends_with(
            "\n+ Would prune Docker  size unknown until it runs\n  container  old-web-1\n  image      redis:7.0\n\n\
             Total  at least 0 B\n"
        ),
        "{stdout}"
    );
    let stderr = text(&output.stderr).replace('\n', " ");
    assert!(
        stderr.contains("Run balai clean to prune Docker."),
        "{stderr}"
    );
}

#[test]
fn the_container_target_is_a_skipped_check_when_no_runtime_runs() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.root.join("bin/docker")).expect("no docker");
    fixture.write_script("podman", "exit 125\n");

    let output = fixture
        .command(&["clean", "--dry-run"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.ends_with(
            "\nCouldn't check\n  containers: Docker and Podman aren't running\n    \
             hint: start Docker or a Podman machine, or set enabled = false in \
             [targets.containers]\n"
        ),
        "{stdout}"
    );
}

#[test]
fn enabled_false_turns_the_container_target_off() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.root.join("bin/docker")).expect("no docker");
    fs::remove_file(fixture.root.join("bin/podman")).expect("no podman");
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.containers]\nenabled = false\n",
        fixture.projects()
    ));

    let output = fixture
        .command(&["clean", "--dry-run"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(!stdout.contains("containers"), "{stdout}");
}

#[test]
fn a_verbose_command_target_from_the_config_without_a_dry_run_shows_its_command() {
    let fixture = Fixture::new();
    fixture.write_script("tool", "touch \"$HOME/ran\"\n");
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.tool-clean]\ncommand = [\"tool\", \"clean\", \"--all\"]\n\
         requires = \"tool\"\n",
        fixture.projects()
    ));

    let output = fixture
        .command(&["clean", "--dry-run", "--verbose"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.ends_with(
            "\n+ Would run tool-clean  size unknown until it runs\n  tool clean --all\n\nTotal  at least 0 B\n"
        ),
        "{stdout}"
    );
    assert!(!fixture.root.join("home/ran").exists());
}

#[test]
fn a_command_target_runs_from_the_home_folder_whatever_folder_balai_starts_in() {
    let fixture = Fixture::new();
    fixture.write_script("tool", "pwd -P\n");
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.tool-clean]\ncommand = [\"tool\"]\nrequires = \"tool\"\n\
         dry_run = [\"tool\"]\n",
        fixture.projects()
    ));

    let output = fixture
        .command(&["clean", "--dry-run", "--verbose"])
        .current_dir(fixture.projects())
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.ends_with(&format!(
            "\n+ Would run tool-clean  size unknown until it runs\n  {}\n\nTotal  at least 0 B\n",
            fixture.root.join("home").display()
        )),
        "{stdout}"
    );
}

#[test]
fn a_dry_run_that_fails_is_a_failed_step_and_exits_1() {
    let fixture = Fixture::new();
    fixture.write_script(
        "mise",
        "echo \"mise ERROR config not trusted\" >&2\nexit 1\n",
    );

    let output = fixture
        .command(&["clean", "--dry-run"])
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(1), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.ends_with(
            "\nFailed\n  x mise-prune: mise ls --prunable exited with code 1\n    \
             mise ERROR config not trusted\n"
        ),
        "{stdout}"
    );
}

#[test]
fn a_dry_run_past_the_deadline_is_a_failed_step() {
    let fixture = Fixture::new();
    fixture.write_script("mise", "/bin/sleep 20\n");

    let output = fixture
        .command(&["clean", "--dry-run"])
        .env("BALAI_TEST_DEADLINE", "1")
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(1), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.contains("x mise-prune: mise ls --prunable didn't finish within 1 s\n"),
        "{stdout}"
    );
}

#[test]
fn reviews_a_merged_worktree_outside_every_scan_folder_of_a_main_checkout_outside_them() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let main = fixture.projects().join("app");
    init_repo(&main);
    idle_worktree_at(&main, &code.join("feature"), "feature");
    let outside = idle_worktree_at(&main, &fixture.root.join("home/elsewhere/other"), "other");

    let listing = fixture.listing();

    assert_eq!(
        without_sizes(section(&listing, "Decide on")),
        "  o outside your folders  app  other  <size>\n                          ~/elsewhere/other\n",
        "{listing}"
    );
    assert!(
        !section(&listing, "Would remove").contains(&fixture.shown(&outside)),
        "{listing}"
    );
}

/// A repository in `~/../projects` whose only worktree under the scan folder `~/code` is busy.
fn main_checkout_outside_the_scan_folders(fixture: &Fixture) -> PathBuf {
    let code = fixture.code_scan_folder();
    let main = fixture.projects().join("app");
    init_repo(&main);
    run(git(&main, &["worktree", "add", "-q", "-b", "busy"]).arg(code.join("busy")));
    main
}

#[test]
fn an_outside_worktree_that_is_already_a_review_keeps_its_own_reason_and_sorts_first() {
    let fixture = Fixture::new();
    let main = main_checkout_outside_the_scan_folders(&fixture);
    let elsewhere = fixture.root.join("home/elsewhere");
    idle_worktree_at(&main, &elsewhere.join("merged"), "merged");
    let changed = elsewhere.join("changed");
    run(git(&main, &["worktree", "add", "-q", "-b", "changed"]).arg(&changed));
    fs::write(changed.join("draft.txt"), "unsaved\n").expect("draft");
    age_worktree(&changed);
    let locked = idle_worktree_at(&main, &elsewhere.join("locked"), "locked");
    run(git(&main, &["worktree", "lock"]).arg(&locked));

    let listing = fixture.listing();

    assert_eq!(
        without_sizes(section(&listing, "Decide on")),
        "  * uncommitted           app  changed  <size>  merged\n\
         \x20                         ~/elsewhere/changed\n\
         \x20 o outside your folders  app  merged  <size>\n\
         \x20                         ~/elsewhere/merged\n",
        "{listing}"
    );
    assert!(line_for(&fixture, section(&listing, "Leave"), &locked).contains("locked"));
}

#[test]
fn lists_the_stale_records_under_a_scan_folder_of_a_main_checkout_outside_them_as_not_pruned() {
    let fixture = Fixture::new();
    let main = main_checkout_outside_the_scan_folders(&fixture);
    let stale = idle_worktree_at(&main, &fixture.root.join("home/code/stale"), "stale");
    let gone = idle_worktree_at(&main, &fixture.root.join("home/elsewhere/gone"), "gone");
    fs::remove_dir_all(&stale).expect("remove stale");
    fs::remove_dir_all(&gone).expect("remove gone");

    let listing = fixture.listing();

    assert_eq!(
        section(&listing, "Leave"),
        "  app  stale  not cleaned up: main checkout outside your folders\n  ~/code/stale\n",
        "{listing}"
    );
    assert!(!listing.contains("Prune"), "{listing}");
    assert!(!listing.contains("elsewhere"), "{listing}");
}

#[test]
fn skips_a_merged_worktree_outside_every_scan_folder_and_outside_home() {
    let fixture = Fixture::new();
    let main = main_checkout_outside_the_scan_folders(&fixture);
    let outside = idle_worktree_at(&main, &fixture.root.join("elsewhere/other"), "other");

    let listing = fixture.listing();

    let line = line_for(&fixture, section(&listing, "Leave"), &outside);
    assert!(line.contains("outside your home folder"), "{listing}");
    assert_eq!(section(&listing, "Decide on"), "", "{listing}");
}

#[test]
fn a_dry_run_writes_no_run_record() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    fixture.idle_worktree(&repo, "merged");

    let listing = fixture.listing();

    assert!(listing.contains("merged"), "{listing}");
    assert!(!fixture.run_record().exists());
}

/// A plan with a merged worktree, a worktree to decide on, a path target with a path left alone,
/// a command target with a dry run, and a scan folder that isn't there.
fn every_kind_of_target() -> Fixture {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    fixture.idle_worktree(&repo, "merged");
    let unmerged = fixture.worktree(&repo, "unmerged");
    commit(&unmerged, "work");
    age_worktree(&unmerged);
    fixture.home_file("logs/old.log", FIFTEEN_DAYS);
    let outside = fixture.root.join("elsewhere.log");
    fs::write(&outside, "log\n").expect("outside file");
    std::os::unix::fs::symlink(&outside, fixture.root.join("home/logs/external.log"))
        .expect("link");
    fixture.write_script(
        "brew",
        "echo \"==> Would autoremove 1 unneeded formula:\"\necho jq\n",
    );
    fixture.write_config(&format!(
        "scan_folders = [{:?}, {:?}]\n\n[targets.worktrees]\nidle_days = 3\n\n\
         [targets.build-logs]\npaths = [\"~/logs/*\"]\nolder_than = \"1d\"\n",
        fixture.projects(),
        fixture.root.join("nowhere"),
    ));
    fixture
}

/// The dry run's stdout then stderr, with sizes and the fixture's root replaced.
fn dry_run_screen(fixture: &Fixture, args: &[&str]) -> String {
    let output = fixture.command(args).output().expect("balai runs");
    let screen = text(&output.stdout) + &text(&output.stderr);
    without_sizes(&screen).replace(&fixture.root.display().to_string(), "<root>")
}

#[test]
fn a_dry_run_shows_each_target_on_one_line() {
    let fixture = every_kind_of_target();

    assert_snapshot(
        "plan-10-every-target.txt",
        &dry_run_screen(&fixture, &["clean", "--dry-run"]),
    );
}

#[test]
fn a_verbose_dry_run_lists_every_item_of_every_target() {
    let fixture = every_kind_of_target();

    assert_snapshot(
        "plan-10-every-target-verbose.txt",
        &dry_run_screen(&fixture, &["clean", "--dry-run", "--verbose"]),
    );
}
