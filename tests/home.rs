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
fn escape_and_ctrl_c_quit_with_0_and_leave_the_home_screen_above_the_prompt() {
    let fixture = Fixture::new();
    for key in [ESCAPE, CTRL_C] {
        let ended = press_on_home(&fixture, &[("NO_COLOR", "1")], &[key]);

        assert_eq!(ended.status.code(), Some(0), "{key:?}: {}", screen(&ended));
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

#[test]
fn arrows_move_the_selection_and_j_and_k_do_not() {
    let fixture = Fixture::new();
    let dry_run = typed(&fixture, &["clean", "--dry-run"]);
    let clean = typed(&fixture, &["clean"]);

    for (keys, run) in [
        (&[DOWN, ENTER][..], &dry_run),
        (&[DOWN, UP, ENTER], &clean),
        (&[DOWN, DOWN, UP, ENTER], &dry_run),
        (&["j", ENTER], &clean),
        (&[DOWN, "k", ENTER], &dry_run),
    ] {
        let ended = press_on_home(&fixture, &[], keys);

        assert_eq!(ended.status.code(), run.status.code(), "{keys:?}");
        assert_eq!(ended.screen.lines(), run.screen.lines(), "{keys:?}");
    }
}

#[test]
fn a_number_starts_its_entry_from_a_screen_erased_from_the_top() {
    let fixture = Fixture::new();

    for (key, args) in [("1", &["clean"][..]), ("2", &["clean", "--dry-run"])] {
        let ended = press_on_home(&fixture, &[], &[key]);
        let run = typed(&fixture, args);

        assert_eq!(ended.status.code(), Some(0), "{key}: {}", screen(&ended));
        assert_eq!(ended.screen.lines(), run.screen.lines(), "{key}");
        assert!(
            ended.screen.lines()[0].starts_with("✓ Found"),
            "{key}: {}",
            screen(&ended)
        );
    }
}

#[test]
fn balai_exits_with_the_code_of_the_run_it_started() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let worktree = fixture.idle_worktree(&repo, "feature");
    let logs = git_dir(&worktree).join("logs");
    fs::set_permissions(&logs, fs::Permissions::from_mode(0o000)).expect("lock logs");

    let ended = press_on_home(&fixture, &[], &["2"]);

    fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).expect("unlock logs");
    assert_eq!(ended.status.code(), Some(1), "{}", screen(&ended));
}

#[test]
fn a_first_run_opens_setup_in_place_of_the_home_screen() {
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

const TOO_SMALL: &str = "Make the window at least 52x12 (now 52x10).  Q Quit";

/// Opens the home screen without colour, shrinks the terminal to 52x10, where the screen wraps
/// to 12 rows, and waits for the line that asks for a bigger window.
fn shrunk_home(fixture: &Fixture, vars: &[(&str, &str)]) -> pty::Session {
    let pty = Pty::open();
    let mut command = home_on(fixture, &pty);
    command.env("NO_COLOR", "1").envs(vars.iter().copied());
    let mut session = pty.spawn(command);
    session.wait_for_frame(QUIT_HINT);
    session.set_size(52, 10);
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
    session.wait_for_frame("Need 40x15 (now 36x24).  Q Quit");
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
        session.set_size(52, 10);
        session.wait_for_frame(TOO_SMALL);
        let drawn = session.output_since(before);
        session.send("q");
        let ended = session.finish();

        assert_eq!(drawn, format!("\x1b[H\x1b[J{TOO_SMALL}"), "{vars:?}");
        assert_eq!(ended.screen.lines(), [TOO_SMALL], "{vars:?}");
    }
}

#[test]
fn on_the_too_small_line_only_q_and_ctrl_c_work_and_quit_with_0() {
    let fixture = Fixture::new();
    for quit in ["q", CTRL_C] {
        let mut session = shrunk_home(&fixture, &[]);
        for key in [ENTER, ESCAPE, "1", "2", DOWN] {
            session.press(key);
        }
        session.send(quit);
        let ended = session.finish();

        assert_eq!(ended.status.code(), Some(0), "{quit:?}: {}", screen(&ended));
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

/// Starts `command` on `pty`, sends `keys` once each is waited for, then leaves setup with
/// Ctrl-C at its first question.
fn leave_setup(pty: Pty, mut command: Command, keys: &[&str]) -> Ended {
    command.env_remove("SSH_AUTH_SOCK");
    let mut session = pty.spawn(command);
    if let Some((last, before)) = keys.split_last() {
        session.wait_for_frame(QUIT_HINT);
        for key in before {
            session.press(key);
        }
        session.send(last);
    }
    session.wait_for_question(FOLDERS_QUESTION);
    session.send(CTRL_C);
    session.finish()
}

#[test]
fn setup_starts_balai_setup_from_a_screen_erased_from_the_top_and_exits_with_its_code() {
    let fixture = Fixture::new();
    let typed = {
        let pty = Pty::open();
        let mut command = fixture.command(&["setup"]);
        command
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .env_remove("LC_ALL")
            .env_remove("LC_CTYPE")
            .env_remove("CLICOLOR")
            .stdin(pty.stdio())
            .stdout(pty.stdio())
            .stderr(pty.stdio());
        leave_setup(pty, command, &[])
    };

    for keys in [&["3"][..], &[DOWN, DOWN, DOWN, ENTER]] {
        let pty = Pty::open();
        let command = home_on(&fixture, &pty);
        let ended = leave_setup(pty, command, keys);

        assert_eq!(
            ended.status.code(),
            Some(130),
            "{keys:?}: {}",
            screen(&ended)
        );
        assert_eq!(ended.screen.lines(), typed.screen.lines(), "{keys:?}");
    }
}
