use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::Result;

use crate::plan::Plan;
use crate::prompt::{Choice, Interrupted, Launch, Prompt};
use crate::screen::{Render, Styled};
use crate::term::Decision;
use crate::worktrees;

/// Colour on and Unicode glyphs, as on a UTF-8 terminal.
pub const STYLED: Decision = Decision {
    colour: true,
    unicode: true,
};

/// `value` rendered with colour on and Unicode glyphs.
pub fn styled(value: &(impl Render + ?Sized)) -> String {
    Styled::new(value, STYLED).to_string()
}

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
    pub reported: String,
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
    fn show(&mut self, value: &dyn Render) {
        self.shown
            .push_str(&Styled::new(value, Decision::PLAIN).to_string());
    }

    fn report(&mut self, value: &dyn Render) {
        self.reported
            .push_str(&Styled::new(value, Decision::PLAIN).to_string());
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

pub struct Fixture {
    _dir: tempfile::TempDir,
    pub home: PathBuf,
    pub repo: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        Self::init(&[])
    }

    /// Returns `None` when this git predates the reftable backend.
    pub fn reftable() -> Option<Self> {
        let version = Command::new("git").arg("--version").output().unwrap();
        has_reftable(&String::from_utf8_lossy(&version.stdout))
            .then(|| Self::init(&["--ref-format=reftable"]))
    }

    fn init(options: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap().join("home");
        let repo = home.join("projects/app");
        fs::create_dir_all(&repo).unwrap();
        let mut init = vec!["init", "-q", "-b", "main"];
        init.extend(options);
        git(&repo, &init);
        fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        Self {
            _dir: dir,
            home,
            repo,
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

    pub fn plan(&self) -> Plan {
        worktrees::plan(
            &[self.home.join("projects")],
            Duration::ZERO,
            SystemTime::now() + Duration::from_secs(60),
            &self.home,
        )
    }

    pub fn commit_submodule(&self, path: &str) {
        let library = self.home.with_file_name(path.replace('/', "-"));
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
                path,
            ],
        );
        git(&self.repo, &["commit", "-q", "-m", &format!("add {path}")]);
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

/// Returns `None` when this git can't store a non-UTF-8 ref.
pub fn worktree_on_non_utf8_branch() -> Option<(Fixture, PathBuf)> {
    let Some(fixture) = Fixture::reftable() else {
        eprintln!("skipped: a non-UTF-8 ref needs the reftable backend of git 2.46+");
        return None;
    };
    let path = fixture.home.join("worktrees/feature");
    let added = git_command(&fixture.repo, &["worktree", "add", "-q", "-b"])
        .arg(OsStr::from_bytes(&NON_UTF8_REF[b"refs/heads/".len()..]))
        .arg(&path)
        .status()
        .unwrap();
    assert!(added.success());
    Some((fixture, path))
}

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

fn has_reftable(version: &str) -> bool {
    let mut numbers = version
        .split_whitespace()
        .nth(2)
        .unwrap_or_default()
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or_default());
    (
        numbers.next().unwrap_or_default(),
        numbers.next().unwrap_or_default(),
    ) >= (2, 46)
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

/// Compares `actual` with `tests/snapshots/<name>`, or rewrites that file when `UPDATE_SNAPSHOTS=1`.
pub fn assert_snapshot(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(name);
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some_and(|value| value == "1") {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "{}: {error}; run with UPDATE_SNAPSHOTS=1 to write it",
            path.display()
        )
    });
    assert!(
        actual == expected,
        "{} differs; run with UPDATE_SNAPSHOTS=1 to accept\n--- expected\n{expected}\n--- actual\n{actual}",
        path.display()
    );
}

/// `text` without its SGR sequences (`ESC[<params>m`); any other escape stays.
pub fn strip(text: &str) -> String {
    let mut plain = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('\x1b') {
        plain.push_str(&rest[..start]);
        rest = match sgr_length(&rest[start..]) {
            Some(length) => &rest[start + length..],
            None => {
                plain.push('\x1b');
                &rest[start + 1..]
            }
        };
    }
    plain.push_str(rest);
    plain
}

/// The parameters of each SGR sequence in `text`, in order: `1` for `ESC[1m`.
pub fn sgr_codes(text: &str) -> Vec<&str> {
    text.match_indices('\x1b')
        .filter_map(|(start, _)| {
            let length = sgr_length(&text[start..])?;
            Some(&text[start + 2..start + length - 1])
        })
        .collect()
}

/// The length of the SGR sequence (`ESC[<digits and ;>m`) that opens `text`, if one does.
fn sgr_length(text: &str) -> Option<usize> {
    let params = text.strip_prefix("\x1b[")?;
    let end = params.find(|c: char| !(c.is_ascii_digit() || c == ';'))?;
    params[end..].starts_with('m').then_some(end + 3)
}

#[test]
fn reftable_needs_git_2_46() {
    assert!(has_reftable("git version 2.46.0"));
    assert!(has_reftable("git version 2.56.1\n"));
    assert!(has_reftable("git version 3.0.0"));
    assert!(!has_reftable("git version 2.45.2"));
    assert!(!has_reftable("git version 2.39.5 (Apple Git-154)"));
}
