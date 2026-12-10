//! `balai setup`, driven on a pty with the home folder and config in a temp folder.

mod fixture;
mod pty;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fixture::{Fixture, init_repo};
use pty::{Ended, Pty};

const FOLDERS_QUESTION: &str = "? Which folders should balai look in for repositories?";
const TARGETS_QUESTION: &str = "? Which targets should run unattended?";
const FETCH_QUESTION: &str = "? Fetch before each unattended run?";
const SPACE: &str = " ";
const ENTER: &str = "\r";

fn config_path(fixture: &Fixture) -> PathBuf {
    fixture.root.join("home/.config/balai/config.toml")
}

/// A fixture with no config, so setup makes its first run.
fn first_run() -> Fixture {
    let fixture = Fixture::new();
    fs::remove_file(config_path(&fixture)).expect("remove the config");
    fixture
}

fn setup_on(fixture: &Fixture, pty: &Pty) -> Command {
    let mut command = fixture.command(&["setup"]);
    command
        .env("TERM", "xterm-256color")
        .env_remove("SSH_AUTH_SOCK")
        .stdin(pty.stdio())
        .stdout(pty.stdio())
        .stderr(pty.stdio());
    command
}

fn screen(ended: &Ended) -> String {
    ended.screen.lines().join("\n")
}

#[test]
fn a_first_run_suggests_the_folders_that_hold_repositories_and_writes_only_the_picked_ones() {
    let fixture = first_run();
    let home = fixture.root.join("home");
    init_repo(&home.join("code/app"));
    init_repo(&home.join("code/lib"));
    let pty = Pty::open();
    let command = setup_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(FOLDERS_QUESTION);
    session.press(SPACE);
    session.send(ENTER);
    session.wait_for_question(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_question(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        screen.contains(
            "Setup  first run\n\
             No config yet. Answers go to ~/.config/balai/config.toml.\n\
             Setup removes nothing. Each run asks before it removes."
        ),
        "{screen}"
    );
    assert!(
        ended.output.contains("~/code  2 repos"),
        "{:?}",
        ended.output
    );
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = [\"~/code\"]\n"
    );
    assert!(
        screen.contains(
            "Saved ~/.config/balai/config.toml\n\
             Run balai clean --unattended --dry-run to see what an unattended run would do."
        ),
        "{screen}"
    );
}

const DOWN: &str = "\x1b[B";

#[test]
fn an_existing_config_changes_only_the_keys_whose_answers_differ_and_keeps_its_comments() {
    let fixture = Fixture::new();
    init_repo(&fixture.root.join("home/code/app"));
    fixture.write_config(
        "# My balai config\n\
         scan_folders = [\"~/projects\"] # where I work\n\
         \n\
         # Worktrees\n\
         [targets.worktrees]\n\
         idle_days = 5 # five days\n\
         \n\
         [targets.codex-tmp]\n\
         older_than = \"30d\"\n",
    );
    let pty = Pty::open();
    let command = setup_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_question(TARGETS_QUESTION);
    session.press(DOWN);
    session.press(SPACE);
    session.send(ENTER);
    session.wait_for_question(FETCH_QUESTION);
    session.press("y");
    session.send(ENTER);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert!(!screen(&ended).contains("first run"), "{}", screen(&ended));
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "# My balai config\n\
         scan_folders = [\"~/projects\"] # where I work\n\
         \n\
         # Worktrees\n\
         [targets.worktrees]\n\
         idle_days = 5 # five days\n\
         unattended_fetch = true\n\
         \n\
         [targets.codex-tmp]\n\
         older_than = \"30d\"\n\
         \n\
         [targets.worktrunk-trash]\n\
         unattended = false\n"
    );
}

const ESCAPE: &str = "\x1b";
const CTRL_C: &str = "\x03";

/// Answers the folders and targets questions with Enter, then sends `keys` at the fetch question.
fn leave_at_the_fetch_question(fixture: &Fixture, keys: &str) -> Ended {
    let pty = Pty::open();
    let command = setup_on(fixture, &pty);
    let mut session = pty.spawn(command);
    session.wait_for_question(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_question(TARGETS_QUESTION);
    session.press(SPACE);
    session.send(ENTER);
    session.wait_for_question(FETCH_QUESTION);
    session.send(keys);
    session.finish()
}

#[test]
fn q_or_escape_leaves_with_nothing_saved_and_exit_0() {
    for keys in ["q", ESCAPE] {
        let fixture = first_run();
        init_repo(&fixture.root.join("home/code/app"));

        let ended = leave_at_the_fetch_question(&fixture, keys);

        let screen = screen(&ended);
        assert_eq!(ended.status.code(), Some(0), "{keys:?}: {screen}");
        assert!(screen.ends_with("Nothing saved."), "{keys:?}: {screen}");
        assert!(!config_path(&fixture).exists(), "{keys:?}");
    }
}

#[test]
fn ctrl_c_leaves_with_nothing_saved_and_exit_130() {
    let fixture = Fixture::new();
    let before = fs::read_to_string(config_path(&fixture)).expect("the config");

    let ended = leave_at_the_fetch_question(&fixture, CTRL_C);

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(130), "{screen}");
    assert!(screen.ends_with("Nothing saved."), "{screen}");
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        before
    );
}

const FOLDER_FIELD: &str = "? Folder to look in:";

#[test]
fn a_typed_folder_that_breaks_the_scan_folder_rules_is_asked_again_then_added_checked() {
    let fixture = first_run();
    init_repo(&fixture.root.join("home/code/app"));
    let pty = Pty::open();
    let command = setup_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(FOLDERS_QUESTION);
    session.press(DOWN);
    session.send(ENTER);
    session.wait_for_question(FOLDER_FIELD);
    session.send("projects\r");
    session.wait_for_question_again(FOLDER_FIELD, 2);
    session.send("~/elsewhere\r");
    session.wait_for_question_again(FOLDERS_QUESTION, 2);
    session.send(ENTER);
    session.wait_for_question(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_question(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        ended.output.contains("+   Type another folder..."),
        "{:?}",
        ended.output
    );
    assert!(
        screen.contains("projects isn't a scan folder: start it with / or ~/"),
        "{screen}"
    );
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = [\"~/elsewhere\"]\n"
    );
}

#[test]
fn with_no_folder_to_suggest_setup_asks_for_one_and_escape_leaves_with_nothing_saved() {
    let fixture = first_run();
    let pty = Pty::open();
    let command = setup_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(FOLDER_FIELD);
    session.send(ESCAPE);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(screen.ends_with("Nothing saved."), "{screen}");
    assert!(!config_path(&fixture).exists());
}

#[test]
fn with_no_folder_to_suggest_an_empty_folder_goes_on_with_none() {
    let fixture = first_run();
    let pty = Pty::open();
    let command = setup_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(FOLDER_FIELD);
    session.send(ENTER);
    session.wait_for_question(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_question(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = []\n"
    );
}

/// The screen when setup reaches the fetch question with `ssh_auth_sock` in its environment.
fn fetch_step_with(ssh_auth_sock: &str) -> String {
    let fixture = Fixture::new();
    let pty = Pty::open();
    let mut command = setup_on(&fixture, &pty);
    command.env("SSH_AUTH_SOCK", ssh_auth_sock);
    let mut session = pty.spawn(command);
    session.wait_for_question(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_question(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_question(FETCH_QUESTION);
    session.send("q");
    let ended = session.finish();
    ended.screen.lines().join(" ")
}

#[test]
fn the_fetch_step_explains_what_fetching_changes_and_warns_about_agents_that_ask() {
    let screen = fetch_step_with("/private/tmp/com.apple.launchd.AbC123/Listeners");

    for text in [
        "Unattended runs don't fetch",
        "a worktree that landed since waits for a later run",
        "An SSH agent that asks for approval",
        "may then prompt with nobody at the Mac",
    ] {
        assert!(screen.contains(text), "{text}: {screen}");
    }
    assert!(!screen.contains("SSH_AUTH_SOCK"), "{screen}");
}

#[test]
fn a_shell_agent_other_than_launchds_gets_a_warning_that_points_to_identity_agent() {
    let screen = fetch_step_with("/Users/someone/.1password/agent.sock");

    for text in [
        "Your shell's SSH_AUTH_SOCK isn't launchd's",
        "unattended fetches won't use your shell's SSH agent",
        "IdentityAgent in ~/.ssh/config",
    ] {
        assert!(screen.contains(text), "{text}: {screen}");
    }
}

#[test]
fn setup_without_a_terminal_stops_with_an_error_and_writes_nothing() {
    let fixture = first_run();

    let output = fixture.command(&["setup"]).output().expect("balai runs");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(
        stderr,
        "error: balai setup asks about each setting, so it needs a terminal\n\
         hint: run balai setup in a terminal\n"
    );
    assert!(!config_path(&fixture).exists());
}

#[test]
fn a_config_edited_while_setup_is_open_is_kept_and_setup_saves_nothing() {
    let fixture = Fixture::new();
    fixture.write_config("scan_folders = []\n\n[targets.worktrees]\nidle_days = 7\n");
    let pty = Pty::open();
    let command = setup_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_question(FOLDER_FIELD);
    let edited = "scan_folders = []\n\n[targets.worktrees]\nidle_days = 14\n";
    fixture.write_config(edited);
    session.send(ENTER);
    session.wait_for_question(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_question(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    assert!(
        ended.output.contains(
            "~/.config/balai/config.toml changed while setup was open, so setup saved nothing: \
             run balai setup again"
        ),
        "{:?}",
        ended.output
    );
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        edited
    );
}
