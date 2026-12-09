use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::gh::{self, PullRequest, State};
use crate::git;
use crate::identity::Identity;

const REMOTE: &str = "origin";
const DEFAULT_BRANCH_NAMES: [&str; 2] = ["main", "master"];
const GITHUB_HOSTS: [&str; 2] = [gh::HOST, "ssh.github.com"];

pub struct DefaultBranch {
    pub reference: String,
    pub fetch: Result<()>,
}

pub fn fetched_default_branch(repo: &Path) -> Result<Option<DefaultBranch>> {
    if !has_remote(repo)? {
        let local = "refs/heads/";
        return Ok(
            first_existing_branch(repo, local)?.map(|name| DefaultBranch {
                reference: format!("{local}{name}"),
                fetch: Ok(()),
            }),
        );
    }
    let Some(branch) = remote_default_branch(repo)? else {
        return Ok(None);
    };
    let tracking = format!("refs/remotes/{REMOTE}/{branch}");
    let refspec = format!("+refs/heads/{branch}:{tracking}");
    let fetch = git::output(git::at(repo).args(["fetch", REMOTE, &refspec]))
        .map(drop)
        .with_context(|| format!("can't fetch {branch} from {REMOTE}"));
    Ok(Some(DefaultBranch {
        reference: tracking,
        fetch,
    }))
}

pub fn is_default_branch(branch: &str, default_branch: Option<&str>) -> bool {
    DEFAULT_BRANCH_NAMES.contains(&branch)
        || default_branch.is_some_and(|reference| {
            reference.strip_prefix("refs/heads/") == Some(branch)
                || reference.strip_prefix(&format!("refs/remotes/{REMOTE}/")) == Some(branch)
        })
}

pub fn commit_is_in(worktree: &Path, commit: &str, reference: &str) -> Result<bool> {
    let answer =
        git::query(git::at(worktree).args(["merge-base", "--is-ancestor", commit, reference]))?;
    Ok(answer.is_some())
}

pub enum Origin {
    Missing,
    NotGitHub,
    GitHub(String),
}

pub fn origin(repo: &Path) -> Result<Origin> {
    if !has_remote(repo)? {
        return Ok(Origin::Missing);
    }
    let url = git::output(git::at(repo).args(["remote", "get-url", REMOTE]))?;
    Ok(
        match github_repository(&String::from_utf8_lossy(url.trim_ascii_end())) {
            Some(repository) => Origin::GitHub(repository),
            None => Origin::NotGitHub,
        },
    )
}

#[derive(Default)]
pub struct PullRequestRule {
    gh_unavailable: Option<Option<&'static str>>,
    skipped: BTreeMap<&'static str, usize>,
}

impl PullRequestRule {
    pub fn pull_request(
        &mut self,
        identity: &Identity,
        origin: &Origin,
    ) -> Result<Option<PullRequest>> {
        let (Some(head), Some(branch)) = (&identity.head, identity.branch_utf8()) else {
            return Ok(None);
        };
        let repository = match origin {
            Origin::Missing => return Ok(None),
            Origin::NotGitHub => return Ok(self.skip("remote isn't GitHub")),
            Origin::GitHub(repository) => repository,
        };
        let Ok(branch) = branch else {
            return Ok(self.skip("branch name isn't valid UTF-8"));
        };
        if let Some(reason) = *self
            .gh_unavailable
            .get_or_insert_with(gh::unavailable_reason)
        {
            return Ok(self.skip(reason));
        }
        Ok(gh::pull_requests(repository, branch)?
            .into_iter()
            .filter(|pull_request| pull_request.head == *head)
            .max_by_key(|pull_request| precedence(pull_request.state)))
    }

    pub fn skipped_checks(&self) -> impl Iterator<Item = String> {
        self.skipped.iter().map(|(reason, count)| {
            let worktrees = if *count == 1 { "worktree" } else { "worktrees" };
            format!("pull request check: {reason} ({count} {worktrees})")
        })
    }

    fn skip(&mut self, reason: &'static str) -> Option<PullRequest> {
        *self.skipped.entry(reason).or_default() += 1;
        None
    }
}

fn precedence(state: State) -> u8 {
    match state {
        State::Merged => 2,
        State::Open => 1,
        State::Closed => 0,
    }
}

fn github_repository(url: &str) -> Option<String> {
    let (authority, path) = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        None => url.split_once(':')?,
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    if !GITHUB_HOSTS
        .iter()
        .any(|github| host.eq_ignore_ascii_case(github))
    {
        return None;
    }
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return None;
    }
    Some(format!("{owner}/{name}"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_default_branch_matches_main_master_and_the_resolved_default() {
        assert!(is_default_branch("main", None));
        assert!(is_default_branch(
            "master",
            Some("refs/remotes/origin/trunk")
        ));
        assert!(is_default_branch(
            "trunk",
            Some("refs/remotes/origin/trunk")
        ));
        assert!(is_default_branch("trunk", Some("refs/heads/trunk")));
        assert!(!is_default_branch(
            "feature",
            Some("refs/remotes/origin/trunk")
        ));
        assert!(!is_default_branch("origin/trunk", Some("refs/heads/trunk")));
    }

    #[test]
    fn a_remote_that_is_not_github_is_reported_before_a_branch_name_that_is_not_utf8() {
        let identity = Identity {
            path: "/worktrees/feature".into(),
            repo: "/projects/app".into(),
            head: Some("abc".to_owned()),
            reference: Some(b"refs/heads/feature-\xff".to_vec()),
        };
        let mut rule = PullRequestRule::default();

        assert_eq!(
            rule.pull_request(&identity, &Origin::NotGitHub).unwrap(),
            None
        );
        assert_eq!(
            rule.skipped_checks().collect::<Vec<_>>(),
            ["pull request check: remote isn't GitHub (1 worktree)"]
        );
    }

    #[test]
    fn github_repository_reads_ssh_https_and_scp_urls() {
        for url in [
            "git@github.com:acme/app.git",
            "github.com:acme/app",
            "https://github.com/acme/app.git",
            "https://user@github.com/acme/app/",
            "ssh://git@github.com:22/acme/app.git",
            "ssh://git@ssh.github.com:443/acme/app.git",
        ] {
            assert_eq!(github_repository(url).as_deref(), Some("acme/app"), "{url}");
        }
    }

    #[test]
    fn github_repository_rejects_other_hosts_and_local_paths() {
        for url in [
            "git@gitlab.com:acme/app.git",
            "https://github.example.com/acme/app",
            "/srv/git/app.git",
            "file:///srv/git/app.git",
            "https://github.com/acme",
        ] {
            assert_eq!(github_repository(url), None, "{url}");
        }
    }
}
