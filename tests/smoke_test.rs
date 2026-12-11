use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

fn smoke_test(balai: &Path, version: &str) -> Output {
    Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/smoke-test.sh"))
        .arg(balai)
        .arg(version)
        .output()
        .expect("run the smoke test")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn the_built_binary_passes() {
    let output = smoke_test(
        Path::new(env!("CARGO_BIN_EXE_balai")),
        env!("CARGO_PKG_VERSION"),
    );

    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn a_binary_of_another_version_fails() {
    let output = smoke_test(Path::new(env!("CARGO_BIN_EXE_balai")), "9.9.9");

    assert!(!output.status.success(), "{output:?}");
    assert!(
        stderr(&output).contains(&format!(
            "printed balai {}, not balai 9.9.9",
            env!("CARGO_PKG_VERSION")
        )),
        "{output:?}"
    );
}

#[test]
fn a_binary_that_lists_no_merged_worktree_fails() {
    let dir = TempDir::new().expect("temp dir");
    let balai = dir.path().join("balai");
    fs::write(&balai, "#!/bin/sh\necho 'balai 1.2.3'\n").expect("fake balai");
    fs::set_permissions(&balai, fs::Permissions::from_mode(0o755)).expect("make executable");

    let output = smoke_test(&balai, "1.2.3");

    assert!(!output.status.success(), "{output:?}");
    assert!(
        stderr(&output).contains("didn't list the merged worktree"),
        "{output:?}"
    );
}
