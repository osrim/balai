use std::collections::BTreeMap;
use std::panic;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};

use crate::detached::NoAnswer;
use crate::fetch;
use crate::gh::{self, PullRequest, State};
use crate::git;
use crate::identity::Identity;
use crate::plan::{Call, Failure, ReviewReason, SkippedCheck, Step, Unanswered};
use crate::pool;
use crate::progress::Progress;

const REMOTE: &str = "origin";
const DEFAULT_BRANCH_NAMES: [&str; 2] = ["main", "master"];
const GITHUB_HOSTS: [&str; 2] = [gh::HOST, "ssh.github.com"];

pub trait PullRequests: Send {
    /// Why pull requests can't be looked up in this run, or `None`.
    fn unavailable_reason(&mut self) -> Option<gh::Unavailable>;

    /// One result per lookup, in order: the pull requests, in any state, whose head branch is
    /// exactly the lookup's branch in `repository`. The list may end at a merged pull request
    /// whose head is the lookup's head. A lookup gh gave no answer for fails with `NoAnswer`.
    fn pull_requests(
        &mut self,
        repository: &str,
        lookups: &[Lookup],
    ) -> Vec<Result<Vec<PullRequest>>>;
}

/// A branch to look up pull requests for, and the commit its worktree has checked out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lookup<'a> {
    pub branch: &'a str,
    pub head: &'a str,
}

/// The merged rule for one run: it asks whether pull requests are available at most once,
/// counts the worktrees whose pull request check it skipped, and collects the hosts that gave
/// no answer. After one lookup without an answer, it starts no further lookup.
pub struct Rule<'a> {
    /// `None` judges from local Git state alone, looking up no pull requests.
    pull_requests: Option<&'a mut dyn PullRequests>,
    unavailable: Option<Option<gh::Unavailable>>,
    skipped: BTreeMap<PullRequestSkip, usize>,
    unanswered: Vec<Unanswered>,
    silent_lookups: Option<NoAnswer>,
    looked_up: usize,
    failed_lookups: usize,
}

pub struct RepositoryCheck {
    /// One per worktree, in the order they were given.
    pub verdicts: Vec<Result<Verdict>>,
    /// The resolved default branch, kept after a failed fetch so removal still protects it.
    pub default_branch: Option<String>,
    /// The default branch the worktrees were compared with: `None` when it wasn't found or fetched.
    pub compared_with: Option<String>,
    pub github_repository: Option<String>,
    pub failures: Vec<Failure>,
}

/// Why the pull request check was skipped for a worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PullRequestSkip {
    Gh(gh::Unavailable),
    BranchNotUtf8,
}

/// An origin balai looks up no pull requests on, by its host when its URL has one.
#[derive(Debug, Clone, PartialEq)]
pub struct UncheckedOrigin {
    pub host: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Verdict {
    /// Why the worktree isn't merged, empty when it is.
    pub reasons: Vec<ReviewReason>,
    pub pull_request: Option<PullRequest>,
    /// Set when the origin stopped the worktree's pull request check.
    pub unchecked_origin: Option<UncheckedOrigin>,
}

impl<'a> Rule<'a> {
    pub fn new(pull_requests: Option<&'a mut dyn PullRequests>) -> Self {
        Self {
            pull_requests,
            unavailable: None,
            skipped: BTreeMap::new(),
            unanswered: Vec::new(),
            silent_lookups: None,
            looked_up: 0,
            failed_lookups: 0,
        }
    }

    /// Judges the worktrees from what their commits show, looking up pull requests where those
    /// leave the verdict open.
    pub fn check<'w>(
        &mut self,
        comparison: Comparison,
        worktrees: impl IntoIterator<Item = (&'w Identity, Result<Commits>)>,
    ) -> RepositoryCheck {
        let Comparison {
            repo,
            default_branch,
            compared_with,
            origin,
            failures,
            unanswered_fetch,
            ..
        } = comparison;
        if let Some((host, deadline)) = unanswered_fetch {
            self.record_unanswered(Call::Fetch, &host, deadline, &repo);
        }
        let verdicts = self.verdicts(&repo, worktrees, &compared_with, &origin);
        RepositoryCheck {
            verdicts,
            default_branch,
            compared_with: compared_with.ok(),
            github_repository: match origin {
                Origin::GitHub(repository) => Some(repository),
                Origin::Missing | Origin::NotGitHub(_) => None,
            },
            failures,
        }
    }

    /// Runs `work` while another thread asks whether pull requests are available, then waits for
    /// the answer, so it is ready before the first lookup. When no thread starts, the first lookup
    /// asks.
    pub fn ask_availability_during<T>(&mut self, work: impl FnOnce() -> T) -> T {
        let Some(pull_requests) = self.pull_requests.as_deref_mut() else {
            return work();
        };
        let (output, answer) = thread::scope(|scope| {
            let asking = thread::Builder::new()
                .spawn_scoped(scope, move || pull_requests.unavailable_reason())
                .ok();
            let output = work();
            let answer = asking.map(|asking| {
                asking
                    .join()
                    .unwrap_or_else(|panic| panic::resume_unwind(panic))
            });
            (output, answer)
        });
        if answer.is_some() {
            self.unavailable = answer;
        }
        output
    }

    /// What `gh auth status` answered, `None` when this run didn't ask it.
    pub fn gh_answer(&self) -> Option<Result<(), gh::Unavailable>> {
        self.unavailable.map(|reason| reason.map_or(Ok(()), Err))
    }

    /// How many repositories needed a pull request lookup.
    pub fn looked_up(&self) -> usize {
        self.looked_up
    }

    /// How many repositories had a pull request lookup that failed or got no answer.
    pub fn failed_lookups(&self) -> usize {
        self.failed_lookups
    }

    pub fn unanswered(&self) -> impl Iterator<Item = Unanswered> {
        self.unanswered.iter().cloned()
    }

    pub fn skipped_checks(&self) -> impl Iterator<Item = SkippedCheck> {
        self.skipped
            .iter()
            .map(|(&cause, &worktrees)| SkippedCheck::PullRequests { cause, worktrees })
    }

    /// Looks up the pull requests of all `worktrees` that need them in one call.
    fn verdicts<'w>(
        &mut self,
        repo: &Path,
        worktrees: impl IntoIterator<Item = (&'w Identity, Result<Commits>)>,
        compared_with: &Result<String, ReviewReason>,
        origin: &Origin,
    ) -> Vec<Result<Verdict>> {
        let local: Vec<Result<Local<'w>>> = worktrees
            .into_iter()
            .map(|(identity, commits)| Ok(self.local_verdict(identity, commits?, origin)))
            .collect();
        let lookups: Vec<Lookup> = local
            .iter()
            .filter_map(|local| match local {
                Ok(Local {
                    pull_request: PullRequestCheck::Lookup(lookup),
                    ..
                }) => Some(*lookup),
                _ => None,
            })
            .collect();
        if matches!(origin, Origin::GitHub(_)) && !lookups.is_empty() {
            self.looked_up += 1;
        }
        let mut answers = match (origin, &self.silent_lookups) {
            (Origin::GitHub(_), Some(no_answer)) => lookups
                .iter()
                .map(|_| Err(no_answer.clone().into()))
                .collect(),
            (Origin::GitHub(repository), None) if !lookups.is_empty() => self
                .pull_requests
                .as_deref_mut()
                .map_or_else(Vec::new, |pull_requests| {
                    pull_requests.pull_requests(repository, &lookups)
                }),
            _ => Vec::new(),
        }
        .into_iter();
        let mut lookup_failed = false;
        let verdicts = local
            .into_iter()
            .map(|local| {
                let Local {
                    mut reasons,
                    pull_request,
                } = local?;
                let mut unchecked_origin = None;
                let found = match pull_request {
                    PullRequestCheck::NotNeeded => {
                        return Ok(Verdict {
                            reasons,
                            pull_request: None,
                            unchecked_origin,
                        });
                    }
                    PullRequestCheck::Skipped => None,
                    PullRequestCheck::OriginNotGitHub(origin) => {
                        unchecked_origin = Some(origin);
                        None
                    }
                    PullRequestCheck::Lookup(lookup) => {
                        let answer = answers.next().unwrap_or_else(|| {
                            Err(anyhow!("gh gave no answer for {}", lookup.branch))
                        });
                        match answer.map_err(|error| error.downcast::<NoAnswer>()) {
                            Ok(answer) => best_for_head(answer, lookup.head),
                            Err(Ok(no_answer)) => {
                                lookup_failed = true;
                                self.stop_lookups(no_answer, repo);
                                None
                            }
                            Err(Err(error)) => {
                                lookup_failed = true;
                                return Err(error);
                            }
                        }
                    }
                };
                match &found {
                    None if compared_with.is_ok() => reasons.push(ReviewReason::NotMerged),
                    None => {}
                    Some(found) => match found.state {
                        State::Merged => reasons.clear(),
                        State::Open => reasons.push(ReviewReason::PullRequestOpen),
                        State::Closed => reasons.push(ReviewReason::PullRequestClosed),
                    },
                }
                Ok(Verdict {
                    reasons,
                    pull_request: found,
                    unchecked_origin,
                })
            })
            .collect();
        if lookup_failed {
            self.failed_lookups += 1;
        }
        verdicts
    }

    /// Whether the worktree's pull requests still need a lookup after what its commits show.
    fn local_verdict<'w>(
        &mut self,
        identity: &'w Identity,
        commits: Commits,
        origin: &Origin,
    ) -> Local<'w> {
        let pull_request = match &identity.head {
            Some(head) if !commits.in_default_branch => {
                self.pull_request_check(identity, head, origin)
            }
            _ => PullRequestCheck::NotNeeded,
        };
        Local {
            reasons: commits.reasons,
            pull_request,
        }
    }

    fn pull_request_check<'w>(
        &mut self,
        identity: &'w Identity,
        head: &'w str,
        origin: &Origin,
    ) -> PullRequestCheck<'w> {
        let Some(branch) = identity.branch_utf8() else {
            return PullRequestCheck::Skipped;
        };
        match origin {
            Origin::Missing => return PullRequestCheck::Skipped,
            Origin::NotGitHub(origin) => return PullRequestCheck::OriginNotGitHub(origin.clone()),
            Origin::GitHub(_) => {}
        }
        let Ok(branch) = branch else {
            return self.skip(PullRequestSkip::BranchNotUtf8);
        };
        let Some(pull_requests) = self.pull_requests.as_deref_mut() else {
            return PullRequestCheck::Skipped;
        };
        if let Some(reason) = *self
            .unavailable
            .get_or_insert_with(|| pull_requests.unavailable_reason())
        {
            return self.skip(PullRequestSkip::Gh(reason));
        }
        PullRequestCheck::Lookup(Lookup { branch, head })
    }

    fn skip(&mut self, cause: PullRequestSkip) -> PullRequestCheck<'static> {
        *self.skipped.entry(cause).or_default() += 1;
        PullRequestCheck::Skipped
    }

    fn stop_lookups(&mut self, no_answer: NoAnswer, repo: &Path) {
        let host = no_answer.host.as_deref().unwrap_or(gh::HOST);
        self.record_unanswered(Call::PullRequestLookup, host, no_answer.deadline, repo);
        self.silent_lookups = Some(no_answer);
    }

    fn record_unanswered(&mut self, call: Call, host: &str, deadline: Duration, repo: &Path) {
        let found = self
            .unanswered
            .iter_mut()
            .find(|entry| entry.call == call && entry.host == host);
        match found {
            Some(entry) if entry.repositories.iter().any(|known| known == repo) => {}
            Some(entry) => entry.repositories.push(repo.to_owned()),
            None => self.unanswered.push(Unanswered {
                call,
                host: host.to_owned(),
                deadline,
                repositories: vec![repo.to_owned()],
            }),
        }
    }
}

/// What a repository's worktrees are compared with after the fetch, read without git.
pub struct Comparison {
    repo: PathBuf,
    default_branch: Option<String>,
    compared_with: Result<String, ReviewReason>,
    /// The commit the default branch was read at without a fetch, so a worktree there needs
    /// no `merge-base`.
    last_fetched: Option<String>,
    origin: Origin,
    failures: Vec<Failure>,
    /// The host the fetch got no answer from, and the deadline it waited.
    unanswered_fetch: Option<(String, Duration)>,
}

impl Comparison {
    /// `resolution` is the repository's, after `fetch_default_branches`.
    pub fn new(repo: &Path, resolution: Resolution) -> Self {
        let mut failures = Vec::new();
        let mut unanswered_fetch = None;
        let Resolution {
            origin_url,
            default_branch,
        } = resolution;
        let failure = |step: fn(PathBuf) -> Step, error| Failure {
            step: step(repo.to_owned()),
            error,
        };
        let (default_branch, last_fetched, failed) = match default_branch {
            Ok(Some(DefaultBranch {
                reference, source, ..
            })) => match source.into_fetch_result() {
                Ok(last_fetched) => (Some(reference), last_fetched, None),
                Err(error) => (Some(reference), None, Some(failure(Step::Fetch, error))),
            },
            Ok(None) => (None, None, None),
            Err(error) => (None, None, Some(failure(Step::Repository, error))),
        };
        let compared_with = match failed {
            None => default_branch
                .clone()
                .ok_or(ReviewReason::DefaultBranchNotFound),
            Some(failed) if failed.error.is::<LastFetchedGone>() => {
                Err(ReviewReason::DefaultBranchNotFound)
            }
            Some(failed) => {
                match failed.error.downcast_ref::<NoAnswer>() {
                    Some(NoAnswer {
                        host: Some(host),
                        deadline,
                    }) => unanswered_fetch = Some((host.clone(), *deadline)),
                    _ => failures.push(failed),
                }
                Err(ReviewReason::FetchFailed)
            }
        };
        let origin = origin_url.map(origin).unwrap_or_else(|error| {
            failures.push(failure(Step::Repository, error));
            Origin::Missing
        });
        Self {
            repo: repo.to_owned(),
            default_branch,
            compared_with,
            last_fetched,
            origin,
            failures,
            unanswered_fetch,
        }
    }

    /// Only a repository whose origin is on GitHub can look up pull requests.
    pub fn has_github_origin(&self) -> bool {
        matches!(self.origin, Origin::GitHub(_))
    }

    /// What the worktree's own commits show; several worktrees can be checked at once.
    pub fn commits(&self, identity: &Identity) -> Result<Commits> {
        let mut reasons = Vec::new();
        let in_default_branch = match (&self.compared_with, &identity.head) {
            (Ok(_), None) => {
                reasons.push(ReviewReason::NoCommits);
                false
            }
            (Ok(reference), Some(head)) => {
                self.last_fetched.as_ref() == Some(head)
                    || commit_is_in(&identity.path, head, reference)?
            }
            (Err(reason), _) => {
                reasons.push(*reason);
                false
            }
        };
        Ok(Commits {
            reasons,
            in_default_branch,
        })
    }
}

/// A worktree's verdict from its commits alone.
#[derive(Clone)]
pub struct Commits {
    reasons: Vec<ReviewReason>,
    in_default_branch: bool,
}

/// A worktree's verdict before its pull request lookup.
struct Local<'w> {
    reasons: Vec<ReviewReason>,
    pull_request: PullRequestCheck<'w>,
}

enum PullRequestCheck<'w> {
    /// The worktree is in the default branch or has no commits.
    NotNeeded,
    /// The pull request check doesn't apply, or was skipped and counted.
    Skipped,
    OriginNotGitHub(UncheckedOrigin),
    Lookup(Lookup<'w>),
}

/// Never deleted: `main`, `master` and the repository's resolved default branch.
pub fn is_default_branch(branch: &str, default_branch: Option<&str>) -> bool {
    DEFAULT_BRANCH_NAMES.contains(&branch)
        || default_branch.is_some_and(|reference| {
            reference.strip_prefix("refs/heads/") == Some(branch)
                || reference.strip_prefix(&format!("refs/remotes/{REMOTE}/")) == Some(branch)
        })
}

/// A repository's default branch, resolved before the fetch, which runs on the pool.
pub struct DefaultBranch {
    repo: PathBuf,
    reference: String,
    source: Source,
}

enum Source {
    /// A local branch, in a repository without `origin`: nothing to fetch.
    Local,
    /// `fetched` stays `None` until `fetch_default_branches` or `use_last_fetched` records a
    /// result.
    Origin {
        branch: String,
        url: Option<String>,
        fetched: Option<Result<()>>,
        /// The commit `use_last_fetched` read the default branch at.
        last_fetched: Option<String>,
    },
}

impl Source {
    /// The fetch result, with the commit the default branch was read at when it wasn't fetched.
    fn into_fetch_result(self) -> Result<Option<String>> {
        match self {
            Source::Local => Ok(None),
            Source::Origin {
                branch,
                fetched,
                last_fetched,
                ..
            } => fetched
                .unwrap_or_else(|| Err(anyhow!("the fetch ended without a result")))
                .map(|()| last_fetched)
                .with_context(|| format!("can't fetch {branch} from {REMOTE}")),
        }
    }
}

/// What planning learns about a repository's `origin` and default branch before the fetch.
pub struct Resolution {
    /// `None` when the repository has no `origin`.
    origin_url: Result<Option<String>>,
    default_branch: Result<Option<DefaultBranch>>,
}

impl Resolution {
    /// Whether `origin` is on GitHub, so the repository's worktrees may need a pull request lookup.
    pub fn has_github_origin(&self) -> bool {
        matches!(&self.origin_url, Ok(Some(url)) if github_repository(url).is_some())
    }

    pub fn fetches_from_origin(&self) -> bool {
        matches!(
            self.default_branch,
            Ok(Some(DefaultBranch {
                source: Source::Origin { .. },
                ..
            }))
        )
    }

    pub fn default_branch_to_fetch(&mut self) -> Option<&mut DefaultBranch> {
        self.default_branch.as_mut().ok()?.as_mut()
    }
}

/// Resolves the branch the repository's worktrees are compared with, without fetching it.
pub fn resolve_default_branch(repo: &Path) -> Resolution {
    match has_remote(repo) {
        Ok(has_origin) => {
            let origin_url = if has_origin {
                origin_url(repo).map(Some)
            } else {
                Ok(None)
            };
            let host_url = origin_url.as_ref().ok().cloned().flatten();
            Resolution {
                default_branch: default_branch(repo, has_origin, host_url),
                origin_url,
            }
        }
        Err(error) => Resolution {
            origin_url: Ok(None),
            default_branch: Err(error),
        },
    }
}

/// `url` is origin's URL when known, so the fetch can tell which host it waits for.
fn default_branch(
    repo: &Path,
    has_origin: bool,
    url: Option<String>,
) -> Result<Option<DefaultBranch>> {
    if !has_origin {
        let local = "refs/heads/";
        return Ok(
            first_existing_branch(repo, local)?.map(|name| DefaultBranch {
                repo: repo.to_owned(),
                reference: format!("{local}{name}"),
                source: Source::Local,
            }),
        );
    }
    Ok(remote_default_branch(repo)?.map(|branch| DefaultBranch {
        repo: repo.to_owned(),
        reference: format!("refs/remotes/{REMOTE}/{branch}"),
        source: Source::Origin {
            branch,
            url,
            fetched: None,
            last_fetched: None,
        },
    }))
}

/// Fetches each default branch from `origin`, the first alone and the rest on the pool, each
/// within `deadline`.
pub fn fetch_default_branches<'b>(
    branches: impl IntoIterator<Item = &'b mut DefaultBranch>,
    deadline: Duration,
    progress: &dyn Progress,
) {
    let (fetches, results): (Vec<fetch::Fetch>, Vec<&mut Option<Result<()>>>) = branches
        .into_iter()
        .filter_map(|DefaultBranch { repo, source, .. }| match source {
            Source::Local => None,
            Source::Origin {
                branch,
                url,
                fetched,
                ..
            } => {
                let refspec = format!("+refs/heads/{branch}:refs/remotes/{REMOTE}/{branch}");
                let fetch = fetch::Fetch {
                    repo,
                    remote: REMOTE,
                    url: url.as_deref(),
                    refspec,
                };
                Some((fetch, fetched))
            }
        })
        .unzip();
    for (slot, fetched) in results
        .into_iter()
        .zip(fetch::run_all(&fetches, deadline, progress))
    {
        *slot = fetched;
    }
}

/// Compares each default branch with its last fetched ref, for a run that doesn't fetch.
pub fn use_last_fetched<'b>(branches: impl IntoIterator<Item = &'b mut DefaultBranch>) {
    pool::each(
        branches.into_iter().collect(),
        |DefaultBranch {
             repo,
             reference,
             source,
         }| {
            if let Source::Origin {
                fetched,
                last_fetched,
                ..
            } = source
            {
                *fetched = Some(match commit_of(repo, reference) {
                    Ok(Some(commit)) => {
                        *last_fetched = Some(commit);
                        Ok(())
                    }
                    Ok(None) => Err(LastFetchedGone.into()),
                    Err(error) => Err(error),
                });
            }
        },
    );
}

/// The commit `reference` points at, or `None` when it is gone.
fn commit_of(repo: &Path, reference: &str) -> Result<Option<String>> {
    let refs = git::output(git::at(repo).args([
        "for-each-ref",
        "--format=%(refname) %(objectname)",
        reference,
    ]))?;
    Ok(refs
        .split(|byte| *byte == b'\n')
        .find_map(|line| line.strip_prefix(reference.as_bytes())?.strip_prefix(b" "))
        .map(|commit| String::from_utf8_lossy(commit).into_owned()))
}

/// The last fetched ref of the default branch is gone, as after `origin` renames that branch.
#[derive(Debug)]
struct LastFetchedGone;

impl std::fmt::Display for LastFetchedGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the last fetched ref is gone")
    }
}

impl std::error::Error for LastFetchedGone {}

fn commit_is_in(worktree: &Path, commit: &str, reference: &str) -> Result<bool> {
    // A worktree can turn replace refs off alone; original history answers alike in every one.
    let answer = git::query(git::at(worktree).args([
        "--no-replace-objects",
        "merge-base",
        "--is-ancestor",
        commit,
        reference,
    ]))?;
    Ok(answer.is_some())
}

enum Origin {
    Missing,
    NotGitHub(UncheckedOrigin),
    GitHub(String),
}

fn origin_url(repo: &Path) -> Result<String> {
    let url = git::output(git::at(repo).args(["remote", "get-url", REMOTE]))?;
    Ok(String::from_utf8_lossy(url.trim_ascii_end()).into_owned())
}

fn origin(url: Option<String>) -> Origin {
    let Some(url) = url else {
        return Origin::Missing;
    };
    match github_repository(&url) {
        Some(repository) => Origin::GitHub(repository),
        None => Origin::NotGitHub(UncheckedOrigin {
            host: host_and_path(&url).map(|(host, _)| host.to_owned()),
        }),
    }
}

/// The pull request whose head is `head`: merged over open over closed, the later among equals.
fn best_for_head(pull_requests: Vec<PullRequest>, head: &str) -> Option<PullRequest> {
    pull_requests
        .into_iter()
        .filter(|pull_request| pull_request.head == head)
        .max_by_key(|pull_request| precedence(pull_request.state))
}

fn precedence(state: State) -> u8 {
    match state {
        State::Merged => 2,
        State::Open => 1,
        State::Closed => 0,
    }
}

/// The host and path of a remote URL, scp-style included; `None` for a local path.
fn host_and_path(url: &str) -> Option<(&str, &str)> {
    let (authority, path) = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        None => url
            .split_once(':')
            .filter(|(authority, _)| !authority.contains('/'))?,
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    Some((host, path)).filter(|(host, _)| !host.is_empty())
}

fn github_repository(url: &str) -> Option<String> {
    let (host, path) = host_and_path(url)?;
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
    use std::path::PathBuf;

    use super::*;
    use crate::progress::Silent;
    use crate::test_support::{DEADLINE, Fixture, GitHub, REPOSITORY, commit, git, text};

    fn fetched(repo: &Path) -> Resolution {
        let mut resolution = resolve_default_branch(repo);
        fetch_default_branches(resolution.default_branch_to_fetch(), DEADLINE, &Silent);
        resolution
    }

    /// Runs the stages planning runs on the pool and in order, one after the other.
    fn check_with<'w>(
        rule: &mut Rule,
        repo: &Path,
        resolution: Resolution,
        worktrees: impl IntoIterator<Item = &'w Identity>,
    ) -> RepositoryCheck {
        let comparison = Comparison::new(repo, resolution);
        let worktrees: Vec<(&Identity, Result<Commits>)> = worktrees
            .into_iter()
            .map(|identity| (identity, comparison.commits(identity)))
            .collect();
        rule.check(comparison, worktrees)
    }

    fn check(fixture: &Fixture, github: &mut GitHub, worktrees: &[&Path]) -> RepositoryCheck {
        let identities: Vec<Identity> = worktrees
            .iter()
            .map(|worktree| fixture.identity(worktree))
            .collect();
        check_with(
            &mut Rule::new(Some(github)),
            &fixture.repo,
            fetched(&fixture.repo),
            &identities,
        )
    }

    fn verdict(fixture: &Fixture, github: &mut GitHub, worktree: &Path) -> Verdict {
        let mut check = check(fixture, github, &[worktree]);
        assert!(check.failures.is_empty(), "{:?}", check.failures);
        check.verdicts.remove(0).unwrap()
    }

    fn merged(pull_request: Option<PullRequest>) -> Verdict {
        Verdict {
            reasons: Vec::new(),
            pull_request,
            unchecked_origin: None,
        }
    }

    fn not_merged(reasons: &[ReviewReason], pull_request: Option<PullRequest>) -> Verdict {
        Verdict {
            reasons: reasons.to_vec(),
            pull_request,
            unchecked_origin: None,
        }
    }

    /// A verdict in a clone of a local repository, whose origin stops the pull request check.
    fn not_merged_on_a_local_origin(reasons: &[ReviewReason]) -> Verdict {
        Verdict {
            unchecked_origin: Some(UncheckedOrigin { host: None }),
            ..not_merged(reasons, None)
        }
    }

    fn pull_request(state: State, head: &str, number: usize) -> PullRequest {
        PullRequest {
            state,
            head: head.to_owned(),
            url: format!("https://github.com/{REPOSITORY}/pull/{number}"),
        }
    }

    fn head(worktree: &Path) -> String {
        git(worktree, &["rev-parse", "HEAD"]).trim().to_owned()
    }

    fn ahead(fixture: &Fixture, name: &str) -> PathBuf {
        let worktree = fixture.worktree(name);
        commit(&worktree, "work.txt", "work");
        worktree
    }

    fn github_fixture() -> Fixture {
        let fixture = Fixture::cloned("main");
        fixture.serve_origin_as_github();
        fixture
    }

    /// `origin/HEAD` names `trunk`, which the fetch can't reach.
    fn github_fixture_on_trunk_that_cannot_fetch() -> Fixture {
        let fixture = Fixture::new();
        git(
            &fixture.repo,
            &["remote", "add", "origin", "git@github.com:acme/app.git"],
        );
        git(
            &fixture.repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        );
        fixture.break_origin_fetch();
        fixture
    }

    #[test]
    fn compares_with_the_local_default_branch_without_a_remote() {
        let fixture = Fixture::new();
        let merged_worktree = fixture.worktree("merged");
        let ahead = ahead(&fixture, "ahead");
        let mut github = GitHub::default();

        let check = check(&fixture, &mut github, &[&merged_worktree, &ahead]);

        assert_eq!(check.default_branch.as_deref(), Some("refs/heads/main"));
        assert_eq!(check.compared_with.as_deref(), Some("refs/heads/main"));
        assert_eq!(check.github_repository, None);
        let verdicts: Vec<Verdict> = check.verdicts.into_iter().map(Result::unwrap).collect();
        assert_eq!(
            verdicts,
            [merged(None), not_merged(&[ReviewReason::NotMerged], None)]
        );
    }

    #[test]
    fn compares_with_the_branch_origin_head_points_at() {
        let fixture = Fixture::cloned("trunk");
        let worktree = fixture.worktree("feature");

        let check = check(&fixture, &mut GitHub::default(), &[&worktree]);

        assert_eq!(
            check.compared_with.as_deref(),
            Some("refs/remotes/origin/trunk")
        );
        assert_eq!(check.verdicts[0].as_ref().unwrap(), &merged(None));
    }

    #[test]
    fn a_remote_without_a_default_branch_proves_no_worktree_merged() {
        let fixture = Fixture::cloned("trunk");
        git(&fixture.repo, &["remote", "set-head", "origin", "--delete"]);
        let worktree = fixture.worktree("feature");

        let check = check(&fixture, &mut GitHub::default(), &[&worktree]);

        assert_eq!(check.default_branch, None);
        assert!(check.failures.is_empty());
        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &not_merged_on_a_local_origin(&[ReviewReason::DefaultBranchNotFound])
        );
    }

    #[test]
    fn fetches_the_default_branch_before_comparing() {
        let fixture = Fixture::cloned("main");
        let worktree = ahead(&fixture, "feature");
        git(&worktree, &["push", "-q", "origin", "feature"]);
        git(
            &fixture.upstream(),
            &["merge", "-q", "--ff-only", "feature"],
        );

        let verdict = verdict(&fixture, &mut GitHub::default(), &worktree);

        assert_eq!(verdict, merged(None));
    }

    #[test]
    fn fetches_the_default_branch_when_the_fetch_refspec_tracks_another_branch() {
        let fixture = Fixture::cloned("main");
        git(
            &fixture.repo,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/other:refs/remotes/origin/other",
            ],
        );
        let worktree = fixture.worktree("feature");
        git(
            &fixture.upstream(),
            &["commit", "-q", "--amend", "-m", "rewritten"],
        );

        let verdict = verdict(&fixture, &mut GitHub::default(), &worktree);

        assert_eq!(
            verdict,
            not_merged_on_a_local_origin(&[ReviewReason::NotMerged])
        );
    }

    #[test]
    fn a_deleted_remote_branch_alone_does_not_prove_a_worktree_merged() {
        let fixture = Fixture::cloned("main");
        let worktree = ahead(&fixture, "feature");
        git(&worktree, &["push", "-q", "origin", "feature"]);
        git(&fixture.upstream(), &["branch", "-q", "-D", "feature"]);
        git(&fixture.repo, &["fetch", "-q", "--prune", "origin"]);

        let verdict = verdict(&fixture, &mut GitHub::default(), &worktree);

        assert_eq!(
            verdict,
            not_merged_on_a_local_origin(&[ReviewReason::NotMerged])
        );
    }

    #[test]
    fn a_worktree_without_commits_is_not_merged() {
        let fixture = Fixture::cloned("main");
        let worktree = fixture.home.join("worktrees/orphan");
        git(
            &fixture.repo,
            &[
                "worktree",
                "add",
                "-q",
                "--orphan",
                "-b",
                "orphan",
                &text(&worktree),
            ],
        );
        let mut github = GitHub::default();

        let verdict = verdict(&fixture, &mut github, &worktree);

        assert_eq!(verdict, not_merged(&[ReviewReason::NoCommits], None));
        assert_eq!(github.probes, 0);
    }

    #[test]
    fn a_failed_fetch_keeps_the_resolved_default_branch_and_proves_no_worktree_merged() {
        let fixture = github_fixture_on_trunk_that_cannot_fetch();
        let worktree = fixture.worktree("feature");

        let check = check(&fixture, &mut GitHub::default(), &[&worktree]);

        assert_eq!(
            check.default_branch.as_deref(),
            Some("refs/remotes/origin/trunk")
        );
        assert_eq!(check.compared_with, None);
        assert_eq!(check.failures.len(), 1);
        assert!(matches!(check.failures[0].step, Step::Fetch(_)));
        let failure = format!("{:#}", check.failures[0].error);
        assert!(
            failure.contains("can't fetch trunk from origin"),
            "{failure}"
        );
        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &not_merged(&[ReviewReason::FetchFailed], None)
        );
    }

    #[test]
    fn a_fetch_without_a_result_keeps_the_default_branch_and_proves_no_worktree_merged() {
        let fixture = Fixture::cloned("main");
        let worktree = fixture.worktree("feature");
        let unfetched = resolve_default_branch(&fixture.repo);

        let check = check_with(
            &mut Rule::new(Some(&mut GitHub::default())),
            &fixture.repo,
            unfetched,
            [&fixture.identity(&worktree)],
        );

        assert_eq!(
            check.default_branch.as_deref(),
            Some("refs/remotes/origin/main")
        );
        assert_eq!(check.compared_with, None);
        let failures: Vec<String> = check
            .failures
            .iter()
            .map(|failure| format!("{:#}", failure.error))
            .collect();
        assert_eq!(
            failures,
            ["can't fetch main from origin: the fetch ended without a result"]
        );
        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &not_merged_on_a_local_origin(&[ReviewReason::FetchFailed])
        );
    }

    #[test]
    fn keeps_each_fetch_result_with_its_repository() {
        let fetched = Fixture::cloned("main");
        let broken = Fixture::cloned("main");
        broken.serve_origin_as_github();
        broken.break_origin_fetch();
        let local = Fixture::new();
        let also_fetched = Fixture::cloned("trunk");
        let repos = [&fetched.repo, &broken.repo, &local.repo, &also_fetched.repo];
        let mut branches: Vec<DefaultBranch> = repos
            .iter()
            .map(|repo| {
                resolve_default_branch(repo)
                    .default_branch
                    .unwrap()
                    .unwrap()
            })
            .collect();

        fetch_default_branches(&mut branches, DEADLINE, &Silent);

        let outcomes: Vec<(String, Option<String>)> = branches
            .into_iter()
            .map(|branch| {
                let error = branch.source.into_fetch_result().err();
                (branch.reference, error.map(|error| format!("{error:#}")))
            })
            .collect();
        assert_eq!(outcomes[0], ("refs/remotes/origin/main".to_owned(), None));
        assert_eq!(outcomes[1].0, "refs/remotes/origin/main");
        let failure = outcomes[1].1.as_deref().unwrap_or_default();
        assert!(
            failure.starts_with("can't fetch main from origin: git failed"),
            "{failure}"
        );
        assert_eq!(outcomes[2], ("refs/heads/main".to_owned(), None));
        assert_eq!(outcomes[3], ("refs/remotes/origin/trunk".to_owned(), None));
    }

    #[test]
    fn a_merged_pull_request_for_the_head_proves_the_worktree_merged() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        let mut github = GitHub::default().with("feature", State::Merged, &head(&worktree));

        let check = check(&fixture, &mut github, &[&worktree]);

        assert_eq!(check.github_repository.as_deref(), Some(REPOSITORY));
        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &merged(Some(pull_request(State::Merged, &head(&worktree), 1)))
        );
        assert_eq!(
            github.calls,
            [(REPOSITORY.to_owned(), vec!["feature".to_owned()])]
        );
    }

    #[test]
    fn looks_up_every_branch_that_needs_it_in_one_call_per_repository() {
        let fixture = github_fixture();
        let one = ahead(&fixture, "one");
        let merged_worktree = fixture.worktree("merged");
        let two = ahead(&fixture, "two");
        let mut github = GitHub::default();

        let check = check(&fixture, &mut github, &[&one, &merged_worktree, &two]);

        let verdicts: Vec<Verdict> = check.verdicts.into_iter().map(Result::unwrap).collect();
        assert_eq!(
            verdicts,
            [
                not_merged(&[ReviewReason::NotMerged], None),
                merged(None),
                not_merged(&[ReviewReason::NotMerged], None),
            ]
        );
        assert_eq!(
            github.calls,
            [(
                REPOSITORY.to_owned(),
                vec!["one".to_owned(), "two".to_owned()]
            )]
        );
    }

    #[test]
    fn keeps_each_answer_with_its_worktree() {
        let fixture = github_fixture();
        let one = ahead(&fixture, "one");
        let merged_worktree = fixture.worktree("merged");
        let two = ahead(&fixture, "two");
        let mut github = GitHub::default()
            .with("one", State::Merged, &head(&one))
            .failing("two");

        let check = check(&fixture, &mut github, &[&one, &merged_worktree, &two]);

        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &merged(Some(pull_request(State::Merged, &head(&one), 1)))
        );
        assert_eq!(check.verdicts[1].as_ref().unwrap(), &merged(None));
        let failure = format!("{:#}", check.verdicts[2].as_ref().unwrap_err());
        assert!(failure.contains("lookup of two failed"), "{failure}");
    }

    #[test]
    fn a_fork_branch_with_the_same_name_and_another_commit_proves_no_worktree_merged() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        let fork_head = "f0".repeat(20);
        let mut github = GitHub::default()
            .with("feature", State::Merged, &fork_head)
            .with("feature", State::Open, &head(&worktree));

        let verdict = verdict(&fixture, &mut github, &worktree);

        assert_eq!(
            verdict,
            not_merged(
                &[ReviewReason::PullRequestOpen],
                Some(pull_request(State::Open, &head(&worktree), 2))
            )
        );
    }

    #[test]
    fn a_merged_pull_request_proves_merged_a_worktree_whose_head_branch_was_deleted() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        git(
            &worktree,
            &["push", "-q", &text(&fixture.upstream()), "feature"],
        );
        git(&fixture.upstream(), &["branch", "-q", "-D", "feature"]);
        let mut github = GitHub::default().with("feature", State::Merged, &head(&worktree));

        let verdict = verdict(&fixture, &mut github, &worktree);

        assert_eq!(
            verdict,
            merged(Some(pull_request(State::Merged, &head(&worktree), 1)))
        );
    }

    #[test]
    fn an_open_pull_request_for_the_head_wins_over_a_closed_one_and_another_commit_s_merge() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        let sha = head(&worktree);
        let earlier = git(&worktree, &["rev-parse", "HEAD~1"]);
        let mut github = GitHub::default()
            .with("feature", State::Closed, &sha)
            .with("feature", State::Open, &sha)
            .with("feature", State::Merged, earlier.trim());

        let verdict = verdict(&fixture, &mut github, &worktree);

        assert_eq!(
            verdict,
            not_merged(
                &[ReviewReason::PullRequestOpen],
                Some(pull_request(State::Open, &sha, 2))
            )
        );
    }

    #[test]
    fn a_reused_branch_is_merged_by_its_exact_merged_pull_request_after_the_others() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        let sha = head(&worktree);
        let earlier = git(&worktree, &["rev-parse", "HEAD~1"]);
        let mut github = GitHub::default()
            .with("feature", State::Merged, earlier.trim())
            .with("feature", State::Closed, earlier.trim())
            .with("feature", State::Open, &"f0".repeat(20))
            .with("feature", State::Merged, &sha);

        let verdict = verdict(&fixture, &mut github, &worktree);

        assert_eq!(verdict, merged(Some(pull_request(State::Merged, &sha, 4))));
    }

    #[test]
    fn ignores_a_merged_pull_request_whose_head_is_another_commit() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        let earlier = git(&worktree, &["rev-parse", "HEAD~1"]);
        let mut github = GitHub::default().with("feature", State::Merged, earlier.trim());

        let verdict = verdict(&fixture, &mut github, &worktree);

        assert_eq!(verdict, not_merged(&[ReviewReason::NotMerged], None));
    }

    #[test]
    fn a_closed_pull_request_replaces_not_in_the_default_branch() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        let mut github = GitHub::default().with("feature", State::Closed, &head(&worktree));

        let verdict = verdict(&fixture, &mut github, &worktree);

        assert_eq!(
            verdict,
            not_merged(
                &[ReviewReason::PullRequestClosed],
                Some(pull_request(State::Closed, &head(&worktree), 1))
            )
        );
    }

    #[test]
    fn an_open_pull_request_replaces_not_in_the_default_branch() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        let mut github = GitHub::default().with("feature", State::Open, &head(&worktree));

        let verdict = verdict(&fixture, &mut github, &worktree);

        assert_eq!(
            verdict,
            not_merged(
                &[ReviewReason::PullRequestOpen],
                Some(pull_request(State::Open, &head(&worktree), 1))
            )
        );
    }

    #[test]
    fn a_merged_pull_request_wins_over_a_closed_one_for_the_same_commit() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        let sha = head(&worktree);
        let mut github = GitHub::default().with("feature", State::Closed, &sha).with(
            "feature",
            State::Merged,
            &sha,
        );

        let verdict = verdict(&fixture, &mut github, &worktree);

        assert_eq!(verdict, merged(Some(pull_request(State::Merged, &sha, 2))));
    }

    #[test]
    fn a_merged_pull_request_proves_merged_a_worktree_whose_fetch_failed() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        fixture.break_origin_fetch();
        let mut github = GitHub::default().with("feature", State::Merged, &head(&worktree));

        let check = check(&fixture, &mut github, &[&worktree]);

        assert_eq!(check.failures.len(), 1);
        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &merged(Some(pull_request(State::Merged, &head(&worktree), 1)))
        );
    }

    #[test]
    fn a_merged_pull_request_proves_merged_a_worktree_whose_last_fetched_default_branch_is_gone() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        git(
            &fixture.repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/renamed",
            ],
        );
        let mut resolution = resolve_default_branch(&fixture.repo);
        use_last_fetched(resolution.default_branch_to_fetch());
        let mut github = GitHub::default().with("feature", State::Merged, &head(&worktree));

        let identity = fixture.identity(&worktree);
        let check = check_with(
            &mut Rule::new(Some(&mut github)),
            &fixture.repo,
            resolution,
            [&identity],
        );

        assert!(check.failures.is_empty(), "{:?}", check.failures);
        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &merged(Some(pull_request(State::Merged, &head(&worktree), 1)))
        );
    }

    #[test]
    fn keeps_the_fetch_failure_beside_an_open_pull_request() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        fixture.break_origin_fetch();
        let mut github = GitHub::default().with("feature", State::Open, &head(&worktree));

        let check = check(&fixture, &mut github, &[&worktree]);

        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &not_merged(
                &[ReviewReason::FetchFailed, ReviewReason::PullRequestOpen],
                Some(pull_request(State::Open, &head(&worktree), 1))
            )
        );
    }

    #[test]
    fn keeps_worktrees_for_review_and_looks_up_nothing_more_after_a_lookup_without_an_answer() {
        let fixture = github_fixture();
        let worktree = ahead(&fixture, "feature");
        let identities = [fixture.identity(&worktree)];
        let mut github = GitHub::silent();
        let mut rule = Rule::new(Some(&mut github));

        let checks = [fetched(&fixture.repo), fetched(&fixture.repo)].map(|default_branch| {
            check_with(&mut rule, &fixture.repo, default_branch, &identities)
        });

        let unanswered: Vec<Unanswered> = rule.unanswered().collect();
        assert_eq!(rule.failed_lookups(), 2);
        assert_eq!(github.calls.len(), 1);
        for mut check in checks {
            assert!(check.failures.is_empty(), "{:?}", check.failures);
            assert_eq!(
                check.verdicts.remove(0).unwrap(),
                not_merged(&[ReviewReason::NotMerged], None)
            );
        }
        assert_eq!(
            unanswered,
            [Unanswered {
                call: Call::PullRequestLookup,
                host: gh::HOST.to_owned(),
                deadline: DEADLINE,
                repositories: vec![fixture.repo.clone()],
            }]
        );
    }

    #[test]
    fn a_failed_lookup_fails_only_its_worktree() {
        let fixture = github_fixture();
        let failing = ahead(&fixture, "failing");
        let other = ahead(&fixture, "other");
        let mut github = GitHub::default().failing("failing");

        let check = check(&fixture, &mut github, &[&failing, &other]);

        assert!(check.verdicts[0].is_err());
        assert_eq!(
            check.verdicts[1].as_ref().unwrap(),
            &not_merged(&[ReviewReason::NotMerged], None)
        );
    }

    #[test]
    fn counts_the_worktrees_the_rule_would_decide_when_pull_requests_are_unavailable() {
        let fixture = github_fixture();
        let one = ahead(&fixture, "one");
        let two = ahead(&fixture, "two");
        let merged_worktree = fixture.worktree("merged");
        let mut github = GitHub::unavailable(gh::Unavailable::NotFound);
        let mut rule = Rule::new(Some(&mut github));

        let identities = [&one, &two, &merged_worktree].map(|path| fixture.identity(path));
        check_with(
            &mut rule,
            &fixture.repo,
            fetched(&fixture.repo),
            &identities,
        );

        assert_eq!(
            rule.skipped_checks().collect::<Vec<_>>(),
            [SkippedCheck::PullRequests {
                cause: PullRequestSkip::Gh(gh::Unavailable::NotFound),
                worktrees: 2
            }]
        );
        drop(rule);
        assert!(github.calls.is_empty());
    }

    #[test]
    fn asks_whether_pull_requests_are_available_once_per_run() {
        let fixture = github_fixture();
        let one = fixture.identity(&ahead(&fixture, "one"));
        let two = fixture.identity(&ahead(&fixture, "two"));
        let mut github = GitHub::unavailable(gh::Unavailable::LoginUnconfirmed);
        let mut rule = Rule::new(Some(&mut github));

        check_with(&mut rule, &fixture.repo, fetched(&fixture.repo), [&one]);
        check_with(&mut rule, &fixture.repo, fetched(&fixture.repo), [&two]);

        assert_eq!(
            rule.skipped_checks().collect::<Vec<_>>(),
            [SkippedCheck::PullRequests {
                cause: PullRequestSkip::Gh(gh::Unavailable::LoginUnconfirmed),
                worktrees: 2
            }]
        );
        drop(rule);
        assert_eq!(github.probes, 1);
    }

    #[test]
    fn a_remote_that_is_not_github_is_on_the_verdict_and_not_a_skipped_check() {
        let fixture = Fixture::cloned("main");
        let worktree = fixture.identity(&ahead(&fixture, "feature"));
        let mut github = GitHub::default();
        let mut rule = Rule::new(Some(&mut github));

        let check = check_with(
            &mut rule,
            &fixture.repo,
            fetched(&fixture.repo),
            [&worktree],
        );

        assert_eq!(check.github_repository, None);
        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &Verdict {
                unchecked_origin: Some(UncheckedOrigin { host: None }),
                ..not_merged(&[ReviewReason::NotMerged], None)
            }
        );
        assert_eq!(rule.skipped_checks().count(), 0);
        drop(rule);
        assert_eq!(github.probes, 0);
    }

    #[test]
    fn checks_no_pull_request_and_reports_nothing_without_a_remote() {
        let fixture = Fixture::new();
        let worktree = fixture.identity(&ahead(&fixture, "feature"));
        let mut github = GitHub::default();
        let mut rule = Rule::new(Some(&mut github));

        check_with(
            &mut rule,
            &fixture.repo,
            fetched(&fixture.repo),
            [&worktree],
        );

        assert_eq!(rule.skipped_checks().count(), 0);
        drop(rule);
        assert_eq!(github.probes, 0);
    }

    #[test]
    fn looks_up_no_pull_request_for_a_worktree_in_the_default_branch() {
        let fixture = github_fixture();
        let worktree = fixture.worktree("merged");
        let mut github = GitHub::default();

        let verdict = verdict(&fixture, &mut github, &worktree);

        assert_eq!(verdict, merged(None));
        assert_eq!(github.probes, 0);
        assert!(github.calls.is_empty());
    }

    #[test]
    fn looks_up_no_pull_request_for_a_detached_worktree() {
        let fixture = github_fixture();
        let worktree = fixture.home.join("worktrees/detached");
        git(
            &fixture.repo,
            &["worktree", "add", "-q", "--detach", &text(&worktree)],
        );
        commit(&worktree, "work.txt", "work");
        let mut github = GitHub::default().with("detached", State::Merged, &head(&worktree));
        let mut rule = Rule::new(Some(&mut github));

        let check = check_with(
            &mut rule,
            &fixture.repo,
            fetched(&fixture.repo),
            [&fixture.identity(&worktree)],
        );

        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &not_merged(&[ReviewReason::NotMerged], None)
        );
        assert_eq!(rule.skipped_checks().count(), 0);
        drop(rule);
        assert_eq!(github.probes, 0);
    }

    const NON_UTF8_CHECK: SkippedCheck = SkippedCheck::PullRequests {
        cause: PullRequestSkip::BranchNotUtf8,
        worktrees: 1,
    };

    #[test]
    fn skips_the_pull_request_check_for_a_branch_name_that_is_not_utf8() {
        let Some(fixture) = Fixture::cloned_reftable("main") else {
            return;
        };
        fixture.serve_origin_as_github();
        let worktree = fixture.non_utf8_worktree();
        commit(&worktree, "work.txt", "work");
        let mut github = GitHub::default();
        let mut rule = Rule::new(Some(&mut github));

        let check = check_with(
            &mut rule,
            &fixture.repo,
            fetched(&fixture.repo),
            [&fixture.identity(&worktree)],
        );

        assert_eq!(
            check.verdicts[0].as_ref().unwrap(),
            &not_merged(&[ReviewReason::NotMerged], None)
        );
        assert_eq!(rule.skipped_checks().collect::<Vec<_>>(), [NON_UTF8_CHECK]);
        drop(rule);
        assert_eq!(github.probes, 0);
        assert!(github.calls.is_empty());
    }

    #[test]
    fn names_the_branch_not_gh_when_both_stop_the_pull_request_check() {
        let Some(fixture) = Fixture::cloned_reftable("main") else {
            return;
        };
        fixture.serve_origin_as_github();
        let worktree = fixture.non_utf8_worktree();
        commit(&worktree, "work.txt", "work");
        let mut github = GitHub::unavailable(gh::Unavailable::NotFound);
        let mut rule = Rule::new(Some(&mut github));

        check_with(
            &mut rule,
            &fixture.repo,
            fetched(&fixture.repo),
            [&fixture.identity(&worktree)],
        );

        assert_eq!(rule.skipped_checks().collect::<Vec<_>>(), [NON_UTF8_CHECK]);
    }

    #[test]
    fn a_worktree_on_a_non_utf8_branch_is_merged_without_a_skipped_check() {
        let Some(fixture) = Fixture::cloned_reftable("main") else {
            return;
        };
        fixture.serve_origin_as_github();
        let worktree = fixture.non_utf8_worktree();
        let mut github = GitHub::default();
        let mut rule = Rule::new(Some(&mut github));

        let check = check_with(
            &mut rule,
            &fixture.repo,
            fetched(&fixture.repo),
            [&fixture.identity(&worktree)],
        );

        assert_eq!(check.verdicts[0].as_ref().unwrap(), &merged(None));
        assert_eq!(rule.skipped_checks().count(), 0);
        drop(rule);
        assert!(github.calls.is_empty());
    }

    #[test]
    fn a_remote_that_is_not_github_is_stated_before_a_branch_name_that_is_not_utf8() {
        let Some(fixture) = Fixture::cloned_reftable("main") else {
            return;
        };
        let worktree = fixture.non_utf8_worktree();
        commit(&worktree, "work.txt", "work");
        let mut github = GitHub::default();
        let mut rule = Rule::new(Some(&mut github));

        let check = check_with(
            &mut rule,
            &fixture.repo,
            fetched(&fixture.repo),
            [&fixture.identity(&worktree)],
        );

        assert_eq!(
            check.verdicts[0].as_ref().unwrap().unchecked_origin,
            Some(UncheckedOrigin { host: None })
        );
        assert_eq!(rule.skipped_checks().count(), 0);
    }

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
    fn an_origin_that_is_not_github_is_named_by_its_host() {
        for (url, host) in [
            ("ssh://git@gitlab.com/acme/app.git", Some("gitlab.com")),
            ("git@gitlab.com:acme/app.git", Some("gitlab.com")),
            ("gl:acme/app.git", Some("gl")),
            (
                "https://user@git.example.com:8443/acme/app",
                Some("git.example.com"),
            ),
            ("/srv/git/app.git", None),
            ("/srv/git:old/app.git", None),
            ("../app.git", None),
            ("file:///srv/git/app.git", None),
        ] {
            let Origin::NotGitHub(origin) = origin(Some(url.to_owned())) else {
                panic!("{url} is not GitHub");
            };
            assert_eq!(origin.host.as_deref(), host, "{url}");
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
