mod fixture;
mod pty;

use std::fs::{self, File};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use fixture::{Fixture, age_worktree, commit, git, idle_worktree_at, init_repo, run, trash_entry};
use pty::{Ended, Pty};
use rustix::termios::LocalModes;

const LANDED_QUESTION: &str = "? Remove 1 landed worktree (";
const REVIEW_QUESTION: &str = "? What should balai do with this worktree?";
const CTRL_C: &str = "\x03";
const ESCAPE: &str = "\x1b";
const DOWN: &str = "\x1b[B";
const UP: &str = "\x1b[A";
const BACKSPACE: &str = "\x7f";
const LIST_KEYS: &str = "up/down or a letter to move, enter to choose, esc to keep, ctrl-c to stop";
const REMOVE_STARTS: &str = "<git worktree remove starts>";
const REMOVING: &str = "Removing worktrees, 1 of 1: app landed";
const SIGINT: i32 = 2;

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

/// One landed worktree whose `git worktree remove` waits a second, on a UTF-8 terminal.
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
fn the_live_line_names_the_removal_at_once_then_gives_way_to_its_outcome_line() {
    let (worktrees, pty, command) = slow_removal();
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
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
    let removed = line_starting(&ended, "  ✓ removed  app  landed  ");
    assert!(removed.ends_with(" kB"), "{screen}");
    assert!(!screen.contains("Removing worktrees"), "{screen}");
    assert!(
        ended
            .output
            .contains("\x1b[32m✓\x1b[0m removed  app  landed"),
        "{:?}",
        ended.output
    );
    assert!(!worktrees.landed().exists());
}

#[test]
fn with_stdout_in_a_file_each_removal_names_its_folder_first_and_the_live_line_stays_on_the_terminal()
 {
    let (worktrees, pty, mut command) = slow_removal();
    let record = worktrees.fixture.root.join("record.txt");
    command.stdout(File::create(&record).expect("record file"));
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.send("y\r");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert!(ended.output.contains(REMOVING), "{:?}", ended.output);
    let record = fs::read_to_string(record).expect("record");
    assert!(
        record.contains("\nRemoving ~/worktrees/landed\n\nRemoved 1 landed worktree."),
        "{record:?}"
    );
    assert!(!record.contains("removed"), "{record:?}");
    assert!(!record.contains(['\x1b', '\r']), "{record:?}");
    assert!(!worktrees.landed().exists());
}

#[test]
fn ctrl_c_while_removing_ends_balai_by_sigint_and_leaves_the_live_line_drawn() {
    let (worktrees, pty, command) = slow_removal();
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.send("y\r");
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
    assert!(worktrees.landed().exists());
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
        output.contains("no flag removes without asking"),
        "{output}"
    );
    assert_eq!(fs::read_to_string(&stdout).expect("stdout"), "");
    assert!(worktrees.landed().exists());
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
            ["Nothing removed.", "Kept 1 landed worktree.", "Stopped."],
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
    assert_eq!(summary.len(), 4, "{screen}");
    assert!(
        summary[0].starts_with("Removed 1 landed worktree. Freed "),
        "{screen}"
    );
    assert_eq!(
        summary[1..],
        [
            "Deleted 1 branch: app landed",
            "Kept 1 unreviewed worktree.",
            "Stopped."
        ],
        "{screen}"
    );
    assert!(!screen.contains("up/down"), "{screen}");
    assert!(ended.screen.cursor_visible, "{:?}", ended.output);
    assert!(!worktrees.landed().exists());
    assert!(worktrees.review().exists());
}

#[test]
fn one_blank_line_separates_the_plan_from_the_landed_question_with_colour_and_without() {
    for no_color in [false, true] {
        let worktrees = Worktrees::new(true, false);
        let pty = Pty::open();
        let mut command = worktrees.clean_on(&pty);
        if no_color {
            command.env("NO_COLOR", "1");
        }
        let mut session = pty.spawn(command);

        session.wait_for_question("(y/N)");
        session.send("\r");
        let ended = session.finish();

        let lines = ended.screen.lines();
        let screen = lines.join("\n");
        assert_eq!(ended.status.code(), Some(0), "{screen}");
        let question = lines
            .iter()
            .position(|line| line.starts_with(LANDED_QUESTION))
            .unwrap_or_else(|| panic!("no landed question:\n{screen}"));
        assert_eq!(lines[question - 1], "", "NO_COLOR {no_color}:\n{screen}");
        assert!(
            lines[question - 2].starts_with("Total  ") && lines[question - 3].is_empty(),
            "NO_COLOR {no_color}:\n{screen}"
        );
        let row = &lines[question - 4];
        assert!(
            row.starts_with("  app  landed  ") && row.ends_with(" kB"),
            "NO_COLOR {no_color}:\n{screen}"
        );
    }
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

/// The question's two rows joined as one line, and the non-blank lines below them.
fn wrapped_question(ended: &Ended) -> (String, Vec<String>) {
    let lines = ended.screen.lines();
    let screen = lines.join("\n");
    let first = lines
        .iter()
        .position(|line| line.starts_with(LANDED_QUESTION))
        .unwrap_or_else(|| panic!("no landed question:\n{screen}"));
    assert!(lines[first].chars().count() <= 80, "{screen}");
    let continued = &lines[first + 1];
    assert!(
        continued.starts_with("  ") && !continued[2..].starts_with(' '),
        "not wrapped at a space:\n{screen}"
    );
    let question = format!("{} {}", lines[first], &continued[2..]);
    let below = lines[first + 2..]
        .iter()
        .filter(|line| !line.is_empty())
        .cloned()
        .collect();
    (question, below)
}

#[test]
fn ctrl_c_at_a_wrapped_landed_question_rewrites_it_wrapped_at_spaces_with_stopped() {
    for columns in [80, 48] {
        let (worktrees, gone) = with_a_stale_record();
        let pty = Pty::with_size(columns, 24);
        let command = worktrees.clean_on(&pty);
        let mut session = pty.spawn(command);

        session.wait_for_question("/N)");
        session.send(CTRL_C);
        let ended = session.finish();

        let lines = ended.screen.lines();
        let screen = lines.join("\n");
        assert_eq!(ended.status.code(), Some(130), "{columns}:\n{screen}");
        let first = lines
            .iter()
            .position(|line| line.starts_with(LANDED_QUESTION))
            .unwrap_or_else(|| panic!("no landed question:\n{screen}"));
        let continued = lines[first + 1..]
            .iter()
            .take_while(|line| line.starts_with("  "))
            .count();
        let question = &lines[first..=first + continued];
        assert!(continued > 0, "not wrapped at {columns}:\n{screen}");
        for line in question {
            assert!(
                line.chars().count() <= usize::from(columns),
                "{columns}:\n{screen}"
            );
        }
        for line in &question[1..] {
            assert!(!line[2..].starts_with(' '), "{columns}:\n{screen}");
        }
        let joined: Vec<&str> = question.iter().map(|line| line.trim()).collect();
        assert!(
            joined
                .join(" ")
                .ends_with(", delete 1 branch and prune stale records in 1 repository? stopped"),
            "{columns}:\n{screen}"
        );
        let below: Vec<&String> = lines[first + continued + 1..]
            .iter()
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(
            below,
            ["Nothing removed.", "Kept 1 landed worktree.", "Stopped."],
            "{columns}:\n{screen}"
        );
        assert!(worktrees.landed().exists());
        let records = worktrees.fixture.projects().join("app/.git/worktrees/gone");
        assert!(records.exists(), "pruned {}", gone.display());
    }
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
    assert!(below[0].contains("removed  app  landed  "), "{screen}");
    let freed = below[1]
        .strip_prefix("Removed 1 landed worktree. Freed ")
        .and_then(|rest| rest.strip_suffix('.'))
        .unwrap_or_else(|| panic!("{screen}"));
    assert_eq!(
        below[2..],
        [
            "Deleted 1 branch: app landed",
            "Pruned 1 stale record.",
            &format!("Freed {freed} in total."),
        ],
        "{screen}"
    );
    assert!(!screen.contains("(y/N)"), "{screen}");
    assert!(!worktrees.landed().exists());
    let records = worktrees.fixture.projects().join("app/.git/worktrees/gone");
    assert!(!records.exists(), "{screen}");
}

#[test]
fn repo_prunes_and_removes_only_in_the_repositories_it_names() {
    let fixture = Fixture::new();
    let mut gone = Vec::new();
    for name in ["app", "other"] {
        let (_, repo) = fixture.cloned_repo(name, "main");
        fixture.idle_worktree(&repo, &format!("{name}-landed"));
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
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.send("y\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        screen.starts_with("Clean worktrees\nLimited to 1 of 2 repositories: app\n\n"),
        "{screen}"
    );
    assert!(!fixture.worktrees().join("app-landed").exists(), "{screen}");
    assert!(!gone[0].exists(), "{screen}");
    assert!(
        fixture.worktrees().join("other-landed").exists(),
        "{screen}"
    );
    assert!(gone[1].exists(), "pruned outside the selection:\n{screen}");
    assert!(!screen.contains("other"), "{screen}");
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
fn escape_leaves_no_in_bold_with_stdout_piped() {
    let worktrees = Worktrees::new(true, false);
    let pty = Pty::open();
    let mut command = worktrees.clean_on(&pty);
    command.stdout(Stdio::null());
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.send(ESCAPE);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{:?}", ended.output);
    assert!(
        ended.output.contains("\x1b[1mno\x1b[0m"),
        "{:?}",
        ended.output
    );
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
fn a_letter_the_card_lacks_and_an_uppercase_letter_leave_the_highlight_on_keep_it() {
    let worktrees = Worktrees::new(false, true);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.press("p");
    session.press("D");
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert_eq!(
        line_starting(&ended, REVIEW_QUESTION),
        format!("{REVIEW_QUESTION} Keep it"),
        "{screen}"
    );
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
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.press("f");
    session.press("\r");
    session.send(ESCAPE);
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert_eq!(
        lines_after(&ended, "Review 1 of 1")
            .into_iter()
            .skip_while(|line| !line.starts_with(REVIEW_QUESTION))
            .take(3)
            .collect::<Vec<_>>(),
        [
            &format!("{REVIEW_QUESTION} Open the folder"),
            "  Opened ~/worktrees/work",
            &format!("{REVIEW_QUESTION} Keep it"),
        ],
        "{screen}"
    );
    let folder = fs::read_to_string(&opened).expect("open ran");
    assert_eq!(folder.trim_end(), worktrees.review().display().to_string());
}

#[test]
fn the_key_hint_is_faint_with_no_brackets_and_each_choice_has_its_letter() {
    let worktrees = Worktrees::new(false, true);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.send(ESCAPE);
    let ended = session.finish();

    let output = &ended.output;
    assert!(
        output.contains(&format!("\x1b[2m{LIST_KEYS}\x1b[0m")),
        "{output:?}"
    );
    assert!(
        !output.contains("[up/down") && !output.contains("stop]"),
        "{output:?}"
    );
    assert!(
        output.contains(
            "\x1b[1m> k  Keep it\x1b[0m\r\n  f  Open the folder\r\n  d  Delete the worktree...\r\n"
        ),
        "{output:?}"
    );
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
fn keeping_the_one_after_it_ends_the_queue_with_the_summary_and_exits_0() {
    let worktrees = Worktrees::new(false, true);
    let later = worktrees
        .fixture
        .worktree(&worktrees.fixture.projects().join("app"), "zlater");
    commit(&later, "later.txt");
    age_worktree(&later);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.press(DOWN);
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(!screen.contains("Review 2 of 2"), "{screen}");
    assert_eq!(
        lines_after(&ended, "Review 1 of 2: app work")
            .into_iter()
            .skip_while(|line| !line.starts_with(REVIEW_QUESTION))
            .collect::<Vec<_>>(),
        [
            &format!("{REVIEW_QUESTION} Keep it and the 1 after it"),
            "Nothing removed.",
            "Kept 1 reviewed worktree and 1 unreviewed worktree.",
        ],
        "{screen}"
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
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.press(UP);
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert_eq!(
        line_starting(&ended, REVIEW_QUESTION),
        format!("{REVIEW_QUESTION} Keep it"),
        "{screen}"
    );
    assert!(!screen.contains("Delete it?"), "{screen}");
    assert!(draft.exists(), "{screen}");
}

#[test]
fn d_then_enter_asks_delete_it_and_enter_there_keeps_it_and_asks_again() {
    let (worktrees, draft) = dirty_review();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.press("d");
    session.send("\r");
    session.wait_for_question("? Delete it? (y/N)");
    session.press("\r");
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
            "Kept 1 reviewed worktree.",
        ],
        "{screen}"
    );
    assert!(draft.exists(), "{screen}");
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
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.send(ESCAPE);
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(screen.contains("untracked  draft.txt"), "{screen}");
    assert!(!screen.contains("main-only.txt"), "{screen}");
}

#[test]
fn no_keys_without_y_then_enter_at_delete_it_remove_the_review() {
    let (worktrees, draft) = dirty_review();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    for key in ["d", "\r", "n", "\r"] {
        session.press(key);
    }
    for _ in 0..5 {
        session.press(DOWN);
    }
    for key in ["\r", ESCAPE, "d", "\r", "Y", BACKSPACE, "\r", "y"] {
        session.press(key);
    }
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert_eq!(screen.matches("? Delete it? no").count(), 3, "{screen}");
    assert!(!screen.contains("? Delete it? yes"), "{screen}");
    assert_eq!(
        screen
            .lines()
            .rfind(|line| line.starts_with(REVIEW_QUESTION)),
        Some(format!("{REVIEW_QUESTION} Keep it").as_str()),
        "{screen}"
    );
    assert!(draft.exists(), "{screen}");
}

#[test]
fn a_delete_exchange_at_48_columns_wraps_at_spaces_with_colour_and_without() {
    for no_color in [false, true] {
        let (worktrees, draft) = dirty_review();
        let pty = Pty::with_size(48, 40);
        let mut command = worktrees.clean_on(&pty);
        if no_color {
            command.env("NO_COLOR", "1");
        }
        let mut session = pty.spawn(command);

        session.wait_for_question(REVIEW_QUESTION);
        session.press("d");
        session.send("\r");
        session.wait_for_question("? Delete it? (y/N)");
        session.press("\r");
        session.send(ESCAPE);
        let ended = session.finish();

        let screen = ended.screen.lines().join("\n");
        assert_eq!(ended.status.code(), Some(0), "{screen}");
        assert_eq!(
            lines_after(&ended, "  Uncommitted")
                .into_iter()
                .skip_while(|line| !line.starts_with(REVIEW_QUESTION))
                .collect::<Vec<_>>(),
            [
                REVIEW_QUESTION,
                "  Delete the worktree...",
                "  Deleting removes ~/worktrees/work",
                "  and permanently discards 1 uncommitted file.",
                "  The branch is kept.",
                "? Delete it? no",
                REVIEW_QUESTION,
                "  Keep it",
                "Nothing removed.",
                "Kept 1 reviewed worktree.",
            ],
            "NO_COLOR {no_color}:\n{screen}"
        );
        let hint = if no_color {
            "up/down or a letter to move, enter to choose,\r\nesc to keep, ctrl-c to stop"
        } else {
            "\x1b[2mup/down or a letter to move, enter to choose,\x1b[0m\r\n\x1b[2mesc to keep, ctrl-c to stop\x1b[0m"
        };
        assert!(ended.output.contains(hint), "{:?}", ended.output);
        assert!(draft.exists(), "{screen}");
    }
}

#[test]
fn ctrl_c_at_delete_it_stops_with_the_summary_and_restores_the_terminal() {
    let (worktrees, draft) = dirty_review();
    let pty = Pty::open();
    let modes = pty.modes();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.press("d");
    session.send("\r");
    session.wait_for_question("? Delete it? (y/N)");
    session.press("y");
    session.send(CTRL_C);
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(130), "{screen}");
    assert_eq!(
        lines_after(&ended, "  Deleting removes "),
        [
            "  and permanently discards 1 uncommitted file. The branch is kept.",
            "? Delete it? stopped",
            "Nothing removed.",
            "Kept 1 unreviewed worktree.",
            "Stopped.",
        ],
        "{screen}"
    );
    assert!(ended.screen.cursor_visible, "{:?}", ended.output);
    let lasting = |modes: LocalModes| modes - LocalModes::PENDIN;
    assert_eq!(lasting(ended.modes.local_modes), lasting(modes.local_modes));
    assert_eq!(ended.modes.input_modes, modes.input_modes);
    assert!(draft.exists(), "{screen}");
}
#[test]
fn a_key_other_than_y_or_n_leaves_the_field_empty_so_enter_answers_no() {
    let worktrees = Worktrees::new(true, false);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.press("x");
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

#[test]
fn uppercase_y_answers_yes_and_backspace_takes_it_back() {
    for (keys, answer) in [(&["Y"][..], "yes"), (&["Y", BACKSPACE][..], "no")] {
        let worktrees = Worktrees::new(true, false);
        let pty = Pty::open();
        let command = worktrees.clean_on(&pty);
        let mut session = pty.spawn(command);

        session.wait_for_question("(y/N)");
        for key in keys {
            session.press(key);
        }
        session.send("\r");
        let ended = session.finish();

        let screen = ended.screen.lines().join("\n");
        assert_eq!(ended.status.code(), Some(0), "{keys:?}:\n{screen}");
        assert!(
            line_starting(&ended, LANDED_QUESTION).ends_with(&format!("? {answer}")),
            "{keys:?}:\n{screen}"
        );
        assert_eq!(
            worktrees.landed().exists(),
            answer == "no",
            "{keys:?}:\n{screen}"
        );
    }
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
        landed: None,
        review: None,
    };
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question("(y/N)");
    session.press("y");
    session.send("\r");
    let ended = session.finish();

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
    assert!(screen.contains("Pruned 1 stale record."), "{screen}");
}

const TRASH_QUESTION: &str = "? Remove 1 Worktrunk trash entry (";
const A_DAY_AND_AN_HOUR: Duration = Duration::from_secs(25 * 60 * 60);

/// A repository under `~/code` with a landed worktree and an old Worktrunk trash entry.
fn landed_and_trash() -> (Worktrees, PathBuf) {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let main = code.join("app");
    init_repo(&main);
    let landed = idle_worktree_at(&main, &code.join("landed"), "landed");
    let trash = trash_entry(&main, "gone-1733000000", A_DAY_AND_AN_HOUR);
    let worktrees = Worktrees {
        fixture,
        landed: Some(landed),
        review: None,
    };
    (worktrees, trash)
}

#[test]
fn asks_once_about_the_trash_after_the_landed_question_and_removes_it_on_yes() {
    let (worktrees, trash) = landed_and_trash();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(LANDED_QUESTION);
    session.send("y\r");
    session.wait_for_question(TRASH_QUESTION);
    session.send("y\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        line_starting(&ended, TRASH_QUESTION).ends_with(")? yes"),
        "{screen}"
    );
    let summary = lines_after(&ended, TRASH_QUESTION);
    assert!(
        summary
            .iter()
            .any(|line| line.starts_with("Removed 1 landed worktree. Freed ")),
        "{screen}"
    );
    assert!(
        summary
            .iter()
            .any(|line| line.starts_with("Removed 1 Worktrunk trash entry. Freed ")),
        "{screen}"
    );
    assert!(
        summary.last().is_some_and(|line| line.starts_with("Freed ")
            && !line.starts_with("Freed at least")
            && line.ends_with(" in total.")),
        "{screen}"
    );
    assert!(!worktrees.landed().exists(), "{screen}");
    assert!(!trash.exists(), "{screen}");
}

#[test]
fn no_at_the_trash_question_keeps_the_trash_and_leaves_the_worktrees_removed() {
    let (worktrees, trash) = landed_and_trash();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(LANDED_QUESTION);
    session.send("y\r");
    session.wait_for_question(TRASH_QUESTION);
    session.send("n\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let summary = lines_after(&ended, TRASH_QUESTION);
    let freed = summary
        .iter()
        .find_map(|line| line.strip_prefix("Removed 1 landed worktree. Freed "))
        .and_then(|rest| rest.strip_suffix('.'))
        .unwrap_or_else(|| panic!("{screen}"));
    assert_eq!(
        summary[summary.len() - 2..],
        [
            "Kept 1 Worktrunk trash entry.".to_owned(),
            format!("Freed {freed} in total.")
        ],
        "{screen}"
    );
    assert!(!worktrees.landed().exists(), "{screen}");
    assert!(trash.exists(), "{screen}");
}

#[test]
fn ctrl_c_at_the_trash_question_stops_with_the_summary_so_far() {
    let (worktrees, trash) = landed_and_trash();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(LANDED_QUESTION);
    session.send("y\r");
    session.wait_for_question(TRASH_QUESTION);
    session.send(CTRL_C);
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(130), "{screen}");
    let summary = lines_after(&ended, TRASH_QUESTION);
    assert_eq!(
        summary[summary.len() - 2..],
        ["Kept 1 Worktrunk trash entry.", "Stopped."],
        "{screen}"
    );
    assert!(trash.exists(), "{screen}");
}

#[test]
fn trash_outside_the_home_folder_is_kept_as_a_failed_step_and_exits_1() {
    let fixture = Fixture::new();
    let app = fixture.repo("app");
    let trash = trash_entry(&app, "gone-1733000000", A_DAY_AND_AN_HOUR);
    let worktrees = Worktrees {
        fixture,
        landed: None,
        review: None,
    };
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(TRASH_QUESTION);
    session.send("y\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    assert!(
        ended
            .output
            .contains("refused to remove a path outside your home folder"),
        "{screen}"
    );
    assert!(trash.exists(), "{screen}");
}

#[test]
fn asks_about_each_path_target_after_the_trash_and_removes_what_the_answers_allow() {
    let (worktrees, trash) = landed_and_trash();
    let fifteen_days = Duration::from_secs(15 * 24 * 60 * 60);
    let checkout = worktrees
        .fixture
        .home_file(".codex/.tmp/git-old/HEAD", fifteen_days);
    let log = worktrees
        .fixture
        .home_file(".t3/userdata/logs/server.trace.ndjson.1", fifteen_days);
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(LANDED_QUESTION);
    session.send("y\r");
    session.wait_for_question(TRASH_QUESTION);
    session.send("y\r");
    session.wait_for_question("? Remove 1 codex-tmp path (");
    session.send("y\r");
    session.wait_for_question("? Remove 1 t3-logs path (");
    session.send("n\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let summary = lines_after(&ended, "? Remove 1 t3-logs path (");
    assert!(
        summary
            .iter()
            .any(|line| line.starts_with("Removed 1 codex-tmp path. Freed ")),
        "{screen}"
    );
    assert!(
        summary.iter().any(|line| line == "Kept 1 t3-logs path."),
        "{screen}"
    );
    assert!(
        summary
            .last()
            .is_some_and(|line| line.starts_with("Freed ") && line.ends_with(" in total.")),
        "{screen}"
    );
    assert!(!trash.exists(), "{screen}");
    assert!(!checkout.parent().unwrap().exists(), "{screen}");
    assert!(log.exists(), "{screen}");
}

#[test]
fn asks_about_each_command_target_after_the_path_targets_and_runs_what_the_answers_allow() {
    let (worktrees, _) = landed_and_trash();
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
    let mut session = pty.spawn(command);

    session.wait_for_question(LANDED_QUESTION);
    session.send("n\r");
    session.wait_for_question(TRASH_QUESTION);
    session.send("n\r");
    session.wait_for_question("? Run brew autoremove?");
    session.send("y\r");
    session.wait_for_question("? Run mise prune --yes?");
    session.send("n\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert_eq!(
        fs::read_to_string(&calls).expect("calls"),
        "brew autoremove --dry-run\nmise ls --prunable\nbrew autoremove\n",
        "{screen}"
    );
    let home = fixture.root.join("home");
    assert_eq!(
        fs::read_to_string(&folders).expect("folders"),
        format!("{0}\n{0}\n{0}\n", home.display()),
        "{screen}"
    );
    let summary = lines_after(&ended, "? Run mise prune --yes?");
    let ran = summary
        .iter()
        .position(|line| line == "Ran brew-autoremove.")
        .unwrap_or_else(|| panic!("{screen}"));
    assert_eq!(
        summary[ran + 1..ran + 3],
        ["  brew would clean", "  ==> Autoremoving 1 formula"],
        "{screen}"
    );
    assert_eq!(
        summary[summary.len() - 2..],
        ["Didn't run mise-prune.", "Freed at least 0 B in total."],
        "{screen}"
    );
}

#[test]
fn a_command_that_fails_is_a_failed_step_with_its_output_and_exits_1() {
    let (worktrees, _) = landed_and_trash();
    worktrees.fixture.write_script(
        "brew",
        "[ \"$*\" = autoremove ] || { echo would clean; exit 0; }\n\
         echo \"Error: permission denied\" >&2\nexit 1\n",
    );
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(LANDED_QUESTION);
    session.send("n\r");
    session.wait_for_question(TRASH_QUESTION);
    session.send("n\r");
    session.wait_for_question("? Run brew autoremove?");
    session.send("y\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    let summary = lines_after(&ended, "? Run brew autoremove?");
    let failed = summary
        .iter()
        .position(|line| line == "Failed")
        .unwrap_or_else(|| panic!("{screen}"));
    assert_eq!(
        summary[failed + 1..failed + 3],
        [
            "  ✗ brew-autoremove: brew autoremove exited with code 1",
            "    Error: permission denied"
        ],
        "{screen}"
    );
}

#[test]
fn asks_about_the_container_target_last_and_shows_the_space_each_runtime_freed() {
    let (worktrees, _) = landed_and_trash();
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
    let mut session = pty.spawn(command);
    let question = "? Remove 1 stopped container with its data from Docker?";

    session.wait_for_question(LANDED_QUESTION);
    session.send("y\r");
    session.wait_for_question(TRASH_QUESTION);
    session.send("n\r");
    session.wait_for_question(question);
    session.send("y\r");
    let ended = session.finish();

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
    let summary = lines_after(&ended, question);
    assert!(
        summary[0].starts_with("Removed 1 landed worktree. Freed "),
        "{screen}"
    );
    assert_eq!(
        summary[1..],
        [
            "Deleted 1 branch: app landed",
            "Kept 1 Worktrunk trash entry.",
            "Pruned Docker. Freed 1.2 GB.",
            "Freed 1.2 GB in total.",
        ],
        "{screen}"
    );
}

#[test]
fn a_command_target_that_ran_makes_the_freed_total_a_lower_bound() {
    let (worktrees, _) = landed_and_trash();
    let fixture = &worktrees.fixture;
    fixture.write_script("brew", "echo \"brew $*\"\n");
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(LANDED_QUESTION);
    session.send("y\r");
    session.wait_for_question(TRASH_QUESTION);
    session.send("n\r");
    session.wait_for_question("? Run brew autoremove?");
    session.send("y\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let summary = lines_after(&ended, "? Run brew autoremove?");
    let freed = summary
        .iter()
        .find_map(|line| line.strip_prefix("Removed 1 landed worktree. Freed "))
        .and_then(|rest| rest.strip_suffix('.'))
        .unwrap_or_else(|| panic!("{screen}"));
    assert_eq!(
        summary.last(),
        Some(&format!("Freed at least {freed} in total.")),
        "{screen}"
    );
}

#[test]
fn no_to_every_question_shows_no_freed_total() {
    let (worktrees, _) = landed_and_trash();
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(LANDED_QUESTION);
    session.send("n\r");
    session.wait_for_question(TRASH_QUESTION);
    session.send("n\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert_eq!(
        lines_after(&ended, TRASH_QUESTION)[..],
        [
            "Nothing removed.",
            "Kept 1 landed worktree.",
            "Kept 1 Worktrunk trash entry."
        ],
        "{screen}"
    );
}

#[test]
fn deleting_a_landed_worktree_outside_every_scan_folder_shows_its_reason_and_removes_it() {
    let fixture = Fixture::new();
    let code = fixture.code_scan_folder();
    let main = fixture.projects().join("app");
    init_repo(&main);
    run(git(&main, &["worktree", "add", "-q", "-b", "busy"]).arg(code.join("busy")));
    let outside = idle_worktree_at(&main, &fixture.root.join("home/elsewhere/other"), "other");
    let worktrees = Worktrees {
        fixture,
        landed: None,
        review: None,
    };
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.press("d");
    session.send("\r");
    session.wait_for_question("? Delete it? (y/N)");
    session.press("y");
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let card: Vec<String> = lines_after(&ended, "? Review 1 worktree")
        .into_iter()
        .skip_while(|line| !line.starts_with("Review 1 of 1"))
        .take(3)
        .collect();
    assert_eq!(
        card,
        [
            "Review 1 of 1: app other",
            "  ~/elsewhere/other",
            "  Reason         outside every scan folder",
        ],
        "{screen}"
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
        landed: None,
        review: None,
    };
    let pty = Pty::open();
    let command = worktrees.clean_on(&pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(REVIEW_QUESTION);
    session.press("d");
    session.send("\r");
    session.wait_for_question("? Delete it? (y/N)");
    session.press("y");
    session.send("\r");
    let ended = session.finish();

    let screen = ended.screen.lines().join("\n");
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    assert!(
        ended
            .output
            .contains("refused to remove a path outside your home folder"),
        "{screen}"
    );
    assert!(outside.join("draft.txt").exists(), "{screen}");
}
