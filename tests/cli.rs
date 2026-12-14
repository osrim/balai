mod pty;

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

use pty::Pty;

struct Env {
    home: TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().expect("temp home"),
        }
    }

    fn home(&self) -> &Path {
        self.home.path()
    }

    fn with_config(text: &str) -> Self {
        let env = Self::new();
        write_config(&env.home().join(".config"), text);
        env
    }

    /// balai with a `PATH` that holds no program, so no command target runs a real tool.
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_balai"));
        command
            .env("HOME", self.home())
            .env("PATH", self.home().join("bin"))
            .env("BALAI_TEST_TMP", self.home().join("tmp"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLICOLOR_FORCE");
        command
    }

    /// A command on a colour terminal, before the variable under test is set.
    fn terminal_command(&self, args: &[&str]) -> Command {
        let mut command = self.command();
        command
            .args(args)
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR");
        command
    }

    fn balai(&self, args: &[&str]) -> Output {
        self.command().args(args).output().expect("balai runs")
    }

    fn run_record(&self) -> PathBuf {
        self.home()
            .join("Library/Application Support/balai/last-run.toml")
    }

    /// Holds the run lock as another run would, until the file drops.
    fn hold_lock(&self) -> File {
        let lock_dir = self.home().join("Library/Caches/balai");
        fs::create_dir_all(&lock_dir).expect("lock folder");
        let lock = File::create(lock_dir.join("run.lock")).expect("lock file");
        lock.try_lock().expect("hold the lock");
        lock
    }
}

fn write_config(config_home: &Path, text: &str) {
    let dir = config_home.join("balai");
    fs::create_dir_all(&dir).expect("config dir");
    fs::write(dir.join("config.toml"), text).expect("config file");
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn help_lists_the_clean_command() {
    let output = Env::new().balai(&["--help"]);

    assert!(output.status.success());
    assert!(stdout(&output).contains("clean"));
}

#[test]
fn clean_help_shows_the_dry_run_flag() {
    let output = Env::new().balai(&["clean", "--help"]);

    assert!(output.status.success());
    assert!(stdout(&output).contains("--dry-run"));
}

#[test]
fn clean_dry_run_reads_the_config_in_dot_config_by_default() {
    let output =
        Env::with_config(r#"scan_folders = ["~/projects"]"#).balai(&["clean", "--dry-run"]);

    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn clean_n_prints_what_clean_dry_run_prints() {
    let env = Env::with_config(r#"scan_folders = ["~/projects"]"#);

    let short = env.balai(&["clean", "-n"]);
    let long = env.balai(&["clean", "--dry-run"]);

    assert!(short.status.success(), "{}", stderr(&short));
    assert_eq!(stdout(&short), stdout(&long));
    assert_eq!(stderr(&short), stderr(&long));
}

#[test]
fn clean_capital_n_is_a_usage_error() {
    let output = Env::with_config(r#"scan_folders = ["~/projects"]"#).balai(&["clean", "-N"]);

    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).starts_with("error: unexpected argument '-N' found"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn clean_dry_run_reads_the_config_in_xdg_config_home() {
    let env = Env::new();
    let config_home = tempfile::tempdir().expect("temp config home");
    write_config(config_home.path(), r#"scan_folders = ["~/projects"]"#);

    let output = env
        .command()
        .env("XDG_CONFIG_HOME", config_home.path())
        .args(["clean", "--dry-run"])
        .output()
        .expect("balai runs");

    assert!(output.status.success(), "{}", stderr(&output));
}

/// The lines of stderr, for a setup error checked by its first line and its `hint:` line.
fn error_lines(output: &Output) -> Vec<String> {
    stderr(output).lines().map(str::to_owned).collect()
}

fn hint(lines: &[String]) -> Option<&str> {
    lines.iter().find_map(|line| line.strip_prefix("hint: "))
}

#[test]
fn a_dry_run_reports_a_closed_stdout_pipe() {
    let (reader, writer) = std::io::pipe().expect("stdout pipe");
    drop(reader);
    let output = Env::with_config("scan_folders = []")
        .command()
        .args(["clean", "--dry-run"])
        .stdout(writer)
        .output()
        .expect("balai runs");

    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).starts_with("error: Broken pipe"),
        "{output:?}"
    );
}

#[test]
fn a_missing_config_names_its_path_and_hints_at_settings() {
    let output = Env::new().balai(&["clean", "--dry-run"]);

    let lines = error_lines(&output);
    assert_eq!(output.status.code(), Some(1), "{lines:?}");
    assert_eq!(
        lines[0],
        "error: balai isn't set up yet: no config at ~/.config/balai/config.toml"
    );
    assert_eq!(
        hint(&lines),
        Some("run balai settings to choose where your repositories are")
    );
}

#[test]
fn a_config_syntax_error_shows_toml_s_caret_block_then_a_hint() {
    let output =
        Env::with_config("scan_folders = [\"~/projects\"\n\n[targets.worktrees]\nidle_days = 3\n")
            .balai(&["clean", "--dry-run"]);

    let lines = error_lines(&output);
    assert_eq!(output.status.code(), Some(1), "{lines:?}");
    assert_eq!(
        lines,
        [
            "error: the config at ~/.config/balai/config.toml has a mistake",
            "  TOML parse error at line 3, column 1",
            "    |",
            "  3 | [targets.worktrees]",
            "    | ^",
            "  missing comma between array elements, expected `,`",
            "hint: fix the line shown",
        ]
    );
}

#[test]
fn a_config_without_scan_folders_hints_at_the_key_instead_of_showing_toml() {
    let output =
        Env::with_config("[targets.worktrees]\nidle_days = 3\n").balai(&["clean", "--dry-run"]);

    let lines = error_lines(&output);
    assert_eq!(output.status.code(), Some(1), "{lines:?}");
    assert_eq!(
        lines,
        [
            "error: the config at ~/.config/balai/config.toml doesn't say where to look (scan_folders)",
            "hint: add the folders that hold your repositories: scan_folders = [\"~/projects\"]",
        ]
    );
}

#[test]
fn a_relative_scan_folder_is_named_last_after_a_colon() {
    let output = Env::with_config("scan_folders = [\"projects\"]\n").balai(&["clean", "--dry-run"]);

    let lines = error_lines(&output);
    assert_eq!(output.status.code(), Some(1), "{lines:?}");
    assert_eq!(
        lines,
        [
            "error: the folder projects in ~/.config/balai/config.toml needs a full path",
            "hint: start it with / or ~/",
        ]
    );
}

#[test]
fn clean_without_dry_run_reports_a_missing_config_first() {
    let output = Env::new().balai(&["clean"]);

    let lines = error_lines(&output);
    assert_eq!(output.status.code(), Some(1), "{lines:?}");
    assert!(
        lines[0].starts_with("error: balai isn't set up yet"),
        "{lines:?}"
    );
}

#[test]
fn clean_without_a_terminal_stops_and_hints_at_a_dry_run() {
    let output = Env::with_config(r#"scan_folders = ["~/projects"]"#).balai(&["clean"]);

    let lines = error_lines(&output);
    assert_eq!(output.status.code(), Some(1), "{lines:?}");
    assert_eq!(
        lines,
        [
            "error: balai clean asks before it removes anything, so run it in a terminal",
            "hint: run balai clean --dry-run to see what it would remove",
        ]
    );
}

/// `balai clean` with every stream on a terminal, after `prepare` sets the variable under test.
fn clean_on_a_terminal(
    env: &Env,
    prepare: impl FnOnce(&mut Command),
) -> (Option<i32>, Vec<String>) {
    on_a_terminal(env, &["clean"], prepare)
}

/// balai with `args` and every stream on a terminal, after `prepare` sets the variable under test.
fn on_a_terminal(
    env: &Env,
    args: &[&str],
    prepare: impl FnOnce(&mut Command),
) -> (Option<i32>, Vec<String>) {
    let pty = Pty::open();
    let mut command = env.terminal_command(args);
    command
        .stdin(pty.stdio())
        .stdout(pty.stdio())
        .stderr(pty.stdio());
    prepare(&mut command);

    let (status, output) = pty.run(command);

    (
        status.code(),
        output
            .lines()
            .map(|line| line.trim_end_matches('\r').to_owned())
            .collect(),
    )
}

#[test]
fn a_dumb_or_unset_term_stops_clean_and_names_the_setting() {
    let env = Env::with_config(r#"scan_folders = ["~/projects"]"#);
    for (term, named) in [(Some("dumb"), "TERM=dumb"), (None, "TERM is unset")] {
        let (code, lines) = clean_on_a_terminal(&env, |command| {
            match term {
                Some(term) => command.env("TERM", term),
                None => command.env_remove("TERM"),
            };
        });

        assert_eq!(code, Some(1), "{lines:?}");
        assert_eq!(
            lines,
            [
                format!("error: balai clean needs a terminal that can move the cursor ({named})"),
                "hint: run balai clean --dry-run to see what it would remove".to_owned(),
            ]
        );
    }
}

#[test]
fn bare_balai_without_a_terminal_stops_and_hints_at_help() {
    let output = Env::new().balai(&[]);

    let lines = error_lines(&output);
    assert_eq!(output.status.code(), Some(1), "{lines:?}");
    assert_eq!(
        lines,
        [
            "error: balai shows a menu, so run it in a terminal",
            "hint: run balai --help to see the commands",
        ]
    );
}

#[test]
fn a_dumb_or_unset_term_stops_bare_balai_in_the_words_of_clean() {
    let env = Env::new();
    for (term, named) in [(Some("dumb"), "TERM=dumb"), (None, "TERM is unset")] {
        let (code, lines) = on_a_terminal(&env, &[], |command| {
            match term {
                Some(term) => command.env("TERM", term),
                None => command.env_remove("TERM"),
            };
        });

        assert_eq!(code, Some(1), "{lines:?}");
        assert_eq!(
            lines,
            [
                format!("error: balai needs a terminal that can move the cursor ({named})"),
                "hint: run balai clean --dry-run to see what it would remove".to_owned(),
            ]
        );
    }
}

#[test]
fn a_flag_with_no_command_is_a_usage_error() {
    let output = Env::new().balai(&["--dry-run"]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stdout(&output).is_empty());
}

#[test]
fn help_and_version_need_no_terminal() {
    let help = Env::new().balai(&["--help"]);
    let version = Env::new().balai(&["--version"]);

    assert!(help.status.success());
    assert!(
        stdout(&help).contains("Run balai with no command to open the menu."),
        "{}",
        stdout(&help)
    );
    assert!(version.status.success());
    assert_eq!(
        stdout(&version),
        format!("balai {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn a_held_lock_stops_clean_with_a_red_error_and_a_faint_hint() {
    let env = Env::with_config(r#"scan_folders = ["~/projects"]"#);
    let _lock = env.hold_lock();

    let (code, lines) = clean_on_a_terminal(&env, |_| {});

    assert_eq!(code, Some(1), "{lines:?}");
    assert_eq!(
        lines,
        [
            "\x1b[31merror:\x1b[0m balai is already running",
            "\x1b[2mhint:\x1b[0m wait for it to finish, then try again",
        ]
    );
    assert!(!env.run_record().exists());
}

const NO_SCAN_FOLDERS: &str = "[targets.worktrees]\nidle_days = 3\n";

#[test]
fn a_setup_error_replaces_the_run_record_with_the_error_and_when_it_happened() {
    let env = Env::with_config(NO_SCAN_FOLDERS);
    fs::create_dir_all(env.run_record().parent().expect("a folder")).expect("record folder");
    fs::write(env.run_record(), "an earlier record\n").expect("an earlier record");

    let output = env.balai(&["clean"]);

    let lines = error_lines(&output);
    assert_eq!(output.status.code(), Some(1), "{lines:?}");
    assert_eq!(
        lines,
        [
            "error: the config at ~/.config/balai/config.toml doesn't say where to look (scan_folders)",
            "hint: add the folders that hold your repositories: scan_folders = [\"~/projects\"]",
        ]
    );
    let text = fs::read_to_string(env.run_record()).expect("a run record");
    let record: toml::Table = toml::from_str(&text).expect("a TOML run record");
    assert_eq!(
        record.keys().collect::<Vec<_>>(),
        ["at", "error", "run"],
        "{text}"
    );
    assert!(record["at"].is_datetime(), "{text}");
    assert_eq!(record["run"].as_str(), Some("interactive"), "{text}");
    assert_eq!(
        record["error"].as_str(),
        Some("the config at ~/.config/balai/config.toml doesn't say where to look (scan_folders)"),
        "{text}"
    );
}

#[test]
fn an_unattended_run_stopped_by_a_setup_error_is_recorded_as_unattended() {
    let env = Env::new();

    let output = env.balai(&["clean", "--unattended"]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = fs::read_to_string(env.run_record()).expect("a run record");
    let record: toml::Table = toml::from_str(&text).expect("a TOML run record");
    assert_eq!(record["run"].as_str(), Some("unattended"), "{text}");
    assert_eq!(
        record["error"].as_str(),
        Some("balai isn't set up yet: no config at ~/.config/balai/config.toml"),
        "{text}"
    );
}

#[test]
fn a_run_that_finds_the_lock_held_writes_no_run_record_whatever_the_config_holds() {
    let env = Env::with_config(NO_SCAN_FOLDERS);
    let _lock = env.hold_lock();

    for args in [&["clean"][..], &["clean", "--unattended"]] {
        let output = env.balai(args);

        assert!(
            stderr(&output).contains("balai is already running"),
            "{args:?}: {}",
            stderr(&output)
        );
        assert!(!env.run_record().exists(), "{args:?}");
    }
}

#[test]
fn a_dry_run_stopped_by_a_setup_error_writes_no_run_record() {
    let env = Env::with_config(NO_SCAN_FOLDERS);

    let output = env.balai(&["clean", "--dry-run"]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(!env.run_record().exists());
}

#[test]
fn a_mistyped_flag_exits_2_with_clap_styled_tip() {
    let pty = Pty::open();
    let mut command = Env::new().terminal_command(&["clean", "--dryrun"]);
    command.stdout(Stdio::null()).stderr(pty.stdio());

    let (status, error) = pty.run(command);

    assert_eq!(status.code(), Some(2), "{error}");
    assert!(
        error.starts_with(
            "\x1b[1m\x1b[31merror:\x1b[0m unexpected argument '\x1b[1m--dryrun\x1b[0m' found"
        ),
        "{error:?}"
    );
    assert!(
        error.contains("\x1b[1mtip:\x1b[0m a similar argument exists: '\x1b[1m--dry-run\x1b[0m'"),
        "{error:?}"
    );
}

#[test]
fn completion_prints_a_script_that_completes_the_commands_and_clean_s_flags() {
    for (shell, registers) in [
        ("zsh", "#compdef balai"),
        ("bash", "complete -F _balai"),
        ("fish", "complete -c balai"),
    ] {
        let output = Env::new().balai(&["completion", shell]);

        let script = stdout(&output);
        assert!(output.status.success(), "{shell}: {}", stderr(&output));
        assert!(script.contains(registers), "{shell}: {script}");
        for word in ["clean", "settings", "dry-run", "verbose", "repo"] {
            assert!(script.contains(word), "{shell} lacks {word}: {script}");
        }
        assert!(!script.contains("setup"), "{shell}: {script}");
    }
}

#[test]
fn completion_for_an_unknown_shell_is_a_usage_error() {
    let output = Env::new().balai(&["completion", "tcsh"]);

    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).starts_with("error: invalid value 'tcsh' for '<SHELL>'"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn unknown_command_fails() {
    assert!(!Env::new().balai(&["sweep"]).status.success());
}

#[test]
fn setup_is_an_unknown_command_with_no_alias_for_settings() {
    let output = Env::new().balai(&["setup"]);

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).starts_with("error: unrecognized subcommand 'setup'"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn help_on_a_terminal_styles_headings_and_literals_bold() {
    let pty = Pty::open();
    let mut command = Env::new().terminal_command(&["--help"]);
    command.stdout(pty.stdio()).stderr(Stdio::null());

    let (status, help) = pty.run(command);

    assert!(status.success(), "{help}");
    assert!(help.contains("\x1b[1mUsage:\x1b[0m"), "{help:?}");
    assert!(help.contains("\x1b[1mCommands:\x1b[0m"), "{help:?}");
    assert!(help.contains("\x1b[1mclean\x1b[0m"), "{help:?}");
    let plain = help.replace("\x1b[1m", "").replace("\x1b[0m", "");
    assert!(!plain.contains('\x1b'), "{help:?}");
}

#[test]
fn help_on_a_terminal_is_plain_with_no_color_clicolor_0_or_a_dumb_terminal() {
    for (name, value) in [("NO_COLOR", "1"), ("CLICOLOR", "0"), ("TERM", "dumb")] {
        let pty = Pty::open();
        let mut command = Env::new().terminal_command(&["--help"]);
        command
            .env(name, value)
            .stdout(pty.stdio())
            .stderr(Stdio::null());

        let (status, help) = pty.run(command);

        assert!(status.success(), "{help}");
        assert!(help.contains("Usage:"), "{help:?}");
        assert!(!help.contains('\x1b'), "{name}={value}: {help:?}");
    }
}

#[test]
fn a_usage_error_on_a_terminal_has_a_bold_red_error_label() {
    let pty = Pty::open();
    let mut command = Env::new().terminal_command(&["sweep"]);
    command.stdout(Stdio::null()).stderr(pty.stdio());

    let (status, error) = pty.run(command);

    assert_eq!(status.code(), Some(2), "{error}");
    assert!(error.contains("\x1b[1m\x1b[31merror:\x1b[0m"), "{error:?}");
}

#[test]
fn a_usage_error_follows_stderr_not_stdout() {
    let env = Env::new();
    let stderr = env.home().join("stderr.txt");
    let pty = Pty::open();
    let mut command = env.terminal_command(&["sweep"]);
    command
        .stdout(pty.stdio())
        .stderr(File::create(&stderr).expect("stderr file"));

    let (status, _) = pty.run(command);

    let error = fs::read_to_string(&stderr).expect("stderr");
    assert_eq!(status.code(), Some(2), "{error}");
    assert!(error.contains("error:"), "{error:?}");
    assert!(!error.contains('\x1b'), "{error:?}");
}
