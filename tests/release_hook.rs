use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const INTRO: &str = "# Changelog\n\nWhat each release changes.\n\n";
const OLDER_ENTRY: &str = "## [0.1.0-alpha.1](https://github.com/osrim/balai/releases/tag/v0.1.0-alpha.1) (2026-11-02)\n\nThe first alpha.\n";
const DRAFT: &str =
    "The first stable release.\n\n### Highlights\n\nbalai removes landed worktrees.\n";

struct Checkout {
    dir: TempDir,
}

impl Checkout {
    fn new(changelog: &str) -> Self {
        let checkout = Self {
            dir: tempfile::tempdir().expect("temp dir"),
        };
        fs::write(checkout.dir.path().join("CHANGELOG.md"), changelog).expect("changelog");
        checkout.git(&["init", "--quiet"]);
        checkout.commit();
        checkout
    }

    fn with_draft(self, draft: &str) -> Self {
        let head = self.git(&["rev-parse", "HEAD"]);
        fs::write(
            self.draft_path(),
            format!("<!-- drafted from {} -->\n{draft}", head.trim()),
        )
        .expect("draft");
        self
    }

    fn commit(&self) {
        self.git(&[
            "commit",
            "--quiet",
            "--allow-empty",
            "--message",
            "A change",
        ]);
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args([
                "-c",
                "user.name=Maintainer",
                "-c",
                "user.email=maintainer@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(self.dir.path())
            .output()
            .expect("run git");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).expect("git output")
    }

    fn draft_path(&self) -> PathBuf {
        self.dir.path().join("CHANGELOG.draft.md")
    }

    fn changelog(&self) -> String {
        fs::read_to_string(self.dir.path().join("CHANGELOG.md")).expect("changelog")
    }

    fn release(&self, version: &str, dry_run: bool) -> Output {
        let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release-hook.sh");
        Command::new("sh")
            .arg(hook)
            .arg("2026-12-10")
            .env("NEW_VERSION", version)
            .env("DRY_RUN", dry_run.to_string())
            .current_dir(self.dir.path())
            .output()
            .expect("run the release hook")
    }
}

fn changelog_with_unreleased(unreleased: &str) -> String {
    format!("{INTRO}## Unreleased\n{unreleased}\n{OLDER_ENTRY}")
}

#[test]
fn release_moves_the_draft_under_the_version_heading() {
    let checkout = Checkout::new(&changelog_with_unreleased("\n- A note.\n")).with_draft(DRAFT);

    let output = checkout.release("0.1.0", false);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        checkout.changelog(),
        format!(
            "{INTRO}## Unreleased\n\n## [0.1.0](https://github.com/osrim/balai/releases/tag/v0.1.0) (2026-12-10)\n\n{DRAFT}\n{OLDER_ENTRY}"
        )
    );
    assert!(!checkout.draft_path().exists());
}

#[test]
fn dry_run_writes_nothing() {
    let changelog = changelog_with_unreleased("");
    let checkout = Checkout::new(&changelog).with_draft(DRAFT);
    let draft = fs::read_to_string(checkout.draft_path()).unwrap();

    let output = checkout.release("0.1.0", true);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(checkout.changelog(), changelog);
    assert_eq!(fs::read_to_string(checkout.draft_path()).unwrap(), draft);
}

#[test]
fn missing_draft_stops_the_release_even_in_a_dry_run() {
    let changelog = changelog_with_unreleased("");
    let checkout = Checkout::new(&changelog);

    let output = checkout.release("0.1.0", true);

    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("/start-release 0.1.0"),
        "{output:?}"
    );
}

#[test]
fn draft_from_an_earlier_commit_stops_the_release_even_in_a_dry_run() {
    let changelog = changelog_with_unreleased("");
    let checkout = Checkout::new(&changelog).with_draft(DRAFT);
    checkout.commit();

    let output = checkout.release("0.1.0", true);

    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("/start-release 0.1.0"),
        "{output:?}"
    );
}

#[test]
fn empty_draft_stops_the_release() {
    let changelog = changelog_with_unreleased("");
    let checkout = Checkout::new(&changelog).with_draft("\n  \n");

    let output = checkout.release("0.1.0", false);

    assert!(!output.status.success(), "{output:?}");
    assert_eq!(checkout.changelog(), changelog);
}

#[test]
fn changelog_without_unreleased_stops_the_release() {
    let changelog = format!("{INTRO}{OLDER_ENTRY}");
    let checkout = Checkout::new(&changelog).with_draft(DRAFT);

    let output = checkout.release("0.1.0", false);

    assert!(!output.status.success(), "{output:?}");
    assert_eq!(checkout.changelog(), changelog);
    assert!(checkout.draft_path().exists());
}
