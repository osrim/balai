use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;

const TEN_DAYS: Duration = Duration::from_secs(10 * 24 * 60 * 60);

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("canonical temp dir");
        fs::create_dir_all(root.join("home/.config/balai")).expect("config dir");
        fs::create_dir_all(root.join("projects")).expect("projects dir");
        fs::create_dir_all(root.join("home/worktrees")).expect("worktrees dir");
        fs::create_dir_all(root.join("bin")).expect("bin dir");
        symlink(installed_git(), root.join("bin/git")).expect("git on the test PATH");
        let fixture = Self { _dir: dir, root };
        fixture.write_script(
            "ssh",
            &format!(
                "repo=${{2#*/}}\nexec git upload-pack \"{}/upstream/${{repo%.git\\'}}\"\n",
                fixture.root.display()
            ),
        );
        fixture.write_config(&format!(
            "roots = [{:?}]\n\n[worktrees]\nidle_days = 3\n",
            fixture.projects()
        ));
        fixture
    }

    fn write_config(&self, text: &str) {
        fs::write(self.root.join("home/.config/balai/config.toml"), text).expect("config");
    }

    fn projects(&self) -> PathBuf {
        self.root.join("projects")
    }

    fn worktrees(&self) -> PathBuf {
        self.root.join("home/worktrees")
    }

    fn repo(&self, name: &str) -> PathBuf {
        let repo = self.projects().join(name);
        init_repo(&repo);
        repo
    }

    fn cloned_repo(&self, name: &str, default_branch: &str) -> (PathBuf, PathBuf) {
        let upstream = self.root.join("upstream").join(name);
        init_repo_on(&upstream, default_branch);
        let repo = self.projects().join(name);
        run(git(&self.projects(), &["clone", "-q"])
            .arg(&upstream)
            .arg(&repo));
        (upstream, repo)
    }

    fn github_repo(&self, name: &str) -> PathBuf {
        let (_, repo) = self.cloned_repo(name, "main");
        run(&mut git(
            &repo,
            &[
                "remote",
                "set-url",
                "origin",
                &format!("git@github.com:acme/{name}.git"),
            ],
        ));
        repo
    }

    fn write_script(&self, name: &str, body: &str) {
        let path = self.root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).expect("script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make executable");
    }

    fn gh(&self, logged_in: bool, pull_requests: &[(&str, &str, &str)]) {
        let lines: String = pull_requests
            .iter()
            .map(|(state, head, url)| format!("{state}\t{head}\t{url}\n"))
            .collect();
        self.write_script(
            "gh",
            &format!(
                "printf '%s\\n' \"$*\" >> \"{log}\"\n\
case \"$1 $2\" in\n\
  'auth status') exit {status} ;;\n\
  'pr list') printf '%s' '{lines}' ;;\n\
esac\n",
                log = self.gh_log().display(),
                status = if logged_in { 0 } else { 1 },
            ),
        );
    }

    /// Puts a `git` on the test PATH that logs each call's arguments before running the real one.
    fn log_git_calls(&self) -> PathBuf {
        let log = self.root.join("git.log");
        fs::remove_file(self.root.join("bin/git")).expect("remove the git link");
        self.write_script(
            "git",
            &format!(
                "printf '%s\\n' \"$*\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
                log.display(),
                installed_git().display()
            ),
        );
        log
    }

    fn gh_log(&self) -> PathBuf {
        self.root.join("gh.log")
    }

    fn gh_calls(&self) -> Vec<String> {
        fs::read_to_string(self.gh_log())
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn worktree(&self, repo: &Path, name: &str) -> PathBuf {
        let path = self.worktrees().join(name);
        run(git(repo, &["worktree", "add", "-q", "-b", name]).arg(&path));
        path
    }

    fn idle_worktree(&self, repo: &Path, name: &str) -> PathBuf {
        let path = self.worktree(repo, name);
        age_worktree(&path);
        path
    }

    fn dry_run_command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_balai"));
        command
            .args(["clean", "--dry-run"])
            .env("HOME", self.root.join("home"))
            .env("PATH", self.root.join("bin"))
            .env("GIT_SSH_COMMAND", self.root.join("bin/ssh"))
            .env("GIT_SSH_VARIANT", "simple")
            .env_remove("XDG_CONFIG_HOME");
        command
    }

    fn dry_run(&self) -> Output {
        self.dry_run_command().output().expect("balai runs")
    }

    fn listing(&self) -> String {
        let output = self.dry_run();
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
    }
}

fn installed_git() -> PathBuf {
    env::split_paths(&env::var_os("PATH").expect("PATH is set"))
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("git is installed")
}

fn head(worktree: &Path) -> String {
    run(&mut git(worktree, &["rev-parse", "HEAD"]))
        .trim()
        .to_owned()
}

fn git(dir: &Path, args: &[&str]) -> Command {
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

fn run(command: &mut Command) -> String {
    let output = command.output().expect("git runs");
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout)
}

fn init_repo(path: &Path) {
    init_repo_on(path, "main");
}

fn init_repo_on(path: &Path, branch: &str) {
    fs::create_dir_all(path).expect("repo dir");
    run(&mut git(path, &["init", "-q", "-b", branch]));
    fs::write(path.join("README.md"), "hello\n").expect("readme");
    fs::write(path.join(".gitignore"), "ignored/\n").expect("gitignore");
    run(&mut git(path, &["add", "."]));
    run(&mut git(path, &["commit", "-q", "-m", "first"]));
}

fn commit(dir: &Path, name: &str) {
    fs::write(dir.join(name), "work\n").expect("work file");
    run(&mut git(dir, &["add", "."]));
    run(&mut git(dir, &["commit", "-q", "-m", name]));
}

fn section<'a>(listing: &'a str, title: &str) -> &'a str {
    let header = format!("{title}:\n");
    let Some(start) = listing.find(&header) else {
        return "";
    };
    let body = &listing[start + header.len()..];
    body.find("\n\n").map_or(body, |end| &body[..end])
}

fn line_for<'a>(text: &'a str, path: &Path) -> &'a str {
    let path = path.display().to_string();
    text.lines()
        .find(|line| line.contains(&path))
        .unwrap_or_else(|| panic!("{path} missing from:\n{text}"))
}

fn git_dir(worktree: &Path) -> PathBuf {
    PathBuf::from(run(&mut git(worktree, &["rev-parse", "--absolute-git-dir"])).trim())
}

fn age_worktree(worktree: &Path) {
    age_files_in(worktree);
    age(worktree);
    let git_dir = git_dir(worktree);
    for name in ["HEAD", "index", "logs/HEAD"] {
        let path = git_dir.join(name);
        if path.exists() {
            age(&path);
        }
    }
}

fn age_files_in(dir: &Path) {
    for entry in fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("dir entry").path();
        if path.file_name() == Some(".git".as_ref()) {
            continue;
        }
        if path.is_dir() {
            age_files_in(&path);
        }
        age(&path);
    }
}

fn age(path: &Path) {
    File::open(path)
        .expect("open to age")
        .set_modified(SystemTime::now() - TEN_DAYS)
        .expect("set modified");
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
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
fn lists_an_idle_worktree_with_its_size_and_a_total() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");

    let listing = fixture.listing();

    let line = listing
        .lines()
        .find(|line| line.contains(&worktree.display().to_string()))
        .unwrap_or_else(|| panic!("worktree missing from:\n{listing}"));
    assert!(line.contains(" kB") || line.contains(" B"), "{listing}");
    assert!(listing.contains("Total: "), "{listing}");
}

#[test]
fn lists_landed_worktrees_with_submodules_git_wont_remove_as_reviews() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let library = fixture.root.join("library");
    init_repo(&library);
    let submodule = "vendor/shared library";
    run(git(
        &repo,
        &["-c", "protocol.file.allow=always", "submodule", "add", "-q"],
    )
    .arg(&library)
    .arg(submodule));
    let embedded = "embedded";
    run(git(&repo, &["clone", "-q"]).arg(&library).arg(embedded));
    run(&mut git(&repo, &["add", embedded]));
    run(&mut git(&repo, &["commit", "-qm", "add library twice"]));

    let uninitialized = fixture.worktree(&repo, "uninitialized");
    let initialized = fixture.worktree(&repo, "initialized");
    run(&mut git(
        &initialized,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "-q",
            "--",
            submodule,
        ],
    ));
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
    line_for(remove, &uninitialized);
    for worktree in [&initialized, &populated] {
        assert!(
            !remove.contains(&worktree.display().to_string()),
            "{listing}"
        );
        assert!(
            line_for(review, worktree).contains("has submodules"),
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

    assert!(!listing.contains(&repo.display().to_string()), "{listing}");
}

#[test]
fn leaves_out_a_worktree_with_a_recent_file() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::write(worktree.join("notes.txt"), "new\n").expect("new file");

    let listing = fixture.listing();

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
}

#[test]
fn leaves_out_a_worktree_with_recent_git_state() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::write(git_dir(&worktree).join("HEAD"), "ref: refs/heads/feature\n").expect("touch HEAD");

    let listing = fixture.listing();

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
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

    assert!(listing.contains("No idle worktrees"), "{listing}");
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
    assert!(
        !stdout.contains(&worktree.display().to_string()),
        "{stdout}"
    );
    let calls = fs::read_to_string(log).expect("git call log");
    assert_eq!(calls_in(&calls, &worktree), Vec::<&str>::new(), "{calls}");
}

#[test]
fn lists_files_of_a_recent_worktree_when_git_resolves_its_git_folder() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = recent_worktree_with_a_corrupt_index(&fixture, &repo);

    let output = fixture
        .dry_run_command()
        .env("GIT_CEILING_DIRECTORIES", fixture.root.join("nowhere"))
        .output()
        .expect("balai runs");

    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    line_for(section(&stdout, "Failed"), &worktree);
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
    line_for(section(&stdout, "Failed"), &worktree);
}

#[test]
fn ignores_recent_gitignored_files() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::create_dir_all(worktree.join("ignored")).expect("ignored dir");
    fs::write(worktree.join("ignored/cache.bin"), vec![0u8; 200_000]).expect("ignored file");

    let listing = fixture.listing();

    let line = listing
        .lines()
        .find(|line| line.contains(&worktree.display().to_string()))
        .unwrap_or_else(|| panic!("worktree missing from:\n{listing}"));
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
    assert!(
        skipped.contains(&worktree.display().to_string()),
        "{listing}"
    );
    assert!(skipped.contains("locked"), "{listing}");
    assert!(!listing.contains("Total: "), "{listing}");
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
        listing.contains("Worktree records to prune: 1"),
        "{listing}"
    );
    assert!(record.exists(), "the dry run pruned the record");
}

#[test]
fn changes_nothing_on_disk_but_what_the_fetch_brings() {
    let fixture = Fixture::new();
    let (_, app) = fixture.cloned_repo("app", "main");
    let (lib_upstream, lib) = fixture.cloned_repo("lib", "main");
    for (repo, idle) in [(&app, "app-idle"), (&lib, "lib-idle")] {
        run(&mut git(repo, &["fetch", "-q"]));
        fixture.idle_worktree(repo, idle);
    }
    fixture.worktree(&app, "busy");
    let gone = fixture.idle_worktree(&app, "gone");
    fs::remove_dir_all(&gone).expect("remove worktree folder");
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
        listing.contains(&shallow_worktree.display().to_string()),
        "{listing}"
    );
    assert!(
        !listing.contains(&deep_worktree.display().to_string()),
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
        listing.matches(&worktree.display().to_string()).count(),
        1,
        "{listing}"
    );
}

#[test]
fn says_so_when_no_worktree_is_idle() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    fixture.worktree(&repo, "busy");

    let listing = fixture.listing();

    assert!(listing.contains("No idle worktrees"), "{listing}");
}

#[test]
fn leaves_out_a_locked_worktree_that_is_not_idle() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktree(&repo, "feature");
    run(git(&repo, &["worktree", "lock"]).arg(&worktree));

    let listing = fixture.listing();

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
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
    assert!(
        skipped.contains(&worktree.display().to_string()),
        "{listing}"
    );
    assert!(skipped.contains("folder missing"), "{listing}");
    assert!(!listing.contains("records to prune"), "{listing}");
}

#[test]
fn reports_a_missing_root_as_a_skipped_check() {
    let fixture = Fixture::new();
    let missing = fixture.root.join("nowhere");
    fixture.write_config(&format!("roots = [{missing:?}]\n"));

    let listing = fixture.listing();

    assert!(listing.contains("Skipped checks"), "{listing}");
    assert!(
        listing.contains(&missing.display().to_string()),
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
    assert!(stdout.contains(&healthy.display().to_string()), "{stdout}");
    let failed = stdout
        .split("Failed")
        .nth(1)
        .unwrap_or_else(|| panic!("no failed section in:\n{stdout}"));
    assert!(failed.contains(&broken.display().to_string()), "{stdout}");
}

#[test]
fn removes_a_landed_clean_worktree() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.idle_worktree(&repo, "feature");

    let listing = fixture.listing();

    line_for(section(&listing, "Remove"), &worktree);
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

    let line = line_for(section(&listing, "Review"), &worktree);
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
        line_for(review, &changed).contains("has changes"),
        "{listing}"
    );
    assert!(
        line_for(review, &untracked).contains("has changes"),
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
    run(git(
        &repo,
        &["-c", "protocol.file.allow=always", "submodule", "add", "-q"],
    )
    .arg(&vendor)
    .arg("vendor"));
    run(&mut git(&repo, &["commit", "-q", "-m", "add vendor"]));
    run(&mut git(&repo, &["config", "diff.ignoreSubmodules", "all"]));
    let worktree = fixture.worktree(&repo, "feature");
    run(&mut git(
        &worktree,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "-q",
            "--init",
        ],
    ));
    fs::write(worktree.join("vendor/README.md"), "changed\n").expect("change submodule");
    age_worktree(&worktree);
    age(&worktree.join("vendor"));

    let listing = fixture.listing();

    let line = line_for(section(&listing, "Review"), &worktree);
    assert!(line.contains("has changes"), "{listing}");
    assert!(section(&listing, "Remove").is_empty(), "{listing}");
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
    let line = line_for(section(&listing, "Review"), &worktree);
    assert!(line.contains("fetch failed"), "{listing}");
    assert!(section(&listing, "Remove").is_empty(), "{listing}");
    line_for(section(&listing, "Failed"), &repo);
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

    let line = line_for(section(&listing, "Skipped"), &outside);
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

    line_for(section(&listing, "Remove"), &worktree);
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
fn reports_once_that_gh_is_not_installed_with_the_worktrees_affected() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    idle_worktree_ahead(&fixture, &repo, "one");
    idle_worktree_ahead(&fixture, &repo, "two");
    fixture.idle_worktree(&repo, "landed");

    let listing = fixture.listing();

    let checks = section(&listing, "Skipped checks");
    assert_eq!(checks.lines().count(), 1, "{listing}");
    assert!(checks.contains("gh isn't installed"), "{listing}");
    assert!(checks.contains("2 worktrees"), "{listing}");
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

    let checks = section(&listing, "Skipped checks");
    assert!(checks.contains("gh isn't logged in"), "{listing}");
    assert!(checks.contains("2 worktrees"), "{listing}");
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

    let checks = section(&listing, "Skipped checks");
    assert!(checks.contains("gh is older than 2.57"), "{listing}");
    assert!(!checks.contains("logged in"), "{listing}");
}

#[test]
fn leaves_out_a_worktree_with_a_deleted_tracked_file() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::remove_file(worktree.join("README.md")).expect("delete tracked file");

    let listing = fixture.listing();

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
}

#[test]
fn leaves_out_a_worktree_with_a_renamed_tracked_file() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::rename(worktree.join("README.md"), worktree.join("OLD.md")).expect("rename");

    let listing = fixture.listing();

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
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

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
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
    assert!(stdout.contains(&worktree.display().to_string()), "{stdout}");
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

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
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

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
}

#[test]
fn lists_a_worktree_whose_tracked_file_was_deleted_before_the_idle_period() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktree(&repo, "feature");
    fs::remove_file(worktree.join("README.md")).expect("delete tracked file");
    age_worktree(&worktree);

    let listing = fixture.listing();

    assert!(
        listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
}

#[test]
fn ignores_a_root_that_is_a_checkout_with_an_upper_case_git_folder() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    fs::rename(repo.join(".git"), repo.join(".GIT")).expect("rename .git");
    fixture.write_config(&format!("roots = [{repo:?}]\n"));

    let listing = fixture.listing();

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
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
        line_for(section(&listing, "Remove"), worktree);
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

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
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

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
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

    assert!(!listing.contains(&moved.display().to_string()), "{listing}");
}

#[test]
fn reads_git_state_from_the_git_dir_the_environment_sets() {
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
    assert!(
        !stdout.contains(&worktree.display().to_string()),
        "{stdout}"
    );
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

    let remove = section(&listing, "Remove");
    line_for(remove, &sparse);
    line_for(remove, &sparse_index);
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

    line_for(section(&listing, "Remove"), &worktree);
}

#[test]
fn leaves_out_a_worktree_whose_tracked_symlink_was_deleted() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.worktree(&repo, "feature");
    symlink("README.md", worktree.join("link")).expect("symlink");
    run(&mut git(&worktree, &["add", "link"]));
    run(&mut git(&worktree, &["commit", "-q", "-m", "link"]));
    age_worktree(&worktree);
    fs::remove_file(worktree.join("link")).expect("delete symlink");

    let listing = fixture.listing();

    assert!(
        !listing.contains(&worktree.display().to_string()),
        "{listing}"
    );
}
