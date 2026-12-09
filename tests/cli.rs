use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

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
