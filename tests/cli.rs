use std::process::{Command, Output};

fn balai(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_balai"))
        .args(args)
        .output()
        .expect("balai runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn help_lists_the_clean_command() {
    let output = balai(&["--help"]);

    assert!(output.status.success());
    assert!(stdout(&output).contains("clean"));
}

#[test]
fn clean_help_shows_the_dry_run_flag() {
    let output = balai(&["clean", "--help"]);

    assert!(output.status.success());
    assert!(stdout(&output).contains("--dry-run"));
}

#[test]
fn clean_dry_run_succeeds() {
    assert!(balai(&["clean", "--dry-run"]).status.success());
}

#[test]
fn clean_without_dry_run_refuses_until_removal_exists() {
    let output = balai(&["clean"]);

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--dry-run"));
}

#[test]
fn unknown_command_fails() {
    assert!(!balai(&["sweep"]).status.success());
}
