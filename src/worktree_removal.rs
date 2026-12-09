use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::git;
use crate::identity::Identity;
use crate::landed;
use crate::safety;
use crate::worktrees;

/// What allowed the removal. It decides whether git may force it and what happens to the branch.
#[derive(Clone, Copy)]
pub enum Authorization<'a> {
    /// Never forced; deletes the branch unless it is protected (D35) or moved since the plan.
    Landed { default_branch: Option<&'a str> },
    /// Keeps the branch; forced only when the person confirmed discarding files or submodules.
    Reviewed { confirmed: &'a Losses },
}

#[derive(Debug)]
pub enum Outcome {
    Removed,
    /// The worktree is gone, but its landed branch stayed, for the reason given.
    RemovedKeepingBranch(anyhow::Error),
    /// Nothing changed on disk, for the reason given.
    Kept(anyhow::Error),
}

/// Something that makes git refuse `git worktree remove` without `--force`.
#[derive(Clone, Copy)]
pub enum Refusal {
    HasChanges,
    HasSubmodules,
}

impl Refusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::HasChanges => "has changes",
            Self::HasSubmodules => "has submodules",
        }
    }

    pub fn applies(self, worktree: &Path, git_dir: &Path) -> Result<bool> {
        match self {
            Self::HasChanges => has_changes(worktree),
            Self::HasSubmodules => has_submodules(worktree, git_dir),
        }
    }
}

fn has_changes(worktree: &Path) -> Result<bool> {
    let status = git::output(git::at(worktree).args([
        "--no-optional-locks",
        "status",
        "--porcelain",
        "--untracked-files=normal",
        "--ignore-submodules=none",
    ]))?;
    Ok(!status.is_empty())
}

/// Mirrors the check behind git refusing `worktree remove` without `--force`.
fn has_submodules(worktree: &Path, git_dir: &Path) -> Result<bool> {
    match fs::metadata(git_dir.join("modules")) {
        Ok(metadata) if metadata.is_dir() => return Ok(true),
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let index = git::output(git::at(worktree).args(["ls-files", "--stage", "-z"]))?;
    let gitlinks = index
        .split(|byte| *byte == 0)
        .filter(|entry| entry.starts_with(b"160000 "))
        .filter_map(|entry| {
            let tab = entry.iter().position(|byte| *byte == b'\t')?;
            Some(OsStr::from_bytes(&entry[tab + 1..]))
        });
    for gitlink in gitlinks {
        match fs::symlink_metadata(worktree.join(gitlink).join(".git")) {
            Ok(_) => return Ok(true),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(false)
}

/// What a forced removal would discard, read when the person chooses Delete.
pub struct Losses {
    status: Vec<u8>,
    submodules: bool,
}

impl Losses {
    pub fn read(worktree: &Path) -> Result<Self> {
        let git_dir = worktrees::git_dir(worktree)?;
        Ok(Self {
            status: status(worktree)?,
            submodules: has_submodules(worktree, &git_dir)?,
        })
    }

    pub fn status(&self) -> &[u8] {
        &self.status
    }

    pub fn submodules(&self) -> bool {
        self.submodules
    }

    fn need_force(&self) -> bool {
        !self.status.is_empty() || self.submodules
    }
}

/// The `git status` entries that a forced removal discards.
pub fn status(worktree: &Path) -> Result<Vec<u8>> {
    git::output(git::at(worktree).args([
        "--no-optional-locks",
        "status",
        "--porcelain",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ]))
}

/// Removes one planned worktree: the `$HOME` check and the recheck against the plan on the
/// resolved path, then `git worktree remove` on that path, then the branch for a landed one.
pub fn remove(planned: &Identity, authorization: Authorization<'_>, home: &Path) -> Outcome {
    let confirmed = match authorization {
        Authorization::Landed { .. } => None,
        Authorization::Reviewed { confirmed } => Some(confirmed),
    };
    if let Err(error) = remove_worktree(planned, home, confirmed) {
        return Outcome::Kept(error);
    }
    match authorization {
        Authorization::Reviewed { .. } => Outcome::Removed,
        Authorization::Landed { default_branch } => {
            match delete_landed_branch(planned, default_branch) {
                Ok(()) => Outcome::Removed,
                Err(error) => Outcome::RemovedKeepingBranch(error),
            }
        }
    }
}

fn remove_worktree(planned: &Identity, home: &Path, confirmed: Option<&Losses>) -> Result<()> {
    let path = safety::removable(&planned.path, home)?;
    ensure_unchanged_since_plan(&path, planned)?;
    let mut remove = git::at(&planned.repo);
    remove.args(["worktree", "remove"]);
    if let Some(confirmed) = confirmed.filter(|confirmed| confirmed.need_force()) {
        if status(&path)? != confirmed.status {
            bail!("its uncommitted files changed after you confirmed, so balai kept this worktree");
        }
        remove.arg("--force");
    }
    git::output(remove.arg(&path))?;
    Ok(())
}

fn ensure_unchanged_since_plan(worktree: &Path, planned: &Identity) -> Result<()> {
    let head = git::query(git::at(worktree).args(["rev-parse", "--verify", "--quiet", "HEAD"]))?;
    if head.as_deref().map(<[u8]>::trim_ascii_end) != planned.head.as_deref().map(str::as_bytes) {
        bail!("HEAD moved since the plan, so balai kept this worktree");
    }
    let checked_out = git::query(git::at(worktree).args(["symbolic-ref", "-q", "HEAD"]))?;
    if checked_out.as_deref().map(<[u8]>::trim_ascii_end) != planned.reference.as_deref() {
        bail!("the checked-out branch changed since the plan, so balai kept this worktree");
    }
    Ok(())
}

fn delete_landed_branch(planned: &Identity, default_branch: Option<&str>) -> Result<()> {
    if let Some(branch) = planned.display_branch()
        && !landed::is_default_branch(&branch, default_branch)
        && let (Some(reference), Some(head)) = (&planned.reference, &planned.head)
    {
        delete_branch_at(&planned.repo, reference, head)?;
    }
    Ok(())
}

fn delete_branch_at(repo: &Path, reference: &[u8], head: &str) -> Result<()> {
    let branch = reference
        .strip_prefix(b"refs/heads/")
        .context("kept a branch that isn't under refs/heads")?;
    let name = String::from_utf8_lossy(branch);
    let checked_out_in = git::output(
        git::at(repo)
            .args(["for-each-ref", "--format=%(worktreepath)"])
            .arg(OsStr::from_bytes(reference)),
    )?;
    let checked_out_in = checked_out_in.trim_ascii();
    if !checked_out_in.is_empty() {
        bail!(
            "kept the branch {name}, checked out in {}",
            String::from_utf8_lossy(checked_out_in)
        );
    }
    if let Some(admin_dir) = paused_operation_using(repo, reference, branch)
        .with_context(|| format!("kept the branch {name}"))?
    {
        bail!(
            "kept the branch {name}, used by a rebase or bisect in {}",
            admin_dir.display()
        );
    }
    git::output(
        git::at(repo)
            .args(["update-ref", "--no-deref", "-d"])
            .arg(OsStr::from_bytes(reference))
            .arg(head),
    )
    .with_context(|| format!("kept the branch {name}"))?;
    remove_branch_config(repo, branch)
        .with_context(|| format!("deleted the branch {name}, but kept its config"))
}

/// Mirrors the rebase and bisect checks behind `git branch -D` refusing a branch in use.
fn paused_operation_using(repo: &Path, reference: &[u8], branch: &[u8]) -> Result<Option<PathBuf>> {
    for admin_dir in admin_dirs(repo)? {
        if pauses_on(&admin_dir, reference, branch)? {
            return Ok(Some(admin_dir));
        }
    }
    Ok(None)
}

fn admin_dirs(repo: &Path) -> Result<Vec<PathBuf>> {
    let common_dir = worktrees::common_dir(repo)?;
    let mut admin_dirs = vec![common_dir.clone()];
    match fs::read_dir(common_dir.join("worktrees")) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    admin_dirs.push(entry.path());
                }
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(admin_dirs)
}

fn pauses_on(admin_dir: &Path, reference: &[u8], branch: &[u8]) -> Result<bool> {
    Ok(
        first_line(&admin_dir.join("rebase-merge/head-name"))?.as_deref() == Some(reference)
            || first_line(&admin_dir.join("rebase-apply/head-name"))?.as_deref() == Some(reference)
            || first_line(&admin_dir.join("BISECT_START"))?.as_deref() == Some(branch)
            || read_if_present(&admin_dir.join("rebase-merge/update-refs"))?.is_some_and(|refs| {
                refs.split(|byte| *byte == b'\n')
                    .any(|line| line == reference)
            }),
    )
}

fn first_line(path: &Path) -> Result<Option<Vec<u8>>> {
    Ok(read_if_present(path)?.map(|contents| {
        contents
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default()
            .to_vec()
    }))
}

fn read_if_present(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("can't read {}", path.display())),
    }
}

fn remove_branch_config(repo: &Path, branch: &[u8]) -> Result<()> {
    let names =
        git::output(git::at(repo).args(["config", "--local", "--name-only", "--list", "-z"]))?;
    let section = [b"branch.", branch].concat();
    if names.split(|byte| *byte == 0).any(|name| {
        name.rsplitn(2, |byte| *byte == b'.')
            .nth(1)
            .is_some_and(|name_section| name_section == section)
    }) {
        git::output(
            git::at(repo)
                .args(["config", "--local", "--remove-section"])
                .arg(OsStr::from_bytes(&section)),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::thread;

    use crate::test_support::{
        Fixture, NON_UTF8_REF, SUBMODULE, commit, git, git_command, init_submodules, text,
        worktree_on_non_utf8_branch,
    };

    const LANDED: Authorization<'static> = Authorization::Landed {
        default_branch: None,
    };

    /// The identity `git worktree list` gives `worktree` now.
    fn planned(fixture: &Fixture, worktree: &Path) -> Identity {
        let reference = git_command(worktree, &["symbolic-ref", "-q", "HEAD"])
            .output()
            .unwrap()
            .stdout;
        Identity {
            path: worktree.to_owned(),
            repo: fixture.repo.clone(),
            head: Some(git(worktree, &["rev-parse", "HEAD"]).trim().to_owned()),
            reference: Some(reference.trim_ascii_end().to_vec()).filter(|r| !r.is_empty()),
        }
    }

    /// A second worktree on the branch `worktree` has checked out.
    fn share_branch(fixture: &Fixture, worktree: &Path, name: &str) -> PathBuf {
        let path = fixture.home.join("worktrees").join(name);
        let reference = git(worktree, &["symbolic-ref", "HEAD"]);
        let branch = &reference.trim()["refs/heads/".len()..];
        git(
            &fixture.repo,
            &["worktree", "add", "-q", "--force", &text(&path), branch],
        );
        path
    }

    fn pause_rebase(worktree: &Path, args: &[&str]) {
        let stopped = git_command(
            worktree,
            &[&["rebase", "-q", "--exec", "false"], args].concat(),
        )
        .output()
        .unwrap();
        assert!(!stopped.status.success(), "the rebase did not pause");
    }

    fn has_ref(repo: &Path, reference: &[u8]) -> bool {
        let status = git_command(repo, &["show-ref", "--verify", "--quiet"])
            .arg(OsStr::from_bytes(reference))
            .status()
            .unwrap();
        assert!(matches!(status.code(), Some(0 | 1)), "{status}");
        status.success()
    }

    fn kept_branch(outcome: Outcome) -> String {
        match outcome {
            Outcome::RemovedKeepingBranch(error) => format!("{error:#}"),
            outcome => panic!("expected a removal that kept the branch, got {outcome:?}"),
        }
    }

    fn kept(outcome: Outcome) -> String {
        match outcome {
            Outcome::Kept(error) => format!("{error:#}"),
            outcome => panic!("expected the worktree kept, got {outcome:?}"),
        }
    }

    #[test]
    fn landed_removal_deletes_the_worktree_and_its_branch() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");

        let outcome = remove(&planned(&fixture, &worktree), LANDED, &fixture.home);

        assert!(matches!(outcome, Outcome::Removed), "{outcome:?}");
        assert!(!worktree.exists());
        assert!(!fixture.has_branch("feature"));
    }

    #[test]
    fn landed_removal_is_never_forced() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let identity = planned(&fixture, &worktree);
        fs::write(worktree.join("notes.txt"), "new since the plan\n").unwrap();

        let error = kept(remove(&identity, LANDED, &fixture.home));

        assert!(error.contains("git failed"), "{error}");
        assert!(worktree.join("notes.txt").exists());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn landed_removal_keeps_a_worktree_with_submodules() {
        let fixture = Fixture::new();
        fixture.commit_submodule();
        let worktree = fixture.worktree("feature");
        init_submodules(&worktree);

        let error = kept(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

        assert!(error.contains("submodules"), "{error}");
        assert!(worktree.join(SUBMODULE).join("library.txt").exists());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn landed_removal_keeps_the_branch_the_repository_compares_with() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("trunk");
        let landed = Authorization::Landed {
            default_branch: Some("refs/remotes/origin/trunk"),
        };

        let outcome = remove(&planned(&fixture, &worktree), landed, &fixture.home);

        assert!(matches!(outcome, Outcome::Removed), "{outcome:?}");
        assert!(!worktree.exists());
        assert!(fixture.has_branch("trunk"));
    }

    #[test]
    fn refuses_a_path_outside_home() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let elsewhere = tempfile::tempdir().unwrap();

        let error = kept(remove(
            &planned(&fixture, &worktree),
            LANDED,
            elsewhere.path(),
        ));

        assert!(error.contains("outside your home folder"), "{error}");
        assert!(worktree.exists());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_worktree_whose_head_moved_since_the_plan() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let identity = planned(&fixture, &worktree);
        commit(&worktree, "work.txt", "work");

        let error = kept(remove(&identity, LANDED, &fixture.home));

        assert!(error.contains("HEAD moved"), "{error}");
        assert!(worktree.exists());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_worktree_whose_branch_changed_since_the_plan() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let identity = planned(&fixture, &worktree);
        git(&worktree, &["switch", "-q", "-c", "other"]);

        let error = kept(remove(&identity, LANDED, &fixture.home));

        assert!(error.contains("branch changed"), "{error}");
        assert!(worktree.exists());
        assert!(fixture.has_branch("feature"));
    }

    /// Runs `change` on the repository while the branch check waits on reading BISECT_START,
    /// after git removed the worktree, as another process could.
    fn while_the_branch_check_waits(fixture: &Fixture, change: &'static [&'static str]) {
        let bisect_start = fixture.repo.join(".git/BISECT_START");
        let made = Command::new("mkfifo").arg(&bisect_start).status().unwrap();
        assert!(made.success());
        let repo = fixture.repo.clone();
        thread::spawn(move || {
            let fifo = fs::OpenOptions::new().write(true).open(bisect_start);
            git(&repo, change);
            drop(fifo);
        });
    }

    #[test]
    fn keeps_and_reports_a_branch_whose_tip_moved() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let identity = planned(&fixture, &worktree);
        commit(&fixture.repo, "later.txt", "later");
        while_the_branch_check_waits(&fixture, &["branch", "-f", "feature", "main"]);

        let error = kept_branch(remove(&identity, LANDED, &fixture.home));

        assert!(error.contains("kept the branch feature"), "{error}");
        assert!(!worktree.exists());
        assert_eq!(
            git(&fixture.repo, &["rev-parse", "feature"]),
            git(&fixture.repo, &["rev-parse", "main"])
        );
    }

    #[test]
    fn keeps_a_branch_checked_out_in_another_worktree() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let other = share_branch(&fixture, &worktree, "other");

        let error = kept_branch(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

        assert!(error.contains("checked out in"), "{error}");
        assert!(error.contains(&text(&other)), "{error}");
        assert!(!worktree.exists());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_non_utf8_branch_checked_out_in_another_worktree() {
        let Some((fixture, worktree)) = worktree_on_non_utf8_branch() else {
            return;
        };
        let other = fixture.home.join("worktrees/other");
        let added = git_command(&fixture.repo, &["worktree", "add", "-q", "--force"])
            .arg(&other)
            .arg(OsStr::from_bytes(&NON_UTF8_REF[b"refs/heads/".len()..]))
            .status()
            .unwrap();
        assert!(added.success());

        let error = kept_branch(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

        assert!(error.contains("checked out in"), "{error}");
        assert!(!worktree.exists());
        assert!(has_ref(&fixture.repo, NON_UTF8_REF));
    }

    #[test]
    fn deletes_a_symbolic_ref_without_deleting_its_target() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        git(&fixture.repo, &["branch", "target", "feature"]);
        while_the_branch_check_waits(
            &fixture,
            &["symbolic-ref", "refs/heads/feature", "refs/heads/target"],
        );

        let outcome = remove(&planned(&fixture, &worktree), LANDED, &fixture.home);

        assert!(matches!(outcome, Outcome::Removed), "{outcome:?}");
        assert!(!fixture.has_branch("feature"));
        assert!(fixture.has_branch("target"));
    }

    #[test]
    fn keeps_a_branch_that_a_paused_rebase_uses() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "second", "second");
        let rebasing = share_branch(&fixture, &worktree, "rebasing");
        pause_rebase(&rebasing, &["HEAD~1"]);

        let error = kept_branch(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

        assert!(error.contains("rebase or bisect"), "{error}");
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_branch_that_a_paused_rebase_will_update() {
        let fixture = Fixture::new();
        let top = fixture.worktree("top");
        commit(&top, "second", "second");
        git(&fixture.repo, &["branch", "feature", "top"]);
        commit(&top, "third", "third");
        pause_rebase(&top, &["--update-refs", "main"]);
        let worktree = fixture.home.join("worktrees/feature");
        git(
            &fixture.repo,
            &[
                "worktree",
                "add",
                "-q",
                "--force",
                &text(&worktree),
                "feature",
            ],
        );

        let error = kept_branch(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

        assert!(error.contains("rebase or bisect"), "{error}");
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_branch_that_a_bisect_started_from() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "second", "second");
        commit(&worktree, "third", "third");
        let bisecting = share_branch(&fixture, &worktree, "bisecting");
        git(&bisecting, &["bisect", "start", "HEAD", "HEAD~2"]);

        let error = kept_branch(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

        assert!(error.contains("rebase or bisect"), "{error}");
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn reviewed_removal_keeps_the_branch() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let losses = Losses::read(&worktree).unwrap();

        let outcome = remove(
            &planned(&fixture, &worktree),
            Authorization::Reviewed { confirmed: &losses },
            &fixture.home,
        );

        assert!(matches!(outcome, Outcome::Removed), "{outcome:?}");
        assert!(!worktree.exists());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn reviewed_removal_of_a_clean_worktree_is_not_forced() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let losses = Losses::read(&worktree).unwrap();
        fs::write(worktree.join("late.txt"), "late\n").unwrap();

        let error = kept(remove(
            &planned(&fixture, &worktree),
            Authorization::Reviewed { confirmed: &losses },
            &fixture.home,
        ));

        assert!(error.contains("git failed"), "{error}");
        assert!(worktree.join("late.txt").exists());
    }

    #[test]
    fn reviewed_removal_forces_only_the_confirmed_changes() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let losses = Losses::read(&worktree).unwrap();
        fs::write(worktree.join("late.txt"), "late\n").unwrap();

        let error = kept(remove(
            &planned(&fixture, &worktree),
            Authorization::Reviewed { confirmed: &losses },
            &fixture.home,
        ));

        assert!(error.contains("changed after you confirmed"), "{error}");
        assert!(worktree.join("late.txt").exists());
    }

    #[test]
    fn reviewed_removal_forces_confirmed_submodules() {
        let fixture = Fixture::new();
        fixture.commit_submodule();
        let worktree = fixture.worktree("feature");
        init_submodules(&worktree);
        let losses = Losses::read(&worktree).unwrap();
        assert!(losses.submodules());

        let outcome = remove(
            &planned(&fixture, &worktree),
            Authorization::Reviewed { confirmed: &losses },
            &fixture.home,
        );

        assert!(matches!(outcome, Outcome::Removed), "{outcome:?}");
        assert!(!worktree.exists());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn refusals_name_changes_and_submodules_as_git_refuses_them() {
        let fixture = Fixture::new();
        fixture.commit_submodule();
        let worktree = fixture.worktree("feature");
        let git_dir = crate::worktrees::git_dir(&worktree).unwrap();
        let applies = |refusal: Refusal| refusal.applies(&worktree, &git_dir).unwrap();
        assert!(!applies(Refusal::HasChanges));
        assert!(!applies(Refusal::HasSubmodules));

        init_submodules(&worktree);
        fs::write(worktree.join("notes.txt"), "new\n").unwrap();

        assert!(applies(Refusal::HasChanges));
        assert!(applies(Refusal::HasSubmodules));
        assert_eq!(Refusal::HasChanges.reason(), "has changes");
        assert_eq!(Refusal::HasSubmodules.reason(), "has submodules");
    }
}
