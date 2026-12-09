use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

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

    /// Answers `gh api graphql` with the pull requests given as (branch, state, head, url).
    fn gh(&self, logged_in: bool, pull_requests: &[(&str, &str, &str, &str)]) {
        self.gh_with_answer(logged_in, pull_requests, &self.gh_answer());
    }

    fn gh_with_answer(
        &self,
        logged_in: bool,
        pull_requests: &[(&str, &str, &str, &str)],
        answer: &str,
    ) {
        for (branch, state, head, url) in pull_requests {
            let rows = self.gh_db().join(branch);
            let mut text = fs::read_to_string(&rows).unwrap_or_default();
            text.push_str(&format!("{state}\t{head}\t{url}\n"));
            fs::write(rows, text).expect("pull request rows");
        }
        self.write_script(
            "gh",
            &format!(
                "printf '%s\\n' \"$*\" >> \"{log}\"\n\
case \"$1 $2\" in\n\
  'auth status') exit {status} ;;\n\
  'api graphql')\n{answer} ;;\n\
esac\n",
                log = self.gh_log().display(),
                status = if logged_in { 0 } else { 1 },
            ),
        );
    }

    /// Prints the rows of each `-f bN=<branch>` from `ghdb/<branch>`, then that alias's last page.
    fn gh_answer(&self) -> String {
        r#"for arg; do
  case $arg in
    b[0-9]*=*)
      alias=${arg%%=*}
      rows="DB/${arg#*=}"
      if [ -f "$rows" ]; then
        while IFS= read -r row; do printf '%s\t%s\n' "$alias" "$row"; done < "$rows"
      fi
      printf '%s\tPAGE\tfalse\t\n' "$alias" ;;
  esac
done"#
            .replace("DB", &self.gh_db().display().to_string())
    }

    fn gh_db(&self) -> PathBuf {
        let db = self.root.join("ghdb");
        fs::create_dir_all(&db).expect("gh db");
        db
    }

    /// Logs the start and end of each `git fetch`, which waits `delay` seconds before it runs.
    fn trace_git_fetches(&self, delay: &str) -> PathBuf {
        let log = self.root.join("fetches.log");
        let git = self.root.join("bin/git");
        fs::remove_file(&git).expect("remove the git link before writing over it");
        self.write_script(
            "git",
            &format!(
                "case \" $* \" in\n\
  *' fetch '*)\n\
    echo start >> \"{log}\"\n\
    sleep {delay}\n\
    \"{real}\" \"$@\"\n\
    status=$?\n\
    echo end >> \"{log}\"\n\
    exit $status ;;\n\
esac\n\
exec \"{real}\" \"$@\"\n",
                log = log.display(),
                real = installed_git().display(),
            ),
        );
        log
    }

    /// Logs the start and end of each gh call; gh is logged in and finds no pull request.
    fn trace_gh(&self) -> PathBuf {
        let log = self.root.join("gh-calls.log");
        self.write_script(
            "gh",
            &format!(
                "echo \"start $1 $2\" >> \"{log}\"\nsleep 0.05\n{answer}\necho end >> \"{log}\"\n",
                log = log.display(),
                answer = self.gh_answer(),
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

fn events(log: &Path) -> Vec<String> {
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The most calls running at once in a log of `start` and `end` lines.
fn peak(events: &[String]) -> usize {
    let mut running = 0;
    let mut peak = 0;
    for event in events {
        if event.starts_with("start") {
            running += 1;
            peak = peak.max(running);
        } else {
            running -= 1;
        }
    }
    peak
}

/// The plan with each size in the Remove and Review lists replaced by `<size>`.
fn without_sizes(plan: &str) -> String {
    plan.lines()
        .map(|line| {
            let mut fields: Vec<&str> = line.split("  ").collect();
            if line.starts_with("Total: ") {
                fields = vec!["Total: <size>"];
            } else if fields.len() >= 3 && fields[0].is_empty() {
                fields[2] = "<size>";
            }
            fields.join("  ") + "\n"
        })
        .collect()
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
fn fetches_the_first_repository_alone_then_eight_at_once_and_calls_gh_one_at_a_time() {
    let fixture = Fixture::new();
    for index in 0..10 {
        let repo = fixture.github_repo(&format!("app{index}"));
        idle_worktree_ahead(&fixture, &repo, &format!("feature{index}"));
    }
    let fetches = fixture.trace_git_fetches("0.5");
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
fn plans_failed_fetches_and_every_kind_of_worktree_in_repository_order() {
    let fixture = Fixture::new();
    let missing = fixture.root.join("missing");
    let (_, alpha) = fixture.cloned_repo("alpha", "main");
    fixture.idle_worktree(&alpha, "alpha-idle");
    run(git(&alpha, &["remote", "set-url", "origin"]).arg(&missing));
    let (_, bravo) = fixture.cloned_repo("bravo", "main");
    fixture.idle_worktree(&bravo, "bravo-landed");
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
        .split_once("\nFailed:\n")
        .unwrap_or_else(|| panic!("no failed section in:\n{listing}"));
    assert_eq!(
        without_sizes(plan),
        "\
Remove:
  <root>/home/worktrees/bravo-landed  <size>
Total: <size>

Review:
  <root>/home/worktrees/alpha-idle  <size>  fetch failed
  <root>/home/worktrees/bravo-dirty  <size>  has changes
  <root>/home/worktrees/charlie-idle  <size>  fetch failed
  <root>/home/worktrees/delta-ahead  <size>  not in the default branch

Skipped:
  <root>/home/worktrees/bravo-locked: locked

Worktree records to prune: 1
  <root>/home/worktrees/bravo-stale

Skipped checks:
  pull request check: remote isn't GitHub (3 worktrees)
"
    );
    let failures: Vec<&str> = failed
        .lines()
        .filter(|line| line.starts_with("  <root>"))
        .map(|line| line.split(": git failed").next().unwrap_or(line))
        .collect();
    assert_eq!(
        failures,
        [
            "  <root>/projects/alpha: can't fetch main from origin",
            "  <root>/projects/charlie: can't fetch main from origin",
        ]
    );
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
    fixture.gh(true, &[("feature", "MERGED", &head(&worktree), PR_URL)]);

    let listing = fixture.listing();

    line_for(section(&listing, "Remove"), &worktree);
    assert!(section(&listing, "Review").is_empty(), "{listing}");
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
    fixture.gh(true, &[]);

    let listing = fixture.listing();

    for worktree in [&feature, &other] {
        let line = line_for(section(&listing, "Review"), worktree);
        assert!(line.ends_with("not in the default branch"), "{listing}");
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
fn looks_up_the_exact_branch_name_when_a_tag_shares_it() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("app");
    idle_worktree_ahead(&fixture, &repo, "release");
    run(&mut git(&repo, &["tag", "release"]));
    fixture.gh(true, &[]);

    fixture.listing();

    let lookups = fixture.pull_request_lookups();
    assert!(lookups[0].contains("-f b0=release "), "{lookups:?}");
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
        line_for(section(&listing, "Remove"), worktree);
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
    assert!(section(&listing, "Remove").is_empty(), "{listing}");
    let line = line_for(section(&listing, "Failed"), &worktree);
    assert!(line.contains("gh: Something went wrong"), "{listing}");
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
    assert!(section(&listing, "Remove").is_empty(), "{listing}");
    line_for(section(&listing, "Failed"), &worktree);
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

    fn spawn_with_test_deadline(&self) -> Child {
        self.dry_run_command()
            .env("BALAI_TEST_DEADLINE", TEST_DEADLINE)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("balai starts")
    }

    fn dry_run_with_test_deadline(&self) -> (Output, Duration) {
        let started = Instant::now();
        let output = self
            .spawn_with_test_deadline()
            .wait_with_output()
            .expect("balai runs");
        (output, started.elapsed())
    }
}

/// The pids of the logged calls, each line `<what> <pid> ...`.
fn logged_pids(log: &Path) -> Vec<String> {
    events(log)
        .iter()
        .filter_map(|line| line.split(' ').nth(1).map(str::to_owned))
        .collect()
}

fn assert_all_ended(pids: &[String]) {
    let started = Instant::now();
    let running = || {
        pids.iter()
            .filter(|pid| {
                Command::new("kill")
                    .args(["-0", pid])
                    .stderr(Stdio::null())
                    .status()
                    .expect("kill runs")
                    .success()
            })
            .count()
    };
    while running() > 0 {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "fixture processes still running: {pids:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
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
    let started = Instant::now();

    let child = fixture.spawn_with_test_deadline();
    while events(&fetches).len() < 2 {
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the second repository's fetch didn't start: {:?}",
            events(&fetches)
        );
        thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().expect("balai runs");

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    for worktree in [&first_worktree, &second_worktree] {
        let line = line_for(section(&listing, "Review"), worktree);
        assert!(line.ends_with("  fetch failed"), "{listing}");
    }
    assert_eq!(
        section(&listing, "Failed").trim_end(),
        "  github.com: git fetch got no answer within 1 s\n    1 repository not fetched: app\n  \
gitlab.example: git fetch got no answer within 1 s\n    1 repository not fetched: lib"
    );
    assert_eq!(
        section(&listing, "Skipped checks"),
        "  pull request check: gh auth status got no answer within 1 s (1 worktree)\n  \
pull request check: remote isn't GitHub (1 worktree)"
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

    let (output, elapsed) = fixture.dry_run_with_test_deadline();

    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    assert_eq!(events(&fetches).len(), 1, "{:?}", events(&fetches));
    assert_eq!(
        section(&listing, "Failed").trim_end(),
        "  github.com: git fetch got no answer within 1 s\n    \
3 repositories not fetched: app0, app1 and 1 more"
    );
    assert_eq!(
        section(&listing, "Review").matches("fetch failed").count(),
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
    let landed = fixture.idle_worktree(&fetched, "landed");
    let fetches = fixture.ssh_hanging_for("none", "*app0*");
    fixture.gh(true, &[]);

    let (output, _) = fixture.dry_run_with_test_deadline();

    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    assert_eq!(events(&fetches).len(), 2, "{:?}", events(&fetches));
    line_for(section(&listing, "Remove"), &landed);
    let failure = line_for(section(&listing, "Failed"), &refused);
    assert!(
        failure.contains("can't fetch main from origin"),
        "{listing}"
    );
    assert!(
        failure.contains("Permission denied (publickey)."),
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

    let (output, elapsed) = fixture.dry_run_with_test_deadline();

    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    let listing = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{listing}");
    let calls = events(&gh_calls);
    assert_eq!(
        calls.iter().filter(|call| call.starts_with("api ")).count(),
        1,
        "{calls:?}"
    );
    for worktree in &worktrees {
        let line = line_for(section(&listing, "Review"), worktree);
        assert!(line.ends_with("  not in the default branch"), "{listing}");
    }
    assert_eq!(
        section(&listing, "Failed").trim_end(),
        "  pull request lookup: gh got no answer from github.com within 1 s\n    \
2 repositories not looked up: app0 and app1"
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

    let (output, _) = fixture.dry_run_with_test_deadline();

    assert_eq!(output.status.code(), Some(1), "{}", text(&output.stdout));
    assert_eq!(
        fs::read_to_string(&fetch_head).expect("FETCH_HEAD"),
        "earlier fetch\n"
    );
}
