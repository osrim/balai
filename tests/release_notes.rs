use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const CHANGELOG: &str = "\
# Changelog

What each release changes.

## Unreleased

## [0.1.0](https://github.com/osrim/balai/releases/tag/v0.1.0) (2026-12-20)

The first stable release.

### Highlights

balai removes landed worktrees.

## [0.1.0-alpha.1](https://github.com/osrim/balai/releases/tag/v0.1.0-alpha.1) (2026-12-10)

The first alpha.
";

fn notes(cargo_version: &str, tag: &str) -> Output {
    let checkout = TempDir::new().expect("temp dir");
    fs::write(
        checkout.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"balai\"\nversion = \"{cargo_version}\"\n\n[dependencies]\nclap = {{ version = \"4.6.10\" }}\n"
        ),
    )
    .expect("Cargo.toml");
    fs::write(checkout.path().join("CHANGELOG.md"), CHANGELOG).expect("changelog");
    Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release-notes.sh"))
        .arg(tag)
        .current_dir(checkout.path())
        .output()
        .expect("run the release notes script")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn notes_are_the_changelog_entry_and_a_pointer_to_install() {
    let output = notes("0.1.0", "v0.1.0");

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        stdout(&output),
        "\
The first stable release.

### Highlights

balai removes landed worktrees.

See [Install](https://github.com/osrim/balai/blob/v0.1.0/README.md#install) in the README.
"
    );
}

#[test]
fn a_tag_that_differs_from_the_cargo_version_fails() {
    let output = notes("0.1.0", "v0.2.0");

    assert!(!output.status.success(), "{output:?}");
    assert_eq!(stdout(&output), "");
    assert!(
        stderr(&output).contains("Cargo.toml has version 0.1.0, but the tag is v0.2.0"),
        "{output:?}"
    );
}

#[test]
fn a_version_without_a_changelog_entry_fails() {
    let output = notes("0.1.0-alpha.2", "v0.1.0-alpha.2");

    assert!(!output.status.success(), "{output:?}");
    assert_eq!(stdout(&output), "");
    assert!(
        stderr(&output).contains("CHANGELOG.md has no entry for 0.1.0-alpha.2"),
        "{output:?}"
    );
}

#[test]
fn a_prerelease_entry_is_not_the_stable_entry() {
    let output = notes("0.1.0-alpha.1", "v0.1.0-alpha.1");

    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout(&output).starts_with("The first alpha.\n\nSee [Install]"),
        "{output:?}"
    );
}
