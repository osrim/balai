use std::path::Path;

use anyhow::{Context, Result};

use crate::git;

const REMOTE: &str = "origin";
const DEFAULT_BRANCH_NAMES: [&str; 2] = ["main", "master"];

pub fn fetched_default_branch(repo: &Path) -> Result<Option<String>> {
    if !has_remote(repo)? {
        let local = "refs/heads/";
        return Ok(first_existing_branch(repo, local)?.map(|name| format!("{local}{name}")));
    }
    let Some(branch) = remote_default_branch(repo)? else {
        return Ok(None);
    };
    let tracking = format!("refs/remotes/{REMOTE}/{branch}");
    let refspec = format!("+refs/heads/{branch}:{tracking}");
    git::output(git::at(repo).args(["fetch", REMOTE, &refspec]))
        .with_context(|| format!("can't fetch {branch} from {REMOTE}"))?;
    Ok(Some(tracking))
}

pub fn has_commits(worktree: &Path) -> Result<bool> {
    let commit = git::query(git::at(worktree).args(["rev-parse", "--verify", "--quiet", "HEAD"]))?;
    Ok(commit.is_some())
}

pub fn head_is_in(worktree: &Path, reference: &str) -> Result<bool> {
    let answer =
        git::query(git::at(worktree).args(["merge-base", "--is-ancestor", "HEAD", reference]))?;
    Ok(answer.is_some())
}

fn has_remote(repo: &Path) -> Result<bool> {
    let remotes = git::output(git::at(repo).arg("remote"))?;
    Ok(remotes
        .split(|byte| *byte == b'\n')
        .any(|name| name == REMOTE.as_bytes()))
}

fn remote_default_branch(repo: &Path) -> Result<Option<String>> {
    let remote = format!("refs/remotes/{REMOTE}/");
    let head = format!("{remote}HEAD");
    if let Some(target) = git::query(git::at(repo).args(["symbolic-ref", "-q", &head]))?
        && let Some(branch) = String::from_utf8_lossy(target.trim_ascii_end()).strip_prefix(&remote)
    {
        return Ok(Some(branch.to_owned()));
    }
    first_existing_branch(repo, &remote)
}

fn first_existing_branch(repo: &Path, namespace: &str) -> Result<Option<String>> {
    for name in DEFAULT_BRANCH_NAMES {
        let reference = format!("{namespace}{name}");
        let found =
            git::query(git::at(repo).args(["show-ref", "--verify", "--quiet", &reference]))?;
        if found.is_some() {
            return Ok(Some(name.to_owned()));
        }
    }
    Ok(None)
}
