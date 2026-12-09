use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::str::Utf8Error;

use anyhow::Result;

use crate::git;

/// A worktree as `git worktree list --porcelain -z` showed it when balai planned, with the branch
/// its HEAD names.
#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    pub path: PathBuf,
    pub repo: PathBuf,
    /// `None` for a checkout without commits.
    pub head: Option<String>,
    /// The exact bytes of the checked-out branch's ref, `None` when HEAD is detached.
    pub reference: Option<Vec<u8>>,
}

/// What differs between a live checkout and the plan's.
#[derive(Debug, PartialEq)]
pub enum Change {
    Head,
    Branch,
}

impl Identity {
    /// The branch name with U+FFFD for bytes that aren't UTF-8, so distinct names can match.
    pub fn lossy_branch(&self) -> Option<Cow<'_, str>> {
        self.branch_bytes().map(String::from_utf8_lossy)
    }

    /// The exact branch name for commands that take text, such as `gh`.
    pub fn branch_utf8(&self) -> Option<Result<&str, Utf8Error>> {
        self.branch_bytes().map(std::str::from_utf8)
    }

    pub fn branch_bytes(&self) -> Option<&[u8]> {
        self.reference.as_deref()?.strip_prefix(b"refs/heads/")
    }

    /// Compares the checkout at `worktree` now with this identity.
    pub fn change_at(&self, worktree: &Path) -> Result<Option<Change>> {
        let head = git::query(git::discovered_at(worktree).args([
            "rev-parse",
            "--verify",
            "--quiet",
            "HEAD",
        ]))?;
        if head.as_deref().map(<[u8]>::trim_ascii_end) != self.head.as_deref().map(str::as_bytes) {
            return Ok(Some(Change::Head));
        }
        if checked_out(worktree)? != self.reference {
            return Ok(Some(Change::Branch));
        }
        Ok(None)
    }
}

/// The branch ref that `worktree`'s HEAD names, read one level deep, so a branch that is a
/// symbolic ref keeps its own name where `git worktree list` gives its target.
pub fn checked_out(worktree: &Path) -> Result<Option<Vec<u8>>> {
    let reference = git::query(git::discovered_at(worktree).args([
        "symbolic-ref",
        "--no-recurse",
        "-q",
        "HEAD",
    ]))?;
    Ok(reference.map(|reference| reference.trim_ascii_end().to_vec()))
}
