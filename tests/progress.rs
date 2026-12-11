//! The live line and the rows it leaves on stderr while `balai clean` builds the plan.

mod fixture;
mod pty;

use std::fs::{self, File};
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use fixture::Fixture;
use pty::{Ended, Pty, assert_snapshot};

const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const ROW_MARKS: [char; 3] = ['✓', '◎', '✗'];
const HIDE_CURSOR: &str = "\x1b[?25l";
const CTRL_C: &str = "\x03";
const SIGINT: i32 = 2;

/// A clone named `name` with one idle merged worktree, whose fetches wait `delay` seconds.
fn landed_worktree_with_slow_fetches(name: &str, delay: &str) -> Fixture {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo(name, "main");
    fixture.idle_worktree(&repo, "landed");
    fixture.trace_git("fetch", delay);
    fixture
}

/// `balai clean --dry-run` on a UTF-8 terminal with colour, every stream on `pty`.
fn dry_run_on(fixture: &Fixture, pty: &Pty) -> Command {
    let mut command = fixture.dry_run_command();
    command
        .env("TERM", "xterm-256color")
        .env("LANG", "en_US.UTF-8")
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE")
        .env_remove("CLICOLOR")
        .stdin(pty.stdio())
        .stdout(pty.stdio())
        .stderr(pty.stdio());
    command
}

/// The text of each live line drawn (`\r<text>ESC[K`), with its styles left out.
fn drawn_lines(output: &str) -> Vec<String> {
    output
        .split('\r')
        .filter_map(|draw| draw.strip_suffix("\x1b[K"))
        .filter(|text| !text.is_empty())
        .map(|text| text.replace("\x1b[2m", "").replace("\x1b[0m", ""))
        .collect()
}

fn assert_only_rows_above_the_plan(ended: &Ended) {
    let lines = ended.screen.lines();
    let plan = lines.iter().position(|line| line.starts_with("Clean"));
    let above = &lines[..plan.unwrap_or(lines.len())];
    assert!(plan.is_some(), "{}", lines.join("\n"));
    assert!(
        above.iter().all(|line| line.starts_with(ROW_MARKS)),
        "{}",
        lines.join("\n")
    );
    let residue = lines.iter().find(|line| line.contains(FRAMES.as_slice()));
    assert_eq!(residue, None, "{}", lines.join("\n"));
}

#[test]
fn the_live_line_starts_at_once_counts_shows_a_wait_and_leaves_only_rows_above_the_plan() {
    let fixture = landed_worktree_with_slow_fetches("app", "3");
    let pty = Pty::open();
    let command = dry_run_on(&fixture, &pty);

    // macOS checks a binary on its first launch from a process: time balai, not that check.
    fixture
        .command(&["--version"])
        .output()
        .expect("balai runs");
    let ended = pty.spawn(command).finish();

    assert!(ended.status.success(), "{:?}", ended.output);
    let first = ended.first_output.expect("some output");
    assert!(first <= Duration::from_millis(100), "{first:?}");
    let drawn = drawn_lines(&ended.output);
    assert!(
        drawn[0].starts_with("⠋ Finding repositories in "),
        "{drawn:?}"
    );
    assert!(
        drawn
            .iter()
            .any(|line| line.contains("Fetching latest changes, 0 of 1: app")),
        "{drawn:?}"
    );
    assert!(
        ended.output.contains("app \x1b[2m(2 s)\x1b[0m\x1b[K"),
        "{:?}",
        ended.output
    );
    assert!(!ended.output.contains(HIDE_CURSOR), "{:?}", ended.output);
    assert_only_rows_above_the_plan(&ended);
}

#[test]
fn at_40_columns_the_live_line_and_each_row_never_take_more_than_39() {
    let fixture =
        landed_worktree_with_slow_fetches("漢字-a-repository-with-a-rather-long-name", "2.5");
    let pty = Pty::with_size(40, 24);
    let command = dry_run_on(&fixture, &pty);

    let ended = pty.spawn(command).finish();

    assert!(ended.status.success(), "{:?}", ended.output);
    let drawn = drawn_lines(&ended.output);
    assert!(
        drawn.iter().any(|line| line.contains(", 0 of 1")),
        "{drawn:?}"
    );
    let widest = drawn
        .iter()
        .map(|line| console::measure_text_width(line))
        .max();
    assert!(widest.is_some_and(|widest| widest <= 39), "{drawn:?}");
    assert_only_rows_above_the_plan(&ended);
    let lines = ended.screen.lines();
    let rows = lines.iter().take_while(|line| !line.starts_with("Clean"));
    let widest_row = rows.map(|row| console::measure_text_width(row)).max();
    assert!(
        widest_row.is_some_and(|widest| widest <= 39),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn after_a_resize_to_40_columns_the_live_line_takes_at_most_39() {
    let fixture =
        landed_worktree_with_slow_fetches("漢字-a-repository-with-a-rather-long-name", "3");
    let pty = Pty::open();
    let command = dry_run_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for(", 0 of 1");
    let resized = session.written();
    session.set_columns(40);
    session.wait_for("(2 s)");
    let drawn_after = drawn_lines(&session.output_since(resized));
    let ended = session.finish();

    assert!(ended.status.success(), "{:?}", ended.output);
    let widest = drawn_after
        .iter()
        .map(|line| console::measure_text_width(line))
        .max();
    assert!(widest.is_some_and(|widest| widest <= 39), "{drawn_after:?}");
}

#[test]
fn a_plan_written_to_a_pipe_keeps_the_live_line_on_the_terminal() {
    let fixture = landed_worktree_with_slow_fetches("app", "0");
    let pty = Pty::open();
    let plan = fixture.root.join("plan.txt");
    let mut command = dry_run_on(&fixture, &pty);
    command.stdout(File::create(&plan).expect("plan file"));

    let ended = pty.spawn(command).finish();

    assert!(ended.status.success(), "{:?}", ended.output);
    assert!(
        ended.output.starts_with("\r⠋ Finding repositories in "),
        "{:?}",
        ended.output
    );
    assert!(
        ended.output.ends_with(
            "\r\x1b[K\r\nDry run complete, nothing removed. Run \x1b[1m\x1b[36mbalai clean\x1b[0m to remove 1 worktree.\r\n"
        ),
        "{:?}",
        ended.output
    );
    let plan = fs::read_to_string(plan).expect("plan");
    assert!(plan.starts_with("Clean"), "{plan:?}");
    assert!(!plan.contains(['\x1b', '\r']), "{plan:?}");
}

#[test]
fn with_stderr_off_the_terminal_no_live_line_is_written() {
    let fixture = landed_worktree_with_slow_fetches("app", "0");
    let pty = Pty::open();
    let errors = fixture.root.join("errors.txt");
    let mut command = dry_run_on(&fixture, &pty);
    command.stderr(File::create(&errors).expect("errors file"));

    let ended = pty.spawn(command).finish();

    assert!(ended.status.success(), "{:?}", ended.output);
    assert_eq!(
        fs::read_to_string(errors).expect("errors"),
        "\nDry run complete, nothing removed. Run balai clean to remove 1 worktree.\n"
    );
    assert!(ended.output.contains("Would remove"), "{:?}", ended.output);
    assert!(!ended.output.contains("Finding"), "{:?}", ended.output);
}

#[test]
fn no_color_keeps_the_spinner_and_the_text_without_styles() {
    let fixture = landed_worktree_with_slow_fetches("app", "2.5");
    let pty = Pty::open();
    let mut command = dry_run_on(&fixture, &pty);
    command.env("NO_COLOR", "1");

    let ended = pty.spawn(command).finish();

    assert!(ended.status.success(), "{:?}", ended.output);
    assert!(
        ended.output.contains("⠋ Finding repositories in "),
        "{:?}",
        ended.output
    );
    assert!(
        ended.output.contains(": app (2 s)\x1b[K"),
        "{:?}",
        ended.output
    );
    assert!(!ended.output.contains("\x1b[2m"), "{:?}", ended.output);
}

#[test]
fn a_locale_that_is_not_utf8_drops_the_spinner() {
    let fixture = landed_worktree_with_slow_fetches("app", "0");
    let pty = Pty::open();
    let mut command = dry_run_on(&fixture, &pty);
    command.env("LC_ALL", "C");

    let ended = pty.spawn(command).finish();

    assert!(ended.status.success(), "{:?}", ended.output);
    assert!(
        ended.output.starts_with("\rFinding repositories in "),
        "{:?}",
        ended.output
    );
    assert!(
        !ended.output.contains(FRAMES.as_slice()),
        "{:?}",
        ended.output
    );
}

#[test]
fn ctrl_c_while_planning_ends_balai_within_a_second_with_the_cursor_shown() {
    let fixture = landed_worktree_with_slow_fetches("app", "60");
    let pty = Pty::open();
    let command = dry_run_on(&fixture, &pty);
    let mut session = pty.spawn(command);
    session.wait_for("Fetching latest changes");
    thread::sleep(Duration::from_millis(300));

    let pressed = Instant::now();
    session.send(CTRL_C);
    let ended = session.finish();
    let took = ended.exited.duration_since(pressed);

    assert!(took < Duration::from_secs(1), "{took:?}");
    assert_eq!(ended.status.signal(), Some(SIGINT), "{:?}", ended.status);
    assert!(ended.screen.cursor_visible, "{:?}", ended.output);
    assert!(!ended.output.contains(HIDE_CURSOR), "{:?}", ended.output);
}

#[test]
fn a_dumb_terminal_gets_no_live_line() {
    let fixture = landed_worktree_with_slow_fetches("app", "0");
    let pty = Pty::open();
    let mut command = dry_run_on(&fixture, &pty);
    command.env("TERM", "dumb");

    let ended = pty.spawn(command).finish();

    assert!(ended.status.success(), "{:?}", ended.output);
    assert!(ended.output.starts_with("Clean"), "{:?}", ended.output);
    assert!(!ended.output.contains("\x1b[K"), "{:?}", ended.output);
}

/// A landed worktree, a mise dry run that fails, and no container runtime running.
fn rows_fixture() -> Fixture {
    let fixture = landed_worktree_with_slow_fetches("app", "0");
    fixture.write_script(
        "mise",
        "echo \"mise ERROR config not trusted\" >&2\nexit 1\n",
    );
    fs::remove_file(fixture.root.join("bin/docker")).expect("no docker");
    fixture.write_script("podman", "exit 125\n");
    fixture
}

/// The rows above the plan, each size written as `<size>`.
fn rows(ended: &Ended) -> String {
    let lines = ended.screen.lines();
    let rows: Vec<String> = lines
        .iter()
        .take_while(|line| !line.starts_with("Clean"))
        .map(|line| match line.split_once(" · ") {
            Some((row, _)) if row.ends_with("Measured sizes") => format!("{row} · <size>"),
            _ => line.clone(),
        })
        .collect();
    format!("{}\n", rows.join("\n"))
}

#[test]
fn a_dry_run_leaves_a_finished_a_skipped_and_a_failed_row_above_the_plan() {
    for (snapshot, locale) in [
        ("progress-rows.txt", "en_US.UTF-8"),
        ("progress-rows.ascii.txt", "C"),
    ] {
        let fixture = rows_fixture();
        let pty = Pty::open();
        let mut command = dry_run_on(&fixture, &pty);
        command.env("LC_ALL", locale);

        let ended = pty.spawn(command).finish();

        assert_eq!(ended.status.code(), Some(1), "{:?}", ended.output);
        assert_snapshot(snapshot, &rows(&ended));
    }
}

#[test]
fn an_unattended_run_on_a_terminal_leaves_no_rows_above_the_plan() {
    for unattended in [
        &["clean", "--unattended", "--dry-run"][..],
        &["clean", "--unattended"],
    ] {
        let fixture = rows_fixture();
        let pty = Pty::open();
        let mut command = fixture.command(unattended);
        command
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .stdin(pty.stdio())
            .stdout(pty.stdio())
            .stderr(pty.stdio());

        let ended = pty.spawn(command).finish();

        let lines = ended.screen.lines();
        let above_the_plan: Vec<&String> = lines
            .iter()
            .take_while(|line| !line.starts_with("Clean"))
            .filter(|line| !line.is_empty())
            .collect();
        assert!(
            above_the_plan.is_empty(),
            "{unattended:?}:\n{}",
            lines.join("\n")
        );
    }
}
