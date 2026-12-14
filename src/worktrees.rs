use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, ErrorKind};
use std::mem;
use std::os::unix::ffi::OsStrExt;
use std::panic;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::config::ScanFolder;
use crate::display;
use crate::git;
use crate::identity::{self, Identity};
use crate::merged::{
    self, Commits, Comparison, DefaultBranch, PullRequestSkip, PullRequests, RepositoryCheck,
    Resolution, Verdict,
};
use crate::plan::{
    Candidate, Failure, Plan, Review, ReviewReason, Skipped, SkippedCheck, StaleRecord, Step,
};
use crate::pool;
use crate::progress::{self, End, Phase, Progress};
use crate::safety;
use crate::scope::{self, NoMatch};
use crate::size::{self, Size};
use crate::worktree_removal;

const GIT_STATE_FILES: [&str; 3] = ["HEAD", "index", "logs/HEAD"];
const GITFILE_PREFIX: &[u8] = b"gitdir: ";

/// The repositories one run cleans, and what finding them added to the plan.
#[derive(Debug, Default)]
pub struct Discovery {
    /// The skipped checks, failures and `--repo` scope of the search.
    pub found: Plan,
    /// In discovery order, limited to the repositories `--repo` names.
    pub repositories: Vec<Found>,
}

/// A repository under the scan folders: its main worktree, and the git folder its worktrees share.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub main: PathBuf,
    pub common_dir: PathBuf,
}

/// Finds the repositories `repos` names among those under the scan folders, or every one found when it
/// names none.
pub fn discover(scan_folders: &[ScanFolder], repos: &[OsString]) -> Result<Discovery, NoMatch> {
    let mut found = Plan::default();
    let mut repositories = find_repositories(scan_folders, &mut found);
    let git_not_found = found.skipped_checks.contains(&SkippedCheck::GitNotFound);
    if !repos.is_empty() && !git_not_found {
        let mains: Vec<PathBuf> = repositories.iter().map(|repo| repo.main.clone()).collect();
        let scope = scope::select(&mains, repos)?;
        repositories.retain(|repo| scope.selected.contains(&repo.main));
        found.scope = Some(scope);
    }
    Ok(Discovery {
        found,
        repositories,
    })
}

/// Plans the worktrees of the repositories discovery found; a worktree untouched since `cutoff`
/// is idle. Each fetch has `fetch_deadline`; without one, the merge check compares with the
/// last fetched default branch.
pub fn plan(
    discovery: Discovery,
    scan_folders: &[ScanFolder],
    cutoff: SystemTime,
    home: &Path,
    fetch_deadline: Option<Duration>,
    pull_requests: Option<&mut dyn PullRequests>,
    progress: &dyn Progress,
) -> Plan {
    let Discovery {
        found: mut plan,
        repositories,
    } = discovery;
    let resolved_scan_folders: Vec<PathBuf> = scan_folders
        .iter()
        .filter_map(|scan_folder| scan_folder.path.canonicalize().ok())
        .collect();
    let listings = pool::each(repositories, |repo| {
        let entries = list_found(&repo);
        Listing::new(repo.main, entries, &resolved_scan_folders)
    });
    plan_listings(
        listings,
        cutoff,
        home,
        fetch_deadline,
        pull_requests,
        progress,
        &mut plan,
    );
    plan.sort_reviews();
    plan
}

/// Plans the listed repositories in their order, whatever order their checks finish in, and
/// measures the idle worktrees inside home in the background while their merged checks run.
fn plan_listings(
    listings: Vec<Listing>,
    cutoff: SystemTime,
    home: &Path,
    fetch_deadline: Option<Duration>,
    pull_requests: Option<&mut dyn PullRequests>,
    progress: &dyn Progress,
    plan: &mut Plan,
) {
    let mut repositories = check_idle(listings, cutoff, progress);
    let inside_home: Vec<PathBuf> = repositories
        .iter()
        .flat_map(|repository| &repository.idle)
        .map(|idle| idle.identity.path.clone())
        .filter(|path| safety::removable(path, home).is_ok())
        .collect();
    let early: Vec<&Path> = inside_home.iter().map(PathBuf::as_path).collect();
    thread::scope(|scope| {
        let (finished, finishing) = mpsc::channel();
        let walk = {
            let early = &early;
            move || {
                size::measure_each(early, |index| {
                    let _ = finished.send(index);
                })
            }
        };
        let walking = thread::Builder::new().spawn_scoped(scope, walk).ok();
        pool::each(
            repositories.iter_mut().collect(),
            Repository::resolve_default_branch,
        );
        let resolutions = || {
            repositories
                .iter()
                .filter_map(|repository| repository.default_branch.as_ref())
        };
        let asks_during_fetch = fetch_deadline.is_some()
            && resolutions().any(Resolution::fetches_from_origin)
            && resolutions().any(Resolution::has_github_origin);
        let mut merged_rule = merged::Rule::new(pull_requests);
        let fetch_and_compare = || {
            let branches = repositories
                .iter_mut()
                .filter_map(Repository::default_branch_to_fetch);
            match fetch_deadline {
                Some(deadline) => merged::fetch_default_branches(branches, deadline, progress),
                None => merged::use_last_fetched(branches),
            }
            compare_commits(repositories, progress)
        };
        let compared = if asks_during_fetch {
            merged_rule.ask_availability_during(fetch_and_compare)
        } else {
            fetch_and_compare()
        };
        let checked = check_merged(compared, &mut merged_rule, progress);
        add_to_plan(checked, home, plan);
        plan.skipped_checks.extend(merged_rule.skipped_checks());
        plan.unanswered.extend(merged_rule.unanswered());
        plan.gh_answer = merged_rule.gh_answer();
        measure_sizes(plan, &early, progress, |report| match walking {
            Some(walking) => {
                finishing.iter().for_each(report);
                walking
                    .join()
                    .unwrap_or_else(|payload| panic::resume_unwind(payload))
            }
            // Without a thread of its own, the walk waits for the merged checks.
            None => size::measure_each(&early, report),
        });
    });
}

/// Starts a counted phase on the live line, unless it has nothing to count, and returns the
/// count.
fn start_phase(
    progress: &dyn Progress,
    activity: &'static str,
    items: impl Iterator<Item = String>,
) -> usize {
    let items: Vec<String> = items.collect();
    let count = items.len();
    if count > 0 {
        progress.phase(Phase::Counted { activity, items });
    }
    count
}

/// How the live line names a worktree: its repository and branch.
fn progress_item(identity: &Identity) -> String {
    let branch = identity.lossy_branch();
    let branch = display::escaped(display::branch(branch.as_deref()));
    format!("{} {branch}", display::folder_name(&identity.repo))
}

/// Reports each planned worktree as its walk finishes: `measure` walks the `early` worktrees, in
/// that order, and a planned worktree outside them is walked after it.
fn measure_sizes(
    plan: &mut Plan,
    early: &[&Path],
    progress: &dyn Progress,
    measure: impl FnOnce(&mut dyn FnMut(usize)) -> Vec<Size>,
) {
    let indices: HashMap<&Path, usize> = early
        .iter()
        .enumerate()
        .map(|(index, path)| (*path, index))
        .collect();
    let identities: Vec<&Identity> = plan
        .to_remove
        .iter()
        .chain(plan.reviews.iter().map(|review| &review.candidate))
        .map(|candidate| &candidate.identity)
        .collect();
    let planned: Vec<Option<usize>> = identities
        .iter()
        .map(|identity| indices.get(identity.path.as_path()).copied())
        .collect();
    let mut item_of = vec![None; early.len()];
    for (item, index) in planned.iter().enumerate() {
        if let Some(index) = index {
            item_of[*index] = Some(item);
        }
    }
    let late: Vec<usize> = (0..planned.len())
        .filter(|item| planned[*item].is_none())
        .collect();
    let late_paths: Vec<&Path> = late
        .iter()
        .map(|item| identities[*item].path.as_path())
        .collect();
    let measured = start_phase(
        progress,
        progress::MEASURING,
        identities.iter().map(|identity| progress_item(identity)),
    );
    let early_sizes = measure(&mut |index| {
        if let Some(item) = item_of[index] {
            progress.finished(item);
        }
    });
    let mut late_sizes =
        size::measure_each(&late_paths, |index| progress.finished(late[index])).into_iter();
    let sizes: Vec<Size> = planned
        .iter()
        .map(|index| match index {
            Some(index) => early_sizes[*index],
            None => late_sizes.next().expect("one late size per late item"),
        })
        .collect();
    let candidates = plan
        .to_remove
        .iter_mut()
        .chain(plan.reviews.iter_mut().map(|review| &mut review.candidate));
    for (candidate, size) in candidates.zip(&sizes) {
        candidate.size = *size;
    }
    if measured > 0 {
        let total: Size = sizes.iter().copied().sum();
        progress.end(End::Done(format!("Measured sizes · {total}")));
    }
}

/// A repository's linked worktrees as its listing sorts them, before their idle checks.
struct Listing {
    path: PathBuf,
    /// What the listing alone settles: the failure of the listing, the folders it can't resolve,
    /// and the counts of what it saw.
    found: Plan,
    linked: Vec<Linked>,
}

impl Listing {
    fn new(path: PathBuf, entries: Result<Vec<Entry>>, scan_folders: &[PathBuf]) -> Self {
        let mut found = Plan::default();
        let linked = match entries.and_then(|entries| listed_from(&path, entries)) {
            Ok(entries) => {
                let whole_repository = scan_folders
                    .iter()
                    .any(|scan_folder| path.starts_with(scan_folder));
                found.seen.repositories += 1;
                let mut linked = Vec::new();
                for entry in entries.into_iter().skip(1) {
                    let scope = if whole_repository {
                        Ok(Scope::Whole)
                    } else {
                        is_under_a_scan_folder(&entry.identity.path, scan_folders).map(|under| {
                            if under {
                                Scope::UnderScanFolder
                            } else {
                                Scope::Outside
                            }
                        })
                    };
                    match scope {
                        Ok(Scope::Outside) if entry.prunable => continue,
                        Ok(scope) => linked.push((entry, scope)),
                        Err(_) => found.skipped.push(Skipped {
                            identity: entry.identity,
                            reason: "can't resolve the folder".to_owned(),
                        }),
                    }
                    found.seen.worktrees += 1;
                }
                linked
                    .into_iter()
                    .map(|(entry, scope)| triage(&path, entry, scope))
                    .collect()
            }
            Err(error) => {
                found.failures.push(Failure {
                    step: Step::Repository(path.clone()),
                    error,
                });
                Vec::new()
            }
        };
        Self {
            path,
            found,
            linked,
        }
    }
}

/// Where a linked worktree sits against the scan folders.
#[derive(Clone, Copy, PartialEq)]
enum Scope {
    /// Its main checkout is under a scan folder.
    Whole,
    UnderScanFolder,
    Outside,
}

/// A linked worktree, settled by its listing or waiting for its idle check.
enum Linked {
    Settled(Settled),
    Unchecked {
        identity: Identity,
        locked: Option<String>,
        outside: bool,
    },
}

/// Where a linked worktree stands before the merged rule.
enum Settled {
    Prune(StaleRecord),
    Skip(Skipped),
    Fail(Failure),
    Idle(Idle),
    /// Used since the cutoff.
    Active,
}

/// Runs the idle check of every listed worktree that needs one, counting them on the live line.
fn check_idle(
    listings: Vec<Listing>,
    cutoff: SystemTime,
    progress: &dyn Progress,
) -> Vec<Repository> {
    let names = listings
        .iter()
        .flat_map(|listing| &listing.linked)
        .filter_map(|linked| match linked {
            Linked::Unchecked { identity, .. } => Some(progress_item(identity)),
            Linked::Settled(_) => None,
        });
    let checked = start_phase(progress, progress::CHECKING, names);
    let mut repositories = Vec::new();
    let mut items = Vec::new();
    let mut unchecked = 0;
    for Listing {
        path,
        found,
        linked,
    } in listings
    {
        repositories.push((path, found, linked.len()));
        for linked in linked {
            let item = unchecked;
            unchecked += usize::from(matches!(linked, Linked::Unchecked { .. }));
            items.push((item, linked));
        }
    }
    let failed = AtomicUsize::new(0);
    let mut settled = pool::each(items, |(item, linked)| match linked {
        Linked::Settled(settled) => settled,
        Linked::Unchecked {
            identity,
            locked,
            outside,
        } => {
            progress.started(item);
            let settled = settle_idle(identity, locked, outside, cutoff);
            if matches!(settled, Settled::Fail(_)) {
                failed.fetch_add(1, Ordering::Relaxed);
            }
            progress.finished(item);
            settled
        }
    })
    .into_iter();
    if checked > 0 {
        progress.end(checking_row(checked, failed.into_inner()));
    }
    repositories
        .into_iter()
        .map(|(path, found, linked)| Repository::new(path, found, settled.by_ref().take(linked)))
        .collect()
}

fn checking_row(checked: usize, failed: usize) -> End {
    let worktrees = |n| display::count(n, "worktree");
    match (checked - failed, failed) {
        (checked, 0) => End::Done(format!("Checked {}", worktrees(checked))),
        (0, failed) => End::Failed(format!("Couldn't check {}", worktrees(failed))),
        (checked, failed) => {
            End::Failed(format!("Checked {} · {failed} failed", worktrees(checked)))
        }
    }
}

/// A repository's idle worktrees, found before its default branch is fetched.
struct Repository {
    /// The folder git lists as the main worktree, which no removal touches; every git call for
    /// the repository runs there.
    path: PathBuf,
    /// The failures, skipped worktrees and stale records found so far, planned in repository order.
    found: Plan,
    idle: Vec<Idle>,
    /// Resolved only when the repository has idle worktrees.
    default_branch: Option<Resolution>,
}

impl Repository {
    fn new(path: PathBuf, mut found: Plan, linked: impl Iterator<Item = Settled>) -> Self {
        let mut idle = Vec::new();
        for settled in linked {
            match settled {
                Settled::Prune(record) => found.records_to_prune.push(record),
                Settled::Skip(skipped) => found.skipped.push(skipped),
                Settled::Fail(failure) => found.failures.push(failure),
                Settled::Idle(worktree) => idle.push(worktree),
                Settled::Active => found.seen.active += 1,
            }
        }
        Self {
            path,
            found,
            idle,
            default_branch: None,
        }
    }

    fn resolve_default_branch(&mut self) {
        if !self.idle.is_empty() {
            self.default_branch = Some(merged::resolve_default_branch(&self.path));
        }
    }

    fn default_branch_to_fetch(&mut self) -> Option<&mut DefaultBranch> {
        self.default_branch.as_mut()?.default_branch_to_fetch()
    }
}

/// Each repository with its comparison, and the commits of every idle worktree, in order.
struct Compared {
    repositories: Vec<(Repository, Option<Comparison>)>,
    commits: Vec<Result<Commits>>,
    /// The repositories with a GitHub origin, whose pull requests may need a lookup.
    lookups: usize,
}

/// Checks the commits of every idle worktree, each repository and head once, then starts the
/// lookup phase.
fn compare_commits(repositories: Vec<Repository>, progress: &dyn Progress) -> Compared {
    let compared: Vec<(Repository, Option<Comparison>)> = repositories
        .into_iter()
        .map(|mut repository| {
            let comparison = repository
                .default_branch
                .take()
                .map(|resolution| Comparison::new(&repository.path, resolution));
            (repository, comparison)
        })
        .collect();
    let worktrees: Vec<(usize, &Comparison, &Identity)> = compared
        .iter()
        .enumerate()
        .flat_map(|(index, (repository, comparison))| {
            comparison.iter().flat_map(move |comparison| {
                repository
                    .idle
                    .iter()
                    .map(move |idle| (index, comparison, &idle.identity))
            })
        })
        .collect();
    let key =
        |(index, _, identity): &(usize, &Comparison, &Identity)| (*index, identity.head.clone());
    let mut seen = HashSet::new();
    let (keys, firsts): (Vec<_>, Vec<_>) = worktrees
        .iter()
        .filter(|worktree| seen.insert(key(worktree)))
        .map(|worktree| (key(worktree), *worktree))
        .unzip();
    let checked = pool::each(firsts, |(_, comparison, identity)| {
        comparison.commits(identity)
    });
    let mut answers: HashMap<_, Result<Commits>> = keys.into_iter().zip(checked).collect();
    let commits = worktrees
        .iter()
        .map(|worktree @ (_, comparison, identity)| {
            let key = key(worktree);
            match answers.get(&key) {
                Some(Ok(commits)) => Ok(commits.clone()),
                Some(Err(_)) => answers.remove(&key).expect("an answer was found"),
                // A worktree whose head failed its check in another worktree checks itself.
                None => comparison.commits(identity),
            }
        })
        .collect();
    let looked_up = compared.iter().filter_map(|(repository, comparison)| {
        let looks_up = comparison
            .as_ref()
            .is_some_and(Comparison::has_github_origin);
        looks_up.then(|| display::folder_name(&repository.path))
    });
    let lookups = start_phase(progress, progress::LOOKING_UP, looked_up);
    Compared {
        repositories: compared,
        commits,
        lookups,
    }
}

/// Looks up pull requests one repository at a time, in order.
fn check_merged(
    compared: Compared,
    merged_rule: &mut merged::Rule,
    progress: &dyn Progress,
) -> Vec<(Repository, Option<RepositoryCheck>)> {
    let mut commits = compared.commits.into_iter();
    let mut lookups = 0;
    let checked = compared
        .repositories
        .into_iter()
        .map(|(repository, comparison)| {
            let check = comparison.map(|comparison| {
                let item = comparison.has_github_origin().then(|| {
                    lookups += 1;
                    lookups - 1
                });
                if let Some(item) = item {
                    progress.started(item);
                }
                let worktrees = repository.idle.iter().map(|idle| &idle.identity);
                let check = merged_rule.check(comparison, worktrees.zip(commits.by_ref()));
                if let Some(item) = item {
                    progress.finished(item);
                }
                check
            });
            (repository, check)
        })
        .collect();
    if compared.lookups > 0 {
        let looked_up = merged_rule.looked_up();
        match merged_rule.gh_answer() {
            Some(Err(unavailable)) => progress.end(End::Skipped(format!(
                "Pull requests on GitHub · skipped, {}",
                PullRequestSkip::Gh(unavailable).reason()
            ))),
            _ if looked_up > 0 => {
                progress.end(lookups_row(looked_up, merged_rule.failed_lookups()));
            }
            _ => {}
        }
    }
    checked
}

fn lookups_row(lookups: usize, failed: usize) -> End {
    let repositories = |n| display::plural(n, "repository", "repositories");
    match (lookups - failed, failed) {
        (checked, 0) => End::Done(format!(
            "Checked pull requests on GitHub for {}",
            repositories(checked)
        )),
        (0, failed) => End::Failed(format!(
            "Couldn't check pull requests on GitHub for {}",
            repositories(failed)
        )),
        (checked, failed) => End::Failed(format!(
            "Checked pull requests on GitHub for {} · {failed} failed",
            repositories(checked)
        )),
    }
}

/// Judges every idle worktree from its verdict and the local checks that follow it, then adds
/// each repository to the plan in order.
fn add_to_plan(
    mut checked: Vec<(Repository, Option<RepositoryCheck>)>,
    home: &Path,
    plan: &mut Plan,
) {
    let mut counts = Vec::new();
    let mut worktrees = Vec::new();
    for (repository, check) in &mut checked {
        let verdicts = check
            .as_mut()
            .map(|check| mem::take(&mut check.verdicts))
            .unwrap_or_default();
        let before = worktrees.len();
        worktrees.extend(mem::take(&mut repository.idle).into_iter().zip(verdicts));
        counts.push(worktrees.len() - before);
    }
    let mut judged =
        pool::each(worktrees, |(idle, verdict)| judge(idle, verdict, home)).into_iter();
    for ((repository, check), count) in checked.into_iter().zip(counts) {
        let Repository { path, found, .. } = repository;
        plan.append(found);
        let Some(check) = check else {
            continue;
        };
        plan.failures.extend(check.failures);
        if let Some(reference) = check.default_branch {
            plan.default_branches.insert(path, reference);
        }
        for judged in judged.by_ref().take(count) {
            match judged {
                Judged::Remove(identity) => plan.to_remove.push(candidate(identity)),
                Judged::Review(
                    identity,
                    Verdict {
                        reasons,
                        pull_request,
                        unchecked_origin,
                    },
                    last_change,
                ) => {
                    plan.reviews.push(Review {
                        candidate: candidate(identity),
                        reasons,
                        pull_request,
                        unchecked_origin,
                        last_change,
                        default_branch: check.compared_with.clone(),
                        github_repository: check.github_repository.clone(),
                    });
                }
                Judged::Skip(skipped) => plan.skipped.push(skipped),
                Judged::Fail(failure) => plan.failures.push(failure),
            }
        }
    }
}

/// Where an idle worktree goes in the plan.
enum Judged {
    Remove(Identity),
    Review(Identity, Verdict, SystemTime),
    Skip(Skipped),
    Fail(Failure),
}

/// Runs the change check only on a verdict, and the submodule check only on a merged worktree
/// that may be removed.
fn judge(
    Idle {
        identity,
        git_dir,
        files,
        last_change,
        outside,
    }: Idle,
    verdict: Result<Verdict>,
    home: &Path,
) -> Judged {
    let review = verdict.and_then(|mut verdict| {
        if files.untracked || worktree_removal::has_changes(&identity.path)? {
            verdict.reasons.push(ReviewReason::Changes);
        }
        Ok(verdict)
    });
    let mut verdict = match review {
        Ok(verdict) => verdict,
        Err(error) => {
            return Judged::Fail(Failure {
                step: Step::Worktree(identity),
                error,
            });
        }
    };
    if verdict.reasons.is_empty() {
        if let Err(refusal) = safety::removable(&identity.path, home) {
            return Judged::Skip(Skipped {
                identity,
                reason: format!("{refusal:#}"),
            });
        }
        match worktree_removal::has_submodules(&identity.path, &git_dir, &files.gitlinks) {
            Ok(false) if outside => verdict.reasons.push(ReviewReason::OutsideScanFolders),
            Ok(false) => return Judged::Remove(identity),
            Ok(true) => verdict.reasons.push(ReviewReason::Submodules),
            Err(error) => {
                return Judged::Fail(Failure {
                    step: Step::Worktree(identity),
                    error,
                });
            }
        }
    }
    Judged::Review(identity, verdict, last_change)
}

/// Resolves the folders under the scan folders on the pool, and records the outcomes in scan folder and folder
/// order.
fn find_repositories(scan_folders: &[ScanFolder], plan: &mut Plan) -> Vec<Found> {
    let walks: Vec<(&ScanFolder, io::Result<Vec<PathBuf>>)> = scan_folders
        .iter()
        .map(|scan_folder| (scan_folder, repository_folders(scan_folder)))
        .collect();
    let folders: Vec<(&Path, &Path)> = walks
        .iter()
        .flat_map(|(scan_folder, folders)| {
            folders
                .iter()
                .flatten()
                .map(|folder| (folder.as_path(), scan_folder.path.as_path()))
        })
        .collect();
    let mut resolved = pool::each(folders, |(folder, scan_folder)| {
        common_dir_within(folder, scan_folder)
    })
    .into_iter();
    let mut common_dirs = HashSet::new();
    let mut repositories = Vec::new();
    for (scan_folder, folders) in walks {
        let folders = match folders {
            Ok(folders) => folders,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                plan.skipped_checks
                    .push(SkippedCheck::ScanFolderNotFound(scan_folder.path.clone()));
                continue;
            }
            Err(error) => {
                plan.failures.push(Failure {
                    step: Step::ScanFolder(scan_folder.path.clone()),
                    error: error.into(),
                });
                continue;
            }
        };
        if folders.is_empty() {
            plan.skipped_checks
                .push(SkippedCheck::ScanFolderWithoutRepositories(
                    scan_folder.clone(),
                ));
        }
        for (folder, common_dir) in folders.into_iter().zip(resolved.by_ref()) {
            match common_dir {
                Ok(common_dir) => {
                    if common_dirs.insert(common_dir.clone()) {
                        repositories.push(Found {
                            main: main_worktree(&common_dir),
                            common_dir,
                        });
                    }
                }
                Err(error) if git::is_not_installed(&error) => {
                    plan.skipped_checks.push(SkippedCheck::GitNotFound);
                    return Vec::new();
                }
                Err(error) => plan.failures.push(Failure {
                    step: Step::Repository(folder),
                    error,
                }),
            }
        }
    }
    repositories
}

/// The folders that look like repositories up to the scan folder's depth, in path order.
pub fn repository_folders(scan_folder: &ScanFolder) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    add_repository_folders(&scan_folder.path, scan_folder.depth.get(), &mut found)?;
    Ok(found)
}

/// Walks `levels` deep below `folder`, never into a repository, a `.git` folder, or a symlink.
fn add_repository_folders(folder: &Path, levels: u32, found: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut children: Vec<PathBuf> = fs::read_dir(folder)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| !is_git_metadata_name(path) && path.is_dir())
        .collect();
    children.sort();
    for child in children {
        if looks_like_repository(&child) {
            found.push(child);
        } else if levels > 1 && !child.is_symlink() {
            // shortcut: a folder balai can't read below the scan folder is passed over silently.
            let _ = add_repository_folders(&child, levels - 1, found);
        }
    }
    Ok(())
}

/// Compares real paths, so a symlink can't bring a folder outside the scan folders under one.
fn is_under_a_scan_folder(path: &Path, scan_folders: &[PathBuf]) -> io::Result<bool> {
    let real = real_path(path)?;
    Ok(scan_folders
        .iter()
        .any(|scan_folder| real.starts_with(scan_folder)))
}

/// A missing folder, such as a stale record's, resolves through its parent.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    match path.canonicalize() {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(error);
            };
            Ok(parent.canonicalize()?.join(name))
        }
        resolved => resolved,
    }
}

fn is_git_metadata_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
}

fn looks_like_repository(dir: &Path) -> bool {
    let is_checkout = fs::symlink_metadata(dir.join(".git")).is_ok();
    let is_bare = dir.join("HEAD").is_file() && dir.join("objects").is_dir();
    is_checkout || is_bare
}

/// Where git puts the main worktree: the common directory's parent when it is a `.git` folder,
/// otherwise the common directory itself, as in a bare repository.
pub fn main_worktree(common_dir: &Path) -> PathBuf {
    match common_dir.parent() {
        Some(parent) if common_dir.file_name() == Some(OsStr::new(".git")) => parent.to_owned(),
        _ => common_dir.to_owned(),
    }
}

fn common_dir_within(dir: &Path, scan_folder: &Path) -> Result<PathBuf> {
    read_common_dir(git::at(dir).env("GIT_CEILING_DIRECTORIES", scan_folder))
}

fn common_dir(repo: &Path) -> Result<PathBuf> {
    read_common_dir(&mut git::at(repo))
}

fn read_common_dir(command: &mut Command) -> Result<PathBuf> {
    let output =
        git::output(command.args(["rev-parse", "--path-format=absolute", "--git-common-dir"]))?;
    Ok(path_from_line(&output))
}

struct Idle {
    identity: Identity,
    git_dir: PathBuf,
    files: Files,
    /// The newest change to its files or git state.
    last_change: SystemTime,
    /// Outside every scan folder, so never removed without a review.
    outside: bool,
}

/// Counts the records `git worktree prune` removed, including any that went stale after the plan.
pub fn prune_records(repo: &Path) -> Result<usize> {
    let records = common_dir(repo)?.join("worktrees");
    let mut before = entry_names(&records)?;
    before.retain(|name| records.join(name).is_dir());
    git::output(git::at(repo).args(["worktree", "prune"]))?;
    let after = entry_names(&records)?;
    Ok(before.difference(&after).count())
}

fn entry_names(records: &Path) -> Result<HashSet<OsString>> {
    let names = match fs::read_dir(records) {
        Ok(entries) => entries
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect(),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(HashSet::new()),
        Err(error) => Err(error),
    };
    names.with_context(|| format!("can't read {}", records.display()))
}

#[derive(Debug, PartialEq)]
struct Entry {
    identity: Identity,
    locked: Option<String>,
    prunable: bool,
}

/// Lists the main worktree alone, without git, when the repository holds no worktree record.
fn list_found(repo: &Found) -> Result<Vec<Entry>> {
    if may_have_linked_worktrees(repo) {
        return list(&repo.main);
    }
    Ok(vec![Entry {
        identity: Identity {
            path: repo.main.clone(),
            repo: repo.main.clone(),
            head: None,
            reference: None,
        },
        locked: None,
        prunable: false,
    }])
}

/// A bare repository, or a `worktrees` folder that holds anything, leaves the answer to git.
fn may_have_linked_worktrees(repo: &Found) -> bool {
    if repo.common_dir != repo.main.join(".git") {
        return true;
    }
    match fs::read_dir(repo.common_dir.join("worktrees")) {
        Ok(mut records) => records.next().is_some(),
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

fn list(repo: &Path) -> Result<Vec<Entry>> {
    let output = git::output(git::at(repo).args(["worktree", "list", "--porcelain", "-z"]))?;
    Ok(parse_list(repo, &output))
}

/// Keeps a listing only when git lists `repo` as the main worktree, so no planned removal can
/// take away the folder the repository's git calls run from.
fn listed_from(repo: &Path, entries: Vec<Entry>) -> Result<Vec<Entry>> {
    match entries.first() {
        Some(main) if main.identity.path == repo => Ok(entries),
        Some(main) => bail!(
            "can't resolve the main checkout: git lists {}",
            main.identity.path.display()
        ),
        None => bail!("can't resolve the main checkout: git lists no worktree"),
    }
}

fn parse_list(repo: &Path, output: &[u8]) -> Vec<Entry> {
    let mut entries = Vec::new();
    for field in output.split(|byte| *byte == 0) {
        let (key, value) = match field.iter().position(|byte| *byte == b' ') {
            Some(space) => (&field[..space], &field[space + 1..]),
            None => (field, &[][..]),
        };
        match key {
            b"worktree" => entries.push(Entry {
                identity: Identity {
                    path: PathBuf::from(OsStr::from_bytes(value)),
                    repo: repo.to_owned(),
                    head: None,
                    reference: None,
                },
                locked: None,
                prunable: false,
            }),
            b"HEAD" => {
                if let Some(entry) = entries.last_mut() {
                    entry.identity.head = commit_id(value);
                }
            }
            b"branch" => {
                if let Some(entry) = entries.last_mut() {
                    entry.identity.reference = Some(value.to_owned());
                }
            }
            b"locked" => {
                if let Some(entry) = entries.last_mut() {
                    entry.locked = Some(String::from_utf8_lossy(value).into_owned());
                }
            }
            b"prunable" => {
                if let Some(entry) = entries.last_mut() {
                    entry.prunable = true;
                }
            }
            _ => {}
        }
    }
    entries
}

/// `git worktree list` gives a checkout on a branch with no commits the all-zero HEAD.
fn commit_id(head: &[u8]) -> Option<String> {
    if head.iter().all(|byte| *byte == b'0') {
        return None;
    }
    Some(String::from_utf8_lossy(head).into_owned())
}

fn candidate(identity: Identity) -> Candidate {
    Candidate {
        size: Size::ZERO,
        identity,
    }
}

/// Settles a stale record or a locked worktree whose folder is missing without an idle check.
/// Prunes only for a whole repository, since `git worktree prune` takes every stale record it has.
fn triage(repo: &Path, entry: Entry, scope: Scope) -> Linked {
    let Entry {
        identity,
        locked,
        prunable,
    } = entry;
    if prunable {
        return Linked::Settled(if scope == Scope::Whole {
            Settled::Prune(StaleRecord {
                repo: repo.to_owned(),
                path: identity.path,
            })
        } else {
            Settled::Skip(Skipped {
                identity,
                reason: "not cleaned up: main checkout outside your folders".to_owned(),
            })
        });
    }
    if locked.is_some() && !identity.path.exists() {
        return Linked::Settled(Settled::Skip(Skipped {
            identity,
            reason: "locked, folder missing".to_owned(),
        }));
    }
    Linked::Unchecked {
        identity,
        locked,
        outside: scope == Scope::Outside,
    }
}

fn settle_idle(
    identity: Identity,
    locked: Option<String>,
    outside: bool,
    cutoff: SystemTime,
) -> Settled {
    let idle = idle_git_dir(&identity.path, cutoff).and_then(|idle| {
        idle.map(|(git_dir, files, last_change)| {
            Ok((
                git_dir,
                files,
                last_change,
                identity::checked_out(&identity.path)?,
            ))
        })
        .transpose()
    });
    match idle {
        Ok(None) => Settled::Active,
        Ok(Some((git_dir, files, last_change, reference))) => {
            let identity = Identity {
                reference,
                ..identity
            };
            match locked {
                Some(reason) => Settled::Skip(Skipped {
                    identity,
                    reason: lock_reason(&reason),
                }),
                None => Settled::Idle(Idle {
                    identity,
                    git_dir,
                    files,
                    last_change,
                    outside,
                }),
            }
        }
        Err(error) => Settled::Fail(Failure {
            step: Step::Worktree(identity),
            error,
        }),
    }
}

fn lock_reason(reason: &str) -> String {
    if reason.is_empty() {
        "locked".to_owned()
    } else {
        format!("locked ({reason})")
    }
}

pub fn git_dir(worktree: &Path) -> Result<PathBuf> {
    if let Some(git_dir) = gitfile_target(worktree) {
        return Ok(git_dir);
    }
    Ok(path_from_line(&git::output(
        git::at(worktree).args(["rev-parse", "--absolute-git-dir"]),
    )?))
}

/// The git folder a linked worktree's `.git` file names, or `None` when git could resolve it differently.
fn gitfile_target(worktree: &Path) -> Option<PathBuf> {
    let git_dir = gitfile_path(worktree)?;
    let is_linked_git_dir = git_dir.join("HEAD").is_file() && git_dir.join("commondir").is_file();
    is_linked_git_dir.then_some(git_dir)
}

/// The folder a `.git` file names, read as git reads it.
pub fn gitfile_path(worktree: &Path) -> Option<PathBuf> {
    let gitfile = worktree.join(".git");
    if !fs::symlink_metadata(&gitfile).ok()?.is_file() {
        return None;
    }
    let contents = fs::read(gitfile).ok()?;
    let target = contents.strip_prefix(GITFILE_PREFIX)?;
    let end = target
        .iter()
        .rposition(|byte| !matches!(byte, b'\n' | b'\r'))
        .map_or(0, |last| last + 1);
    let target = &target[..end];
    if target.is_empty() || target.iter().any(|byte| matches!(byte, 0 | b'\n' | b'\r')) {
        return None;
    }
    Some(worktree.join(OsStr::from_bytes(target)))
}

/// An idle worktree's git folder, files and newest change, or `None` when it changed after
/// `cutoff`. Only a git folder read from the `.git` file may end the check before git lists the
/// files.
fn idle_git_dir(
    worktree: &Path,
    cutoff: SystemTime,
) -> Result<Option<(PathBuf, Files, SystemTime)>> {
    if let Some(git_dir) = gitfile_target(worktree) {
        let Some(git_state) = idle_git_state(&git_dir, cutoff)? else {
            return Ok(None);
        };
        return Ok(idle_files(worktree, cutoff)?
            .map(|(files, last_change)| (git_dir, files, last_change.max(git_state))));
    }
    let git_dir = git_dir(worktree)?;
    let Some((files, last_change)) = idle_files(worktree, cutoff)? else {
        return Ok(None);
    };
    Ok(idle_git_state(&git_dir, cutoff)?
        .map(|git_state| (git_dir, files, last_change.max(git_state))))
}

fn idle_git_state(git_dir: &Path, cutoff: SystemTime) -> Result<Option<SystemTime>> {
    last_change_by(
        GIT_STATE_FILES.iter().map(|name| git_dir.join(name)),
        cutoff,
    )
}

/// What `git ls-files` shows of an idle worktree's files.
struct Files {
    /// Any untracked file that isn't ignored.
    untracked: bool,
    /// The gitlink entries of the index, as `git ls-files --stage -z` gives them.
    gitlinks: Vec<u8>,
}

/// The worktree's files and the newest change to them, or `None` when one changed after `cutoff`.
fn idle_files(worktree: &Path, cutoff: SystemTime) -> Result<Option<(Files, SystemTime)>> {
    let listed = git::output(git::at(worktree).args([
        "ls-files",
        "-t",
        "--cached",
        "--others",
        "--exclude-standard",
        "--stage",
        "-z",
    ]))?;
    let mut files = Files {
        untracked: false,
        gitlinks: Vec::new(),
    };
    let mut names = Vec::new();
    for entry in listed.split(|byte| *byte == 0) {
        let [tag, b' ', rest @ ..] = entry else {
            continue;
        };
        if *tag == b'?' {
            files.untracked = true;
            names.push(rest);
        } else if let Some(tab) = rest.iter().position(|byte| *byte == b'\t') {
            names.push(&rest[tab + 1..]);
            if rest.starts_with(b"160000 ") {
                files.gitlinks.extend_from_slice(rest);
                files.gitlinks.push(0);
            }
        }
    }
    // shortcut: the idle check uses surviving file mtimes, so it cannot date deletions.
    let paths = names
        .into_iter()
        .map(|name| worktree.join(OsStr::from_bytes(name)));
    Ok(last_change_by(paths, cutoff)?.map(|last_change| (files, last_change)))
}

/// The newest modification time of the `paths` that exist, or `None` as soon as one is after
/// `cutoff`.
fn last_change_by(
    paths: impl Iterator<Item = PathBuf>,
    cutoff: SystemTime,
) -> Result<Option<SystemTime>> {
    let mut newest = UNIX_EPOCH;
    for path in paths {
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                let modified = metadata.modified()?;
                if modified > cutoff {
                    return Ok(None);
                }
                newest = newest.max(modified);
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Some(newest))
}

fn path_from_line(output: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(
        output.strip_suffix(b"\n").unwrap_or(output),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex};

    use crate::gh::{self, State};
    use crate::progress::{self, Silent};
    use crate::removal::{self, Summary};
    use crate::test_support::{
        DEADLINE, Fixture, GitHub, Recorder, SUBMODULE, Script, commit, git, init_submodules,
    };

    fn plan_from(fixture: &Fixture, entries: Vec<Entry>) -> Plan {
        let mut plan = Plan::default();
        let listing = Listing::new(
            fixture.repo.clone(),
            Ok(entries),
            std::slice::from_ref(&fixture.home),
        );
        plan_listings(
            vec![listing],
            SystemTime::now() + Duration::from_secs(60),
            &fixture.home,
            Some(DEADLINE),
            Some(&mut GitHub::default()),
            &Silent,
            &mut plan,
        );
        plan
    }

    fn plan_under(scan_folder: &Path, home: &Path) -> Plan {
        let scan_folders = [crate::test_support::scan_folder(scan_folder)];
        plan(
            discover(&scan_folders, &[]).expect("no --repo value to miss"),
            &scan_folders,
            SystemTime::now() + Duration::from_secs(60),
            home,
            Some(DEADLINE),
            Some(&mut GitHub::default()),
            &Silent,
        )
    }

    fn remove_all(plan: &Plan, home: &Path) -> Summary {
        let mut summary = Summary::for_plan(plan);
        removal::run(plan, home, &mut Script::default(), &mut summary);
        summary
    }

    #[test]
    fn a_deep_scan_stops_at_a_symlink_into_a_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().join("outer");
        fs::create_dir_all(outer.join(".git")).unwrap();
        fs::create_dir_all(outer.join("vendor/nested/.git")).unwrap();
        let scan_folder = dir.path().join("scan");
        fs::create_dir(&scan_folder).unwrap();
        symlink(&outer, scan_folder.join("outer")).unwrap();
        symlink(outer.join("vendor"), scan_folder.join("vendor")).unwrap();

        let found = repository_folders(&ScanFolder {
            path: scan_folder.clone(),
            depth: std::num::NonZeroU32::new(3).unwrap(),
        })
        .unwrap();

        assert_eq!(found, [scan_folder.join("outer")]);
    }

    #[test]
    fn removes_the_worktrees_under_the_scan_folders_of_a_main_checkout_outside_them() {
        let fixture = Fixture::new();
        let scan_folder = fixture.home.join("worktrees");
        let first = fixture.worktree("a-feature");
        let later = fixture.worktree("z-later");
        let outside = fixture.worktree_at(&fixture.home.join("elsewhere/outside"), "outside");
        fixture.worktree_at(&scan_folder.join("nested/moved"), "moved");
        let moved_parent = fixture.home.join("elsewhere/moved-parent");
        fs::rename(scan_folder.join("nested"), &moved_parent).unwrap();
        symlink(&moved_parent, scan_folder.join("nested")).unwrap();
        fs::write(fixture.repo.join(".git/info/exclude"), "*.local\n").unwrap();
        fs::write(outside.join("settings.local"), "kept\n").unwrap();
        fs::write(moved_parent.join("moved/settings.local"), "kept\n").unwrap();

        let plan = plan_under(&scan_folder, &fixture.home);
        let summary = remove_all(&plan, &fixture.home);

        assert!(summary.failures().is_empty(), "{summary}");
        assert_eq!(plan.to_remove.len(), 2, "{plan}");
        assert_eq!(plan.to_remove[0].identity.repo, fixture.repo, "{plan}");
        assert!(!first.exists() && !later.exists(), "{summary}");
        assert!(!fixture.has_branch("a-feature") && !fixture.has_branch("z-later"));
        assert!(outside.join("settings.local").exists(), "{summary}");
        assert!(fixture.has_branch("outside"));
        assert!(
            moved_parent.join("moved/settings.local").exists(),
            "{summary}"
        );
        assert!(fixture.has_branch("moved"));
        assert!(fixture.repo.join("README.md").exists());
        assert!(fixture.has_branch("main"));
    }

    #[test]
    fn keeps_and_reports_the_stale_records_under_the_scan_folders_of_a_main_checkout_outside_them()
    {
        let fixture = Fixture::new();
        let scan_folder = fixture.home.join("worktrees");
        fixture.worktree("live");
        let under = fixture.worktree("stale");
        let outside = fixture.worktree_at(&fixture.home.join("elsewhere/outside"), "outside");
        fs::remove_dir_all(&under).unwrap();
        fs::remove_dir_all(&outside).unwrap();

        let plan = plan_under(&scan_folder, &fixture.home);
        let summary = remove_all(&plan, &fixture.home);

        assert!(plan.records_to_prune.is_empty(), "{plan}");
        assert_eq!(plan.skipped.len(), 1, "{plan}");
        assert_eq!(plan.skipped[0].identity.path, under, "{plan}");
        assert!(!plan.to_string().contains("elsewhere"), "{plan}");
        assert_eq!(summary.pruned(), 0, "{summary}");
        let listing = git(&fixture.repo, &["worktree", "list", "--porcelain"]);
        assert_eq!(listing.matches("prunable").count(), 2, "{listing}");
    }

    #[test]
    fn keeps_and_reports_a_worktree_it_cannot_resolve_for_a_main_checkout_outside_the_scan_folders()
    {
        let fixture = Fixture::new();
        let scan_folder = fixture.home.join("worktrees");
        fixture.worktree("live");
        let gone = fixture.worktree_at(&fixture.home.join("elsewhere/gone/parent"), "gone");
        fs::remove_dir_all(fixture.home.join("elsewhere/gone")).unwrap();

        let plan = plan_under(&scan_folder, &fixture.home);

        assert!(plan.records_to_prune.is_empty(), "{plan}");
        assert_eq!(plan.skipped.len(), 1, "{plan}");
        assert_eq!(plan.skipped[0].identity.path, gone, "{plan}");
        assert_eq!(plan.skipped[0].reason, "can't resolve the folder", "{plan}");
    }

    #[test]
    fn removes_the_worktrees_of_a_bare_repository_and_keeps_its_folder() {
        let fixture = Fixture::new();
        let scan_folder = fixture.home.join("code");
        let bare = scan_folder.join("app.git");
        fs::create_dir_all(&bare).unwrap();
        git(&bare, &["init", "-q", "--bare", "-b", "main"]);
        git(
            &fixture.repo,
            &["push", "-q", &bare.to_string_lossy(), "main"],
        );
        let feature = scan_folder.join("a-feature");
        git(
            &bare,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "a-feature",
                &feature.to_string_lossy(),
            ],
        );

        let plan = plan_under(&scan_folder, &fixture.home);
        let summary = remove_all(&plan, &fixture.home);

        assert!(summary.failures().is_empty(), "{summary}");
        assert_eq!(plan.to_remove[0].identity.repo, bare, "{plan}");
        assert!(!feature.exists(), "{summary}");
        assert_eq!(
            git(&bare, &["branch", "--format=%(refname:short)"]),
            "main\n"
        );
    }

    #[test]
    fn plans_nothing_for_a_repository_whose_main_checkout_git_lists_elsewhere() {
        let fixture = Fixture::new();
        fixture.worktree("feature");
        let mut entries = list(&fixture.repo).unwrap();
        entries[0].identity.path = fixture.home.join("elsewhere");

        let plan = plan_from(&fixture, entries);

        assert!(
            plan.to_remove.is_empty() && plan.reviews.is_empty(),
            "{plan}"
        );
        assert_eq!(plan.seen.worktrees, 0, "{plan}");
        let failure = format!("{:#}", plan.failures[0].error);
        assert!(failure.contains("main checkout"), "{failure}");
    }

    #[test]
    fn reports_each_phase_with_its_items_and_each_item_as_it_starts_and_ends() {
        let fixture = Fixture::cloned("main");
        fixture.serve_origin_as_github();
        fixture.worktree("merged");
        let work = fixture.worktree("work");
        commit(&work, "work.txt", "work");
        let recorder = Recorder::default();

        let plan = fixture.plan_reporting(&recorder);

        assert_eq!(
            (plan.to_remove.len(), plan.reviews.len()),
            (1, 1),
            "{plan:?}"
        );
        let mut events = recorder.events();
        let measured = events.pop().unwrap_or_default();
        let sizes = events.split_off(events.len() - 2);
        let checks: Vec<String> = events.drain(1..5).collect();
        assert_eq!(
            sorted(checks),
            ["finished 0", "finished 1", "started 0", "started 1"]
        );
        assert_eq!(
            events,
            [
                r#"Checking worktrees ["app merged", "app work"]"#,
                r#"Done("Checked 2 worktrees")"#,
                r#"Fetching latest changes ["app"]"#,
                "started 0",
                "finished 0",
                r#"Done("Fetched 1 repository")"#,
                r#"Checking pull requests on GitHub ["app"]"#,
                "started 0",
                "finished 0",
                r#"Done("Checked pull requests on GitHub for 1 repository")"#,
                r#"Measuring sizes ["app merged", "app work"]"#,
            ]
        );
        assert_eq!(sorted(sizes), ["finished 0", "finished 1"]);
        let total = plan.to_remove[0].size + plan.reviews[0].candidate.size;
        assert_eq!(measured, format!(r#"Done("Measured sizes · {total}")"#));
    }

    #[test]
    fn the_checking_row_fails_when_a_worktree_inspection_fails() {
        let fixture = Fixture::new();
        fixture.worktree("healthy");
        let broken = fixture.worktree("broken");
        fs::write(broken.join(".git"), "gitdir: /nowhere\n").unwrap();
        let recorder = Recorder::default();

        let plan = fixture.plan_reporting(&recorder);

        assert_eq!(plan.failures.len(), 1, "{plan}");
        let events = recorder.events();
        assert!(
            events.contains(&r#"Failed("Checked 1 worktree · 1 failed")"#.to_owned()),
            "{events:?}"
        );
    }

    #[test]
    fn leaves_no_lookups_row_when_every_worktree_is_merged_without_a_lookup() {
        let fixture = Fixture::cloned("main");
        fixture.serve_origin_as_github();
        fixture.worktree("merged");
        let recorder = Recorder::default();

        let plan = fixture.plan_reporting(&recorder);

        assert_eq!(plan.to_remove.len(), 1, "{plan:?}");
        let events = recorder.events();
        assert!(
            !events
                .iter()
                .any(|event| event.contains("pull requests on GitHub for")),
            "{events:?}"
        );
    }

    #[test]
    fn the_lookups_row_fails_when_a_repository_lookup_failed() {
        assert_eq!(
            format!("{:?}", lookups_row(2, 0)),
            r#"Done("Checked pull requests on GitHub for 2 repositories")"#
        );
        assert_eq!(
            format!("{:?}", lookups_row(3, 1)),
            r#"Failed("Checked pull requests on GitHub for 2 repositories · 1 failed")"#
        );
        assert_eq!(
            format!("{:?}", lookups_row(1, 1)),
            r#"Failed("Couldn't check pull requests on GitHub for 1 repository")"#
        );
    }

    #[test]
    fn lookups_without_gh_end_as_a_skipped_row_with_the_reason() {
        let fixture = Fixture::cloned("main");
        fixture.serve_origin_as_github();
        let work = fixture.worktree("work");
        commit(&work, "work.txt", "work");
        let recorder = Recorder::default();

        fixture.plan_as(
            DEADLINE,
            &mut GitHub::unavailable(gh::Unavailable::NotFound),
            &recorder,
        );

        let events = recorder.events();
        assert!(
            events.contains(
                &r#"Skipped("Pull requests on GitHub · skipped, gh isn't installed")"#.to_owned()
            ),
            "{events:?}"
        );
    }

    #[test]
    fn counts_only_repositories_with_a_github_origin_as_pull_request_lookups() {
        let fixture = Fixture::cloned("main");
        let work = fixture.worktree("work");
        commit(&work, "work.txt", "work");
        let recorder = Recorder::default();

        fixture.plan_reporting(&recorder);

        let events = recorder.events();
        assert!(
            !events
                .iter()
                .any(|event| event.starts_with(progress::LOOKING_UP)),
            "{events:?}"
        );
    }

    /// One log for the phases and the gh calls. The fetch ends only once gh was asked whether pull
    /// requests are available, or after `WAIT`; gh is asked once the fetch started, and answers
    /// once the lookup phase started.
    #[derive(Default)]
    struct Timeline {
        events: Mutex<Vec<&'static str>>,
        changed: Condvar,
        fetching: AtomicBool,
    }

    impl Timeline {
        const WAIT: Duration = Duration::from_secs(2);

        fn record(&self, event: &'static str) {
            self.events.lock().unwrap().push(event);
            self.changed.notify_all();
        }

        fn wait_for(&self, event: &'static str) {
            let events = self.events.lock().unwrap();
            drop(
                self.changed
                    .wait_timeout_while(events, Self::WAIT, |events| !events.contains(&event))
                    .unwrap(),
            );
        }

        fn events(&self) -> Vec<&'static str> {
            self.events.lock().unwrap().clone()
        }
    }

    impl Progress for Timeline {
        fn phase(&self, phase: Phase) {
            if let Phase::Counted { activity, .. } = phase {
                self.fetching
                    .store(activity == progress::FETCHING, Ordering::SeqCst);
                self.record(activity);
            }
        }

        fn started(&self, _: usize) {}

        fn finished(&self, _: usize) {
            if self.fetching.load(Ordering::SeqCst) {
                self.wait_for("asked");
                self.record("fetch ended");
            }
        }

        fn end(&self, _: progress::End) {}
    }

    impl PullRequests for &Timeline {
        fn unavailable_reason(&mut self) -> Option<gh::Unavailable> {
            self.wait_for(progress::FETCHING);
            self.record("asked");
            self.wait_for(progress::LOOKING_UP);
            self.record("answered");
            None
        }

        fn pull_requests(
            &mut self,
            _: &str,
            lookups: &[merged::Lookup],
        ) -> Vec<Result<Vec<gh::PullRequest>>> {
            self.record("lookup");
            lookups.iter().map(|_| Ok(Vec::new())).collect()
        }
    }

    #[test]
    fn asks_gh_during_the_fetch_and_waits_for_the_answer_in_the_lookup_phase() {
        let fixture = Fixture::cloned("main");
        fixture.serve_origin_as_github();
        let work = fixture.worktree("work");
        commit(&work, "work.txt", "work");
        let timeline = Timeline::default();

        let scan_folders = [crate::test_support::scan_folder(
            fixture.home.join("projects"),
        )];
        plan(
            discover(&scan_folders, &[]).expect("no --repo value to miss"),
            &scan_folders,
            SystemTime::now() + Duration::from_secs(60),
            &fixture.home,
            Some(DEADLINE),
            Some(&mut &timeline),
            &timeline,
        );

        assert_eq!(
            timeline.events(),
            [
                progress::CHECKING,
                progress::FETCHING,
                "asked",
                "fetch ended",
                progress::LOOKING_UP,
                "answered",
                "lookup",
                progress::MEASURING,
            ]
        );
    }

    /// Writes a 1 MB file into a worktree during the pull request lookup.
    struct GrowsDuringLookup(PathBuf);

    impl PullRequests for GrowsDuringLookup {
        fn unavailable_reason(&mut self) -> Option<gh::Unavailable> {
            None
        }

        fn pull_requests(
            &mut self,
            _: &str,
            lookups: &[merged::Lookup],
        ) -> Vec<Result<Vec<gh::PullRequest>>> {
            std::thread::sleep(Duration::from_millis(100));
            fs::write(self.0.join("grown.bin"), vec![1; 1_000_000]).unwrap();
            lookups.iter().map(|_| Ok(Vec::new())).collect()
        }
    }

    #[test]
    fn measures_idle_worktrees_while_their_pull_requests_are_looked_up() {
        let fixture = Fixture::cloned("main");
        fixture.serve_origin_as_github();
        let work = fixture.worktree("work");
        commit(&work, "work.txt", "work");
        let mut github = GrowsDuringLookup(work);

        let scan_folders = [crate::test_support::scan_folder(
            fixture.home.join("projects"),
        )];
        let plan = plan(
            discover(&scan_folders, &[]).expect("no --repo value to miss"),
            &scan_folders,
            SystemTime::now() + Duration::from_secs(60),
            &fixture.home,
            Some(DEADLINE),
            Some(&mut github),
            &Silent,
        );

        assert_eq!(plan.reviews.len(), 1, "{plan}");
        let size = plan.reviews[0].candidate.size;
        assert!(size.bytes > 0 && size.bytes < 1_000_000, "{size}");
    }

    #[test]
    fn measures_a_worktree_outside_home_only_once_it_is_up_for_review() {
        let fixture = Fixture::cloned("main");
        fixture.serve_origin_as_github();
        let work = fixture.worktree_at(&fixture.home.with_file_name("elsewhere/work"), "work");
        commit(&work, "work.txt", "work");
        let mut github = GrowsDuringLookup(work);

        let scan_folders = [crate::test_support::scan_folder(
            fixture.home.join("projects"),
        )];
        let plan = plan(
            discover(&scan_folders, &[]).expect("no --repo value to miss"),
            &scan_folders,
            SystemTime::now() + Duration::from_secs(60),
            &fixture.home,
            Some(DEADLINE),
            Some(&mut github),
            &Silent,
        );

        assert_eq!(plan.reviews.len(), 1, "{plan}");
        let size = plan.reviews[0].candidate.size;
        assert!(size.bytes >= 1_000_000, "{size}");
    }

    #[test]
    fn asks_gh_nothing_when_no_repository_with_an_idle_worktree_has_a_github_origin() {
        let fixture = Fixture::cloned("main");
        let work = fixture.worktree("work");
        commit(&work, "work.txt", "work");
        let mut github = GitHub::default();

        let plan = fixture.plan_with(&mut github);

        assert_eq!(plan.reviews.len(), 1, "{plan}");
        assert_eq!((github.probes, github.calls.len()), (0, 0));
    }

    #[test]
    fn the_plan_carries_what_gh_answered() {
        let fixture = Fixture::cloned("main");
        fixture.serve_origin_as_github();
        let work = fixture.worktree("work");
        commit(&work, "work.txt", "work");

        let confirmed = fixture.plan_with(&mut GitHub::default());
        let unconfirmed =
            fixture.plan_with(&mut GitHub::unavailable(gh::Unavailable::LoginUnconfirmed));

        assert_eq!(confirmed.gh_answer, Some(Ok(())));
        assert_eq!(
            unconfirmed.gh_answer,
            Some(Err(gh::Unavailable::LoginUnconfirmed))
        );
    }

    #[test]
    fn the_plan_carries_no_gh_answer_when_gh_was_not_asked() {
        let fixture = Fixture::cloned("main");
        let work = fixture.worktree("work");
        commit(&work, "work.txt", "work");

        let plan = fixture.plan_with(&mut GitHub::default());

        assert_eq!(plan.gh_answer, None);
    }

    fn sorted(mut events: Vec<String>) -> Vec<String> {
        events.sort();
        events
    }

    #[test]
    fn plans_each_section_in_repository_then_worktree_order_with_uncommitted_reviews_first() {
        let fixture = Fixture::new();
        let zeta = fixture.home.join("projects/zeta");
        fs::create_dir_all(&zeta).unwrap();
        git(&zeta, &["init", "-q", "-b", "main"]);
        commit(&zeta, "README.md", "first");
        let worktree_of = |repo: &Path, name: &str| {
            let path = fixture.home.join("worktrees").join(name);
            git(
                repo,
                &["worktree", "add", "-q", "-b", name, &path.to_string_lossy()],
            );
            path
        };
        let app = [
            "a-merged",
            "b-ahead",
            "c-merged",
            "d-changed",
            "e-broken",
            "f-ahead",
            "g-merged",
        ]
        .map(|name| worktree_of(&fixture.repo, name));
        let zeta_worktrees = ["z-merged", "z-ahead", "z-broken", "z-merged-too"]
            .map(|name| worktree_of(&zeta, name));
        for ahead in [&app[1], &app[5], &zeta_worktrees[1]] {
            commit(ahead, "work.txt", "work");
        }
        fs::write(app[3].join("notes.txt"), "new\n").unwrap();
        for broken in [&app[4], &zeta_worktrees[2]] {
            fs::write(broken.join(".git"), "gitdir: /nowhere\n").unwrap();
        }

        let plan = fixture.plan();

        let paths = |identities: Vec<&Identity>| -> Vec<PathBuf> {
            identities
                .into_iter()
                .map(|identity| identity.path.clone())
                .collect()
        };
        assert_eq!(
            paths(
                plan.to_remove
                    .iter()
                    .map(|candidate| &candidate.identity)
                    .collect()
            ),
            [
                &app[0],
                &app[2],
                &app[6],
                &zeta_worktrees[0],
                &zeta_worktrees[3]
            ]
            .map(PathBuf::clone)
        );
        assert_eq!(
            paths(
                plan.reviews
                    .iter()
                    .map(|review| &review.candidate.identity)
                    .collect()
            ),
            [&app[3], &app[1], &app[5], &zeta_worktrees[1]].map(PathBuf::clone)
        );
        let failed: Vec<PathBuf> = plan
            .failures
            .iter()
            .map(|failure| match &failure.step {
                Step::Worktree(identity) => identity.path.clone(),
                step => panic!("expected a worktree failure, got {step:?}"),
            })
            .collect();
        assert_eq!(failed, [&app[4], &zeta_worktrees[2]].map(PathBuf::clone));
    }

    #[test]
    fn judges_merged_by_the_head_in_the_worktree_list() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "work.txt", "work");
        let entries = list(&fixture.repo).unwrap();
        git(&worktree, &["reset", "-q", "--hard", "main"]);

        let plan = plan_from(&fixture, entries);

        assert!(plan.to_remove.is_empty(), "{plan}");
        assert_eq!(plan.reviews[0].reasons, [ReviewReason::NotMerged], "{plan}");
    }

    #[test]
    fn a_head_that_moved_after_the_worktree_list_cannot_authorize_removal() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let entries = list(&fixture.repo).unwrap();
        commit(&worktree, "work.txt", "work");
        let plan = plan_from(&fixture, entries);
        assert_eq!(plan.to_remove.len(), 1, "{plan}");
        let mut summary = Summary::for_plan(&plan);

        removal::run(&plan, &fixture.home, &mut Script::default(), &mut summary);

        assert!(worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed(), 0);
        let failure = format!("{:#}", summary.failures()[0].error);
        assert!(failure.contains("new commit since"), "{failure}");
    }

    #[test]
    fn reviews_a_merged_worktree_whose_submodule_was_deinitialized() {
        let fixture = Fixture::new();
        fixture.commit_submodule(SUBMODULE);
        let worktree = fixture.worktree("feature");
        init_submodules(&worktree);
        git(&worktree, &["submodule", "deinit", "-q", "--all"]);

        let plan = fixture.plan();

        assert!(plan.to_remove.is_empty(), "{plan}");
        assert_eq!(
            plan.reviews[0].reasons,
            [ReviewReason::Submodules],
            "{plan}"
        );
    }

    #[test]
    fn lists_the_rule_reasons_before_changes() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "work.txt", "work");
        fs::write(worktree.join("notes.txt"), "new\n").unwrap();

        let plan = fixture.plan();

        assert_eq!(
            plan.reviews[0].reasons,
            [ReviewReason::NotMerged, ReviewReason::Changes],
            "{plan}"
        );
    }

    #[test]
    fn shows_the_merged_pull_request_of_a_review_with_changes() {
        let fixture = Fixture::cloned("main");
        fixture.serve_origin_as_github();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "work.txt", "work");
        fs::write(worktree.join("README.md"), "changed\n").unwrap();
        let head = git(&worktree, &["rev-parse", "HEAD"]);
        let mut github = GitHub::default().with("feature", State::Merged, head.trim());

        let plan = fixture.plan_with(&mut github);

        assert!(plan.to_remove.is_empty(), "{plan}");
        let review = &plan.reviews[0];
        assert_eq!(review.reasons, [ReviewReason::Changes], "{plan}");
        assert_eq!(
            review.pull_request.as_ref().map(|found| found.url.as_str()),
            Some("https://github.com/acme/app/pull/1")
        );
        assert_eq!(review.github_repository.as_deref(), Some("acme/app"));
    }

    fn entry(path: &str, head: Option<&str>, reference: Option<&[u8]>) -> Entry {
        Entry {
            identity: Identity {
                path: PathBuf::from(path),
                repo: PathBuf::from("/repo"),
                head: head.map(str::to_owned),
                reference: reference.map(<[u8]>::to_vec),
            },
            locked: None,
            prunable: false,
        }
    }

    #[test]
    fn parse_list_reads_paths_heads_branches_locks_and_prunable_markers() {
        let output = b"worktree /repo\0HEAD abc\0branch refs/heads/main\0\0\
worktree /wt/locked\0HEAD def\0detached\0locked\0\0\
worktree /wt/usb\0HEAD def\0detached\0locked on a USB drive\0\0\
worktree /wt/gone\0HEAD 123\0branch refs/heads/gone\0prunable gitdir file points to non-existent location\0\0";

        assert_eq!(
            parse_list(Path::new("/repo"), output),
            [
                entry("/repo", Some("abc"), Some(b"refs/heads/main")),
                Entry {
                    locked: Some(String::new()),
                    ..entry("/wt/locked", Some("def"), None)
                },
                Entry {
                    locked: Some("on a USB drive".to_owned()),
                    ..entry("/wt/usb", Some("def"), None)
                },
                Entry {
                    prunable: true,
                    ..entry("/wt/gone", Some("123"), Some(b"refs/heads/gone"))
                },
            ]
        );
    }

    #[test]
    fn parse_list_reads_the_all_zero_head_of_a_branch_without_commits_as_no_head() {
        let output = b"worktree /repo\0HEAD abc\0branch refs/heads/main\0\0\
worktree /wt/empty\0HEAD 0000000000000000000000000000000000000000\0branch refs/heads/empty\0\0";

        assert_eq!(
            parse_list(Path::new("/repo"), output)[1],
            entry("/wt/empty", None, Some(b"refs/heads/empty"))
        );
    }

    #[test]
    fn parse_list_keeps_a_newline_in_a_path() {
        let entries = parse_list(
            Path::new("/repo"),
            b"worktree /repo\0\0worktree /wt/odd\nname\0\0",
        );

        assert_eq!(entries[1].identity.path, PathBuf::from("/wt/odd\nname"));
    }

    #[test]
    fn asks_git_when_the_gitfile_names_no_linked_git_folder() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let linked = git(&worktree, &["rev-parse", "--absolute-git-dir"]);
        assert_eq!(
            gitfile_target(&worktree),
            Some(PathBuf::from(linked.trim()))
        );
        fs::write(worktree.join(".git"), "gitdir: /nowhere\n").unwrap();

        assert_eq!(gitfile_target(&worktree), None);
        assert!(idle_git_dir(&worktree, SystemTime::now()).is_err());
        assert!(git_dir(&worktree).is_err());
    }

    fn set_modified(path: &Path, time: SystemTime) {
        fs::File::open(path).unwrap().set_modified(time).unwrap();
    }

    #[test]
    fn counts_each_worktree_changed_since_the_cutoff_locked_or_not() {
        let fixture = Fixture::new();
        fixture.worktree("idle");
        let later = SystemTime::now() + Duration::from_secs(60 * 60);
        for name in ["used", "locked"] {
            let draft = fixture.worktree(name).join("draft.txt");
            fs::write(&draft, "draft\n").unwrap();
            set_modified(&draft, later);
        }
        git(&fixture.repo, &["worktree", "lock", "locked"]);

        let plan = fixture.plan();

        assert_eq!(plan.seen.active, 2, "{plan}");
        assert!(plan.skipped.is_empty(), "{plan}");
    }

    #[test]
    fn counts_each_git_state_file_as_recent_only_after_the_cutoff() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let git_dir = gitfile_target(&worktree).unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(10 * 24 * 60 * 60);
        let days_ago = SystemTime::now() - Duration::from_secs(5 * 24 * 60 * 60);
        for name in GIT_STATE_FILES {
            for other in GIT_STATE_FILES {
                set_modified(&git_dir.join(other), long_ago);
            }
            let state_file = git_dir.join(name);
            set_modified(&state_file, days_ago);
            let modified = fs::symlink_metadata(&state_file)
                .unwrap()
                .modified()
                .unwrap();

            assert_eq!(
                idle_git_state(&git_dir, modified).unwrap(),
                Some(modified),
                "{name}"
            );
            assert_eq!(
                idle_git_state(&git_dir, modified - Duration::from_nanos(1)).unwrap(),
                None,
                "{name}"
            );
        }
    }

    #[test]
    fn counts_absent_git_state_files_as_unchanged() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let git_dir = gitfile_target(&worktree).unwrap();
        fs::remove_file(git_dir.join("index")).unwrap();
        fs::remove_dir_all(git_dir.join("logs")).unwrap();
        fs::write(git_dir.join("logs"), "").unwrap();
        let after_head = fs::symlink_metadata(git_dir.join("HEAD"))
            .unwrap()
            .modified()
            .unwrap();

        assert_eq!(
            idle_git_state(&git_dir, after_head).unwrap(),
            Some(after_head)
        );
    }

    #[test]
    fn path_from_line_keeps_trailing_whitespace_in_the_path() {
        assert_eq!(
            path_from_line(b"/repos/bare \n"),
            PathBuf::from("/repos/bare ")
        );
    }

    #[test]
    fn lock_reason_shows_the_reason_when_there_is_one() {
        assert_eq!(lock_reason(""), "locked");
        assert_eq!(lock_reason("on a USB drive"), "locked (on a USB drive)");
    }
}
