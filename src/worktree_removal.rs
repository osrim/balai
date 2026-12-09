use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::git;
use crate::identity::{Change, Identity};
use crate::safety;
use crate::worktrees;

/// What allowed the removal. It decides whether git may force it and what happens to the branch.
#[derive(Clone, Copy)]
pub enum Authorization<'a> {
    /// Never forced; deletes the branch unless the plan keeps it, or it moved or is in use since.
    Landed { keeps_branch: bool },
    /// Keeps the branch; forced only when the person confirmed discarding files or submodules.
    Reviewed { confirmed: &'a Losses },
}

#[derive(Debug)]
pub enum Outcome {
    /// The worktree is gone; a landed removal names the branch it deleted, if any.
    Removed { deleted_branch: Option<String> },
    /// The worktree is gone, but deleting its landed branch failed, for the reason given.
    RemovedWithBranchError(anyhow::Error),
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
    Ok(has_module_store(git_dir)?
        || !initialized_submodules(worktree, &staged(worktree)?)?.is_empty())
}

/// Whether the worktree's git directory holds submodule repositories.
fn has_module_store(git_dir: &Path) -> Result<bool> {
    match fs::metadata(git_dir.join("modules")) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Every index entry as its mode, object, stage and path.
fn staged(worktree: &Path) -> Result<Vec<u8>> {
    git::output(git::at(worktree).args(["ls-files", "--stage", "-z"]))
}

/// The submodules among the `staged` entries whose repository is checked out.
fn initialized_submodules(worktree: &Path, staged: &[u8]) -> Result<Vec<PathBuf>> {
    let gitlinks = staged
        .split(|byte| *byte == 0)
        .filter(|entry| entry.starts_with(b"160000 "))
        .filter_map(|entry| {
            let tab = entry.iter().position(|byte| *byte == b'\t')?;
            Some(worktree.join(OsStr::from_bytes(&entry[tab + 1..])))
        });
    let mut initialized = Vec::new();
    for gitlink in gitlinks {
        match fs::symlink_metadata(gitlink.join(".git")) {
            Ok(_) => initialized.push(gitlink),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(initialized)
}

/// What a forced removal would discard, read when the person chooses Delete.
#[derive(PartialEq)]
pub struct Losses {
    status: Vec<u8>,
    staged: Vec<u8>,
    contents: u64,
    in_no_branch: usize,
    module_store: Option<u64>,
    initialized_submodules: Vec<PathBuf>,
}

impl Losses {
    pub fn read(planned: &Identity) -> Result<Self> {
        let worktree = &planned.path;
        let git_dir = worktrees::git_dir(worktree)?;
        let status = status(worktree)?;
        let in_no_branch = if planned.branch_bytes().is_none() && planned.head.is_some() {
            commits_in_no_branch(worktree)?
        } else {
            0
        };
        let staged = staged(worktree)?;
        Ok(Self {
            contents: contents(worktree, &status)?,
            status,
            in_no_branch,
            module_store: module_store(&git_dir)?,
            initialized_submodules: initialized_submodules(worktree, &staged)?,
            staged,
        })
    }

    pub fn status(&self) -> &[u8] {
        &self.status
    }

    pub fn in_no_branch(&self) -> usize {
        self.in_no_branch
    }

    pub fn submodules(&self) -> bool {
        self.module_store.is_some() || !self.initialized_submodules.is_empty()
    }

    /// git refuses a plain removal of a worktree with uncommitted files or submodules.
    fn need_force(&self) -> bool {
        !self.status.is_empty() || self.submodules()
    }

    /// A plain removal needs only the commits in no branch rechecked, since git refuses the rest.
    fn changed_since(&self, confirmed: &Self) -> bool {
        if confirmed.need_force() {
            self != confirmed
        } else {
            self.in_no_branch != confirmed.in_no_branch
        }
    }
}

fn commits_in_no_branch(worktree: &Path) -> Result<usize> {
    let output = git::output(git::at(worktree).args([
        "rev-list",
        "--count",
        "HEAD",
        "--not",
        "--remotes",
        "--branches",
    ]))?;
    String::from_utf8_lossy(output.trim_ascii_end())
        .parse()
        .context("git rev-list printed an unexpected count")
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

/// The `status` entries as `(x, y, path)`; a rename or copy is followed by its original path.
pub fn entries(status: &[u8]) -> impl Iterator<Item = (u8, u8, &[u8])> {
    let mut entries = status.split(|byte| *byte == 0);
    std::iter::from_fn(move || {
        loop {
            let [x, y, b' ', path @ ..] = entries.next()? else {
                continue;
            };
            if [x, y].iter().any(|code| matches!(code, b'R' | b'C')) {
                entries.next();
            }
            return Some((*x, *y, path));
        }
    })
}

/// Hashes what a forced removal discards, so an edit that leaves the status as it was still shows.
fn contents(worktree: &Path, status: &[u8]) -> Result<u64> {
    let mut hasher = DefaultHasher::new();
    for (_, _, path) in entries(status) {
        hash_tree(&worktree.join(OsStr::from_bytes(path)), &mut hasher)?;
    }
    Ok(hasher.finish())
}

fn hash_tree(path: &Path, hasher: &mut DefaultHasher) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            hasher.write_u8(0);
            return Ok(());
        }
        Err(error) => return Err(error).with_context(|| format!("can't read {}", path.display())),
    };
    metadata.mode().hash(hasher);
    if metadata.is_symlink() {
        fs::read_link(path)?.hash(hasher);
    } else if metadata.is_dir() {
        let mut children = fs::read_dir(path)?
            .map(|child| Ok(child?.path()))
            .collect::<Result<Vec<_>>>()?;
        children.sort();
        for child in children {
            child.file_name().hash(hasher);
            hash_tree(&child, hasher)?;
        }
    } else if metadata.is_file() {
        // A pipe, socket or device holds no file data, and opening a pipe can block.
        io::copy(&mut File::open(path)?, &mut HashWriter(hasher))?;
    }
    Ok(())
}

/// Hashes the module store's metadata, never its files, so an added or removed repository or a moved ref shows.
fn module_store(git_dir: &Path) -> Result<Option<u64>> {
    if !has_module_store(git_dir)? {
        return Ok(None);
    }
    let mut hasher = DefaultHasher::new();
    hash_metadata(&git_dir.join("modules"), &mut hasher)?;
    Ok(Some(hasher.finish()))
}

fn hash_metadata(folder: &Path, hasher: &mut DefaultHasher) -> Result<()> {
    let mut children = fs::read_dir(folder)?
        .map(|child| Ok(child?.path()))
        .collect::<Result<Vec<_>>>()?;
    children.sort();
    for child in children {
        let metadata = fs::symlink_metadata(&child)?;
        child.hash(hasher);
        metadata.mode().hash(hasher);
        if metadata.is_dir() {
            hash_metadata(&child, hasher)?;
        } else {
            (
                metadata.ino(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec(),
            )
                .hash(hasher);
        }
    }
    Ok(())
}

struct HashWriter<'a>(&'a mut DefaultHasher);

impl io::Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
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
        Authorization::Landed {
            keeps_branch: false,
        } => match delete_landed_branch(planned) {
            Ok(deleted_branch) => Outcome::Removed { deleted_branch },
            Err(error) => Outcome::RemovedWithBranchError(error),
        },
        Authorization::Landed { keeps_branch: true } | Authorization::Reviewed { .. } => {
            Outcome::Removed {
                deleted_branch: None,
            }
        }
    }
}

fn remove_worktree(planned: &Identity, home: &Path, confirmed: Option<&Losses>) -> Result<()> {
    let path = safety::removable(&planned.path, home)?;
    ensure_unchanged_since_plan(&path, planned)?;
    if let Some(confirmed) = confirmed
        && Losses::read(planned)?.changed_since(confirmed)
    {
        bail!("what deleting discards changed after you confirmed, so it was kept");
    }
    let mut remove = git::at(&planned.repo);
    remove.args(["worktree", "remove"]);
    if confirmed.is_some_and(Losses::need_force) {
        remove.arg("--force");
    }
    git::output(remove.arg(&path))?;
    Ok(())
}

fn ensure_unchanged_since_plan(worktree: &Path, planned: &Identity) -> Result<()> {
    match planned.change_at(worktree)? {
        Some(change) => Err(ChangedSincePlan(change).into()),
        None => Ok(()),
    }
}

/// The checkout no longer matches the plan, so the removal stopped before git ran.
#[derive(Debug)]
pub struct ChangedSincePlan(pub Change);

impl ChangedSincePlan {
    pub fn reason(&self) -> &'static str {
        match self.0 {
            Change::Head => "HEAD moved since the plan",
            Change::Branch => "the checked-out branch changed since the plan",
        }
    }
}

impl fmt::Display for ChangedSincePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}, so it was kept", self.reason())
    }
}

impl std::error::Error for ChangedSincePlan {}

/// The name of the branch deleted, or `None` for a detached worktree.
fn delete_landed_branch(planned: &Identity) -> Result<Option<String>> {
    if let (Some(reference), Some(head)) = (&planned.reference, &planned.head) {
        return delete_branch_at(&planned.repo, reference, head).map(Some);
    }
    Ok(None)
}

fn delete_branch_at(repo: &Path, reference: &[u8], head: &str) -> Result<String> {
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
        .with_context(|| format!("deleted the branch {name}, but kept its config"))?;
    Ok(name.into_owned())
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
        keeps_branch: false,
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

    fn deleted_branch(outcome: Outcome) -> Option<String> {
        match outcome {
            Outcome::Removed { deleted_branch } => deleted_branch,
            outcome => panic!("expected the worktree removed, got {outcome:?}"),
        }
    }

    fn branch_error(outcome: Outcome) -> String {
        match outcome {
            Outcome::RemovedWithBranchError(error) => format!("{error:#}"),
            outcome => panic!("expected a removal with a branch error, got {outcome:?}"),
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

        assert_eq!(deleted_branch(outcome).as_deref(), Some("feature"));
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
        fixture.commit_submodule(SUBMODULE);
        let worktree = fixture.worktree("feature");
        init_submodules(&worktree);

        let error = kept(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

        assert!(error.contains("submodules"), "{error}");
        assert!(worktree.join(SUBMODULE).join("library.txt").exists());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn landed_removal_keeps_a_branch_the_plan_keeps() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("trunk");
        let landed = Authorization::Landed { keeps_branch: true };

        let outcome = remove(&planned(&fixture, &worktree), landed, &fixture.home);

        assert_eq!(deleted_branch(outcome), None);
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

    /// The error of a landed removal after `change` ran on the planned worktree.
    fn kept_after(change: impl FnOnce(&Path)) -> anyhow::Error {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let identity = planned(&fixture, &worktree);
        change(&worktree);
        match remove(&identity, LANDED, &fixture.home) {
            Outcome::Kept(error) => error,
            outcome => panic!("{outcome:?}"),
        }
    }

    #[test]
    fn a_checkout_changed_since_the_plan_gives_its_reason_apart_from_the_kept_clause() {
        let moved = kept_after(|worktree| commit(worktree, "work.txt", "work"));
        let switched = kept_after(|worktree| {
            git(worktree, &["switch", "-q", "-c", "other"]);
        });

        for (error, reason) in [
            (moved, "HEAD moved since the plan"),
            (switched, "the checked-out branch changed since the plan"),
        ] {
            let changed = error.downcast_ref::<ChangedSincePlan>();
            assert_eq!(changed.map(ChangedSincePlan::reason), Some(reason));
            assert_eq!(format!("{error:#}"), format!("{reason}, so it was kept"));
        }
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

        let error = branch_error(remove(&identity, LANDED, &fixture.home));

        assert!(error.contains("kept the branch feature"), "{error}");
        assert!(!worktree.exists());
        assert_eq!(
            git(&fixture.repo, &["rev-parse", "feature"]),
            git(&fixture.repo, &["rev-parse", "main"])
        );
    }

    #[test]
    fn reports_a_deleted_branch_whose_config_stayed() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        git(
            &fixture.repo,
            &["config", "branch.feature.remote", "origin"],
        );
        fs::write(fixture.repo.join(".git/config.lock"), "").unwrap();

        let error = branch_error(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

        assert!(
            error.contains("deleted the branch feature, but kept its config"),
            "{error}"
        );
        assert!(!worktree.exists());
        assert!(!fixture.has_branch("feature"));
    }

    #[test]
    fn keeps_a_branch_checked_out_in_another_worktree() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let other = share_branch(&fixture, &worktree, "other");

        let error = branch_error(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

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

        let error = branch_error(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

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

        assert_eq!(deleted_branch(outcome).as_deref(), Some("feature"));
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

        let error = branch_error(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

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

        let error = branch_error(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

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

        let error = branch_error(remove(&planned(&fixture, &worktree), LANDED, &fixture.home));

        assert!(error.contains("rebase or bisect"), "{error}");
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn reviewed_removal_keeps_the_branch() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let losses = Losses::read(&planned(&fixture, &worktree)).unwrap();

        let outcome = remove(
            &planned(&fixture, &worktree),
            Authorization::Reviewed { confirmed: &losses },
            &fixture.home,
        );

        assert_eq!(deleted_branch(outcome), None);
        assert!(!worktree.exists());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn reviewed_removal_of_a_clean_worktree_is_not_forced() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let losses = Losses::read(&planned(&fixture, &worktree)).unwrap();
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
        let losses = Losses::read(&planned(&fixture, &worktree)).unwrap();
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
        fixture.commit_submodule(SUBMODULE);
        let worktree = fixture.worktree("feature");
        init_submodules(&worktree);
        let losses = Losses::read(&planned(&fixture, &worktree)).unwrap();
        assert!(losses.submodules());

        let outcome = remove(
            &planned(&fixture, &worktree),
            Authorization::Reviewed { confirmed: &losses },
            &fixture.home,
        );

        assert_eq!(deleted_branch(outcome), None);
        assert!(!worktree.exists());
        assert!(fixture.has_branch("feature"));
    }

    #[test]
    fn refusals_name_changes_and_submodules_as_git_refuses_them() {
        let fixture = Fixture::new();
        fixture.commit_submodule(SUBMODULE);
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
