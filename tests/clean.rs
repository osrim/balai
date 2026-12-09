mod fixture;
mod pty;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use fixture::{Fixture, age_worktree, commit};
use pty::{Ended, Pty};
use rustix::termios::LocalModes;

const LANDED_QUESTION: &str = "? Remove 1 landed worktree (";
const REVIEW_QUESTION: &str = "? What should balai do with this worktree?";
const CTRL_C: &str = "\x03";
const ESCAPE: &str = "\x1b";
const DOWN: &str = "\x1b[B";
const UP: &str = "\x1b[A";

struct Worktrees {
    fixture: Fixture,
    landed: Option<PathBuf>,
    review: Option<PathBuf>,
}

impl Worktrees {
    fn new(landed: bool, review: bool) -> Self {
        let fixture = Fixture::new();
        let (_, repo) = fixture.cloned_repo("app", "main");
        let landed = landed.then(|| fixture.idle_worktree(&repo, "landed"));
        let review = review.then(|| {
            let worktree = fixture.worktree(&repo, "work");
            commit(&worktree, "work.txt");
            age_worktree(&worktree);
            worktree
        });
        Self {
            fixture,
            landed,
            review,
        }
    }

    fn landed(&self) -> &Path {
        self.landed.as_deref().expect("a landed worktree")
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

/// The lines below the first one that starts with `start`, blank lines left out.
fn lines_after(ended: &Ended, start: &str) -> Vec<String> {
    let lines = ended.screen.lines();
    let index = lines
        .iter()
        .position(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("no line starts with {start:?}:\n{}", lines.join("\n")));
    lines[index + 1..]
        .iter()
        .filter(|line| !line.is_empty())
        .cloned()
        .collect()
}

#[test]
fn ctrl_c_at_the_landed_question_stops_and_removes_nothing() {
    for rows in [24, 5] {
        let worktrees = Worktrees::new(true, false);
        let pty = Pty::with_rows(rows);
        let modes = pty.modes();
        let command = worktrees.clean_on(&pty);
        let mut session = pty.spawn(command);

        session.wait_for_question("(y/N)");
        session.send(CTRL_C);
        let ended = session.finish();

        let screen = ended.screen.lines().join("\n");
        assert_eq!(ended.status.code(), Some(130), "{rows} rows:\n{screen}");
        assert!(
            line_starting(&ended, LANDED_QUESTION).ends_with("? stopped"),
            "{rows} rows:\n{screen}"
        );
        assert_eq!(
            lines_after(&ended, LANDED_QUESTION),
            ["Nothing removed.", "Stopped."],
            "{rows} rows:\n{screen}"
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
        assert!(worktrees.landed().exists());
    }
}

#[test]
fn ctrl_c_at_a_review_stops_with_the_summary_so_far() {
    let worktrees = Worktrees::new(true, true);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.send("y\r");
    session.wait_for_question(REVIEW_QUESTION);
    session.send(CTRL_C);
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(130), "{screen}");
    assert_eq!(
        line_starting(&ended, REVIEW_QUESTION),
        format!("{REVIEW_QUESTION} stopped"),
        "{screen}"
    );
    let summary = lines_after(&ended, REVIEW_QUESTION);
    assert_eq!(summary.len(), 3, "{screen}");
    assert!(
        summary[0].starts_with("Removed 1 landed worktree. Freed: "),
        "{screen}"
    );
    assert_eq!(
        summary[1..],
        ["Deleted 1 branch: landed", "Stopped."],
        "{screen}"
    );
    assert!(!screen.contains("up/down"), "{screen}");
    assert!(ended.screen.cursor_visible, "{:?}", ended.output);
    assert!(!worktrees.landed().exists());
    assert!(worktrees.review().exists());
}

#[test]
fn keys_typed_before_the_landed_question_do_not_answer_it() {
    let worktrees = Worktrees::new(true, false);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.send("y\r");
    session.wait_for_question("(y/N)");
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        line_starting(&ended, LANDED_QUESTION).ends_with("? no"),
        "{screen}"
    );
    assert!(worktrees.landed().exists());
}

/// A landed worktree and a stale record, so the landed question has three clauses and wraps.
fn with_a_stale_record() -> (Worktrees, PathBuf) {
    let worktrees = Worktrees::new(true, false);
    let repo = worktrees.fixture.projects().join("app");
    let gone = worktrees.fixture.idle_worktree(&repo, "gone");
    fs::remove_dir_all(&gone).expect("remove worktree folder");
    (worktrees, gone)
}

/// The question's rows joined as one line, and the non-blank lines below them.
fn wrapped_question(ended: &Ended) -> (String, Vec<String>) {
    let lines = ended.screen.lines();
    let screen = lines.join("\n");
    let first = lines
        .iter()
        .position(|line| line.starts_with(LANDED_QUESTION))
        .unwrap_or_else(|| panic!("no landed question:\n{screen}"));
    assert_eq!(lines[first].chars().count(), 80, "not wrapped:\n{screen}");
    let question = format!("{}{}", lines[first], lines[first + 1]);
    let below = lines[first + 2..]
        .iter()
        .filter(|line| !line.is_empty())
        .cloned()
        .collect();
    (question, below)
}

#[test]
fn ctrl_c_at_a_wrapped_landed_question_leaves_it_whole_with_stopped() {
    let (worktrees, gone) = with_a_stale_record();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.send(CTRL_C);
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(130), "{screen}");
    let (question, below) = wrapped_question(&ended);
    assert!(
        question.ends_with(", delete 1 branch and prune stale records in 1 repository? stopped"),
        "{screen}"
    );
    assert_eq!(below, ["Nothing removed.", "Stopped."], "{screen}");
    assert!(worktrees.landed().exists());
    let records = worktrees.fixture.projects().join("app/.git/worktrees/gone");
    assert!(records.exists(), "pruned {}", gone.display());
}

#[test]
fn y_confirms_a_wrapped_landed_question() {
    let (worktrees, _) = with_a_stale_record();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.press("y");
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let (question, below) = wrapped_question(&ended);
    assert!(
        question.ends_with(" and prune stale records in 1 repository? yes"),
        "{screen}"
    );
    assert!(
        below[0].starts_with("Removed 1 landed worktree. Freed: "),
        "{screen}"
    );
    assert_eq!(
        below[1..],
        ["Deleted 1 branch: landed", "Pruned 1 stale record."],
        "{screen}"
    );
    assert!(!screen.contains("(y/N)"), "{screen}");
    assert!(!worktrees.landed().exists());
    let records = worktrees.fixture.projects().join("app/.git/worktrees/gone");
    assert!(!records.exists(), "{screen}");
}

#[test]
fn y_then_enter_confirms_the_landed_question() {
    let worktrees = Worktrees::new(true, false);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.press("y");
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        line_starting(&ended, LANDED_QUESTION).ends_with("? yes"),
        "{screen}"
    );
    assert!(
        ended.output.contains("\x1b[1myes\x1b[0m"),
        "{:?}",
        ended.output
    );
    assert!(!worktrees.landed().exists());
}

#[test]
fn escape_leaves_no_and_keep_it_in_bold() {
    let worktrees = Worktrees::new(true, true);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.send(ESCAPE);
    session.wait_for_question(REVIEW_QUESTION);
    session.send(ESCAPE);
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        line_starting(&ended, LANDED_QUESTION).ends_with("? no"),
        "{screen}"
    );
    assert_eq!(
        line_starting(&ended, REVIEW_QUESTION),
        format!("{REVIEW_QUESTION} Keep it"),
        "{screen}"
    );
    assert!(
        ended.output.contains("\x1b[1mno\x1b[0m"),
        "{:?}",
        ended.output
    );
    assert!(
        ended.output.contains("\x1b[1mKeep it\x1b[0m"),
        "{:?}",
        ended.output
    );
    assert!(worktrees.landed().exists());
    assert!(worktrees.review().exists());
}

#[test]
fn a_typed_n_leaves_no_in_bold() {
    let worktrees = Worktrees::new(true, false);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.send("n\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert!(
        line_starting(&ended, LANDED_QUESTION).ends_with("? no"),
        "{screen}"
    );
    assert!(
        ended.output.contains("\x1b[1mno\x1b[0m"),
        "{:?}",
        ended.output
    );
    assert!(worktrees.landed().exists());
}

#[test]
fn typing_in_the_review_list_does_not_filter_it() {
    let worktrees = Worktrees::new(false, true);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.press("d");
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(
        line_starting(&ended, REVIEW_QUESTION),
        format!("{REVIEW_QUESTION} Keep it"),
        "{screen}"
    );
    assert!(worktrees.review().exists());
}

#[test]
fn a_resize_during_the_review_list_leaves_no_stray_lines() {
    let worktrees = Worktrees::new(false, true);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.set_columns(60);
    session.press(DOWN);
    session.send(ESCAPE);
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(
        line_starting(&ended, REVIEW_QUESTION),
        format!("{REVIEW_QUESTION} Keep it"),
        "{screen}"
    );
    for leftover in ["up/down", "Open the", "Delete the worktree", "> "] {
        assert!(
            !screen.contains(leftover),
            "{leftover:?} left in:\n{screen}"
        );
    }
    assert!(worktrees.review().exists());
}

#[test]
fn up_then_enter_then_enter_on_a_dirty_review_keeps_it_and_asks_again() {
    let worktrees = Worktrees::new(false, true);
    let draft = worktrees.review().join("draft.txt");
    fs::write(&draft, "unsaved\n").expect("draft");
    age_worktree(worktrees.review());
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.press(UP);
    session.send("\r");
    session.wait_for_question("? Delete it? (y/N)");
    session.send("\r");
    session.wait_for_question_again(REVIEW_QUESTION, 2);
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert_eq!(
        lines_after(&ended, "  Deleting removes "),
        [
            "  and permanently discards 1 uncommitted file. The branch is kept.",
            "? Delete it? no",
            &format!("{REVIEW_QUESTION} Keep it"),
            "Nothing removed.",
            "Kept 1 review.",
        ],
        "{screen}"
    );
    assert!(draft.exists(), "{screen}");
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
        let landed = worktrees.landed().display().to_string();
        assert!(!output.contains(&landed), "TERM={term:?} planned: {output}");
    }
}
