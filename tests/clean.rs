mod fixture;
mod pty;

use std::fs::{self, File};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use fixture::{Fixture, age_worktree, commit, git, idle_worktree_at, init_repo, run, trash_entry};
use pty::{Ended, Pty, QUIT_HINT, Session, assert_snapshot};
use rustix::termios::LocalModes;

const MERGED_QUESTION: &str = "? Remove 1 merged worktree (";
const REVIEW_QUESTION: &str = "? What should happen to this worktree?";
const CTRL_C: &str = "\x03";
const ESCAPE: &str = "\x1b";
const DOWN: &str = "\x1b[B";
const UP: &str = "\x1b[A";
const BACKSPACE: &str = "\x7f";
const REMOVE_STARTS: &str = "<git worktree remove starts>";
const REMOVING: &str = "Removing worktrees, 1 of 1: app merged";
const SIGINT: i32 = 2;

struct Worktrees {
    fixture: Fixture,
    merged: Option<PathBuf>,
    review: Option<PathBuf>,
}

impl Worktrees {
    fn new(merged: bool, review: bool) -> Self {
        let fixture = Fixture::new();
        let (_, repo) = fixture.cloned_repo("app", "main");
        let merged = merged.then(|| fixture.idle_worktree(&repo, "merged"));
        let review = review.then(|| {
            let worktree = fixture.worktree(&repo, "work");
            commit(&worktree, "work.txt");
            age_worktree(&worktree);
            worktree
        });
        Self {
            fixture,
            merged,
            review,
        }
    }

    fn merged(&self) -> &Path {
        self.merged.as_deref().expect("a merged worktree")
    }

    fn review(&self) -> &Path {
        self.review.as_deref().expect("a worktree to review")
    }

    fn clean_on(&self, pty: &Pty) -> Command {
        let mut command = self.fixture.command(&["clean"]);
        command
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR")
            .env_remove("CLICOLOR_FORCE")
            .stdin(pty.stdio())
            .stdout(pty.stdio())
            .stderr(pty.stdio());
        command
    }
}

fn line_starting(ended: &Ended, start: &str) -> String {
    let lines = ended.screen.lines();
    lines
        .iter()
        .find(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("no line starts with {start:?}:\n{}", lines.join("\n")))
        .clone()
}

/// Starts `balai clean` and waits for the plan view's first question.
fn open(pty: Pty, command: Command) -> Session {
    let session = pty.spawn(command);
    session.wait_for_frame(QUIT_HINT);
    session
}

/// What the terminal shows now.
fn frame(session: &Session) -> String {
    session.screen().lines().join("\n")
}

/// Checks the view asks each question in turn, moves to the key's choice and confirms it.
fn answer(mut session: Session, answers: &[(&str, &str)]) -> Ended {
    for (index, (question, key)) in answers.iter().enumerate() {
        let asked = frame(&session);
        assert!(asked.contains(question), "{question:?} not asked:\n{asked}");
        session.press(key);
        if index + 1 == answers.len() {
            session.send("\r");
        } else {
            session.press("\r");
        }
    }
    session.finish()
}

/// The non-blank lines left on the terminal after the view closed.
/// The scrollback after the planning rows, which `tests/progress.rs` covers.
fn scrollback(ended: &Ended) -> Vec<String> {
    ended
        .screen
        .lines()
        .into_iter()
        .skip_while(|line| line.starts_with(['✓', '◎', '✗']))
        .filter(|line| !line.is_empty())
        .collect()
}

/// The rows of the summary under the heading of `title`, each with its two-column indent.
fn rows<'a>(summary: &'a [String], title: &str) -> Vec<&'a str> {
    let heading = summary
        .iter()
        .position(|line| line == title || line.starts_with(&format!("{title}  ")))
        .unwrap_or_else(|| panic!("no {title} heading in:\n{}", summary.join("\n")));
    summary[heading + 1..]
        .iter()
        .take_while(|line| line.starts_with("  "))
        .map(String::as_str)
        .collect()
}

/// The size the worktrees summary's merged row freed.
fn freed_by_merged(summary: &[String]) -> &str {
    rows(summary, "Worktrees")
        .into_iter()
        .find_map(|row| row.strip_prefix("  ✓ Removed 1 merged  "))
        .unwrap_or_else(|| panic!("no merged row in:\n{}", summary.join("\n")))
}

/// One merged worktree whose `git worktree remove` waits a second, on a UTF-8 terminal.
fn slow_removal() -> (Worktrees, Pty, Command) {
    let worktrees = Worktrees::new(true, false);
    worktrees
        .fixture
        .delay_git_worktree_remove(REMOVE_STARTS, "1");
    let pty = Pty::open();
    let mut command = worktrees.clean_on(&pty);
    command
        .env("LANG", "en_US.UTF-8")
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE");
    (worktrees, pty, command)
}

#[test]
fn the_live_line_names_the_removal_at_once_then_gives_way_to_its_row() {
    let (worktrees, pty, command) = slow_removal();
    let mut session = open(pty, command);

    session.press("y");
    let answered = Instant::now();
    session.send("\r");
    session.wait_for(REMOVING);
    let shown = answered.elapsed();
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(shown <= Duration::from_millis(250), "{shown:?}");
    let live = ended.output.find(REMOVING).expect("the live line");
    let starts = ended.output.find(REMOVE_STARTS).expect("the removal");
    assert!(live < starts, "{:?}", ended.output);
    let removed = line_starting(&ended, "✓ Removed 1 merged worktree · ");
    assert!(removed.ends_with(" kB"), "{screen}");
    assert!(!screen.contains("Removing worktrees"), "{screen}");
    assert!(!screen.contains("removed  app  merged"), "{screen}");
    assert!(
        ended
            .output
            .contains("\x1b[32m✓\x1b[0m Removed 1 merged worktree · "),
        "{:?}",
        ended.output
    );
    assert!(!worktrees.merged().exists());
}

#[test]
fn with_stdout_in_a_file_each_removal_names_its_folder_first_and_the_live_line_stays_on_the_terminal()
 {
    let (worktrees, pty, mut command) = slow_removal();
    let record = worktrees.fixture.root.join("record.txt");
    command.stdout(File::create(&record).expect("record file"));
    let ended = answer(open(pty, command), &[(MERGED_QUESTION, "y")]);

    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert!(ended.output.contains(REMOVING), "{:?}", ended.output);
    let record = fs::read_to_string(record).expect("record");
    assert!(
        record.starts_with(
            "Removing ~/worktrees/merged\n\nCleanup complete\n\n\
             Worktrees  1 in 1 repository\n  + Removed 1 merged  "
        ),
        "{record:?}"
    );
    assert!(!record.contains("removed"), "{record:?}");
    assert!(!record.contains(['\x1b', '\r']), "{record:?}");
    assert!(!worktrees.merged().exists());
}

#[test]
fn ctrl_c_while_removing_ends_balai_by_sigint_and_leaves_the_live_line_drawn() {
    let (worktrees, pty, command) = slow_removal();
    let mut session = open(pty, command);

    session.press("y");
    session.send("\r");
    session.wait_for(REMOVE_STARTS);
    session.send(CTRL_C);
    let ended = session.finish();

    assert_eq!(
        ended.status.signal(),
        Some(SIGINT),
        "{:?}\n{:?}",
        ended.status,
        ended.output
    );
    let last_draw = ended.output.rfind(REMOVING).expect("the live line");
    assert!(
        !ended.output[last_draw..].contains("\r\x1b[K"),
        "{:?}",
        ended.output
    );
    assert!(worktrees.merged().exists());
    assert!(!worktrees.fixture.run_record().exists());
}

#[test]
fn yes_on_a_piped_stdin_removes_nothing() {
    let worktrees = Worktrees::new(true, false);
    let answer = worktrees.fixture.root.join("answer");
    fs::write(&answer, "y\n").expect("answer y");
    let stdout = worktrees.fixture.root.join("stdout");
    let pty = Pty::open();
    let mut command = worktrees.fixture.command(&["clean"]);
    command
        .env("TERM", "xterm-256color")
        .stdin(File::open(&answer).expect("answer file"))
        .stdout(File::create(&stdout).expect("stdout file"))
        .stderr(pty.stdio());

    let (status, output) = pty.run(command);

    assert_eq!(status.code(), Some(1), "{output}");
    assert!(
        output.contains("run balai clean --dry-run to see what it would remove"),
        "{output}"
    );
    assert_eq!(fs::read_to_string(&stdout).expect("stdout"), "");
    assert!(worktrees.merged().exists());
}

#[test]
fn ctrl_c_at_the_merged_question_stops_and_removes_nothing() {
    for rows in [24, 5] {
        let worktrees = Worktrees::new(true, false);
        let pty = Pty::with_rows(rows);
        let modes = pty.modes();
        let command = worktrees.clean_on(&pty);
        let mut session = open(pty, command);

        session.send(CTRL_C);
        let ended = session.finish();

        let screen = ended.screen.lines().join("\n");
        assert_eq!(ended.status.code(), Some(130), "{rows} rows:\n{screen}");
        assert_eq!(
            scrollback(&ended),
            ["Nothing removed.", "Stopped."],
            "{rows} rows"
        );
        assert!(ended.screen.cursor_visible, "{:?}", ended.output);
        // macOS sets PENDIN whenever canonical mode returns, and clears it on the next input.
        let lasting = |modes: LocalModes| modes - LocalModes::PENDIN;
        assert_eq!(
            lasting(ended.modes.local_modes),
            lasting(modes.local_modes),
            "{rows} rows"
        );
        assert_eq!(ended.modes.input_modes, modes.input_modes, "{rows} rows");
        assert_eq!(ended.modes.output_modes, modes.output_modes, "{rows} rows");
        assert!(worktrees.merged().exists());
        assert!(!worktrees.fixture.run_record().exists(), "{rows} rows");
    }
}

#[test]
fn ctrl_c_at_a_review_after_a_yes_removes_nothing() {
    let worktrees = Worktrees::new(true, true);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    session.press("y");
    session.press("\r");
    let asked = frame(&session);
    session.send(CTRL_C);
    let ended = session.finish();

    assert!(asked.contains(REVIEW_QUESTION), "{asked}");
    assert_eq!(ended.status.code(), Some(130), "{:?}", ended.output);
    assert_eq!(scrollback(&ended), ["Nothing removed.", "Stopped."]);
    assert!(ended.screen.cursor_visible, "{:?}", ended.output);
    assert!(worktrees.merged().exists());
    assert!(worktrees.review().exists());
}

#[test]
fn keys_typed_before_the_merged_question_do_not_answer_it() {
    let worktrees = Worktrees::new(true, false);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.send("y\r");
    session.wait_for_frame(QUIT_HINT);
    let asked = frame(&session);
    session.send("\r");
    let ended = session.finish();

    assert!(asked.contains("➤ n  No"), "{asked}");
    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert!(worktrees.merged().exists());
}

/// A merged worktree and a stale record, so the merged question has three clauses and wraps.
fn with_a_stale_record() -> (Worktrees, PathBuf) {
    let worktrees = Worktrees::new(true, false);
    let repo = worktrees.fixture.projects().join("app");
    let gone = worktrees.fixture.idle_worktree(&repo, "gone");
    fs::remove_dir_all(&gone).expect("remove worktree folder");
    (worktrees, gone)
}

#[test]
fn ctrl_c_at_the_merged_question_with_a_stale_record_prunes_nothing() {
    let (worktrees, gone) = with_a_stale_record();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    let asked = frame(&session);
    session.send(CTRL_C);
    let ended = session.finish();

    assert!(
        asked.contains(
            "delete its branch and clean up git's\n  records of deleted worktrees in 1 repository?"
        ),
        "{asked}"
    );
    assert_eq!(ended.status.code(), Some(130), "{:?}", ended.output);
    assert_eq!(scrollback(&ended), ["Nothing removed.", "Stopped."]);
    assert!(worktrees.merged().exists());
    let records = worktrees.fixture.projects().join("app/.git/worktrees/gone");
    assert!(records.exists(), "pruned {}", gone.display());
}

#[test]
fn y_confirms_the_merged_question_and_prunes_the_stale_record() {
    let (worktrees, _) = with_a_stale_record();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(open(pty, command), &[(MERGED_QUESTION, "y")]);

    let below = scrollback(&ended);
    let screen = below.join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert_eq!(below[0], "Cleanup complete", "{screen}");
    let freed = freed_by_merged(&below);
    assert_eq!(
        line_starting(&ended, "✓ Removed 1 merged worktree"),
        format!("✓ Removed 1 merged worktree · {freed}"),
        "{screen}"
    );
    assert_eq!(
        rows(&below, "Worktrees")[1..],
        [
            "  ✓ Deleted 1 branch",
            "  ✓ Cleaned up git's records of 1 deleted worktree",
        ],
        "{screen}"
    );
    assert_eq!(below.last(), Some(&format!("Freed  {freed}")), "{screen}");
    assert!(!worktrees.merged().exists());
    let records = worktrees.fixture.projects().join("app/.git/worktrees/gone");
    assert!(!records.exists(), "{screen}");
}

#[test]
fn repo_prunes_and_removes_only_in_the_repositories_it_names() {
    let fixture = Fixture::new();
    let mut gone = Vec::new();
    for name in ["app", "other"] {
        let (_, repo) = fixture.cloned_repo(name, "main");
        fixture.idle_worktree(&repo, &format!("{name}-merged"));
        let stale = fixture.idle_worktree(&repo, &format!("{name}-gone"));
        fs::remove_dir_all(&stale).expect("remove worktree folder");
        gone.push(repo.join(format!(".git/worktrees/{name}-gone")));
    }
    let pty = Pty::open();
    let mut command = fixture.command(&["clean", "--repo", "app"]);
    command
        .env("TERM", "xterm-256color")
        .env("NO_COLOR", "1")
        .stdin(pty.stdio())
        .stdout(pty.stdio())
        .stderr(pty.stdio());
    let session = open(pty, command);
    let plan = frame(&session);
    let ended = answer(session, &[(MERGED_QUESTION, "y")]);

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        plan.contains("Worktrees  2 in 1 of 2 repositories: app"),
        "{plan}"
    );
    assert!(!fixture.worktrees().join("app-merged").exists(), "{screen}");
    assert!(!gone[0].exists(), "{screen}");
    assert!(
        fixture.worktrees().join("other-merged").exists(),
        "{screen}"
    );
    assert!(gone[1].exists(), "pruned outside the selection:\n{screen}");
    assert!(!plan.contains("other"), "{plan}");
    assert!(!screen.contains("other"), "{screen}");
}

#[test]
fn escape_keeps_with_stdout_piped() {
    let worktrees = Worktrees::new(true, false);
    let pty = Pty::open();
    let mut command = worktrees.clean_on(&pty);
    command.stdout(Stdio::null());
    let mut session = open(pty, command);

    session.send(ESCAPE);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert!(worktrees.merged().exists());
}

#[test]
fn a_letter_the_card_lacks_and_an_uppercase_letter_leave_the_highlight_on_keep_it() {
    let worktrees = Worktrees::new(false, true);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    session.press("p");
    session.press("D");
    let moved = frame(&session);
    session.send("\r");
    let ended = session.finish();

    assert!(moved.contains("➤ k  Keep it"), "{moved}");
    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert!(worktrees.review().exists());
}

#[test]
fn f_then_enter_opens_the_folder_and_asks_again() {
    let worktrees = Worktrees::new(false, true);
    let opened = worktrees.fixture.root.join("opened");
    worktrees
        .fixture
        .write_script("open", &format!("echo \"$@\" > '{}'\n", opened.display()));
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    session.press("f");
    session.press("\r");
    let asked_again = frame(&session);
    session.send(ESCAPE);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert!(
        asked_again.contains("Opened ~/worktrees/work"),
        "{asked_again}"
    );
    assert!(asked_again.contains(REVIEW_QUESTION), "{asked_again}");
    let folder = fs::read_to_string(&opened).expect("open ran");
    assert_eq!(folder.trim_end(), worktrees.review().display().to_string());
    assert!(worktrees.review().exists());
}

#[test]
fn keeping_the_one_after_it_ends_the_queue_with_the_summary_and_exits_0() {
    let worktrees = Worktrees::new(false, true);
    let later = worktrees
        .fixture
        .worktree(&worktrees.fixture.projects().join("app"), "zlater");
    commit(&later, "later.txt");
    age_worktree(&later);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(open(pty, command), &[("Worktree 1 of 2", DOWN)]);

    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert_eq!(
        ended.screen.lines().first().map(String::as_str),
        Some("✓ Found 1 repository in 1 scan folder"),
        "{:?}",
        ended.output
    );
    assert!(
        !ended.output.contains("Worktree 2 of 2"),
        "{:?}",
        ended.output
    );
    assert_eq!(
        scrollback(&ended),
        [
            "Cleanup complete",
            "Worktrees  2 in 1 repository",
            "  · Kept 1 you decided on",
            "  · Kept 1 undecided",
        ]
    );
    assert!(worktrees.review().exists());
    assert!(later.exists());
}

/// A review with an uncommitted file, so Delete needs `y` at its second question.
fn dirty_review() -> (Worktrees, PathBuf) {
    let worktrees = Worktrees::new(false, true);
    let draft = worktrees.review().join("draft.txt");
    fs::write(&draft, "unsaved\n").expect("draft");
    age_worktree(worktrees.review());
    (worktrees, draft)
}

#[test]
fn up_at_keep_it_stays_on_keep_it() {
    let (worktrees, draft) = dirty_review();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    session.press(UP);
    let moved = frame(&session);
    session.send("\r");
    let ended = session.finish();

    assert!(moved.contains("➤ k  Keep it"), "{moved}");
    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert!(
        !console::strip_ansi_codes(&ended.output).contains("Delete this worktree?"),
        "{:?}",
        ended.output
    );
    assert!(draft.exists());
}

#[test]
fn d_then_enter_asks_delete_it_and_enter_there_keeps_it_and_asks_again() {
    let (worktrees, draft) = dirty_review();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    session.press("d");
    session.press("\r");
    let delete_it = frame(&session);
    session.press("\r");
    let asked_again = frame(&session);
    session.send("\r");
    let ended = session.finish();

    assert!(delete_it.contains("? Delete this worktree?"), "{delete_it}");
    assert!(delete_it.contains("➤ n  No"), "{delete_it}");
    assert!(
        delete_it.contains("and its 1 uncommitted file, for good. Keeps the branch."),
        "{delete_it}"
    );
    assert!(asked_again.contains(REVIEW_QUESTION), "{asked_again}");
    assert!(asked_again.contains("➤ k  Keep it"), "{asked_again}");
    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert_eq!(
        scrollback(&ended),
        [
            "Cleanup complete",
            "Worktrees  1 in 1 repository",
            "  · Kept 1 you decided on",
        ]
    );
    assert!(draft.exists());
}

#[test]
fn the_review_card_lists_the_worktree_files_when_the_environment_names_the_main_checkout() {
    let (worktrees, _) = dirty_review();
    let repo = worktrees.fixture.projects().join("app");
    fs::write(repo.join("main-only.txt"), "main\n").expect("main-only file");
    age_worktree(&repo);
    let pty = Pty::open();
    let mut command = worktrees.clean_on(&pty);
    command
        .env("GIT_DIR", repo.join(".git"))
        .env("GIT_WORK_TREE", &repo);
    let mut session = open(pty, command);

    let card = frame(&session);
    session.send(ESCAPE);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{card}");
    assert!(card.contains("untracked  draft.txt"), "{card}");
    assert!(!card.contains("main-only.txt"), "{card}");
}

#[test]
fn no_keys_without_y_then_enter_at_delete_it_remove_the_review() {
    let (worktrees, draft) = dirty_review();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    for key in ["d", "\r", "n", "\r"] {
        session.press(key);
    }
    for _ in 0..5 {
        session.press(DOWN);
    }
    for key in [
        "\r", ESCAPE, "d", "\r", "Y", BACKSPACE, "\r", "y", BACKSPACE,
    ] {
        session.press(key);
    }
    session.send(ESCAPE);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert_eq!(
        scrollback(&ended),
        [
            "Cleanup complete",
            "Worktrees  1 in 1 repository",
            "  · Kept 1 you decided on",
        ]
    );
    assert!(draft.exists());
}

#[test]
fn ctrl_c_at_delete_it_stops_removes_nothing_and_restores_the_terminal() {
    let (worktrees, draft) = dirty_review();
    let pty = Pty::open();
    let modes = pty.modes();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    session.press("d");
    session.press("\r");
    session.press("y");
    let delete_it = frame(&session);
    session.send(CTRL_C);
    let ended = session.finish();

    assert!(delete_it.contains("➤ y  Yes"), "{delete_it}");
    assert_eq!(ended.status.code(), Some(130), "{:?}", ended.output);
    assert_eq!(scrollback(&ended), ["Nothing removed.", "Stopped."]);
    assert!(ended.screen.cursor_visible, "{:?}", ended.output);
    let lasting = |modes: LocalModes| modes - LocalModes::PENDIN;
    assert_eq!(lasting(ended.modes.local_modes), lasting(modes.local_modes));
    assert_eq!(ended.modes.input_modes, modes.input_modes);
    assert!(draft.exists());
}
#[test]
fn clean_refuses_a_dumb_or_unknown_terminal_before_planning() {
    for term in [Some("dumb"), None] {
        let worktrees = Worktrees::new(true, false);
        let pty = Pty::open();
        let mut command = worktrees.clean_on(&pty);
        match term {
            Some(term) => command.env("TERM", term),
            None => command.env_remove("TERM"),
        };

        let (status, output) = pty.run(command);

        assert_eq!(status.code(), Some(1), "TERM={term:?}: {output}");
        assert!(output.contains("TERM"), "TERM={term:?}: {output}");
        assert!(output.contains("--dry-run"), "TERM={term:?}: {output}");
        let merged = worktrees.merged().display().to_string();
        assert!(!output.contains(&merged), "TERM={term:?} planned: {output}");
    }
}

#[test]
fn removing_a_linked_worktree_that_sorts_before_its_main_checkout_keeps_the_rest_of_the_run() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let main = code.join("b-main");
    init_repo(&main);
    let first = idle_worktree_at(&main, &code.join("a-feature"), "a-feature");
    let later = idle_worktree_at(&main, &code.join("z-later"), "z-later");
    let gone = idle_worktree_at(&main, &fixture.worktrees().join("gone"), "gone");
    fs::remove_dir_all(&gone).expect("remove worktree folder");
    let worktrees = Worktrees {
        fixture,
        merged: None,
        review: None,
    };
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(
        open(pty, command),
        &[("? Remove 2 merged worktrees (", "y")],
    );

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(!first.exists(), "{screen}");
    assert!(!later.exists(), "{screen}");
    assert!(main.join("README.md").exists(), "{screen}");
    let branches = run(&mut git(&main, &["branch", "--format=%(refname:short)"]));
    assert_eq!(
        branches.lines().collect::<Vec<_>>(),
        ["gone", "main"],
        "{screen}"
    );
    assert!(!main.join(".git/worktrees/gone").exists(), "{screen}");
    assert!(
        screen.contains("\n  ✓ Cleaned up git's records of 1 deleted worktree\n"),
        "{screen}"
    );
}

const TRASH_QUESTION: &str = "? Remove 1 worktree in Worktrunk's trash (";
const A_DAY_AND_AN_HOUR: Duration = Duration::from_secs(25 * 60 * 60);

/// A repository under `~/code` with a merged worktree and an old worktree in Worktrunk's trash.
fn merged_and_trash() -> (Worktrees, PathBuf) {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let main = code.join("app");
    init_repo(&main);
    let merged = idle_worktree_at(&main, &code.join("merged"), "merged");
    let trash = trash_entry(&main, "gone-1733000000", A_DAY_AND_AN_HOUR);
    let worktrees = Worktrees {
        fixture,
        merged: Some(merged),
        review: None,
    };
    (worktrees, trash)
}

#[test]
fn asks_once_about_the_trash_after_the_merged_question_and_removes_it_on_yes() {
    let (worktrees, trash) = merged_and_trash();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(
        open(pty, command),
        &[(MERGED_QUESTION, "y"), (TRASH_QUESTION, "y")],
    );

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let summary = scrollback(&ended);
    freed_by_merged(&summary);
    let trash_rows = rows(&summary, "Worktrunk trash");
    assert!(
        matches!(&trash_rows[..], [row] if row.starts_with("  ✓ Removed 1  ")),
        "{screen}"
    );
    assert!(
        summary
            .last()
            .is_some_and(|line| line.starts_with("Freed  ") && !line.contains("at least")),
        "{screen}"
    );
    assert!(!worktrees.merged().exists(), "{screen}");
    assert!(!trash.exists(), "{screen}");
}

#[test]
fn no_at_the_trash_question_keeps_the_trash_and_leaves_the_worktrees_removed() {
    let (worktrees, trash) = merged_and_trash();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(
        open(pty, command),
        &[(MERGED_QUESTION, "y"), (TRASH_QUESTION, "n")],
    );

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let summary = scrollback(&ended);
    let freed = freed_by_merged(&summary);
    assert_eq!(
        rows(&summary, "Worktrunk trash"),
        ["  · Kept 1"],
        "{screen}"
    );
    assert_eq!(summary.last(), Some(&format!("Freed  {freed}")), "{screen}");
    assert!(!worktrees.merged().exists(), "{screen}");
    assert!(trash.exists(), "{screen}");
}

#[test]
fn ctrl_c_at_the_trash_question_after_a_yes_removes_nothing() {
    let (worktrees, trash) = merged_and_trash();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    session.press("y");
    session.press("\r");
    let asked = frame(&session);
    session.send(CTRL_C);
    let ended = session.finish();

    assert!(asked.contains(TRASH_QUESTION), "{asked}");
    assert_eq!(ended.status.code(), Some(130), "{:?}", ended.output);
    assert_eq!(scrollback(&ended), ["Nothing removed.", "Stopped."]);
    assert!(worktrees.merged().exists());
    assert!(trash.exists());
}

#[test]
fn trash_outside_the_home_folder_is_kept_as_a_failed_step_and_exits_1() {
    let fixture = Fixture::new();
    let app = fixture.repo("app");
    let trash = trash_entry(&app, "gone-1733000000", A_DAY_AND_AN_HOUR);
    let worktrees = Worktrees {
        fixture,
        merged: None,
        review: None,
    };
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(open(pty, command), &[(TRASH_QUESTION, "y")]);

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    assert!(
        ended
            .output
            .contains("won't remove a path outside your home folder"),
        "{screen}"
    );
    assert!(trash.exists(), "{screen}");
    let record = worktrees.fixture.read_run_record();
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
fn a_finished_run_replaces_the_run_record_with_what_it_freed_and_held() {
    let (worktrees, trash) = merged_and_trash();
    let path = worktrees.fixture.run_record();
    fs::create_dir_all(path.parent().expect("a folder above")).expect("record folder");
    fs::write(&path, "an earlier record\n").expect("earlier record");
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(MERGED_QUESTION);
    session.send("y\r");
    session.wait_for_frame(TRASH_QUESTION);
    session.send("n\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let record = worktrees.fixture.read_run_record();
    assert_eq!(record["run"].as_str(), Some("interactive"), "{record}");
    assert!(record["at"].as_datetime().is_some(), "{record}");
    assert!(
        record["freed"]["bytes"]
            .as_integer()
            .is_some_and(|bytes| bytes > 0),
        "{record}"
    );
    assert_eq!(record["failed_steps"].as_array(), Some(&vec![]), "{record}");
    assert_eq!(record["reviews"].as_array(), Some(&vec![]), "{record}");
    let held = record["held"].as_array().expect("held candidates");
    assert_eq!(held.len(), 1, "{record}");
    assert_eq!(
        held[0]["target"].as_str(),
        Some("Worktrunk trash"),
        "{record}"
    );
    assert_eq!(held[0]["candidate"].as_str(), trash.to_str(), "{record}");
    assert_eq!(held[0]["reason"].as_str(), Some("answered-no"), "{record}");
    assert!(
        held[0]["size"]["bytes"]
            .as_integer()
            .is_some_and(|bytes| bytes > 0),
        "{record}"
    );
}

#[test]
fn a_run_record_that_cant_be_written_ends_the_run_with_an_error_and_exits_1() {
    let worktrees = Worktrees::new(false, true);
    let record = worktrees.fixture.run_record();
    fs::create_dir_all(record.join("blocking")).expect("a folder where the record goes");
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(REVIEW_QUESTION);
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    assert!(
        screen.contains("error: can't write the run record"),
        "{screen}"
    );
    assert!(worktrees.review().exists(), "{screen}");
}

#[test]
fn a_kept_review_is_held_in_the_run_record_with_its_space() {
    let worktrees = Worktrees::new(false, true);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(REVIEW_QUESTION);
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let record = worktrees.fixture.read_run_record();
    let reviews = record["reviews"].as_array().expect("kept reviews");
    assert_eq!(reviews.len(), 1, "{record}");
    assert_eq!(
        reviews[0]["candidate"].as_str(),
        worktrees.review().to_str(),
        "{record}"
    );
    assert_eq!(
        reviews[0]["reason"].as_str(),
        Some("answered-no"),
        "{record}"
    );
    assert!(
        reviews[0]["size"]["bytes"]
            .as_integer()
            .is_some_and(|bytes| bytes > 0),
        "{record}"
    );
    assert_eq!(record["held"].as_array(), Some(&vec![]), "{record}");
}

#[test]
fn asks_about_each_path_target_after_the_trash_and_removes_what_the_answers_allow() {
    let (worktrees, trash) = merged_and_trash();
    let fifteen_days = Duration::from_secs(15 * 24 * 60 * 60);
    let checkout = worktrees
        .fixture
        .home_file(".codex/.tmp/git-old/HEAD", fifteen_days);
    let log = worktrees
        .fixture
        .home_file(".t3/userdata/logs/server.trace.ndjson.1", fifteen_days);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(
        open(pty, command),
        &[
            (MERGED_QUESTION, "y"),
            (TRASH_QUESTION, "y"),
            ("? Remove 1 Codex temporary checkout (", "y"),
            ("? Remove 1 T3 Code log (", "n"),
        ],
    );

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let summary = scrollback(&ended);
    let checkout_rows = rows(&summary, "Codex temporary checkouts");
    assert!(
        matches!(&checkout_rows[..], [row] if row.starts_with("  ✓ Removed 1  ")),
        "{screen}"
    );
    assert_eq!(rows(&summary, "T3 Code logs"), ["  · Kept 1"], "{screen}");
    assert!(
        summary
            .last()
            .is_some_and(|line| line.starts_with("Freed  ")),
        "{screen}"
    );
    assert!(!trash.exists(), "{screen}");
    assert!(!checkout.parent().unwrap().exists(), "{screen}");
    assert!(log.exists(), "{screen}");
}

#[test]
fn asks_about_each_command_target_after_the_path_targets_and_runs_what_the_answers_allow() {
    let (worktrees, _) = merged_and_trash();
    let fixture = &worktrees.fixture;
    let calls = fixture.root.join("calls");
    let folders = fixture.root.join("folders");
    for program in ["brew", "mise"] {
        fixture.write_script(
            program,
            &format!(
                "echo \"{program} $*\" >> {calls:?}\npwd -P >> {folders:?}\n\
                 echo \"{program} would clean\"\n\
                 [ \"$*\" = autoremove ] && echo \"==> Autoremoving 1 formula\"\nexit 0\n"
            ),
        );
    }
    let pty = Pty::open();
    let mut command = worktrees.clean_on(&pty);
    command.current_dir(fixture.projects());
    let ended = answer(
        open(pty, command),
        &[
            (MERGED_QUESTION, "n"),
            (TRASH_QUESTION, "n"),
            ("? Run brew autoremove?", "y"),
            ("? Run mise prune --yes?", "n"),
        ],
    );

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let calls = fs::read_to_string(&calls).expect("calls");
    let mut calls: Vec<_> = calls.lines().collect();
    calls[..2].sort_unstable();
    assert_eq!(
        calls,
        [
            "brew autoremove --dry-run",
            "mise ls --prunable",
            "brew autoremove"
        ],
        "{screen}"
    );
    let home = fixture.root.join("home");
    assert_eq!(
        fs::read_to_string(&folders).expect("folders"),
        format!("{0}\n{0}\n{0}\n", home.display()),
        "{screen}"
    );
    let summary = scrollback(&ended);
    assert_eq!(
        rows(&summary, "Homebrew"),
        ["  ✓ Ran brew autoremove"],
        "{screen}"
    );
    assert_eq!(
        rows(&summary, "mise"),
        ["  · Didn't run mise prune --yes"],
        "{screen}"
    );
}

#[test]
fn a_command_that_fails_is_a_failed_step_with_its_output_and_exits_1() {
    let (worktrees, _) = merged_and_trash();
    worktrees.fixture.write_script(
        "brew",
        "[ \"$*\" = autoremove ] || { echo would clean; exit 0; }\n\
         echo \"Error: permission denied\" >&2\nexit 1\n",
    );
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(
        open(pty, command),
        &[
            (MERGED_QUESTION, "n"),
            (TRASH_QUESTION, "n"),
            ("? Run brew autoremove?", "y"),
        ],
    );

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    let summary = scrollback(&ended);
    assert_eq!(
        rows(&summary, "Homebrew"),
        [
            "  ✗ brew-autoremove: brew autoremove exited with code 1",
            "    Error: permission denied"
        ],
        "{screen}"
    );
}

#[test]
fn asks_about_the_container_target_last_and_shows_the_space_each_runtime_freed() {
    let (worktrees, _) = merged_and_trash();
    let fixture = &worktrees.fixture;
    let calls = fixture.root.join("calls");
    fixture.write_script(
        "docker",
        &format!(
            "case \"$*\" in\n\
             'container ls --all'*) printf 'c1\\t2020-01-01 10:00:00 +0100 CET\\told-web-1\\n' ;;\n\
             'container prune'*) echo \"$*\" >> {calls:?}; echo 'Total reclaimed space: 2MB' ;;\n\
             'image prune'*) echo \"$*\" >> {calls:?}; echo 'Total reclaimed space: 1.2GB' ;;\n\
             'network prune'*) echo \"$*\" >> {calls:?} ;;\n\
             esac\n"
        ),
    );
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let question = "? Remove 1 stopped container and its data from Docker?";
    let ended = answer(
        open(pty, command),
        &[
            (MERGED_QUESTION, "y"),
            (TRASH_QUESTION, "n"),
            (question, "y"),
        ],
    );

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let pruned: Vec<String> = fs::read_to_string(&calls)
        .expect("calls")
        .lines()
        .map(|line| line.split(" --").next().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        pruned,
        ["container prune", "image prune", "network prune"],
        "{screen}"
    );
    let summary = scrollback(&ended);
    assert_eq!(
        line_starting(&ended, "✓ Pruned"),
        "✓ Pruned Docker · 1.2 GB"
    );
    assert_eq!(summary[0], "Cleanup complete", "{screen}");
    freed_by_merged(&summary);
    assert_eq!(
        rows(&summary, "Worktrees")[1..],
        ["  ✓ Deleted 1 branch"],
        "{screen}"
    );
    assert_eq!(
        rows(&summary, "Worktrunk trash"),
        ["  · Kept 1"],
        "{screen}"
    );
    assert_eq!(
        rows(&summary, "Containers"),
        ["  ✓ Pruned Docker  1.2 GB"],
        "{screen}"
    );
    assert_eq!(
        summary.last().map(String::as_str),
        Some("Freed  1.2 GB"),
        "{screen}"
    );
}

/// The summary on screen, with the merged worktree's size, which depends on the fixture's path,
/// as `<size>`.
fn summary_on_screen(ended: &Ended) -> String {
    let lines: Vec<String> = ended
        .screen
        .lines()
        .into_iter()
        .skip_while(|line| line != "Cleanup complete")
        .collect();
    let text = lines.join("\n") + "\n";
    match rows(&scrollback(ended), "Worktrees")
        .into_iter()
        .find_map(|row| row.strip_prefix("  ✓ Removed 1 merged  "))
    {
        Some(size) => text.replace(size, "<size>"),
        None => text,
    }
}

#[test]
fn a_run_that_freed_an_unknown_amount_too_prints_the_bytes_it_measured() {
    let (worktrees, _) = merged_and_trash();
    worktrees.fixture.write_script("brew", "echo \"brew $*\"\n");
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(
        open(pty, command),
        &[
            (MERGED_QUESTION, "y"),
            (TRASH_QUESTION, "n"),
            ("? Run brew autoremove?", "y"),
        ],
    );

    assert_eq!(
        ended.status.code(),
        Some(0),
        "{}",
        summary_on_screen(&ended)
    );
    assert_snapshot("summary-freed-lower-bound.txt", &summary_on_screen(&ended));
}

#[test]
fn a_run_that_measured_nothing_of_what_it_freed_has_no_freed_line() {
    let (worktrees, _) = merged_and_trash();
    worktrees.fixture.write_script("brew", "echo \"brew $*\"\n");
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(
        open(pty, command),
        &[
            (MERGED_QUESTION, "n"),
            (TRASH_QUESTION, "n"),
            ("? Run brew autoremove?", "y"),
        ],
    );

    assert_eq!(
        ended.status.code(),
        Some(0),
        "{}",
        summary_on_screen(&ended)
    );
    assert_snapshot("summary-freed-unknown.txt", &summary_on_screen(&ended));
}

#[test]
fn no_to_every_question_shows_no_freed_total() {
    let (worktrees, _) = merged_and_trash();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let ended = answer(
        open(pty, command),
        &[(MERGED_QUESTION, "n"), (TRASH_QUESTION, "n")],
    );

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert_eq!(
        scrollback(&ended)[..],
        [
            "Cleanup complete",
            "Worktrees  1 in 1 repository",
            "  · Kept 1 merged",
            "Worktrunk trash",
            "  · Kept 1",
        ],
        "{screen}"
    );
}

#[test]
fn deleting_a_merged_worktree_outside_every_scan_folder_shows_its_reason_and_removes_it() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let main = fixture.projects().join("app");
    init_repo(&main);
    run(git(&main, &["worktree", "add", "-q", "-b", "busy"]).arg(code.join("busy")));
    let outside = idle_worktree_at(&main, &fixture.root.join("home/elsewhere/other"), "other");
    let worktrees = Worktrees {
        fixture,
        merged: None,
        review: None,
    };
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    let asked = frame(&session);
    for key in ["d", "\r", "y"] {
        session.press(key);
    }
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(asked.starts_with("Worktree 1 of 1  app other "), "{asked}");
    assert!(
        asked.contains("\n  ~/elsewhere/other\n  Why it's here  outside your folders\n"),
        "{asked}"
    );
    assert!(!outside.exists(), "{screen}");
}

#[test]
fn deleting_a_changed_worktree_outside_home_is_refused_and_kept() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let main = fixture.projects().join("app");
    init_repo(&main);
    run(git(&main, &["worktree", "add", "-q", "-b", "busy"]).arg(code.join("busy")));
    let outside = idle_worktree_at(&main, &fixture.root.join("elsewhere/other"), "other");
    fs::write(outside.join("draft.txt"), "draft").expect("draft");
    age_worktree(&outside);
    let worktrees = Worktrees {
        fixture,
        merged: None,
        review: None,
    };
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = open(pty, command);

    for key in ["d", "\r", "y"] {
        session.press(key);
    }
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    assert!(
        ended
            .output
            .contains("won't remove a path outside your home folder"),
        "{screen}"
    );
    assert!(outside.join("draft.txt").exists(), "{screen}");
}
