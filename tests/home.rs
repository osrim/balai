//! The home screen that bare `balai` opens on a terminal.

mod fixture;
mod pty;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use fixture::{Fixture, age_worktree, commit, git_dir};
use pty::{Ended, Pty, QUIT_HINT, assert_snapshot};

/// Bare balai on a UTF-8 colour terminal, started by a shell that printed a line first.
fn home_on(fixture: &Fixture, pty: &Pty) -> Command {
    let balai = fixture.command(&[]);
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "printf '%s\\n' '$ balai'; exec \"$0\" \"$@\""])
        .arg(balai.get_program())
        .envs(
            balai
                .get_envs()
                .filter_map(|(key, value)| Some((key, value?))),
        )
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR")
        .env("TERM", "xterm-256color")
        .env("LANG", "en_US.UTF-8")
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE")
        .stdin(pty.stdio())
        .stdout(pty.stdio())
        .stderr(pty.stdio());
    command
}

fn screen(ended: &Ended) -> String {
    let lines = ended.screen.lines().join("\n") + "\n";
    lines.replace(env!("CARGO_PKG_VERSION"), "<version>")
}

#[test]
fn bare_balai_draws_the_home_screen_at_the_top_and_q_leaves_it_above_the_prompt() {
    let fixture = Fixture::new();
    let pty = Pty::open();
    let mut command = home_on(&fixture, &pty);
    command.env("NO_COLOR", "1");
    let mut session = pty.spawn(command);

    session.wait_for_frame(QUIT_HINT);
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_snapshot("home-34.txt", &screen(&ended));
    assert!(ended.screen.cursor_visible);
}

#[test]
fn a_notice_line_between_the_banner_and_the_entries_says_what_an_unattended_run_left() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let review = fixture.worktree(&repo, "work");
    commit(&review, "work.txt");
    age_worktree(&review);
    let unattended = fixture
        .command(&["clean", "--unattended"])
        .output()
        .expect("balai runs");
    assert_eq!(unattended.status.code(), Some(0), "{unattended:?}");
    let launch_agent = fixture
        .root
        .join("home/Library/LaunchAgents/io.github.osrim.balai.plist");
    fs::create_dir_all(launch_agent.parent().expect("LaunchAgents")).expect("LaunchAgents folder");
    fs::write(
        launch_agent,
        "<plist version=\"1.0\">\n<dict>\n<key>StartCalendarInterval</key>\n<array>\n\
         <dict>\n<key>Hour</key>\n<integer>9</integer>\n<key>Minute</key>\n<integer>0</integer>\n\
         </dict>\n</array>\n</dict>\n</plist>\n",
    )
    .expect("the LaunchAgent");

    let ended = press_on_home(&fixture, &[("NO_COLOR", "1")], &["q"]);

    assert_snapshot("home-69-notice.txt", &screen(&ended));
}

const ESCAPE: &str = "\x1b";
const CTRL_C: &str = "\x03";
const DOWN: &str = "\x1b[B";
const UP: &str = "\x1b[A";
const ENTER: &str = "\r";
const SHIFT_DOWN: &str = "\x1b[1;2B";

/// Opens the home screen with `vars` set, types each of `keys` once balai waits for it, and
/// returns how it ended.
fn press_on_home(fixture: &Fixture, vars: &[(&str, &str)], keys: &[&str]) -> Ended {
    let pty = Pty::open();
    let mut command = home_on(fixture, &pty);
    command.envs(vars.iter().copied());
    let mut session = pty.spawn(command);
    session.wait_for_frame(QUIT_HINT);
    let (last, before) = keys.split_last().expect("a key");
    for key in before {
        session.press(key);
    }
    session.send(last);
    session.finish()
}

/// `balai` with `args` typed directly on a UTF-8 colour terminal.
fn typed(fixture: &Fixture, args: &[&str]) -> Ended {
    let pty = Pty::open();
    let mut command = fixture.command(args);
    command
        .env("TERM", "xterm-256color")
        .env("LANG", "en_US.UTF-8")
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE")
        .env_remove("CLICOLOR")
        .stdin(pty.stdio())
        .stdout(pty.stdio())
        .stderr(pty.stdio());
    pty.spawn(command).finish()
}

#[test]
fn escape_quits_with_0_and_ctrl_c_with_130_and_both_leave_the_home_screen_above_the_prompt() {
    let fixture = Fixture::new();
    for (key, code) in [(ESCAPE, 0), (CTRL_C, 130)] {
        let ended = press_on_home(&fixture, &[("NO_COLOR", "1")], &[key]);

        assert_eq!(
            ended.status.code(),
            Some(code),
            "{key:?}: {}",
            screen(&ended)
        );
        assert_snapshot("home-34.txt", &screen(&ended));
    }
}

#[test]
fn ascii_glyphs_replace_the_marker_and_the_arrows() {
    let ended = press_on_home(&Fixture::new(), &[("NO_COLOR", "1"), ("LANG", "C")], &["q"]);

    assert_snapshot("home-34.ascii.txt", &screen(&ended));
}

#[test]
fn without_colour_the_marker_alone_marks_the_selection() {
    for lang in ["en_US.UTF-8", "C"] {
        let ended = press_on_home(
            &Fixture::new(),
            &[("NO_COLOR", "1"), ("LANG", lang)],
            &["q"],
        );

        assert!(!ended.output.contains("\x1b[3"), "{:?}", ended.output);
        assert!(!ended.output.contains("\x1b[9"), "{:?}", ended.output);
    }
}

#[test]
fn the_logo_is_green_the_selected_entry_cyan_and_the_hint_grey() {
    for (lang, snapshot) in [("en_US.UTF-8", "home-34.ansi"), ("C", "home-34.ascii.ansi")] {
        let ended = press_on_home(&Fixture::new(), &[("LANG", lang)], &["q"]);
        let output = ended.output.replace(env!("CARGO_PKG_VERSION"), "<version>");

        assert_snapshot(snapshot, &output);
    }
}

const HOME_HINT: &str = "1-2  |  Q Quit";
const WAIT_HINT: &str = "Enter Home  |  V Details  |  Q Quit";

/// Opens the home screen without colour, types each of `keys` once balai waits for it, and
/// waits for the line a Clean started from home ends on.
fn clean_from_home(fixture: &Fixture, keys: &[&str]) -> pty::Session {
    clean_from_home_with(fixture, &[], keys)
}

/// Like `clean_from_home`, with `vars` set on top.
fn clean_from_home_with(fixture: &Fixture, vars: &[(&str, &str)], keys: &[&str]) -> pty::Session {
    let pty = Pty::open();
    let mut command = home_on(fixture, &pty);
    command.env("NO_COLOR", "1").envs(vars.iter().copied());
    let mut session = pty.spawn(command);
    session.wait_for_frame(QUIT_HINT);
    let (last, before) = keys.split_last().expect("a key");
    for key in before {
        session.press(key);
    }
    session.send(last);
    session.wait_for_frame(WAIT_HINT);
    session
}

#[test]
fn arrows_move_the_selection_and_j_and_k_do_not() {
    let fixture = Fixture::new();

    for keys in [
        &[DOWN, UP, ENTER][..],
        &["j", ENTER],
        &[DOWN, DOWN, UP, UP, ENTER],
        &[DOWN, DOWN, ENTER],
    ] {
        let mut session = clean_from_home(&fixture, keys);
        session.send("q");
        let ended = session.finish();

        assert_eq!(ended.status.code(), Some(0), "{keys:?}: {}", screen(&ended));
    }
}

#[test]
fn clean_started_from_home_runs_as_typed_from_the_top_then_waits_on_enter_home() {
    let fixture = Fixture::new();
    let typed = typed(&fixture, &["clean"]);

    for keys in [&["1"][..], &[ENTER]] {
        let mut session = clean_from_home(&fixture, keys);
        let waiting = session.screen().lines();
        session.send("q");
        let ended = session.finish();

        assert_eq!(ended.status.code(), typed.status.code(), "{keys:?}");
        let ran = &waiting[..waiting.len() - 2];
        assert_eq!(ran, typed.screen.lines(), "{keys:?}");
        assert_eq!(waiting[waiting.len() - 2..], ["", WAIT_HINT], "{keys:?}");
    }
}

#[test]
fn enter_on_the_wait_shows_home_with_the_new_run_status() {
    let fixture = Fixture::new();
    let mut session = clean_from_home(&fixture, &["1"]);
    let waiting = session.screen().lines();

    session.press_until(ENTER, HOME_HINT);
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    let lines = ended.screen.lines();
    assert_eq!(lines[..waiting.len()], waiting, "{}", screen(&ended));
    assert_snapshot(
        "home-34-after-clean.txt",
        &(lines[waiting.len() + 1..].join("\n") + "\n")
            .replace(env!("CARGO_PKG_VERSION"), "<version>"),
    );
}

#[test]
fn q_on_the_wait_exits_with_the_code_of_the_clean() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    let logs = git_dir(&worktree).join("logs");
    fs::set_permissions(&logs, fs::Permissions::from_mode(0o000)).expect("lock logs");

    let mut session = clean_from_home(&fixture, &["1"]);
    session.send("q");
    let ended = session.finish();

    fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).expect("unlock logs");
    assert_eq!(ended.status.code(), Some(1), "{}", screen(&ended));
}

/// A fixture with a merged worktree, whose branch the full summary names.
fn with_a_merged_worktree() -> Fixture {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    fixture.idle_worktree(&repo, "merged");
    fixture
}

/// `screen` from the removal's row on, with the size the run freed, which depends on the
/// fixture's path, as `<size>`.
fn summary_on_screen(screen: &str) -> String {
    let lines: Vec<&str> = screen
        .lines()
        .skip_while(|line| !line.contains("Removed 1 merged worktree · "))
        .collect();
    let size = lines
        .iter()
        .find_map(|line| line.strip_prefix("Freed  "))
        .unwrap_or_else(|| panic!("{screen}"));
    (lines.join("\n") + "\n").replace(size, "<size>")
}

#[test]
fn v_on_the_wait_prints_the_full_summary_once_below_the_short_one() {
    for (lang, before, after) in [
        (
            "en_US.UTF-8",
            "summary-home-before-v.txt",
            "summary-home-after-v.txt",
        ),
        (
            "C",
            "summary-home-before-v.ascii.txt",
            "summary-home-after-v.ascii.txt",
        ),
    ] {
        let fixture = with_a_merged_worktree();
        let mut session = clean_from_home_with(&fixture, &[("LANG", lang)], &["1", "y"]);
        assert_snapshot(
            before,
            &summary_on_screen(&(session.screen().lines().join("\n") + "\n")),
        );

        session.press_until("v", WAIT_HINT);
        session.send("v");
        session.send("q");
        let ended = session.finish();

        assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
        assert_snapshot(after, &summary_on_screen(&screen(&ended)));
    }
}

#[test]
fn enter_after_v_shows_home() {
    let mut session = clean_from_home(&with_a_merged_worktree(), &["1", "y"]);

    session.press_until("v", WAIT_HINT);
    session.press_until(ENTER, HOME_HINT);
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
}

#[test]
fn ctrl_c_on_the_wait_exits_with_130() {
    let mut session = clean_from_home(&Fixture::new(), &["1"]);
    session.send(CTRL_C);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(130), "{}", screen(&ended));
}

/// A fixture with a worktree that needs your decision, so Clean opens the plan view.
fn with_a_review() -> (Fixture, std::path::PathBuf) {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let review = fixture.worktree(&repo, "work");
    commit(&review, "work.txt");
    age_worktree(&review);
    (fixture, review)
}

#[test]
fn q_in_the_plan_view_started_from_home_returns_home_with_nothing_removed() {
    let (fixture, review) = with_a_review();
    let pty = Pty::open();
    let mut command = home_on(&fixture, &pty);
    command.env("NO_COLOR", "1");
    let mut session = pty.spawn(command);
    session.wait_for_frame(HOME_HINT);
    session.press("1");

    session.press_until("q", HOME_HINT);
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert!(review.exists());
    assert_snapshot("home-34.txt", &screen(&ended));
}

#[test]
fn ctrl_c_in_the_plan_view_started_from_home_exits_with_130() {
    let (fixture, review) = with_a_review();
    let pty = Pty::open();
    let mut command = home_on(&fixture, &pty);
    command.env("NO_COLOR", "1");
    let mut session = pty.spawn(command);
    session.wait_for_frame(HOME_HINT);
    session.press("1");

    session.send(CTRL_C);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(130), "{}", screen(&ended));
    assert!(review.exists());
}

#[test]
fn a_first_run_opens_settings_in_place_of_the_home_screen() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.config_path()).expect("remove the config");
    let pty = Pty::open();
    let command = home_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_question("Folder");
    session.send(ESCAPE);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert!(
        screen(&ended).contains("Nothing saved."),
        "{}",
        screen(&ended)
    );
    assert!(!ended.output.contains(QUIT_HINT), "{:?}", ended.output);
}

#[test]
fn a_config_balai_cannot_parse_stops_bare_balai_before_the_home_screen() {
    let fixture = Fixture::new();
    fixture.write_config("scan_folders = [");
    let pty = Pty::open();
    let command = home_on(&fixture, &pty);
    let ended = pty.spawn(command).finish();

    assert_eq!(ended.status.code(), Some(1), "{}", screen(&ended));
    assert!(
        screen(&ended).contains("error: the config at ~/.config/balai/config.toml has a mistake"),
        "{}",
        screen(&ended)
    );
    assert!(!ended.output.contains(QUIT_HINT), "{:?}", ended.output);
}

#[test]
fn a_modified_arrow_keeps_the_home_screen_open() {
    let fixture = Fixture::new();
    let pty = Pty::open();
    let mut command = home_on(&fixture, &pty);
    command.env("NO_COLOR", "1");
    let mut session = pty.spawn(command);

    session.wait_for_frame(QUIT_HINT);
    session.press(SHIFT_DOWN);
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_snapshot("home-34.txt", &screen(&ended));
}

#[test]
fn a_resize_keeps_the_home_screen_open() {
    let fixture = Fixture::new();
    let pty = Pty::open();
    let mut command = home_on(&fixture, &pty);
    command.env("NO_COLOR", "1");
    let mut session = pty.spawn(command);

    session.wait_for_frame(QUIT_HINT);
    session.set_columns(100);
    session.wait_for_frame(QUIT_HINT);
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_snapshot("home-34.txt", &screen(&ended));
}

#[test]
fn clean_typed_directly_starts_at_the_cursor_and_clears_nothing() {
    let fixture = Fixture::new();
    let pty = Pty::open();
    let mut command = home_on(&fixture, &pty);
    command.arg("clean");
    let ended = pty.spawn(command).finish();

    assert_eq!(ended.screen.lines()[0], "$ balai", "{}", screen(&ended));
    assert!(!ended.output.contains("\x1b[H"), "{:?}", ended.output);
}

const TOO_SMALL: &str = "Make the window at least 52x9 (now 52x8).  Q Quit";

/// Opens the home screen without colour, shrinks the terminal to 52x8, one row short of
/// the screen, and waits for the line that asks for a bigger window.
fn shrunk_home(fixture: &Fixture, vars: &[(&str, &str)]) -> pty::Session {
    let pty = Pty::open();
    let mut command = home_on(fixture, &pty);
    command.env("NO_COLOR", "1").envs(vars.iter().copied());
    let mut session = pty.spawn(command);
    session.wait_for_frame(QUIT_HINT);
    session.set_size(52, 8);
    session.wait_for_frame(TOO_SMALL);
    session
}

#[test]
fn at_40_columns_the_home_screen_wraps_the_tagline_status_and_descriptions_to_the_width() {
    let fixture = Fixture::new();
    let pty = Pty::open();
    let mut command = home_on(&fixture, &pty);
    command.env("NO_COLOR", "1");
    let mut session = pty.spawn(command);

    session.wait_for_frame(QUIT_HINT);
    session.set_columns(40);
    session.wait_for_frame(QUIT_HINT);
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_snapshot("home-34-40-columns.txt", &screen(&ended));
}

#[test]
fn narrower_than_40_columns_the_short_line_names_the_rows_the_screen_needs_at_40() {
    let fixture = Fixture::new();
    let pty = Pty::open();
    let mut command = home_on(&fixture, &pty);
    command.env("NO_COLOR", "1");
    let mut session = pty.spawn(command);
    session.wait_for_frame(QUIT_HINT);

    session.set_columns(36);
    session.wait_for_frame("Need 40x11 (now 36x24).  Q Quit");
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
}

#[test]
fn too_short_for_the_screen_one_line_asks_for_a_bigger_window_and_growing_brings_it_back() {
    let fixture = Fixture::new();
    let mut session = shrunk_home(&fixture, &[]);

    session.set_size(80, 24);
    session.wait_for_frame(QUIT_HINT);
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_snapshot("home-34.txt", &screen(&ended));
}

#[test]
fn the_too_small_line_is_ascii_without_colour_at_the_top_left() {
    for vars in [&[][..], &[("LANG", "C")]] {
        let fixture = Fixture::new();
        let pty = Pty::open();
        let mut command = home_on(&fixture, &pty);
        command.envs(vars.iter().copied());
        let mut session = pty.spawn(command);
        session.wait_for_frame(QUIT_HINT);
        let before = session.written();
        session.set_size(52, 8);
        session.wait_for_frame(TOO_SMALL);
        let drawn = session.output_since(before);
        session.send("q");
        let ended = session.finish();

        assert_eq!(drawn, format!("\x1b[H\x1b[J{TOO_SMALL}"), "{vars:?}");
        assert_eq!(ended.screen.lines(), [TOO_SMALL], "{vars:?}");
    }
}

#[test]
fn on_the_too_small_line_only_q_and_ctrl_c_work_and_quit_with_0_and_130() {
    let fixture = Fixture::new();
    for (quit, code) in [("q", 0), (CTRL_C, 130)] {
        let mut session = shrunk_home(&fixture, &[]);
        for key in [ENTER, ESCAPE, "1", "2", DOWN] {
            session.press(key);
        }
        session.send(quit);
        let ended = session.finish();

        assert_eq!(
            ended.status.code(),
            Some(code),
            "{quit:?}: {}",
            screen(&ended)
        );
        assert_eq!(ended.screen.lines(), [TOO_SMALL], "{quit:?}");
    }
}

#[test]
fn ctrl_z_and_ctrl_backslash_do_nothing_on_the_home_screen() {
    let ended = press_on_home(
        &Fixture::new(),
        &[("NO_COLOR", "1")],
        &["\x1a", "\x1c", "q"],
    );

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_snapshot("home-34.txt", &screen(&ended));
}

#[test]
fn sigterm_and_sighup_restore_the_terminal_and_end_balai_by_the_signal_printing_nothing() {
    use rustix::process::Signal;
    use rustix::termios::LocalModes;
    use std::os::unix::process::ExitStatusExt;

    let fixture = Fixture::new();
    for signal in [Signal::TERM, Signal::HUP] {
        let pty = Pty::open();
        let saved = pty.modes();
        let mut command = home_on(&fixture, &pty);
        command.env("NO_COLOR", "1");
        let session = pty.spawn(command);
        session.wait_for_frame(QUIT_HINT);
        let drawn = session.written();
        session.signal(signal);
        let ended = session.finish();

        assert_eq!(
            ended.status.signal(),
            Some(signal.as_raw()),
            "{signal:?}: {}",
            screen(&ended)
        );
        assert!(ended.screen.cursor_visible, "{signal:?}");
        assert_eq!(ended.modes.local_modes, saved.local_modes, "{signal:?}");
        assert!(
            ended
                .modes
                .local_modes
                .contains(LocalModes::ICANON | LocalModes::ISIG)
        );
        assert_eq!(ended.output[drawn..], *"\x1b[?25h", "{signal:?}");
        assert_snapshot("home-34.txt", &screen(&ended));
    }
}

#[test]
fn every_line_fits_80_columns_with_ascii_glyphs_and_no_colour() {
    let ended = press_on_home(&Fixture::new(), &[("NO_COLOR", "1"), ("LANG", "C")], &["q"]);

    for line in ended.screen.lines() {
        assert!(line.is_ascii() && line.chars().count() <= 80, "{line:?}");
    }
}

const FOLDERS_QUESTION: &str = "? Where are your repositories?";
const SCHEDULE_QUESTION: &str = "? Clean automatically?";
const DELETE_QUESTION: &str = "? Ask again before deleting a worktree?";
const IDLE_QUESTION: &str = "? Leave worktrees alone for how long after their last change?";

/// Opens the home screen without colour with `SSH_AUTH_SOCK` unset, and types each of `keys`
/// until Settings asks its first question.
fn settings_from_home(fixture: &Fixture, keys: &[&str]) -> pty::Session {
    let pty = Pty::open();
    let mut command = home_on(fixture, &pty);
    command.env("NO_COLOR", "1").env_remove("SSH_AUTH_SOCK");
    let mut session = pty.spawn(command);
    session.wait_for_frame(HOME_HINT);
    let (last, before) = keys.split_last().expect("a key");
    for key in before {
        session.press(key);
    }
    session.send(last);
    session.wait_for_question(FOLDERS_QUESTION);
    session
}

#[test]
fn settings_started_from_home_returns_home_after_saving() {
    let fixture = Fixture::new();
    let mut session = settings_from_home(&fixture, &["2"]);

    session.send(ENTER);
    session.wait_for_question(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_question(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_question(SCHEDULE_QUESTION);
    session.press_until(ENTER, HOME_HINT);
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_snapshot("home-34.txt", &screen(&ended));
}

#[test]
fn up_on_the_first_entry_selects_the_last() {
    let fixture = Fixture::new();
    let mut session = settings_from_home(&fixture, &[UP, ENTER]);

    session.press_until("q", HOME_HINT);
    session.send("q");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
}

#[test]
fn settings_started_from_home_returns_home_when_left_with_q_or_escape() {
    let fixture = Fixture::new();
    for leave in ["q", ESCAPE] {
        let mut session = settings_from_home(&fixture, &[DOWN, ENTER]);

        session.press_until(leave, HOME_HINT);
        session.send("q");
        let ended = session.finish();

        assert_eq!(
            ended.status.code(),
            Some(0),
            "{leave:?}: {}",
            screen(&ended)
        );
        assert_snapshot("home-34.txt", &screen(&ended));
    }
}

#[test]
fn ctrl_c_in_settings_started_from_home_exits_with_130_as_typed() {
    let fixture = Fixture::new();
    let typed = {
        let pty = Pty::open();
        let mut command = fixture.command(&["settings"]);
        command
            .env("NO_COLOR", "1")
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .env_remove("LC_ALL")
            .env_remove("LC_CTYPE")
            .env_remove("CLICOLOR")
            .env_remove("SSH_AUTH_SOCK")
            .stdin(pty.stdio())
            .stdout(pty.stdio())
            .stderr(pty.stdio());
        let mut session = pty.spawn(command);
        session.wait_for_question(FOLDERS_QUESTION);
        session.send(CTRL_C);
        session.finish()
    };

    for keys in [&["2"][..], &[DOWN, ENTER]] {
        let mut session = settings_from_home(&fixture, keys);
        session.send(CTRL_C);
        let ended = session.finish();

        assert_eq!(
            ended.status.code(),
            Some(130),
            "{keys:?}: {}",
            screen(&ended)
        );
        assert_eq!(ended.screen.lines(), typed.screen.lines(), "{keys:?}");
    }
}

/// The home screen after a run whose record says it freed `freed`, a lower bound.
fn home_after_freeing_at_least(bytes: i64) -> String {
    let fixture = Fixture::new();
    let run = fixture
        .command(&["clean", "--unattended"])
        .output()
        .expect("balai runs");
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    let mut record = fixture.read_run_record();
    let mut freed = toml::Table::new();
    freed.insert("bytes".to_owned(), bytes.into());
    freed.insert("is_lower_bound".to_owned(), true.into());
    record.insert("freed".to_owned(), freed.into());
    fs::write(fixture.run_record(), record.to_string()).expect("the run record");

    screen(&press_on_home(&fixture, &[("NO_COLOR", "1")], &["q"]))
}

#[test]
fn last_clean_shows_what_a_run_freed_without_at_least() {
    assert_snapshot(
        "home-34-freed-lower-bound.txt",
        &home_after_freeing_at_least(44_900_000),
    );
}

#[test]
fn last_clean_shows_only_when_a_run_that_measured_nothing_of_what_it_freed_happened() {
    assert_snapshot("home-34-freed-unknown.txt", &home_after_freeing_at_least(0));
}
