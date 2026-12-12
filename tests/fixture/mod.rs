#![allow(dead_code, reason = "each test crate uses part of the fixture")]

use std::env;
use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use tempfile::TempDir;

/// The programs the built-in command and container targets run, on the test PATH as stubs
/// that find nothing to do.
pub const BUILT_IN_PROGRAMS: [&str; 4] = ["brew", "mise", "docker", "podman"];

pub const TEN_DAYS: Duration = Duration::from_secs(10 * 24 * 60 * 60);

pub struct Fixture {
    _dir: TempDir,
    pub root: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("canonical temp dir");
        fs::create_dir_all(root.join("home/.config/balai")).expect("config dir");
        fs::create_dir_all(root.join("projects")).expect("projects dir");
        fs::create_dir_all(root.join("home/worktrees")).expect("worktrees dir");
        fs::create_dir_all(root.join("bin")).expect("bin dir");
        fs::create_dir_all(root.join("tmp")).expect("tmp dir");
        fs::create_dir_all(root.join("tmpdir")).expect("TMPDIR");
        symlink(installed("git"), root.join("bin/git")).expect("git on the test PATH");
        symlink(installed("plutil"), root.join("bin/plutil")).expect("plutil on the test PATH");
        symlink(installed("sqlite3"), root.join("bin/sqlite3")).expect("sqlite3 on the test PATH");
        let fixture = Self { _dir: dir, root };
        fixture.write_script(
            "ssh",
            &format!(
                "repo=${{2#*/}}\nexec git upload-pack \"{}/upstream/${{repo%.git\\'}}\"\n",
                fixture.root.display()
            ),
        );
        for program in BUILT_IN_PROGRAMS {
            fixture.write_script(program, "");
        }
        fixture.write_config(&format!(
            "scan_folders = [{:?}]\n\n[targets.worktrees]\nidle_days = 3\n",
            fixture.projects()
        ));
        fixture.write_weekly_check(&format!("last_check = {}\n", today()));
        fixture
    }

    pub fn weekly_check(&self) -> PathBuf {
        self.root
            .join("home/Library/Application Support/balai/weekly-check.toml")
    }

    pub fn write_weekly_check(&self, text: &str) {
        let path = self.weekly_check();
        fs::create_dir_all(path.parent().expect("a folder")).expect("balai's folder");
        fs::write(path, text).expect("weekly-check.toml");
    }

    pub fn write_config(&self, text: &str) {
        fs::write(self.config_path(), text).expect("config");
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join("home/.config/balai/config.toml")
    }

    /// The folder balai treats as `/private/tmp`.
    pub fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }

    pub fn run_record(&self) -> PathBuf {
        self.root
            .join("home/Library/Application Support/balai/last-run.toml")
    }

    pub fn read_run_record(&self) -> toml::Table {
        let text = fs::read_to_string(self.run_record()).expect("a run record");
        toml::from_str(&text).unwrap_or_else(|error| panic!("{error}\n{text}"))
    }

    pub fn projects(&self) -> PathBuf {
        self.root.join("projects")
    }

    pub fn worktrees(&self) -> PathBuf {
        self.root.join("home/worktrees")
    }

    pub fn repo(&self, name: &str) -> PathBuf {
        let repo = self.projects().join(name);
        init_repo(&repo);
        repo
    }

    pub fn cloned_repo(&self, name: &str, default_branch: &str) -> (PathBuf, PathBuf) {
        let upstream = self.root.join("upstream").join(name);
        init_repo_on(&upstream, default_branch);
        let repo = self.projects().join(name);
        run(git(&self.projects(), &["clone", "-q"])
            .arg(&upstream)
            .arg(&repo));
        (upstream, repo)
    }

    pub fn github_repo(&self, name: &str) -> PathBuf {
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

    pub fn write_script(&self, name: &str, body: &str) {
        let path = self.root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).expect("script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make executable");
    }

    /// Answers `gh api graphql` with the pull requests given as (branch, state, head, url).
    pub fn gh(&self, logged_in: bool, pull_requests: &[(&str, &str, &str, &str)]) {
        self.gh_with_answer(logged_in, pull_requests, &self.gh_answer());
    }

    pub fn gh_with_answer(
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
    pub fn gh_answer(&self) -> String {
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

    pub fn gh_db(&self) -> PathBuf {
        let db = self.root.join("ghdb");
        fs::create_dir_all(&db).expect("gh db");
        db
    }

    /// Puts a `git` on the test PATH that logs each call's arguments before running the real one.
    pub fn log_git_calls(&self) -> PathBuf {
        let log = self.root.join("git.log");
        fs::remove_file(self.root.join("bin/git")).expect("remove the git link");
        self.write_script(
            "git",
            &format!(
                "printf '%s\\n' \"$*\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
                log.display(),
                installed("git").display()
            ),
        );
        log
    }

    /// Logs the start and end of each `git` call with `argument`, which waits `delay` seconds
    /// before it runs.
    pub fn trace_git(&self, argument: &str, delay: &str) -> PathBuf {
        let log = self.root.join("git-trace.log");
        let git = self.root.join("bin/git");
        fs::remove_file(&git).expect("remove the git link before writing over it");
        self.write_script(
            "git",
            &format!(
                "case \" $* \" in\n\
  *' {argument} '*)\n\
    echo start >> \"{log}\"\n\
    \"{sleep}\" {delay} || exit 1\n\
    \"{real}\" \"$@\"\n\
    status=$?\n\
    echo end >> \"{log}\"\n\
    exit $status ;;\n\
esac\n\
exec \"{real}\" \"$@\"\n",
                log = log.display(),
                real = installed("git").display(),
                sleep = installed("sleep").display(),
            ),
        );
        log
    }

    /// Makes each `git worktree remove` write `marker` to the terminal, then wait `delay` seconds.
    pub fn delay_git_worktree_remove(&self, marker: &str, delay: &str) {
        let git = self.root.join("bin/git");
        fs::remove_file(&git).expect("remove the git link before writing over it");
        self.write_script(
            "git",
            &format!(
                "case \" $* \" in\n\
  *' worktree remove '*)\n\
    printf '%s' '{marker}' > /dev/tty\n\
    \"{sleep}\" {delay} || exit 1 ;;\n\
esac\n\
exec \"{real}\" \"$@\"\n",
                real = installed("git").display(),
                sleep = installed("sleep").display(),
            ),
        );
    }

    /// Logs the start and end of each gh call; gh is logged in and finds no pull request.
    pub fn trace_gh(&self) -> PathBuf {
        let log = self.root.join("gh-calls.log");
        self.write_script(
            "gh",
            &format!(
                "echo \"start $1 $2\" >> \"{log}\"\n\"{sleep}\" 0.05 || exit 1\n{answer}\necho end >> \"{log}\"\n",
                log = log.display(),
                answer = self.gh_answer(),
                sleep = installed("sleep").display(),
            ),
        );
        log
    }

    pub fn gh_log(&self) -> PathBuf {
        self.root.join("gh.log")
    }

    pub fn gh_calls(&self) -> Vec<String> {
        fs::read_to_string(self.gh_log())
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub fn worktree(&self, repo: &Path, name: &str) -> PathBuf {
        let path = self.worktrees().join(name);
        run(git(repo, &["worktree", "add", "-q", "-b", name]).arg(&path));
        path
    }

    pub fn idle_worktree(&self, repo: &Path, name: &str) -> PathBuf {
        let path = self.worktree(repo, name);
        age_worktree(&path);
        path
    }

    /// Makes `~/code` the only scan folder, so worktrees under it can be removed.
    pub fn code_scan_folder(&self) -> PathBuf {
        let code = self.root.join("home/code");
        fs::create_dir_all(&code).expect("code scan folder");
        self.write_config(&format!("scan_folders = [{code:?}]\n"));
        code
    }

    /// A file at `relative` under the home folder, with it and each folder above it up to the
    /// home folder last changed `age` ago.
    pub fn home_file(&self, relative: &str, age: Duration) -> PathBuf {
        aged_file(&self.root.join("home"), relative, age)
    }

    /// A file in the folder balai treats as `/private/tmp`, aged like `home_file`.
    pub fn tmp_file(&self, relative: &str, age: Duration) -> PathBuf {
        aged_file(&self.tmp(), relative, age)
    }

    pub fn dry_run_command(&self) -> Command {
        self.command(&["clean", "--dry-run", "--verbose"])
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_balai"));
        command
            .args(args)
            .env("HOME", self.root.join("home"))
            .env("PATH", self.root.join("bin"))
            .env("GIT_SSH_COMMAND", self.root.join("bin/ssh"))
            .env("GIT_SSH_VARIANT", "simple")
            .env("BALAI_TEST_TMP", self.tmp())
            .env("TMPDIR", self.root.join("tmpdir"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("T3CODE_HOME")
            .env_remove("CODEX_HOME")
            .env_remove("GHQ_ROOT")
            .env_remove("HERDR_CONFIG_PATH")
            .env_remove("COLUMNS")
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR_FORCE");
        command
    }

    /// The folder as balai shows it: from `~/` inside the home folder, control characters escaped.
    pub fn shown(&self, path: &Path) -> String {
        let shown = match path.strip_prefix(self.root.join("home")) {
            Ok(inside) => format!("~/{}", inside.display()),
            Err(_) => path.display().to_string(),
        };
        shown
            .chars()
            .map(|c| {
                if c.is_control() {
                    c.escape_debug().to_string()
                } else {
                    c.to_string()
                }
            })
            .collect()
    }

    pub fn dry_run(&self) -> Output {
        self.dry_run_command().output().expect("balai runs")
    }

    pub fn listing(&self) -> String {
        let output = self.dry_run();
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
    }
}

/// An idle worktree on a new branch `name` at `path`, linked to `repo`.
pub fn idle_worktree_at(repo: &Path, path: &Path, name: &str) -> PathBuf {
    run(git(repo, &["worktree", "add", "-q", "-b", name]).arg(path));
    age_worktree(path);
    path.to_owned()
}

/// Today's date in UTC, as `weekly-check.toml` writes it.
pub fn today() -> String {
    days_ago(0)
}

/// The UTC date `days` days before today.
pub fn days_ago(days: u32) -> String {
    let output = Command::new("date")
        .args(["-u", "-v", &format!("-{days}d"), "+%F"])
        .output()
        .expect("date runs");
    String::from_utf8(output.stdout)
        .expect("a date")
        .trim()
        .to_owned()
}

pub fn installed(program: &str) -> PathBuf {
    env::split_paths(&env::var_os("PATH").expect("PATH is set"))
        .map(|dir| dir.join(program))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("{program} is installed"))
}

pub fn head(worktree: &Path) -> String {
    run(&mut git(worktree, &["rev-parse", "HEAD"]))
        .trim()
        .to_owned()
}

pub fn git(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        // Detached auto maintenance would keep writing to the repo after git returns.
        .args(["-c", "maintenance.auto=false"])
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

pub fn run(command: &mut Command) -> String {
    let output = command.output().expect("git runs");
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout)
}

pub fn init_repo(path: &Path) {
    init_repo_on(path, "main");
}

pub fn init_repo_on(path: &Path, branch: &str) {
    fs::create_dir_all(path).expect("repo dir");
    run(&mut git(path, &["init", "-q", "-b", branch]));
    fs::write(path.join("README.md"), "hello\n").expect("readme");
    fs::write(path.join(".gitignore"), "ignored/\n").expect("gitignore");
    run(&mut git(path, &["add", "."]));
    run(&mut git(path, &["commit", "-q", "-m", "first"]));
}

pub fn submodule(dir: &Path, args: &[&str]) -> Command {
    let mut command = git(dir, &["-c", "protocol.file.allow=always", "submodule"]);
    command.args(args);
    command
}

pub fn add_submodule(repo: &Path, url: &Path, path: &str) {
    run(submodule(repo, &["add", "-q"]).arg(url).arg(path));
}

pub fn init_submodule(worktree: &Path, path: &str) {
    run(&mut submodule(
        worktree,
        &["update", "--init", "-q", "--", path],
    ));
}

pub fn commit(dir: &Path, name: &str) {
    fs::write(dir.join(name), "work\n").expect("work file");
    run(&mut git(dir, &["add", "."]));
    run(&mut git(dir, &["commit", "-q", "-m", name]));
}

pub fn git_dir(worktree: &Path) -> PathBuf {
    PathBuf::from(run(&mut git(worktree, &["rev-parse", "--absolute-git-dir"])).trim())
}

pub fn age_worktree(worktree: &Path) {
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

pub fn age_files_in(dir: &Path) {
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

pub fn age(path: &Path) {
    File::open(path)
        .expect("open to age")
        .set_modified(SystemTime::now() - TEN_DAYS)
        .expect("set modified");
}

/// Waits up to 2 s for the processes `pids` to end.
pub fn assert_all_ended(pids: &[String]) {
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

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Writes git's temporary file at `relative` in `repo`'s `.git`, last changed `age` ago.
pub fn git_tmp_file(repo: &Path, relative: &str, age: Duration) -> PathBuf {
    let path = repo.join(".git").join(relative);
    fs::create_dir_all(path.parent().expect("a parent")).expect("objects folder");
    fs::write(&path, "partial\n").expect("temporary file");
    File::open(&path)
        .expect("open to age")
        .set_modified(SystemTime::now() - age)
        .expect("set modified");
    path
}

/// Stages a Worktrunk trash entry `name` in `repo`, last changed `age` ago.
pub fn trash_entry(repo: &Path, name: &str, age: Duration) -> PathBuf {
    let path = repo.join(".git/wt/trash").join(name);
    fs::create_dir_all(&path).expect("trash entry");
    fs::write(path.join("README.md"), "staged\n").expect("trash file");
    File::open(&path)
        .expect("open to age")
        .set_modified(SystemTime::now() - age)
        .expect("set modified");
    path
}

/// A file at `relative` in `base`, it and the folders above it up to `base` last changed `age` ago.
fn aged_file(base: &Path, relative: &str, age: Duration) -> PathBuf {
    let path = base.join(relative);
    fs::create_dir_all(path.parent().expect("a folder above")).expect("folders");
    fs::write(&path, "log\n").expect("file");
    for changed in path.ancestors().take_while(|folder| *folder != base) {
        File::open(changed)
            .expect("open to age")
            .set_modified(SystemTime::now() - age)
            .expect("set modified");
    }
    path
}

pub fn events(log: &Path) -> Vec<String> {
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The most calls running at once in a log of `start` and `end` lines.
pub fn peak(events: &[String]) -> usize {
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
