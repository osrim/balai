use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt;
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
    fs::write(git_dir(&broken).join("index"), "not an index").expect("corrupt index");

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
fn shows_every_reason_for_a_review() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = fixture.worktree(&repo, "feature");
    commit(&worktree, "work.txt");
    fs::write(worktree.join("notes.txt"), "new\n").expect("untracked file");
    age_worktree(&worktree);

    let listing = fixture.listing();

    let line = line_for(section(&listing, "Review"), &worktree);
    assert!(line.contains("not in the default branch"), "{listing}");
    assert!(line.contains("has changes"), "{listing}");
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

    line_for(section(&listing, "Remove"), &landed);
    let line = line_for(section(&listing, "Review"), &ahead);
    assert!(line.contains("not in the default branch"), "{listing}");
}

#[test]
fn uses_the_branch_origin_head_points_at() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "trunk");
    let worktree = fixture.idle_worktree(&repo, "feature");

    let listing = fixture.listing();

    line_for(section(&listing, "Remove"), &worktree);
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

    let line = line_for(section(&listing, "Review"), &worktree);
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

    line_for(section(&listing, "Remove"), &worktree);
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

    let line = line_for(section(&listing, "Review"), &worktree);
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

    line_for(section(&listing, "Review"), &worktree);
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

    let line = line_for(section(&listing, "Review"), &worktree);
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
fn shows_the_merged_pull_request_of_a_worktree_with_changes() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fs::write(worktree.join("README.md"), "changed\n").expect("change");
    age_worktree(&worktree);
    fixture.gh(true, &[("MERGED", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(section(&listing, "Review"), &worktree);
    assert!(line.contains("has changes"), "{listing}");
    assert!(line.contains(PR_URL), "{listing}");
}

#[test]
fn ignores_a_merged_pull_request_whose_head_is_another_commit() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    let earlier = run(&mut git(&worktree, &["rev-parse", "HEAD~1"]));
    fixture.gh(true, &[("MERGED", earlier.trim(), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(section(&listing, "Review"), &worktree);
    assert!(line.contains("not in the default branch"), "{listing}");
}

#[test]
fn reviews_a_worktree_whose_pull_request_was_closed_without_merging() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.gh(true, &[("CLOSED", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(section(&listing, "Review"), &worktree);
    assert!(
        line.contains("pull request closed without merging"),
        "{listing}"
    );
    assert!(!line.contains("not in the default branch"), "{listing}");
    assert!(line.contains(PR_URL), "{listing}");
}

#[test]
fn reviews_a_worktree_whose_pull_request_is_open() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.gh(true, &[("OPEN", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    let line = line_for(section(&listing, "Review"), &worktree);
    assert!(line.contains("pull request open"), "{listing}");
    assert!(line.contains(PR_URL), "{listing}");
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

    line_for(section(&listing, "Remove"), &worktree);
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
fn reports_a_remote_that_is_not_github_as_a_skipped_check() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    fixture.gh(true, &[]);

    let listing = fixture.listing();

    let checks = section(&listing, "Skipped checks");
    assert!(checks.contains("remote isn't GitHub"), "{listing}");
    assert!(checks.contains("1 worktree"), "{listing}");
    line_for(section(&listing, "Review"), &worktree);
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

    line_for(section(&listing, "Remove"), &worktree);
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

    line_for(section(&listing, "Review"), &worktree);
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

const NON_UTF8_CHECK: &str = "  pull request check: branch name isn't valid UTF-8 (1 worktree)";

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
    let line = line_for(section(&listing, "Review"), &worktree);
    assert!(line.contains("not in the default branch"), "{listing}");
    assert_eq!(
        section(&listing, "Skipped checks")
            .lines()
            .collect::<Vec<_>>(),
        [NON_UTF8_CHECK],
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
        [NON_UTF8_CHECK],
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

    line_for(section(&listing, "Remove"), &worktree);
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
    line_for(section(&listing, "Remove"), &worktree);
    line_for(section(&listing, "Failed"), &repo);
}

#[test]
fn keeps_the_fetch_failure_beside_an_open_pull_request() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    let worktree = idle_worktree_ahead(&fixture, &repo, "feature");
    break_github_fetch(&repo);
    fixture.gh(true, &[("OPEN", &head(&worktree), PR_URL)]);

    let listing = text(&fixture.dry_run().stdout);

    let line = line_for(section(&listing, "Review"), &worktree);
    assert!(line.contains("fetch failed"), "{listing}");
    assert!(line.contains("pull request open"), "{listing}");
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
