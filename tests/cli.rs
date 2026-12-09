mod pty;

use std::fs::{self, File};
use std::path::Path;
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

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_balai"));
        command
            .env("HOME", self.home())
            .env_remove("XDG_CONFIG_HOME");
        command
    }

    /// A command on a colour terminal, before the variable under test is set.
    fn terminal_command(&self, args: &[&str]) -> Command {
        let mut command = self.command();
        command
            .args(args)
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR")
            .env_remove("CLICOLOR_FORCE");
        command
    }

    fn balai(&self, args: &[&str]) -> Output {
        self.command().args(args).output().expect("balai runs")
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
    let output = Env::with_config(r#"roots = ["~/projects"]"#).balai(&["clean", "--dry-run"]);

    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn clean_dry_run_reads_the_config_in_xdg_config_home() {
    let env = Env::new();
    let config_home = tempfile::tempdir().expect("temp config home");
    write_config(config_home.path(), r#"roots = ["~/projects"]"#);

    let output = env
        .command()
        .env("XDG_CONFIG_HOME", config_home.path())
        .args(["clean", "--dry-run"])
        .output()
        .expect("balai runs");

    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn clean_dry_run_without_a_config_names_the_path_and_shows_an_example() {
    let env = Env::new();

    let output = env.balai(&["clean", "--dry-run"]);

    let expected_path = env.home().join(".config/balai/config.toml");
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains(&expected_path.display().to_string()),
        "{}",
        stderr(&output)
    );
    assert!(stderr(&output).contains("roots = ["), "{}", stderr(&output));
}

#[test]
fn clean_dry_run_with_an_invalid_config_points_at_the_problem() {
    let output = Env::with_config("roots = \"~/projects\"\n").balai(&["clean", "--dry-run"]);

    assert!(!output.status.success());
    assert!(stderr(&output).contains("line 1"), "{}", stderr(&output));
    assert!(stderr(&output).contains("roots"), "{}", stderr(&output));
}

#[test]
fn clean_without_dry_run_reports_a_missing_config_first() {
    let output = Env::new().balai(&["clean"]);

    assert!(!output.status.success());
    assert!(stderr(&output).contains("no config"), "{}", stderr(&output));
}

#[test]
fn clean_without_a_terminal_stops_and_suggests_a_dry_run() {
    let output = Env::with_config(r#"roots = ["~/projects"]"#).balai(&["clean"]);

    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("needs a terminal"),
        "{}",
        stderr(&output)
    );
    assert!(stderr(&output).contains("--dry-run"), "{}", stderr(&output));
}

#[test]
fn unknown_command_fails() {
    assert!(!Env::new().balai(&["sweep"]).status.success());
}

/// The parameters of each SGR sequence in `text`: `1` for `ESC[1m`.
fn sgr_codes(text: &str) -> Vec<&str> {
    text.split('\x1b')
        .skip(1)
        .filter_map(|rest| rest.strip_prefix('[')?.split_once('m'))
        .map(|(params, _)| params)
        .collect()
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
    assert!(
        sgr_codes(&help)
            .iter()
            .all(|code| ["1", "0"].contains(code)),
        "{help:?}"
    );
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
