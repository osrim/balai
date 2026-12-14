//! The weekly check in `balai clean`, driven on a pty with the home folder and config in a temp
//! folder.

mod fixture;
mod pty;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fixture::{Fixture, days_ago, git, idle_worktree_at, init_repo, init_repo_on, run, today};
use pty::{Ended, Pty, QUIT_HINT, Session, assert_snapshot};

const ADD_CONDUCTOR: &str = "? Add ~/conductor/workspaces?";
const ADD_CODE: &str = "? Add ~/code?";
const ENTER: &str = "\r";
const ESCAPE: &str = "\x1b";
const CTRL_C: &str = "\x03";
const HEADING: &str = "Weekly check";

fn clean_on(fixture: &Fixture, pty: &Pty, args: &[&str]) -> Command {
    let mut command = fixture.command(&[&["clean"], args].concat());
    command
        .env("TERM", "xterm-256color")
        .stdin(pty.stdio())
        .stdout(pty.stdio())
        .stderr(pty.stdio());
    command
}

/// A merged idle worktree at `~/conductor/workspaces/app/feature`, whose repository's main
/// checkout is outside every scan folder and the home folder.
fn conductor_worktree(fixture: &Fixture) -> PathBuf {
    let upstream = fixture.root.join("upstream/app");
    init_repo_on(&upstream, "main");
    let main = fixture.root.join("elsewhere/app");
    fs::create_dir_all(main.parent().expect("a parent")).expect("elsewhere");
    run(git(&fixture.root, &["clone", "-q"])
        .arg(&upstream)
        .arg(&main));
    let feature = fixture.root.join("home/conductor/workspaces/app/feature");
    idle_worktree_at(&main, &feature, "feature")
}

fn screen(ended: &Ended) -> String {
    ended.screen.lines().join("\n")
}

fn frame(session: &Session) -> String {
    session.screen().lines().join("\n")
}

fn config(fixture: &Fixture) -> String {
    fs::read_to_string(fixture.config_path()).expect("the config")
}

fn weekly_check(fixture: &Fixture) -> Option<String> {
    fs::read_to_string(fixture.weekly_check()).ok()
}

/// The fixture's config with `added` appended to its scan folders.
fn config_with(fixture: &Fixture, added: &str) -> String {
    format!(
        "scan_folders = [{:?}, {added}]\n\n[targets.worktrees]\nidle_days = 3\n",
        fixture.projects()
    )
}

#[test]
fn a_due_check_asks_about_a_tools_folder_and_a_yes_saves_it_and_plans_it_in_this_run() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.weekly_check()).expect("no weekly check yet");
    conductor_worktree(&fixture);
    let pty = Pty::with_size(120, 30);
    let command = clean_on(&fixture, &pty, &[]);
    let mut session = pty.spawn(command);

    session.wait_for_question(ADD_CONDUCTOR);
    assert!(
        frame(&session).contains(&format!("{ADD_CONDUCTOR}\n  Conductor · misses app\n")),
        "{}",
        frame(&session)
    );
    session.send("y");
    session.send(ENTER);
    session.wait_for_frame(QUIT_HINT);
    session.press("v");
    assert!(frame(&session).contains("feature"), "{}", frame(&session));
    session.send("q");
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        screen.contains(
            "Weekly check  1 new folder\n\
             \x20 ~/conductor/workspaces  new  Conductor  1 repo\n\
             \n\
             ? Add ~/conductor/workspaces? Yes\n\
             \n\
             Saved 1 answer to ~/.config/balai/config.toml\n"
        ),
        "{screen}"
    );
    assert_eq!(
        config(&fixture),
        config_with(
            &fixture,
            r#"{ path = "~/conductor/workspaces", depth = 2 }"#
        )
    );
    assert_eq!(
        weekly_check(&fixture),
        Some(format!("last_check = {}\n", today()))
    );
}

/// A run whose check is due finds `~/conductor/workspaces` from Conductor, and `~/code` with two
/// repositories from the scan of the home folder.
fn two_folders() -> Fixture {
    let fixture = Fixture::new();
    fs::remove_file(fixture.weekly_check()).expect("no weekly check yet");
    conductor_worktree(&fixture);
    init_repo(&fixture.root.join("home/code/app"));
    init_repo(&fixture.root.join("home/code/lib"));
    fixture
}

#[test]
fn the_check_is_due_7_days_after_the_last_one_or_when_its_date_is_missing_or_unreadable() {
    let cases: [(&str, Option<String>); 4] = [
        (
            "7 days ago",
            Some(format!("last_check = {}\n", days_ago(7))),
        ),
        ("missing", None),
        ("not a date", Some("last_check = \"soon\"\n".to_owned())),
        ("not TOML", Some("last_check = \n".to_owned())),
    ];
    for (case, date) in cases {
        let fixture = Fixture::new();
        match &date {
            Some(text) => fixture.write_weekly_check(text),
            None => fs::remove_file(fixture.weekly_check()).expect("no weekly check yet"),
        }
        conductor_worktree(&fixture);
        let pty = Pty::with_size(120, 30);
        let command = clean_on(&fixture, &pty, &[]);
        let mut session = pty.spawn(command);

        session.wait_for_question(ADD_CONDUCTOR);
        session.send(ESCAPE);
        let ended = session.finish();

        let screen = screen(&ended);
        assert_eq!(ended.status.code(), Some(0), "{case}: {screen}");
        assert!(
            screen.contains(&format!("{ADD_CONDUCTOR} No\n")),
            "{case}: {screen}"
        );
        assert!(!screen.contains("Saved"), "{case}: {screen}");
        assert_eq!(
            config(&fixture),
            config_with_nothing_added(&fixture),
            "{case}"
        );
        assert_eq!(
            weekly_check(&fixture),
            Some(format!("last_check = {}\n", today())),
            "{case}"
        );
    }
}

fn config_with_nothing_added(fixture: &Fixture) -> String {
    format!(
        "scan_folders = [{:?}]\n\n[targets.worktrees]\nidle_days = 3\n",
        fixture.projects()
    )
}

#[test]
fn the_check_isnt_due_6_days_after_the_last_one() {
    let fixture = Fixture::new();
    let date = format!("last_check = {}\n", days_ago(6));
    fixture.write_weekly_check(&date);
    conductor_worktree(&fixture);
    let pty = Pty::with_size(120, 30);
    let command = clean_on(&fixture, &pty, &[]);

    let (status, output) = pty.run(command);

    assert_eq!(status.code(), Some(0), "{output}");
    assert!(!output.contains(HEADING), "{output}");
    assert_eq!(weekly_check(&fixture), Some(date));
}

#[test]
fn a_dry_run_a_repo_run_and_an_unattended_run_never_check() {
    for args in [&["--dry-run"][..], &["--repo", "app"], &["--unattended"]] {
        let fixture = Fixture::new();
        fs::remove_file(fixture.weekly_check()).expect("no weekly check yet");
        conductor_worktree(&fixture);
        let pty = Pty::with_size(120, 30);
        let command = clean_on(&fixture, &pty, args);

        let (_, output) = pty.run(command);

        assert!(!output.contains(HEADING), "{args:?}: {output}");
        assert_eq!(weekly_check(&fixture), None, "{args:?}");
        assert_eq!(config(&fixture), config_with_nothing_added(&fixture));
    }
}

#[test]
fn a_due_check_with_nothing_to_suggest_asks_nothing_plans_and_writes_the_date() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.weekly_check()).expect("no weekly check yet");
    let pty = Pty::with_size(120, 30);
    let command = clean_on(&fixture, &pty, &[]);

    let (status, output) = pty.run(command);

    assert_eq!(status.code(), Some(0), "{output}");
    assert!(!output.contains(HEADING), "{output}");
    assert!(output.contains("Clean"), "{output}");
    assert_eq!(
        weekly_check(&fixture),
        Some(format!("last_check = {}\n", today()))
    );
}

/// The screen at the first question, for a config whose `~/conductor/workspaces` is too shallow.
fn first_question(env: &[(&str, &str)]) -> String {
    let fixture = two_folders();
    fixture.write_config(&format!(
        "scan_folders = [{:?}, \"~/conductor/workspaces\"]\n",
        fixture.projects()
    ));
    let pty = Pty::with_size(80, 24);
    let mut command = clean_on(&fixture, &pty, &[]);
    command
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE")
        .env("LANG", "en_US.UTF-8")
        .envs(env.iter().copied());
    let mut session = pty.spawn(command);
    session.wait_for_question("? Set depth 2 for ~/conductor/workspaces?");
    let frame = frame(&session);
    session.send(CTRL_C);
    session.finish();
    format!("{}\n", frame.trim_end())
}

#[test]
fn the_table_and_the_first_question_render_as_their_snapshots() {
    assert_snapshot("weekly-check-01-question.txt", &first_question(&[]));
    assert_snapshot(
        "weekly-check-01-question.ascii.txt",
        &first_question(&[("LANG", "C")]),
    );
}

#[test]
fn a_folder_the_yes_before_it_covers_stays_in_the_table_and_isnt_asked() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.weekly_check()).expect("no weekly check yet");
    let home = fixture.root.join("home");
    fs::create_dir_all(home.join(".t3/userdata")).expect("T3 Code's settings folder");
    fs::write(
        home.join(".t3/userdata/settings.json"),
        r#"{ "worktreesDirectory": "~/wt" }"#,
    )
    .expect("T3 Code's settings");
    init_repo(&home.join("wt/app/main"));
    let pty = Pty::with_size(120, 30);
    let command = clean_on(&fixture, &pty, &[]);
    let mut session = pty.spawn(command);

    session.wait_for_question("? Add ~/wt?");
    session.send("y");
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        screen.contains(
            "Weekly check  2 new folders\n\
             \x20 ~/wt      new  T3 Code               1 repo\n\
             \x20 ~/wt/app  new  found in home folder  1 repo\n\
             \n\
             ? Add ~/wt? Yes\n\
             \n\
             Saved 1 answer to ~/.config/balai/config.toml\n"
        ),
        "{screen}"
    );
    assert!(!screen.contains("? Add ~/wt/app?"), "{screen}");
    assert_eq!(
        config(&fixture),
        config_with(&fixture, r#"{ path = "~/wt", depth = 2 }"#)
    );
}

#[test]
fn never_ask_again_skips_the_folders_inside_it_after_a_later_yes() {
    let fixture = two_folders();
    let home = fixture.root.join("home");
    fs::create_dir_all(home.join(".t3/userdata")).expect("T3 Code's settings folder");
    fs::write(
        home.join(".t3/userdata/settings.json"),
        r#"{ "worktreesDirectory": "~/wt" }"#,
    )
    .expect("T3 Code's settings");
    init_repo(&home.join("wt/app/main"));
    let pty = Pty::with_size(120, 30);
    let command = clean_on(&fixture, &pty, &[]);
    let mut session = pty.spawn(command);

    session.wait_for_question("? Add ~/wt?");
    session.send("x");
    session.send(ENTER);
    session.wait_for_question(ADD_CONDUCTOR);
    session.send("y");
    session.send(ENTER);
    session.wait_for_question(ADD_CODE);
    session.send(ESCAPE);
    session.wait_for_frame(QUIT_HINT);
    session.send("q");
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(screen.contains("  ~/wt/app "), "{screen}");
    assert!(!screen.contains("? Add ~/wt/app?"), "{screen}");
}

#[test]
fn ctrl_c_at_a_question_stops_with_130_keeps_the_saved_answers_and_writes_no_date() {
    let fixture = two_folders();
    let pty = Pty::with_size(120, 30);
    let command = clean_on(&fixture, &pty, &[]);
    let mut session = pty.spawn(command);

    session.wait_for_question(ADD_CONDUCTOR);
    session.send("y");
    session.send(ENTER);
    session.wait_for_question(ADD_CODE);
    session.send(CTRL_C);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(130), "{screen}");
    assert!(
        screen.contains(&format!(
            "{ADD_CONDUCTOR} Yes\n{ADD_CODE} stopped\n\nSaved 1 answer to ~/.config/balai/config.toml"
        )),
        "{screen}"
    );
    assert!(!screen.contains("Clean"), "{screen}");
    assert_eq!(
        config(&fixture),
        config_with(
            &fixture,
            r#"{ path = "~/conductor/workspaces", depth = 2 }"#
        )
    );
    assert_eq!(weekly_check(&fixture), None);
}

#[test]
fn never_ask_again_appends_the_folder_to_never_suggest_and_the_next_due_check_doesnt_ask() {
    let fixture = two_folders();
    let written = format!(
        "# where my repositories are\nscan_folders = [{:?}]\nnever_suggest = [\"~/Desktop\"] # clutter\n\n[targets.worktrees]\nidle_days = 3\n",
        fixture.projects()
    );
    fixture.write_config(&written);
    let pty = Pty::with_size(120, 30);
    let command = clean_on(&fixture, &pty, &[]);
    let mut session = pty.spawn(command);

    session.wait_for_question(ADD_CONDUCTOR);
    session.send("x");
    session.send(ENTER);
    session.wait_for_question(ADD_CODE);
    session.send(ESCAPE);
    let ended = session.finish();

    let first = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{first}");
    assert!(
        first.contains(&format!(
            "{ADD_CONDUCTOR} Never ask again\n{ADD_CODE} No\n\nSaved 1 answer to ~/.config/balai/config.toml\n"
        )),
        "{first}"
    );
    assert_eq!(
        config(&fixture),
        written.replace(
            r#"["~/Desktop"]"#,
            r#"["~/Desktop", "~/conductor/workspaces"]"#
        )
    );

    fixture.write_weekly_check(&format!("last_check = {}\n", days_ago(7)));
    let pty = Pty::with_size(120, 30);
    let command = clean_on(&fixture, &pty, &[]);
    let mut session = pty.spawn(command);
    session.wait_for_question(ADD_CODE);
    session.send(ESCAPE);
    let again = session.finish();

    let again = screen(&again);
    assert!(again.contains("Weekly check  1 new folder\n"), "{again}");
    assert!(!again.contains(ADD_CONDUCTOR), "{again}");
}

#[test]
fn discovery_tools_false_skips_the_tools_configs_and_home_false_skips_the_home_scan() {
    let cases = [
        ("tools = false", ADD_CODE, ADD_CONDUCTOR),
        ("home = false", ADD_CONDUCTOR, ADD_CODE),
    ];
    for (switch, asked, not_asked) in cases {
        let fixture = two_folders();
        fixture.write_config(&format!(
            "scan_folders = [{:?}]\n\n[discovery]\n{switch}\n",
            fixture.projects()
        ));
        let pty = Pty::with_size(120, 30);
        let command = clean_on(&fixture, &pty, &[]);
        let mut session = pty.spawn(command);

        session.wait_for_question(asked);
        session.send(ESCAPE);
        let ended = session.finish();

        let screen = screen(&ended);
        assert_eq!(ended.status.code(), Some(0), "{switch}: {screen}");
        assert!(
            screen.contains("Weekly check  1 new folder\n"),
            "{switch}: {screen}"
        );
        assert!(!screen.contains(not_asked), "{switch}: {screen}");
    }
}

#[test]
fn with_both_discovery_switches_false_the_check_never_runs() {
    let fixture = two_folders();
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[discovery]\ntools = false\nhome = false\n",
        fixture.projects()
    ));
    let pty = Pty::with_size(120, 30);
    let command = clean_on(&fixture, &pty, &[]);

    let (status, output) = pty.run(command);

    assert_eq!(status.code(), Some(0), "{output}");
    assert!(!output.contains(HEADING), "{output}");
    assert!(output.contains("Clean"), "{output}");
    assert_eq!(weekly_check(&fixture), None);
}

#[test]
fn a_tool_config_the_check_cant_read_is_a_skipped_check_and_the_check_counts_as_done() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.weekly_check()).expect("no weekly check yet");
    let settings = fixture.root.join("home/.t3/userdata");
    fs::create_dir_all(&settings).expect("T3 Code's settings folder");
    fs::write(
        settings.join("settings.json"),
        r#"{ "worktreesDirectory": 3 }"#,
    )
    .expect("T3 Code's settings");
    let pty = Pty::with_size(120, 30);
    let command = clean_on(&fixture, &pty, &[]);

    let ended = pty.spawn(command).finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        screen.contains(
            "\nWorktrees\n\
             \x20 ○ No repositories found: run balai settings to choose where to look\n\
             \x20 ◎ tool config unreadable: T3 Code\n\
             \x20   ~/.t3/userdata/settings.json: worktreesDirectory isn't a path\n\
             \x20   default used: ~/.t3/worktrees\n"
        ),
        "{screen}"
    );
    assert_eq!(
        weekly_check(&fixture),
        Some(format!("last_check = {}\n", today()))
    );
}
