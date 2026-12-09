use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::{Result, bail};

use crate::detached::NoAnswer;
use crate::gh::{self, PullRequest, State};
use crate::identity::Identity;
use crate::landed::{Lookup, PullRequests};
use crate::plan::Plan;
use crate::prompt::{Choice, Interrupted, Launch, Prompt};
use crate::worktrees;

#[derive(Debug)]
pub enum Reply {
    Yes,
    No,
    Pick(Choice),
    Interrupt,
}

/// Answers each prompt with the next reply, and panics on a prompt it has no reply for.
#[derive(Default)]
pub struct Script {
    replies: VecDeque<Reply>,
    pub questions: Vec<String>,
    pub offered: Vec<Vec<Choice>>,
    pub shown: String,
}

impl Script {
    pub fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self {
            replies: replies.into_iter().collect(),
            ..Self::default()
        }
    }

    pub fn is_done(&self) -> bool {
        self.replies.is_empty()
    }
}

impl Prompt for Script {
    fn show(&mut self, text: &str) {
        self.shown.push_str(text);
    }

    fn confirm(&mut self, question: &str) -> Result<bool> {
        self.questions.push(question.to_owned());
        match self.replies.pop_front() {
            Some(Reply::Yes) => Ok(true),
            Some(Reply::No) => Ok(false),
            Some(Reply::Interrupt) => Err(Interrupted.into()),
            other => panic!("asked {question:?}, but the script replies {other:?}"),
        }
    }

    fn choose(&mut self, question: &str, choices: &[Choice]) -> Result<Choice> {
        self.questions.push(question.to_owned());
        self.offered.push(choices.to_vec());
        match self.replies.pop_front() {
            Some(Reply::Pick(choice)) => {
                assert!(choices.contains(&choice), "{choice:?} not in {choices:?}");
                Ok(choice)
            }
            Some(Reply::Interrupt) => Err(Interrupted.into()),
            other => panic!("asked {question:?}, but the script replies {other:?}"),
        }
    }
}

/// Records each command instead of running it.
#[derive(Default)]
pub struct Launched {
    pub commands: Vec<Vec<String>>,
}

impl Launch for Launched {
    fn launch(&mut self, command: Command) -> Result<()> {
        let program = command.get_program();
        self.commands.push(
            std::iter::once(program)
                .chain(command.get_args())
                .map(|part| part.to_string_lossy().into_owned())
                .collect(),
        );
        Ok(())
    }
}

/// Answers pull request lookups from a table, and records every call.
#[derive(Default)]
pub struct GitHub {
    unavailable: Option<&'static str>,
    /// Every lookup ends without an answer.
    silent: bool,
    table: BTreeMap<(String, String), Vec<PullRequest>>,
    failing: BTreeSet<(String, String)>,
    pub probes: usize,
    /// The repository and the branches of each call.
    pub calls: Vec<(String, Vec<String>)>,
}

impl GitHub {
    pub fn unavailable(reason: &'static str) -> Self {
        Self {
            unavailable: Some(reason),
            ..Self::default()
        }
    }

    pub fn silent() -> Self {
        Self {
            silent: true,
            ..Self::default()
        }
    }

    pub fn with(mut self, branch: &str, state: State, head: &str) -> Self {
        let pull_requests = self
            .table
            .entry((REPOSITORY.to_owned(), branch.to_owned()))
            .or_default();
        pull_requests.push(PullRequest {
            state,
            head: head.to_owned(),
            url: format!(
                "https://github.com/{REPOSITORY}/pull/{}",
                pull_requests.len() + 1
            ),
        });
        self
    }

    pub fn failing(mut self, branch: &str) -> Self {
        self.failing
            .insert((REPOSITORY.to_owned(), branch.to_owned()));
        self
    }
}

impl PullRequests for GitHub {
    fn unavailable_reason(&mut self) -> Option<String> {
        self.probes += 1;
        self.unavailable.map(str::to_owned)
    }

    fn pull_requests(
        &mut self,
        repository: &str,
        lookups: &[Lookup],
    ) -> Vec<Result<Vec<PullRequest>>> {
        let branches = lookups.iter().map(|lookup| lookup.branch.to_owned());
        self.calls.push((repository.to_owned(), branches.collect()));
        lookups
            .iter()
            .map(|lookup| {
                let key = (repository.to_owned(), lookup.branch.to_owned());
                if self.silent {
                    return Err(NoAnswer {
                        host: Some(gh::HOST.to_owned()),
                        deadline: DEADLINE,
                    }
                    .into());
                }
                if self.failing.contains(&key) {
                    bail!("gh failed: lookup of {} failed", lookup.branch);
                }
                Ok(self.table.get(&key).cloned().unwrap_or_default())
            })
            .collect()
    }
}

/// The deadline of fetches and gh calls in tests that don't wait for one.
pub const DEADLINE: Duration = Duration::from_secs(30);

/// The GitHub repository of `Fixture::serve_origin_as_github`.
pub const REPOSITORY: &str = "acme/app";

pub struct Fixture {
    _dir: tempfile::TempDir,
    pub home: PathBuf,
    pub repo: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap().join("home");
        let repo = home.join("projects/app");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        Self {
            _dir: dir,
            home,
            repo,
        }
    }

    /// A repository cloned from an upstream whose default branch is `default_branch`.
    pub fn cloned(default_branch: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap().join("home");
        let upstream = home.with_file_name("upstream");
        fs::create_dir_all(&upstream).unwrap();
        git(&upstream, &["init", "-q", "-b", default_branch]);
        commit(&upstream, "README.md", "first");
        let repo = home.join("projects/app");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["clone", "-q", &text(&upstream), "."]);
        Self {
            _dir: dir,
            home,
            repo,
        }
    }

    pub fn upstream(&self) -> PathBuf {
        self.home.with_file_name("upstream")
    }

    /// Points origin at `REPOSITORY` on GitHub, fetched from the upstream over a local ssh command.
    pub fn serve_origin_as_github(&self) {
        let github = format!("git@{}:{REPOSITORY}.git", gh::HOST);
        let upload_pack = format!(
            "serve() {{ exec git upload-pack '{}'; }}; serve",
            text(&self.upstream())
        );
        git(&self.repo, &["remote", "set-url", "origin", &github]);
        git(&self.repo, &["config", "ssh.variant", "simple"]);
        git(&self.repo, &["config", "core.sshCommand", &upload_pack]);
    }

    pub fn break_origin_fetch(&self) {
        git(&self.repo, &["config", "core.sshCommand", "false"]);
    }

    /// Makes every fetch from origin wait without an answer.
    pub fn hang_origin_fetch(&self) {
        git(&self.repo, &["config", "ssh.variant", "simple"]);
        git(
            &self.repo,
            &[
                "config",
                "core.sshCommand",
                "hang() { exec sleep 60; }; hang",
            ],
        );
    }

    /// The worktree as `git worktree list` would show it.
    pub fn identity(&self, worktree: &Path) -> Identity {
        let head = git_command(worktree, &["rev-parse", "--verify", "-q", "HEAD"])
            .output()
            .unwrap();
        let reference = git_command(worktree, &["symbolic-ref", "-q", "HEAD"])
            .output()
            .unwrap();
        Identity {
            path: worktree.to_owned(),
            repo: self.repo.clone(),
            head: head
                .status
                .success()
                .then(|| String::from_utf8_lossy(head.stdout.trim_ascii_end()).into_owned()),
            reference: reference
                .status
                .success()
                .then(|| reference.stdout.trim_ascii_end().to_vec()),
        }
    }

    pub fn worktree(&self, name: &str) -> PathBuf {
        self.worktree_at(&self.home.join("worktrees").join(name), name)
    }

    pub fn worktree_at(&self, path: &Path, branch: &str) -> PathBuf {
        git(
            &self.repo,
            &["worktree", "add", "-q", "-b", branch, &text(path)],
        );
        path.to_owned()
    }

    /// Returns `None` when this git can't store a non-UTF-8 ref.
    pub fn worktree_on_non_utf8_branch(&self) -> Option<PathBuf> {
        let migrated = git_command(&self.repo, &["refs", "migrate", "--ref-format=reftable"])
            .output()
            .unwrap();
        if !migrated.status.success() {
            eprintln!("skipped: a non-UTF-8 ref needs the reftable backend (git 2.46 or newer)");
            return None;
        }
        let path = self.home.join("worktrees/feature");
        let added = git_command(&self.repo, &["worktree", "add", "-q", "-b"])
            .arg(OsStr::from_bytes(&NON_UTF8_REF[b"refs/heads/".len()..]))
            .arg(&path)
            .status()
            .unwrap();
        assert!(added.success());
        Some(path)
    }

    pub fn plan(&self) -> Plan {
        self.plan_with(&mut GitHub::default())
    }

    pub fn plan_with(&self, github: &mut GitHub) -> Plan {
        self.plan_within(DEADLINE, github)
    }

    /// Plans with `deadline` for each fetch and gh call.
    pub fn plan_within(&self, deadline: Duration, github: &mut GitHub) -> Plan {
        worktrees::plan(
            &[self.home.join("projects")],
            Duration::ZERO,
            SystemTime::now() + Duration::from_secs(60),
            &self.home,
            deadline,
            github,
        )
    }

    pub fn commit_submodule(&self) {
        let library = self.home.with_file_name("library");
        fs::create_dir_all(&library).unwrap();
        git(&library, &["init", "-q", "-b", "main"]);
        commit(&library, "library.txt", "library");
        git(
            &self.repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &text(&library),
                SUBMODULE,
            ],
        );
        git(&self.repo, &["commit", "-q", "-m", "add library"]);
    }

    pub fn has_branch(&self, name: &str) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args([
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{name}"),
            ])
            .status()
            .unwrap()
            .success()
    }

    pub fn records(&self) -> String {
        git(&self.repo, &["worktree", "list", "--porcelain"])
    }
}

pub const SUBMODULE: &str = "vendor/library";

pub const NON_UTF8_REF: &[u8] = b"refs/heads/feature-\xff";

pub fn init_submodules(worktree: &Path) {
    git(
        worktree,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "-q",
        ],
    );
}

pub fn commit(worktree: &Path, file: &str, message: &str) {
    fs::write(worktree.join(file), format!("{message}\n")).unwrap();
    git(worktree, &["add", "."]);
    git(worktree, &["commit", "-q", "-m", message]);
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = git_command(dir, args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub fn git_command(dir: &Path, args: &[&str]) -> Command {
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

pub fn text(path: &Path) -> String {
    path.display().to_string()
}
