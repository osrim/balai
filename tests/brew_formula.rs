use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const ARM_SHA: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const INTEL_SHA: &str = "2222222222222222222222222222222222222222222222222222222222222222";

fn formula(version: &str, checksums: &str) -> Output {
    let dist = TempDir::new().expect("temp dir");
    let path = dist.path().join("checksums.txt");
    fs::write(&path, checksums).expect("checksums.txt");
    Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/brew-formula.sh"))
        .arg(version)
        .arg(&path)
        .output()
        .expect("run the formula script")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn the_formula_installs_the_archive_for_each_architecture() {
    let output = formula(
        "0.1.0",
        &format!(
            "{ARM_SHA}  balai-aarch64-apple-darwin.tar.gz\n{INTEL_SHA}  balai-x86_64-apple-darwin.tar.gz\n"
        ),
    );

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        stdout(&output),
        format!(
            r##"class Balai < Formula
  desc "Cleans up what software development leaves on a developer's Mac"
  homepage "https://github.com/osrim/balai"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/osrim/balai/releases/download/v0.1.0/balai-aarch64-apple-darwin.tar.gz"
      sha256 "{ARM_SHA}"
    else
      url "https://github.com/osrim/balai/releases/download/v0.1.0/balai-x86_64-apple-darwin.tar.gz"
      sha256 "{INTEL_SHA}"
    end
  end

  def install
    bin.install "balai"
    generate_completions_from_executable(bin/"balai", "completion")
  end

  test do
    assert_equal "balai #{{version}}\n", shell_output("#{{bin}}/balai --version")
  end
end
"##
        )
    );
}

#[test]
fn a_prerelease_formula_states_its_version() {
    let output = formula(
        "0.1.0-alpha.1",
        &format!(
            "{ARM_SHA}  balai-aarch64-apple-darwin.tar.gz\n{INTEL_SHA}  balai-x86_64-apple-darwin.tar.gz\n"
        ),
    );

    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout(&output).contains(
            "  homepage \"https://github.com/osrim/balai\"\n  version \"0.1.0-alpha.1\"\n  license \"AGPL-3.0-only\"\n"
        ),
        "{output:?}"
    );
}

#[test]
fn checksums_without_an_architecture_fail() {
    let output = formula(
        "0.1.0",
        &format!("{ARM_SHA}  balai-aarch64-apple-darwin.tar.gz\n"),
    );

    assert!(!output.status.success(), "{output:?}");
    assert_eq!(stdout(&output), "");
    assert!(
        stderr(&output).contains("has no checksum for balai-x86_64-apple-darwin.tar.gz"),
        "{output:?}"
    );
}
