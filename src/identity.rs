use std::borrow::Cow;
use std::path::PathBuf;
use std::str::Utf8Error;

/// A worktree as `git worktree list --porcelain -z` showed it when balai planned.
#[derive(Debug, PartialEq)]
pub struct Identity {
    pub path: PathBuf,
    pub repo: PathBuf,
    /// `None` for a checkout without commits.
    pub head: Option<String>,
    /// The exact bytes of the checked-out branch's ref, `None` when HEAD is detached.
    pub reference: Option<Vec<u8>>,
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
}
