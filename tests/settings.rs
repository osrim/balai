//! `balai settings`, driven on a pty with the home folder and config in a temp folder.

mod fixture;
mod pty;

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use fixture::{Fixture, assert_all_ended, init_repo, today};
use pty::{Ended, Pty, assert_snapshot};

const FOLDERS_QUESTION: &str = "? Where are your repositories?";
const TARGETS_QUESTION: &str = "? What should the automatic run clean?";
const FETCH_QUESTION: &str = "? Fetch first, to catch work merged since your last fetch?";
const SCHEDULE_QUESTION: &str = "? Clean automatically?";
const DELETE_QUESTION: &str = "? Ask again before deleting a worktree?";
const IDLE_QUESTION: &str = "? Leave worktrees alone for how long after their last change?";
const DAYS_FIELD: &str = "? Days:";
const SPACE: &str = " ";
const ENTER: &str = "\r";

fn config_path(fixture: &Fixture) -> PathBuf {
    fixture.root.join("home/.config/balai/config.toml")
}

fn launch_agent(fixture: &Fixture) -> PathBuf {
    fixture
        .root
        .join("home/Library/LaunchAgents/io.github.osrim.balai.plist")
}

fn launchctl_log(fixture: &Fixture) -> PathBuf {
    fixture.root.join("launchctl.log")
}

/// The `launchctl` calls Settings made, one per line, with `<uid>` for the user's id.
fn launchctl_calls(fixture: &Fixture) -> String {
    let uid = rustix::process::getuid().as_raw().to_string();
    fs::read_to_string(launchctl_log(fixture))
        .unwrap_or_default()
        .replace(&uid, "<uid>")
        .replace(&fixture.root.display().to_string(), "<root>")
}

/// A fixture with no config and no weekly check, so Settings makes its first run.
fn first_run() -> Fixture {
    let fixture = Fixture::new();
    fs::remove_file(config_path(&fixture)).expect("remove the config");
    fs::remove_file(fixture.weekly_check()).expect("remove the weekly check's date");
    fixture
}

/// Logs each `launchctl` call; `bootout` fails as it does for a job launchd hasn't loaded.
fn stub_launchctl(fixture: &Fixture) {
    fixture.write_script(
        "launchctl",
        &format!(
            "printf '%s\\n' \"$*\" >> \"{}\"\n[ \"$1\" = bootout ] && exit 3\nexit 0\n",
            launchctl_log(fixture).display()
        ),
    );
}

fn settings_on(fixture: &Fixture, pty: &Pty) -> Command {
    stub_launchctl(fixture);
    let mut command = fixture.command(&["settings"]);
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

/// Everything the command wrote, without its colours.
fn plain(ended: &Ended) -> String {
    console::strip_ansi_codes(&ended.output).into_owned()
}

#[test]
fn settings_opens_a_view_that_lists_the_steps_and_asks_the_first_in_the_footer() {
    let fixture = first_run();
    init_repo(&fixture.root.join("home/code/app"));
    let pty = Pty::with_size(80, 24);
    let mut command = settings_on(&fixture, &pty);
    command.env("NO_COLOR", "1");
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);

    assert!(session.screen().alternate);
    assert_snapshot("settings-view-where-to-look.txt", &frame(&session));
    session.send("q");
    let ended = session.finish();
    assert!(
        screen(&ended).ends_with("Nothing saved."),
        "{}",
        screen(&ended)
    );
}

#[test]
fn settings_colours_its_welcome_explanations_and_what_it_saved() {
    let fixture = first_run();
    init_repo(&fixture.root.join("home/code/app"));
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    for styled in [
        "\x1b[1mWelcome to balai\x1b[0m",
        "\x1b[2mA few questions, then you're set. Nothing is removed here.\x1b[0m",
        "\x1b[2mRemoves merged worktrees",
        "\x1b[32mSaved to ~/.config/balai/config.toml\x1b[0m",
        "\x1b[1m\x1b[36mbalai clean --dry-run\x1b[0m",
    ] {
        assert!(
            ended.output.contains(styled),
            "{styled:?} in {:?}",
            ended.output
        );
    }
}

#[test]
fn a_first_run_suggests_the_folders_that_hold_repositories_and_writes_only_the_picked_ones() {
    let fixture = first_run();
    let home = fixture.root.join("home");
    init_repo(&home.join("code/app"));
    init_repo(&home.join("code/lib"));
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.press_until(SPACE, FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        plain(&ended).contains("~/code  new  found in home folder  2 repos"),
        "{:?}",
        ended.output
    );
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = [\"~/code\"]\n"
    );
    assert!(!launch_agent(&fixture).exists());
    assert_eq!(launchctl_calls(&fixture), "");
    assert_snapshot("settings-summary-schedule-off.txt", &format!("{screen}\n"));
}

const DOWN: &str = "\x1b[B";

#[test]
fn turning_the_schedule_on_writes_and_loads_a_launch_agent_that_runs_an_unattended_run() {
    let fixture = Fixture::new();
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("w");
    session.wait_for_frame(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let root = fixture.root.display();
    let weekday = |day| {
        format!(
            "\t\t<dict>\n\t\t\t<key>Weekday</key>\n\t\t\t<integer>{day}</integer>\n\
             \t\t\t<key>Hour</key>\n\t\t\t<integer>12</integer>\n\
             \t\t\t<key>Minute</key>\n\t\t\t<integer>0</integer>\n\t\t</dict>\n"
        )
    };
    assert_eq!(
        fs::read_to_string(launch_agent(&fixture)).expect("the LaunchAgent"),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
             \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n\
             <dict>\n\
             \t<key>Label</key>\n\
             \t<string>io.github.osrim.balai</string>\n\
             \t<key>ProgramArguments</key>\n\
             \t<array>\n\
             \t\t<string>{balai}</string>\n\
             \t\t<string>clean</string>\n\
             \t\t<string>--unattended</string>\n\
             \t</array>\n\
             \t<key>EnvironmentVariables</key>\n\
             \t<dict>\n\
             \t\t<key>PATH</key>\n\
             \t\t<string>{root}/bin</string>\n\
             \t</dict>\n\
             \t<key>StandardErrorPath</key>\n\
             \t<string>{root}/home/Library/Logs/balai/balai.log</string>\n\
             \t<key>StartCalendarInterval</key>\n\
             \t<array>\n\
             {days}\
             \t</array>\n\
             </dict>\n\
             </plist>\n",
            balai = env!("CARGO_BIN_EXE_balai"),
            days = (1..=5).map(weekday).collect::<String>(),
        )
    );
    assert_eq!(
        launchctl_calls(&fixture),
        "bootout gui/<uid>/io.github.osrim.balai\n\
         bootstrap gui/<uid> <root>/home/Library/LaunchAgents/io.github.osrim.balai.plist\n"
    );
    assert!(
        screen.contains("  Clean automatically  weekdays at 12:00\n"),
        "{screen}"
    );
}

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
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("w");
    session.wait_for_frame(TARGETS_QUESTION);
    session.press_until(DOWN, TARGETS_QUESTION);
    session.press_until(SPACE, TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
    session.send("y");
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert!(!ended.output.contains("first run"), "{:?}", ended.output);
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
const SIGINT: i32 = 2;

/// Turns the schedule on and answers the folders and targets questions, then sends `keys` at
/// the fetch question.
fn leave_at_the_fetch_question(fixture: &Fixture, keys: &str) -> Ended {
    let pty = Pty::open();
    let command = settings_on(fixture, &pty);
    let mut session = pty.spawn(command);
    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("w");
    session.wait_for_frame(TARGETS_QUESTION);
    session.press_until(SPACE, TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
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
        assert!(!fixture.weekly_check().exists(), "{keys:?}");
        assert!(!launch_agent(&fixture).exists(), "{keys:?}");
        assert_eq!(launchctl_calls(&fixture), "", "{keys:?}");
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

#[test]
fn ctrl_c_while_a_tool_cli_runs_ends_settings_and_the_cli() {
    let fixture = first_run();
    let ghq_log = fixture.root.join("ghq.log");
    fixture.write_script(
        "ghq",
        &format!("echo $$ >> \"{}\"\nexec /bin/sleep 60\n", ghq_log.display()),
    );
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);
    let started = Instant::now();
    while fs::read_to_string(&ghq_log).unwrap_or_default().is_empty() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "ghq didn't start"
        );
        thread::sleep(Duration::from_millis(10));
    }

    session.send(CTRL_C);
    let ended = session.finish();

    assert_eq!(ended.status.signal(), Some(SIGINT), "{:?}", ended.status);
    let pids: Vec<String> = fs::read_to_string(&ghq_log)
        .expect("ghq log")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_all_ended(&pids);
}

const FOLDER_FIELD: &str = "? Folder:";

#[test]
fn a_typed_folder_that_breaks_the_scan_folder_rules_is_asked_again_then_added_checked() {
    let fixture = first_run();
    init_repo(&fixture.root.join("home/code/app"));
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.press_until(DOWN, FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FOLDER_FIELD);
    session.send("projects\r");
    session.wait_for_frame("projects isn't a full path. Start it with / or ~/");
    session.send("~/elsewhere\r");
    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        ended.output.contains("+   Add a folder..."),
        "{:?}",
        ended.output
    );
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = [\"~/elsewhere\"]\n"
    );
}

#[test]
fn with_no_folder_to_suggest_settings_asks_for_one_and_escape_leaves_with_nothing_saved() {
    let fixture = first_run();
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDER_FIELD);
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
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDER_FIELD);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = []\n"
    );
}

#[test]
fn the_home_scan_never_suggests_a_folder_never_suggest_leaves_out() {
    let fixture = Fixture::new();
    let home = fixture.root.join("home");
    for repo in [
        "code/app",
        "scratch/kept",
        "scratch/tmp/app",
        "archive/app",
        "archive/old/app",
    ] {
        init_repo(&home.join(repo));
    }
    fixture.write_config("scan_folders = []\nnever_suggest = [\"~/scratch/*\", \"~/archive\"]\n");
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ESCAPE);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert!(
        plain(&ended).contains("~/code     new  found in home folder  1 repo"),
        "{:?}",
        ended.output
    );
    assert!(
        plain(&ended).contains("~/scratch  new  found in home folder  1 repo"),
        "{:?}",
        ended.output
    );
    assert!(
        !ended.output.contains("~/scratch/tmp"),
        "{:?}",
        ended.output
    );
    assert!(!ended.output.contains("~/archive"), "{:?}", ended.output);
}

/// The screen, its spaces collapsed, when Settings reaches the fetch question with `ssh_auth_sock` in its environment.
fn fetch_step_with(ssh_auth_sock: &str) -> String {
    let fixture = Fixture::new();
    let pty = Pty::open();
    let mut command = settings_on(&fixture, &pty);
    command.env("SSH_AUTH_SOCK", ssh_auth_sock);
    let mut session = pty.spawn(command);
    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("w");
    session.wait_for_frame(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
    let step = session.screen().lines().join(" ");
    session.send("q");
    session.finish();
    step.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_fetch_step_explains_what_fetching_changes_and_warns_about_agents_that_ask() {
    let screen = fetch_step_with("/private/tmp/com.apple.launchd.AbC123/Listeners");

    for text in [
        "Without a fetch, the automatic run only sees merges your Mac already knows about",
        "the rest wait for a later run",
        "an SSH agent that asks for approval",
        "may pop up while you're away",
    ] {
        assert!(screen.contains(text), "{text}: {screen}");
    }
    assert!(!screen.contains("SSH_AUTH_SOCK"), "{screen}");
}

#[test]
fn a_shell_agent_other_than_launchds_gets_a_warning_that_points_to_identity_agent() {
    let screen = fetch_step_with("/Users/someone/.1password/agent.sock");

    for text in [
        "Automatic fetches won't use your shell's SSH agent",
        "IdentityAgent in ~/.ssh/config",
    ] {
        assert!(screen.contains(text), "{text}: {screen}");
    }
}

#[test]
fn settings_without_a_terminal_stops_with_an_error_and_writes_nothing() {
    let fixture = first_run();

    let output = fixture.command(&["settings"]).output().expect("balai runs");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(
        stderr,
        "error: balai settings asks about each setting, so run it in a terminal\n\
         hint: run balai settings in a terminal\n"
    );
    assert!(!config_path(&fixture).exists());
}

/// A LaunchAgent as an earlier Settings left it, with `/old/bin` as its `PATH` and `intervals` as
/// its `StartCalendarInterval` dicts.
fn write_launch_agent(fixture: &Fixture, intervals: &[(Option<u8>, u8, u8)]) {
    let dicts: String = intervals
        .iter()
        .map(|(weekday, hour, minute)| {
            let weekday = weekday
                .map(|day| format!("<key>Weekday</key>\n<integer>{day}</integer>\n"))
                .unwrap_or_default();
            format!(
                "  <dict>\n{weekday}<key>Hour</key>\n<integer>{hour}</integer>\n\
                 <key>Minute</key>\n<integer>{minute}</integer>\n  </dict>\n"
            )
        })
        .collect();
    let path = launch_agent(fixture);
    fs::create_dir_all(path.parent().expect("LaunchAgents")).expect("LaunchAgents folder");
    fs::write(
        path,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\
             <key>EnvironmentVariables</key>\n<dict>\n<key>PATH</key>\n<string>/old/bin</string>\n\
             </dict>\n<key>StartCalendarInterval</key>\n<array>\n{dicts}</array>\n</dict>\n</plist>\n"
        ),
    )
    .expect("the LaunchAgent");
}

const WEEKDAYS_AT_NOON: [(Option<u8>, u8, u8); 5] = [
    (Some(1), 12, 0),
    (Some(2), 12, 0),
    (Some(3), 12, 0),
    (Some(4), 12, 0),
    (Some(5), 12, 0),
];

#[test]
fn settings_starts_on_the_schedule_the_launch_agent_holds_and_refreshes_its_environment() {
    let fixture = Fixture::new();
    write_launch_agent(&fixture, &[(None, 7, 30)]);
    let pty = Pty::open();
    let mut command = settings_on(&fixture, &pty);
    command.env("XDG_CONFIG_HOME", fixture.root.join("home/.config"));
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        plain(&ended).contains("➤ e  Every day at 07:30"),
        "{:?}",
        ended.output
    );
    assert!(
        ended.output.contains("w  Weekdays at 07:30"),
        "{:?}",
        ended.output
    );
    let root = fixture.root.display();
    let plist = fs::read_to_string(launch_agent(&fixture)).expect("the LaunchAgent");
    for text in [
        format!(
            "\t<dict>\n\
             \t\t<key>PATH</key>\n\t\t<string>{root}/bin</string>\n\
             \t\t<key>XDG_CONFIG_HOME</key>\n\t\t<string>{root}/home/.config</string>\n\
             \t</dict>\n"
        ),
        "\t<array>\n\t\t<dict>\n\
         \t\t\t<key>Hour</key>\n\t\t\t<integer>7</integer>\n\
         \t\t\t<key>Minute</key>\n\t\t\t<integer>30</integer>\n\
         \t\t</dict>\n\t</array>\n"
            .to_owned(),
    ] {
        assert!(plist.contains(&text), "{text}\n{plist}");
    }
    assert_eq!(
        launchctl_calls(&fixture),
        "bootout gui/<uid>/io.github.osrim.balai\n\
         bootstrap gui/<uid> <root>/home/Library/LaunchAgents/io.github.osrim.balai.plist\n"
    );
}

#[test]
fn turning_the_schedule_off_unloads_and_removes_the_launch_agent_and_keeps_the_unattended_keys() {
    let fixture = Fixture::new();
    write_launch_agent(&fixture, &WEEKDAYS_AT_NOON);
    let config = format!(
        "scan_folders = [{:?}]\n\n[targets.containers]\nunattended = true\n",
        fixture.projects()
    );
    fixture.write_config(&config);
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("o");
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        plain(&ended).contains("➤ w  Weekdays at 12:00"),
        "{:?}",
        ended.output
    );
    assert!(!launch_agent(&fixture).exists());
    assert_eq!(
        launchctl_calls(&fixture),
        "bootout gui/<uid>/io.github.osrim.balai\n"
    );
    assert!(!screen.contains(TARGETS_QUESTION), "{screen}");
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        config
    );
    assert!(
        screen.ends_with("See what Clean would remove: balai clean --dry-run"),
        "{screen}"
    );
}

const CRON_FIELD: &str = "? Cron expression:";

#[test]
fn a_custom_schedule_is_asked_until_it_reads_as_a_cron_expression_and_writes_its_dicts() {
    let fixture = Fixture::new();
    init_repo(&fixture.root.join("home/code/app"));
    fixture.write_config("scan_folders = [\"~/code\"]\n");
    let pty = Pty::with_size(80, 24);
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("c");
    session.wait_for_frame(CRON_FIELD);
    pty::assert_snapshot("settings-cron-field.txt", &frame(&session));
    session.send("0 9 * * MON\r");
    session.wait_for_frame("MON holds a name. Type numbers, such as 1-5 for Monday to Friday");
    session.send("*/5 */2 * * *\r");
    session.wait_for_frame("needs 144 launchd intervals");
    pty::assert_snapshot("settings-cron-invalid.txt", &frame(&session));
    session.send("0 9,17 1 * 1-5\r");
    session.wait_for_frame(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    pty::assert_snapshot("settings-cron-summary.txt", &format!("{screen}\n"));
    let plist = fs::read_to_string(launch_agent(&fixture)).expect("the LaunchAgent");
    let at = |key: &str, value: u8, hour: u8| {
        format!(
            "\t\t<dict>\n\t\t\t<key>{key}</key>\n\t\t\t<integer>{value}</integer>\n\
             \t\t\t<key>Hour</key>\n\t\t\t<integer>{hour}</integer>\n\
             \t\t\t<key>Minute</key>\n\t\t\t<integer>0</integer>\n\t\t</dict>\n"
        )
    };
    let mut dicts = vec![at("Day", 1, 9), at("Day", 1, 17)];
    for weekday in 1..=5 {
        dicts.extend([at("Weekday", weekday, 9), at("Weekday", weekday, 17)]);
    }
    for dict in &dicts {
        assert!(plist.contains(dict), "{dict}\n{plist}");
    }
    assert_eq!(plist.matches("\t\t<dict>").count(), dicts.len(), "{plist}");
}

#[test]
fn settings_starts_on_the_cron_expression_of_the_launch_agents_dicts_and_keeps_it() {
    let fixture = Fixture::new();
    write_launch_agent(
        &fixture,
        &[
            (Some(1), 9, 0),
            (Some(2), 9, 0),
            (Some(1), 17, 0),
            (Some(2), 17, 0),
        ],
    );
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let plain = plain(&ended);
    for row in [
        "w  Weekdays at 12:00",
        "➤ r  Cron 0 9,17 * * 1,2",
        "c  Custom schedule...",
    ] {
        assert!(plain.contains(row), "{row} in {plain:?}");
    }
    assert!(
        screen.contains("  Clean automatically  cron 0 9,17 * * 1,2\n"),
        "{screen}"
    );
    let plist = fs::read_to_string(launch_agent(&fixture)).expect("the LaunchAgent");
    assert_eq!(plist.matches("<key>Weekday</key>").count(), 4, "{plist}");
}

#[test]
fn settings_keeps_a_custom_launchd_schedule_and_leaves_its_launch_agent_as_it_was() {
    let fixture = Fixture::new();
    write_launch_agent(&fixture, &[(Some(1), 9, 0), (Some(4), 17, 30)]);
    let written = fs::read(launch_agent(&fixture)).expect("the LaunchAgent");
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    let plain = plain(&ended);
    for row in [
        "w  Weekdays at 12:00",
        "e  Every day at 12:00",
        "➤ l  Custom launchd schedule",
    ] {
        assert!(plain.contains(row), "{row} in {plain:?}");
    }
    assert!(
        screen.contains("  Clean automatically  custom launchd schedule\n"),
        "{screen}"
    );
    assert_eq!(
        fs::read(launch_agent(&fixture)).expect("the LaunchAgent"),
        written
    );
    assert_eq!(launchctl_calls(&fixture), "");
}

#[test]
fn a_launch_agent_balai_cant_read_stops_settings_before_it_asks() {
    let fixture = Fixture::new();
    write_launch_agent(&fixture, &[(Some(1), 24, 0)]);
    let pty = Pty::with_size(120, 24);
    let command = settings_on(&fixture, &pty);

    let ended = pty.spawn(command).finish();

    let uid = rustix::process::getuid().as_raw().to_string();
    let screen = screen(&ended).replace(&uid, "<uid>");
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    assert!(
        screen.contains(
            "error: can't read the automatic run's settings in ~/Library/LaunchAgents/io.github.osrim.balai.plist\n\
             hint: run launchctl bootout gui/<uid>/io.github.osrim.balai, remove the file, \
             then run balai settings again"
        ),
        "{screen}"
    );
    assert!(!screen.contains(FOLDERS_QUESTION), "{screen}");
}

#[test]
fn a_launch_agent_launchd_refuses_fails_settings_with_launchctls_error() {
    let fixture = Fixture::new();
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    fixture.write_script(
        "launchctl",
        "[ \"$1\" = bootstrap ] || exit 0\necho 'Bootstrap failed: 5: Input/output error' >&2\nexit 5\n",
    );
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("w");
    session.wait_for_frame(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = ended.screen.lines().join("");
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    assert!(
        screen.ends_with(
            "Saved to ~/.config/balai/config.tomlerror: launchctl bootstrap failed with exit code \
             5: Bootstrap failed: 5: Input/output error"
        ),
        "{screen}"
    );
    assert!(!launch_agent(&fixture).exists());
}

#[test]
fn a_replacement_launchd_refuses_puts_the_previous_launch_agent_back_and_reloads_it() {
    let fixture = Fixture::new();
    write_launch_agent(&fixture, &WEEKDAYS_AT_NOON);
    let previous = fs::read_to_string(launch_agent(&fixture)).expect("the LaunchAgent");
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    fixture.write_script(
        "launchctl",
        &format!(
            "printf '%s\\n' \"$*\" >> \"{}\"\n[ \"$1\" = bootstrap ] || exit 0\n\
             echo 'Bootstrap failed: 5: Input/output error' >&2\nexit 5\n",
            launchctl_log(&fixture).display()
        ),
    );
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("e");
    session.wait_for_frame(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = ended.screen.lines().join("");
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    assert!(
        screen.ends_with("5: Bootstrap failed: 5: Input/output error"),
        "{screen}"
    );
    assert_eq!(
        fs::read_to_string(launch_agent(&fixture)).expect("the LaunchAgent"),
        previous
    );
    let bootstrap =
        "bootstrap gui/<uid> <root>/home/Library/LaunchAgents/io.github.osrim.balai.plist\n";
    assert_eq!(
        launchctl_calls(&fixture),
        format!("bootout gui/<uid>/io.github.osrim.balai\n{bootstrap}{bootstrap}")
    );
}

#[test]
fn a_config_edited_while_settings_is_open_is_kept_and_settings_saves_nothing() {
    let fixture = Fixture::new();
    fixture.write_config("scan_folders = []\n\n[targets.worktrees]\nidle_days = 7\n");
    let pty = Pty::open();
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDER_FIELD);
    let edited = "scan_folders = []\n\n[targets.worktrees]\nidle_days = 14\n";
    fixture.write_config(edited);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("w");
    session.wait_for_frame(TARGETS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(FETCH_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(1), "{screen}");
    assert!(
        ended.output.contains(
            "~/.config/balai/config.toml changed while Settings was open, so nothing was saved: \
             run balai settings again"
        ),
        "{:?}",
        ended.output
    );
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        edited
    );
    assert!(!launch_agent(&fixture).exists());
    assert_eq!(launchctl_calls(&fixture), "");
}

#[test]
fn a_tools_folder_starts_unchecked_and_saving_writes_the_date() {
    let fixture = first_run();
    let home = fixture.root.join("home");
    init_repo(&home.join("conductor/workspaces/app/feature"));
    let pty = Pty::with_size(120, 24);
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert!(
        plain(&ended).contains("[ ] ~/conductor/workspaces  new  Conductor  1 repo"),
        "{:?}",
        ended.output
    );
    assert!(
        ended.output.contains(
            "~/conductor/workspaces: used by Conductor, 1 repo, looks 2 levels deep.\r\n"
        ),
        "{:?}",
        ended.output
    );
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = []\n"
    );
    assert_eq!(
        fs::read_to_string(fixture.weekly_check()).expect("the weekly check's date"),
        format!("last_check = {}\n", today())
    );
}

#[test]
fn a_checked_tools_folder_is_written_with_its_depth() {
    let fixture = first_run();
    init_repo(&fixture.root.join("home/conductor/workspaces/app/feature"));
    let pty = Pty::with_size(120, 24);
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.press_until(SPACE, FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = [{ path = \"~/conductor/workspaces\", depth = 2 }]\n"
    );
}

/// Opens Settings on a config whose `~/conductor/workspaces` scan folder is too shallow, presses
/// Space `spaces` times on its row, and returns the config Settings saved.
fn too_shallow_with(spaces: usize) -> (Ended, String) {
    let fixture = Fixture::new();
    let home = fixture.root.join("home");
    init_repo(&home.join("conductor/workspaces/app/feature"));
    init_repo(&home.join("conductor/workspaces/lib"));
    init_repo(&home.join("code/app"));
    fixture.write_config(
        "scan_folders = [\n  \"~/conductor/workspaces\", # Conductor\n  \"~/code\", # mine\n]\n",
    );
    let pty = Pty::with_size(120, 24);
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);
    session.wait_for_frame(FOLDERS_QUESTION);
    for _ in 0..spaces {
        session.press_until(SPACE, FOLDERS_QUESTION);
    }
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    let ended = session.finish();
    let config = fs::read_to_string(config_path(&fixture)).expect("the config");
    (ended, config)
}

#[test]
fn a_scan_folder_too_shallow_for_a_tool_starts_on_its_new_depth() {
    let (ended, config) = too_shallow_with(0);

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert!(
        plain(&ended)
            .contains("[x] ~/conductor/workspaces  1 \u{2192} 2 levels deep  Conductor  1 repo"),
        "{:?}",
        ended.output
    );
    assert!(
        plain(&ended).contains("[x] ~/code                                                1 repo"),
        "{:?}",
        ended.output
    );
    assert_eq!(
        config,
        "scan_folders = [\n  { path = \"~/conductor/workspaces\", depth = 2 }, # Conductor\n  \
         \"~/code\", # mine\n]\n"
    );
}

#[test]
fn space_keeps_a_too_shallow_scan_folders_depth_then_removes_it() {
    let (ended, config) = too_shallow_with(1);

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert!(
        ended
            .output
            .contains("~/conductor/workspaces: used by Conductor, 1 repo, looks 1 level deep.\r\n"),
        "{:?}",
        ended.output
    );
    assert_eq!(
        config,
        "scan_folders = [\n  \"~/conductor/workspaces\", # Conductor\n  \"~/code\", # mine\n]\n"
    );

    let (ended, config) = too_shallow_with(2);

    assert!(
        ended
            .output
            .contains("~/conductor/workspaces: used by Conductor, 1 repo.\r\n"),
        "{:?}",
        ended.output
    );
    assert_eq!(config, "scan_folders = [\n  \"~/code\", # mine\n]\n");
}

#[test]
fn a_tool_config_settings_cant_read_shows_dimmed_below_the_scan_folder_rows() {
    let fixture = first_run();
    let home = fixture.root.join("home");
    init_repo(&home.join(".t3/worktrees/app/feature"));
    fs::create_dir_all(home.join(".t3/userdata")).expect("T3 Code's userdata folder");
    fs::write(
        home.join(".t3/userdata/settings.json"),
        "{\"worktreesDirectory\": 3}",
    )
    .expect("T3 Code's settings");
    let pty = Pty::with_size(120, 24);
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ESCAPE);
    let ended = session.finish();

    let at = |text: &str| {
        ended
            .output
            .find(text)
            .unwrap_or_else(|| panic!("{text:?} in {:?}", ended.output))
    };
    let lines = [
        "~/.t3/worktrees  new  T3 Code  \x1b[2m1 repo",
        "\x1b[2mtool config unreadable: T3 Code",
        "\x1b[2m  ~/.t3/userdata/settings.json: worktreesDirectory isn't a path",
        "\x1b[2m  default used: ~/.t3/worktrees",
        "+   Add a folder...",
    ];
    let positions: Vec<usize> = lines.iter().map(|line| at(line)).collect();
    assert!(positions.is_sorted(), "{:?}", ended.output);
}

#[test]
fn a_tool_cli_that_runs_past_2_seconds_falls_back_to_the_tools_config() {
    let fixture = first_run();
    let home = fixture.root.join("home");
    init_repo(&home.join("src/github.com/acme/app"));
    fs::write(home.join(".gitconfig"), "[ghq]\n\troot = ~/src\n").expect("git config");
    fixture.write_script("ghq", "/bin/sleep 3\necho /elsewhere\n");
    let pty = Pty::with_size(120, 24);
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ESCAPE);
    let ended = session.finish();

    assert!(
        plain(&ended).contains("[ ] ~/src  new  ghq  1 repo"),
        "{:?}",
        ended.output
    );
}

#[test]
fn a_tool_config_settings_cant_read_shows_dimmed_above_the_folder_field_with_no_rows() {
    let fixture = first_run();
    let home = fixture.root.join("home");
    fs::create_dir_all(home.join(".t3/userdata")).expect("T3 Code's userdata folder");
    fs::write(
        home.join(".t3/userdata/settings.json"),
        "{\"worktreesDirectory\": 3}",
    )
    .expect("T3 Code's settings");
    let pty = Pty::with_size(120, 24);
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDER_FIELD);
    session.send(ESCAPE);
    let ended = session.finish();

    let at = |text: &str| {
        ended
            .output
            .find(text)
            .unwrap_or_else(|| panic!("{text:?} in {:?}", ended.output))
    };
    let lines = [
        "\x1b[2mtool config unreadable: T3 Code",
        "\x1b[2m  ~/.t3/userdata/settings.json: worktreesDirectory isn't a path",
        "\x1b[2m  default used: ~/.t3/worktrees",
        "Folder:",
    ];
    let positions: Vec<usize> = lines.iter().map(|line| at(line)).collect();
    assert!(positions.is_sorted(), "{:?}", ended.output);
}

/// The screen while `session` asks its current question, ending in a line break.
fn frame(session: &pty::Session) -> String {
    format!("{}\n", session.screen().lines().join("\n").trim_end())
}

#[test]
fn the_idle_period_starts_on_three_days_and_a_preset_is_written_to_the_worktrees_table() {
    let fixture = Fixture::new();
    init_repo(&fixture.root.join("home/code/app"));
    fixture.write_config("scan_folders = [\"~/code\"] # mine\n");
    let pty = Pty::with_size(80, 24);
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    pty::assert_snapshot("settings-idle-period.txt", &frame(&session));
    session.send("7");
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    pty::assert_snapshot("settings-idle-period-preset.txt", &frame(&session));
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        screen.contains("  Idle period          1 week\n"),
        "{screen}"
    );
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = [\"~/code\"] # mine\n\n[targets.worktrees]\nidle_days = 7\n"
    );
}

#[test]
fn the_idle_period_starts_on_the_configs_value_and_keeps_the_comment_on_its_line() {
    let fixture = Fixture::new();
    init_repo(&fixture.root.join("home/code/app"));
    fixture.write_config(
        "scan_folders = [\"~/code\"]\n\n[targets.worktrees]\nidle_days = 5 # a working week\n",
    );
    let pty = Pty::with_size(80, 24);
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    pty::assert_snapshot("settings-idle-period-configured.txt", &frame(&session));
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = [\"~/code\"]\n\n[targets.worktrees]\nidle_days = 5 # a working week\n"
    );
}

#[test]
fn other_asks_for_idle_days_until_it_reads_a_whole_number_of_1_or_more() {
    let fixture = Fixture::new();
    init_repo(&fixture.root.join("home/code/app"));
    fixture.write_config("scan_folders = [\"~/code\"]\n");
    let pty = Pty::with_size(80, 24);
    let command = settings_on(&fixture, &pty);
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send("o");
    session.wait_for_frame(DAYS_FIELD);
    pty::assert_snapshot("settings-idle-period-other.txt", &frame(&session));
    session.send("0\r");
    session.wait_for_frame("0 isn't a number of days");
    session.send("two\r");
    session.wait_for_frame("two isn't a number of days");
    pty::assert_snapshot("settings-idle-period-invalid.txt", &frame(&session));
    session.send("10\r");
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send(ENTER);
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        screen.contains("  Idle period          10 days\n"),
        "{screen}"
    );
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = [\"~/code\"]\n\n[targets.worktrees]\nidle_days = 10\n"
    );
}

/// Answers Where to look and Idle period as they stand, answers Ask before deleting with `key`,
/// and leaves the schedule off; returns the frame at Ask before deleting.
fn answer_the_delete_step(fixture: &Fixture, key: &str) -> String {
    let pty = Pty::with_size(80, 24);
    let mut command = settings_on(fixture, &pty);
    command.env("NO_COLOR", "1");
    let mut session = pty.spawn(command);
    session.wait_for_frame(FOLDERS_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    let step = frame(&session);
    session.send(key);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("o");
    let ended = session.finish();
    assert_eq!(ended.status.code(), Some(0), "{}", screen(&ended));
    step
}

#[test]
fn the_delete_step_starts_on_the_config_and_writes_the_key_only_when_it_changed() {
    let fixture = Fixture::new();
    init_repo(&fixture.root.join("home/code/app"));
    fixture.write_config("scan_folders = [\"~/code\"]\n");

    let asked = answer_the_delete_step(&fixture, "n");

    assert_snapshot("settings-delete-step.txt", &asked);
    let turned_off = fs::read_to_string(config_path(&fixture)).expect("the config");
    assert_eq!(
        turned_off,
        "scan_folders = [\"~/code\"]\n\n[targets.worktrees]\nconfirm_delete = false\n"
    );

    let asked_again = answer_the_delete_step(&fixture, ENTER);

    assert!(asked_again.contains("\n➤ n  No\n"), "{asked_again}");
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        turned_off
    );
}

const BACKSPACE: &str = "\x7f";

#[test]
fn backspace_goes_back_one_step_with_its_answer_and_the_step_count_follows_the_schedule() {
    let fixture = Fixture::new();
    init_repo(&fixture.root.join("home/code/app"));
    fixture.write_config("scan_folders = [\"~/code\"]\n");
    let pty = Pty::with_size(80, 24);
    let mut command = settings_on(&fixture, &pty);
    command.env("NO_COLOR", "1");
    let mut session = pty.spawn(command);

    session.wait_for_frame(FOLDERS_QUESTION);
    session.press_until(BACKSPACE, FOLDERS_QUESTION);
    assert!(
        frame(&session).contains("step 1 of 4"),
        "{}",
        frame(&session)
    );
    session.send(ENTER);
    session.wait_for_frame(IDLE_QUESTION);
    session.send("7");
    session.wait_for_frame(DELETE_QUESTION);
    session.send(BACKSPACE);
    session.wait_for_frame(IDLE_QUESTION);
    assert_snapshot("settings-view-back.txt", &frame(&session));
    session.send(ENTER);
    session.wait_for_frame(DELETE_QUESTION);
    session.send(ENTER);
    session.wait_for_frame(SCHEDULE_QUESTION);
    session.send("w");
    session.wait_for_frame(TARGETS_QUESTION);
    assert_snapshot("settings-view-folded.txt", &frame(&session));
    session.send(BACKSPACE);
    session.wait_for_frame(SCHEDULE_QUESTION);
    assert!(
        frame(&session).contains("step 4 of 6"),
        "{}",
        frame(&session)
    );
    session.send("o");
    let ended = session.finish();

    let screen = screen(&ended);
    assert_eq!(ended.status.code(), Some(0), "{screen}");
    assert!(
        screen.ends_with(
            "Settings\n\
             \x20 Where to look        ~/code\n\
             \x20 Idle period          1 week\n\
             \x20 Ask before deleting  yes\n\
             \x20 Clean automatically  off\n\
             Saved to ~/.config/balai/config.toml\n\
             See what Clean would remove: balai clean --dry-run"
        ),
        "{screen}"
    );
    assert_eq!(
        fs::read_to_string(config_path(&fixture)).expect("the config"),
        "scan_folders = [\"~/code\"]\n\n[targets.worktrees]\nidle_days = 7\n"
    );
}
