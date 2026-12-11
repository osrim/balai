use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use anyhow::{Result, bail};

use crate::config::ScanFolder;
use crate::detached::NoAnswer;
use crate::error;
use crate::gh::{self, PullRequest, State};
use crate::identity::Identity;
use crate::merged::{Lookup, PullRequests};
use crate::plan::FailedSection;
use crate::plan::Plan;
use crate::progress::{self, End, Phase, Progress, Silent};
use crate::prompt::{
    self, Answer, Applying, Ask, Asked, Choice, Interrupted, Launch, LaunchError, Prompt, Question,
};
use crate::removal::{Report, Summary};
use crate::screen::{Reflow, Render, Styled};
use crate::target::{self, Detail, Target, View, entries};
use crate::term::Decision;
use crate::worktrees;

/// Colour on and Unicode glyphs, as on a UTF-8 terminal.
pub const STYLED: Decision = Decision {
    colour: true,
    unicode: true,
};

/// Colour off and Unicode glyphs, as with NO_COLOR on a UTF-8 terminal.
pub const UNICODE_PLAIN: Decision = Decision {
    colour: false,
    unicode: true,
};

/// The summary as balai prints it, without colour, for a home of `/Users/dev`, then the steps
/// that failed after the plan.
pub fn report(summary: &Summary) -> String {
    let report = Report {
        summary,
        repositories: &[],
        home: Path::new("/Users/dev"),
        width: 80,
        detail: Detail::Items,
    };
    let failed = FailedSection(entries::failed(&[], summary.failures(), report.home));
    format!(
        "{}{}",
        Styled::new(&report, Decision::PLAIN),
        Styled::new(&failed, Decision::PLAIN)
    )
}

#[derive(Debug)]
pub enum Reply {
    Yes,
    No,
    Pick(Choice),
    /// Esc, which takes the safe answer.
    Escape,
    /// Backspace.
    Back,
    /// `q`.
    Quit,
    /// Ctrl-C.
    Interrupt,
}

/// Answers each question with the next reply, and panics on a question it has no reply for.
#[derive(Default)]
pub struct Script {
    replies: VecDeque<Reply>,
    pub questions: Vec<String>,
    pub offered: Vec<Vec<Choice>>,
    /// The earlier answer highlighted at each question asked.
    pub selected: Vec<Option<Answer>>,
    pub shown: String,
    pub reported: String,
    /// Whether the record of the run goes to a terminal.
    pub on_terminal: bool,
    /// Whether each target leaves a row in place of its per-item lines.
    pub leaves_rows: bool,
    /// Each progress event and each reported text, in order.
    pub events: Recorder,
    /// The terminal columns the conversation wraps at.
    pub width: usize,
}

/// Records each progress event as text, phases with their items.
#[derive(Default)]
pub struct Recorder(Mutex<Vec<String>>);

impl Recorder {
    pub fn record(&self, event: String) {
        self.0.lock().unwrap().push(event);
    }

    pub fn events(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl Progress for Recorder {
    fn phase(&self, phase: Phase) {
        self.record(match phase {
            Phase::Discovery { scan_folders } => format!("discovery {scan_folders:?}"),
            Phase::Counted { activity, items } => format!("{activity} {items:?}"),
            Phase::Removal { items } => format!("{} {items:?}", progress::REMOVING),
            Phase::ToolConfigs { tools } => format!("{} {tools:?}", progress::READING_TOOLS),
            Phase::HomeScan { folder } => format!("{} {folder}", progress::SCANNING_HOME),
        });
    }

    fn started(&self, item: usize) {
        self.record(format!("started {item}"));
    }

    fn finished(&self, item: usize) {
        self.record(format!("finished {item}"));
    }

    fn end(&self, end: End) {
        self.record(format!("{end:?}"));
    }
}

impl Script {
    pub fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self {
            replies: replies.into_iter().collect(),
            width: 80,
            ..Self::default()
        }
    }

    pub fn is_done(&self) -> bool {
        self.replies.is_empty()
    }
}

impl Prompt for Script {
    fn width(&self) -> usize {
        self.width
    }

    fn review(&mut self, heading: &str, card: &dyn Reflow) {
        self.shown.push_str(&format!("\n{heading}\n"));
        Prompt::note(self, card);
    }

    fn note(&mut self, value: &dyn Reflow) {
        self.shown
            .push_str(&Styled::new(&*value.at(self.width), Decision::PLAIN).to_string());
    }

    fn confirm(&mut self, question: &str) -> Result<bool> {
        match self.reply(Question::Confirm(question), None)? {
            prompt::Reply::Answered(Answer::Confirmed(yes)) => Ok(yes),
            other => panic!("asked {question:?}, but the script replies {other:?}"),
        }
    }

    fn choose(&mut self, question: &str, choices: &[Choice]) -> Result<Choice> {
        match self.reply(Question::Choose(question, choices), None)? {
            prompt::Reply::Answered(Answer::Chosen(choice)) => Ok(choice),
            other => panic!("asked {question:?}, but the script replies {other:?}"),
        }
    }
}

impl Script {
    fn reply(&mut self, question: Question, selected: Option<Answer>) -> Result<prompt::Reply> {
        self.questions.push(question.text().to_owned());
        self.selected.push(selected);
        if let Question::Choose(_, choices) = question {
            self.offered.push(choices.to_vec());
        }
        let reply = self.replies.pop_front();
        Ok(match (question, reply) {
            (Question::Confirm(_) | Question::ConfirmDelete(_), Some(Reply::Yes)) => {
                prompt::Reply::Answered(Answer::Confirmed(true))
            }
            (Question::Confirm(_) | Question::ConfirmDelete(_), Some(Reply::No)) => {
                prompt::Reply::Answered(Answer::Confirmed(false))
            }
            (Question::Choose(_, choices), Some(Reply::Pick(choice))) => {
                assert!(choices.contains(&choice), "{choice:?} not in {choices:?}");
                prompt::Reply::Answered(Answer::Chosen(choice))
            }
            (_, Some(Reply::Escape)) => prompt::Reply::Answered(question.safe_answer()),
            (_, Some(Reply::Back)) => prompt::Reply::Back,
            (_, Some(Reply::Quit)) => prompt::Reply::Quit,
            (_, Some(Reply::Interrupt)) => return Err(Interrupted.into()),
            (question, other) => panic!("asked {question:?}, but the script replies {other:?}"),
        })
    }
}

/// Asks through the plan view's conversation, so `Back` and `Quit` work.
impl Ask for Script {
    fn width(&self) -> usize {
        self.width
    }

    fn restart(&mut self) {}

    fn start_target(&mut self) {}

    fn review(&mut self, heading: &str, card: &dyn Reflow) {
        Prompt::review(self, heading, card);
    }

    fn note(&mut self, value: &dyn Reflow) {
        Prompt::note(self, value);
    }

    fn replay(&mut self, _: Question, _: Answer) {}

    fn ask(
        &mut self,
        question: Question,
        selected: Option<Answer>,
        _: bool,
    ) -> Result<prompt::Reply> {
        match self.reply(question, selected) {
            Err(error) if error.is::<Interrupted>() => Ok(prompt::Reply::Stop),
            reply => reply,
        }
    }
}

impl Applying for Script {
    fn report(&mut self, value: &dyn Render) {
        let text = Styled::new(value, Decision::PLAIN).to_string();
        self.reported.push_str(&text);
        self.events.record(text);
    }

    fn records_to_terminal(&self) -> bool {
        self.on_terminal
    }

    fn leaves_rows(&self) -> bool {
        self.leaves_rows
    }

    fn start_progress(&mut self, phase: Phase) {
        self.events.phase(phase);
    }

    fn progress(&self) -> &dyn Progress {
        &self.events
    }
}

/// Asks every question of `target` with `replies`, then applies the answers unless a question
/// failed.
pub fn answer_then_apply(target: &mut dyn Target, replies: Vec<Reply>) -> (Script, Result<()>) {
    let mut script = Script::new(replies);
    let asked = target.ask(&mut script, &mut Launched::default());
    if asked.is_ok() {
        let view = View {
            width: 80,
            dry_run: false,
            detail: Detail::Short,
            plan_view: false,
        };
        let sections = target.sections(view);
        let actions = target::questions(&sections, false);
        // A review asks once or twice, and an unattended run asks about none.
        if target::questions(&sections, true) == actions {
            assert_eq!(
                script.questions.len(),
                actions,
                "a target asks one question for each action it lists"
            );
        }
        drop(sections);
        target.apply(&mut script);
    }
    (script, asked)
}

/// Asks every question of `targets` with `replies` as the plan view does, then applies the
/// answers once every question is answered, as a run does.
pub fn answer_then_apply_all<'a>(
    targets: &mut [Box<dyn Target + 'a>],
    replies: Vec<Reply>,
) -> (Script, Result<Asked>) {
    let mut script = Script::new(replies);
    let asked = prompt::ask_every(targets, &mut script, &mut Launched::default());
    if matches!(asked, Ok(Asked::Answered)) {
        for target in targets {
            target.apply(&mut script);
        }
    }
    (script, asked)
}

/// Records each command instead of running it.
#[derive(Default)]
pub struct Launched {
    pub commands: Vec<Vec<String>>,
    /// What each launched tool writes to stderr before it exits with status 1.
    failing_with: Option<String>,
}

impl Launched {
    pub fn failing_with(stderr: &str) -> Self {
        Self {
            failing_with: Some(stderr.to_owned()),
            ..Self::default()
        }
    }
}

impl Launch for Launched {
    fn launch(&mut self, command: Command) -> Result<(), LaunchError> {
        let program = command.get_program();
        self.commands.push(
            std::iter::once(program)
                .chain(command.get_args())
                .map(|part| part.to_string_lossy().into_owned())
                .collect(),
        );
        match &self.failing_with {
            None => Ok(()),
            Some(stderr) => Err(LaunchError::Failed {
                program: program.to_string_lossy().into_owned(),
                status: ExitStatus::from_raw(256),
                stderr: stderr.as_bytes().to_vec(),
            }),
        }
    }
}

/// Answers pull request lookups from a table, and records every call.
#[derive(Default)]
pub struct GitHub {
    unavailable: Option<gh::Unavailable>,
    /// Every lookup ends without an answer.
    silent: bool,
    table: BTreeMap<(String, String), Vec<PullRequest>>,
    failing: BTreeSet<(String, String)>,
    pub probes: usize,
    /// The repository and the branches of each call.
    pub calls: Vec<(String, Vec<String>)>,
}

impl GitHub {
    pub fn unavailable(reason: gh::Unavailable) -> Self {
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
    fn unavailable_reason(&mut self) -> Option<gh::Unavailable> {
        self.probes += 1;
        self.unavailable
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
        Self::init(&[])
    }

    /// Returns `None` when this git predates the reftable backend.
    pub fn reftable() -> Option<Self> {
        git_has_reftable().then(|| Self::init(&["--ref-format=reftable"]))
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

    /// A repository cloned from an upstream whose default branch is `default_branch`.
    pub fn cloned(default_branch: &str) -> Self {
        Self::clone(default_branch, &[])
    }

    /// `cloned` with the reftable backend; `None` when this git predates it.
    pub fn cloned_reftable(default_branch: &str) -> Option<Self> {
        git_has_reftable().then(|| Self::clone(default_branch, &["--ref-format=reftable"]))
    }

    fn clone(default_branch: &str, options: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap().join("home");
        let upstream = home.with_file_name("upstream");
        fs::create_dir_all(&upstream).unwrap();
        git(&upstream, &["init", "-q", "-b", default_branch]);
        commit(&upstream, "README.md", "first");
        let repo = home.join("projects/app");
        fs::create_dir_all(&repo).unwrap();
        let upstream = text(&upstream);
        let mut clone = vec!["clone", "-q", &upstream, "."];
        clone.extend(options);
        git(&repo, &clone);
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

    /// The worktree as balai plans it.
    pub fn identity(&self, worktree: &Path) -> Identity {
        let head = git_command(worktree, &["rev-parse", "--verify", "-q", "HEAD"])
            .output()
            .unwrap();
        let reference = git_command(worktree, &["symbolic-ref", "--no-recurse", "-q", "HEAD"])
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

    /// Needs a reftable fixture, since only reftable stores a non-UTF-8 ref.
    pub fn non_utf8_worktree(&self) -> PathBuf {
        let path = self.home.join("worktrees/feature");
        let added = git_command(&self.repo, &["worktree", "add", "-q", "-b"])
            .arg(OsStr::from_bytes(&NON_UTF8_REF[b"refs/heads/".len()..]))
            .arg(&path)
            .status()
            .unwrap();
        assert!(added.success());
        path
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
        self.plan_with(&mut GitHub::default())
    }

    pub fn plan_with(&self, github: &mut GitHub) -> Plan {
        self.plan_within(DEADLINE, github)
    }

    /// Plans with `deadline` for each fetch and gh call.
    pub fn plan_within(&self, deadline: Duration, github: &mut GitHub) -> Plan {
        self.plan_as(deadline, github, &Silent)
    }

    /// Plans with every worktree idle, reporting to `progress`.
    pub fn plan_reporting(&self, progress: &dyn Progress) -> Plan {
        self.plan_as(DEADLINE, &mut GitHub::default(), progress)
    }

    pub fn plan_as(
        &self,
        deadline: Duration,
        github: &mut GitHub,
        progress: &dyn Progress,
    ) -> Plan {
        let scan_folders = [scan_folder(self.home.join("projects"))];
        worktrees::plan(
            worktrees::discover(&scan_folders, &[]).expect("no --repo value to miss"),
            &scan_folders,
            SystemTime::now() + Duration::from_secs(60),
            &self.home,
            Some(deadline),
            Some(github),
            progress,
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
    let fixture = Fixture::reftable()?;
    let path = fixture.non_utf8_worktree();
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

fn git_has_reftable() -> bool {
    let version = Command::new("git").arg("--version").output().unwrap();
    let has = has_reftable(&String::from_utf8_lossy(&version.stdout));
    if !has {
        eprintln!("skipped: a non-UTF-8 ref needs the reftable backend of git 2.46+");
    }
    has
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
/// A scan folder that looks one level down, as a plain path in the config.
pub fn scan_folder(path: impl Into<PathBuf>) -> ScanFolder {
    ScanFolder {
        path: path.into(),
        depth: std::num::NonZeroU32::MIN,
    }
}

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

/// `error` as balai prints it on a stream without colour.
pub fn plain_report(error: &anyhow::Error) -> String {
    Styled::new(&error::Report(error), Decision::PLAIN).to_string()
}

/// Compares the plain render of `error` with `tests/snapshots/<name>`, and checks that styling it
/// changes no word.
pub fn assert_error_screen(name: &str, error: &anyhow::Error) {
    let plain = plain_report(error);
    assert_snapshot(name, &plain);
    assert_eq!(
        strip(&Styled::new(&error::Report(error), STYLED).to_string()),
        plain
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
