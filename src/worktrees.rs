use std::collections::HashSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};

use crate::display;
use crate::git;
use crate::identity::Identity;
use crate::landed::{self, DefaultBranch, PullRequests, Resolution, Verdict};
use crate::plan::{Candidate, Failure, Plan, Review, Skipped, SkippedCheck, StaleRecord, Step};
use crate::progress::{self, Phase, Progress};
use crate::safety;
use crate::size::{self, Size};
use crate::worktree_removal::Refusal;

const GIT_STATE_FILES: [&str; 3] = ["HEAD", "index", "logs/HEAD"];
const DISCOVERY_OVERRIDES: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
];
const GITFILE_PREFIX: &[u8] = b"gitdir: ";
const DELETED_TAG: &[u8] = b"R ";
const LISTED_TAGS: [&[u8]; 4] = [b"H ", b"S ", b"M ", b"? "];

pub fn plan(
    roots: &[PathBuf],
    idle_period: Duration,
    now: SystemTime,
    home: &Path,
    deadline: Duration,
    pull_requests: &mut dyn PullRequests,
    progress: &dyn Progress,
) -> Plan {
    let cutoff = now
        .checked_sub(idle_period)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut plan = Plan::default();
    let found = find_repositories(roots, &mut plan);
    let resolved_roots: Vec<PathBuf> = roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .collect();
    start_phase(
        progress,
        progress::CHECKING,
        found.iter().map(|repo| display::folder_name(repo)),
    );
    let mut repositories: Vec<Repository> = found
        .into_iter()
        .enumerate()
        .map(|(item, repo)| {
            progress.started(item);
            let entries = list(&repo);
            let repository = Repository::new(repo, entries, &resolved_roots, cutoff);
            progress.finished(item);
            repository
        })
        .collect();
    landed::fetch_default_branches(
        repositories
            .iter_mut()
            .filter_map(Repository::default_branch_to_fetch),
        deadline,
        progress,
    );
    let looked_up = repositories
        .iter()
        .filter(|repository| repository.has_github_origin());
    start_phase(
        progress,
        progress::LOOKING_UP,
        looked_up.map(|repository| display::folder_name(&repository.path)),
    );
    let mut landed_rule = landed::Rule::new(pull_requests);
    let mut lookups = 0;
    for repository in repositories {
        let item = repository.has_github_origin().then(|| {
            lookups += 1;
            lookups - 1
        });
        if let Some(item) = item {
            progress.started(item);
        }
        plan_repository(repository, home, &mut landed_rule, &mut plan);
        if let Some(item) = item {
            progress.finished(item);
        }
    }
    measure_sizes(&mut plan, progress);
    plan.skipped_checks.extend(landed_rule.skipped_checks());
    plan.unanswered.extend(landed_rule.unanswered());
    plan
}

/// Starts a counted phase on the live line, unless it has nothing to count.
fn start_phase(
    progress: &dyn Progress,
    activity: &'static str,
    items: impl Iterator<Item = String>,
) {
    let items: Vec<String> = items.collect();
    if !items.is_empty() {
        progress.phase(Phase::Counted { activity, items });
    }
}

fn measure_sizes(plan: &mut Plan, progress: &dyn Progress) {
    let identities: Vec<&Identity> = plan
        .to_remove
        .iter()
        .chain(plan.reviews.iter().map(|review| &review.candidate))
        .map(|candidate| &candidate.identity)
        .collect();
    start_phase(
        progress,
        progress::MEASURING,
        identities.iter().map(|identity| {
            let branch = identity.lossy_branch();
            let branch = display::escaped(display::branch(branch.as_deref()));
            format!("{} {branch}", display::folder_name(&identity.repo))
        }),
    );
    let paths: Vec<&Path> = identities
        .iter()
        .map(|identity| identity.path.as_path())
        .collect();
    let sizes = size::measure_each(&paths, |item| progress.finished(item));
    let candidates = plan
        .to_remove
        .iter_mut()
        .chain(plan.reviews.iter_mut().map(|review| &mut review.candidate));
    for (candidate, size) in candidates.zip(sizes) {
        candidate.size = size;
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
    /// Prunes only a whole repository, since `git worktree prune` takes every stale record it has.
    fn new(
        path: PathBuf,
        entries: Result<Vec<Entry>>,
        roots: &[PathBuf],
        cutoff: SystemTime,
    ) -> Self {
        let mut found = Plan::default();
        let scoped = entries
            .and_then(|entries| listed_from(&path, entries))
            .and_then(|entries| {
                let whole_repository = is_under_a_root(&path, roots)
                    .with_context(|| format!("can't resolve {}", path.display()))?;
                Ok((whole_repository, entries))
            });
        let idle: Vec<Idle> = match scoped {
            Ok((whole_repository, entries)) => {
                found.seen.repositories += 1;
                let mut linked = Vec::new();
                for entry in entries.into_iter().skip(1) {
                    let in_scope = if whole_repository {
                        Ok(true)
                    } else {
                        is_under_a_root(&entry.identity.path, roots)
                    };
                    match in_scope {
                        Ok(true) => linked.push(entry),
                        Ok(false) => continue,
                        Err(_) => found.skipped.push(Skipped {
                            identity: entry.identity,
                            reason: "can't resolve the folder".to_owned(),
                        }),
                    }
                    found.seen.worktrees += 1;
                }
                linked
                    .into_iter()
                    .filter_map(|entry| {
                        plan_worktree_entry(&path, entry, whole_repository, cutoff, &mut found)
                    })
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
        let default_branch = (!idle.is_empty()).then(|| landed::resolve_default_branch(&path));
        Self {
            path,
            found,
            idle,
            default_branch,
        }
    }

    fn default_branch_to_fetch(&mut self) -> Option<&mut DefaultBranch> {
        self.default_branch.as_mut()?.default_branch_to_fetch()
    }

    /// Only a repository whose worktrees are checked and whose origin is on GitHub can look up
    /// pull requests.
    fn has_github_origin(&self) -> bool {
        self.default_branch
            .as_ref()
            .is_some_and(Resolution::has_github_origin)
    }
}

fn find_repositories(roots: &[PathBuf], plan: &mut Plan) -> Vec<PathBuf> {
    let mut common_dirs = HashSet::new();
    let mut repositories = Vec::new();
    for root in roots {
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                plan.skipped_checks
                    .push(SkippedCheck::RootNotFound(root.clone()));
                continue;
            }
            Err(error) => {
                plan.failures.push(Failure {
                    step: Step::Root(root.clone()),
                    error: error.into(),
                });
                continue;
            }
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| !is_git_metadata_name(path) && path.is_dir())
            .filter(|path| looks_like_repository(path))
            .collect();
        if children.is_empty() {
            plan.skipped_checks
                .push(SkippedCheck::RootWithoutRepositories(root.clone()));
        }
        children.sort();
        for child in children {
            match common_dir_within(&child, root) {
                Ok(common_dir) => {
                    let main = main_worktree(&common_dir);
                    if common_dirs.insert(common_dir) {
                        repositories.push(main);
                    }
                }
                Err(error) if git::is_not_installed(&error) => {
                    plan.skipped_checks.push(SkippedCheck::GitNotFound);
                    return Vec::new();
                }
                Err(error) => plan.failures.push(Failure {
                    step: Step::Repository(child),
                    error,
                }),
            }
        }
    }
    repositories
}

/// Compares real paths, so a symlink can't bring a folder outside the roots under one.
fn is_under_a_root(path: &Path, roots: &[PathBuf]) -> io::Result<bool> {
    let real = real_path(path)?;
    Ok(roots.iter().any(|root| real.starts_with(root)))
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
fn main_worktree(common_dir: &Path) -> PathBuf {
    match common_dir.parent() {
        Some(parent) if common_dir.file_name() == Some(OsStr::new(".git")) => parent.to_owned(),
        _ => common_dir.to_owned(),
    }
}

fn common_dir_within(dir: &Path, root: &Path) -> Result<PathBuf> {
    read_common_dir(git::at(dir).env("GIT_CEILING_DIRECTORIES", root))
}

pub fn common_dir(repo: &Path) -> Result<PathBuf> {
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
}

/// Counts the records `git worktree prune` removed, including any that went stale after the plan.
pub fn prune_records(repo: &Path) -> Result<usize> {
    let records = common_dir(repo)?.join("worktrees");
    let before = record_names(&records)?;
    git::output(git::at(repo).args(["worktree", "prune"]))?;
    let after = entry_names(&records)?;
    Ok(before.difference(&after).count())
}

fn record_names(records: &Path) -> Result<HashSet<OsString>> {
    let mut names = entry_names(records)?;
    names.retain(|name| records.join(name).is_dir());
    Ok(names)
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

fn plan_repository(
    repository: Repository,
    home: &Path,
    landed_rule: &mut landed::Rule,
    plan: &mut Plan,
) {
    let Repository {
        path: repo,
        found,
        idle,
        default_branch,
    } = repository;
    plan.append(found);
    let Some(default_branch) = default_branch else {
        return;
    };
    let check = landed_rule.check(
        &repo,
        default_branch,
        idle.iter().map(|idle| &idle.identity),
    );
    plan.failures.extend(check.failures);
    if let Some(reference) = check.default_branch {
        plan.default_branches.insert(repo, reference);
    }
    for (Idle { identity, git_dir }, verdict) in idle.into_iter().zip(check.verdicts) {
        let review = verdict.and_then(|mut verdict| {
            if Refusal::HasChanges.applies(&identity.path, &git_dir)? {
                verdict.reasons.push(Refusal::HasChanges.reason());
            }
            Ok(verdict)
        });
        let Verdict {
            mut reasons,
            pull_request,
        } = match review {
            Ok(review) => review,
            Err(error) => {
                plan.failures.push(Failure {
                    step: Step::Worktree(identity),
                    error,
                });
                continue;
            }
        };
        if reasons.is_empty() {
            if let Err(refusal) = safety::removable(&identity.path, home) {
                plan.skipped.push(Skipped {
                    identity,
                    reason: format!("{refusal:#}"),
                });
                continue;
            }
            match Refusal::HasSubmodules.applies(&identity.path, &git_dir) {
                Ok(false) => {
                    plan.to_remove.push(candidate(identity));
                    continue;
                }
                Ok(true) => reasons.push(Refusal::HasSubmodules.reason()),
                Err(error) => {
                    plan.failures.push(Failure {
                        step: Step::Worktree(identity),
                        error,
                    });
                    continue;
                }
            }
        }
        plan.reviews.push(Review {
            candidate: candidate(identity),
            reasons,
            pull_request,
            default_branch: check.compared_with.clone(),
            github_repository: check.github_repository.clone(),
        });
    }
}

fn candidate(identity: Identity) -> Candidate {
    Candidate {
        size: Size::ZERO,
        identity,
    }
}

fn plan_worktree_entry(
    repo: &Path,
    entry: Entry,
    may_prune: bool,
    cutoff: SystemTime,
    plan: &mut Plan,
) -> Option<Idle> {
    let Entry {
        identity,
        locked,
        prunable,
    } = entry;
    if prunable {
        if may_prune {
            plan.records_to_prune.push(StaleRecord {
                repo: repo.to_owned(),
                path: identity.path,
            });
        } else {
            plan.skipped.push(Skipped {
                identity,
                reason: "stale record, main checkout outside the roots".to_owned(),
            });
        }
        return None;
    }
    if locked.is_some() && !identity.path.exists() {
        plan.skipped.push(Skipped {
            identity,
            reason: "locked, folder missing".to_owned(),
        });
        return None;
    }
    match idle_git_dir(&identity.path, cutoff) {
        Ok(None) => None,
        Ok(Some(git_dir)) => match locked {
            Some(reason) => {
                plan.skipped.push(Skipped {
                    identity,
                    reason: lock_reason(&reason),
                });
                None
            }
            None => Some(Idle { identity, git_dir }),
        },
        Err(error) => {
            plan.failures.push(Failure {
                step: Step::Worktree(identity),
                error,
            });
            None
        }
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

/// The git folder a `.git` file names, read as git reads it, or `None` when git could resolve it differently.
fn gitfile_target(worktree: &Path) -> Option<PathBuf> {
    if DISCOVERY_OVERRIDES
        .iter()
        .any(|name| env::var_os(name).is_some())
    {
        return None;
    }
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
    let git_dir = worktree.join(OsStr::from_bytes(target));
    let is_linked_git_dir = git_dir.join("HEAD").is_file() && git_dir.join("commondir").is_file();
    is_linked_git_dir.then_some(git_dir)
}

/// Only a git folder read from the `.git` file may end the check before git lists the files.
fn idle_git_dir(worktree: &Path, cutoff: SystemTime) -> Result<Option<PathBuf>> {
    if let Some(git_dir) = gitfile_target(worktree) {
        let idle = !has_recent_git_state(&git_dir, cutoff)? && !has_recent_files(worktree, cutoff)?;
        return Ok(idle.then_some(git_dir));
    }
    let git_dir = git_dir(worktree)?;
    let idle = !has_recent_files(worktree, cutoff)? && !has_recent_git_state(&git_dir, cutoff)?;
    Ok(idle.then_some(git_dir))
}

fn has_recent_git_state(git_dir: &Path, cutoff: SystemTime) -> Result<bool> {
    any_modified_after(
        GIT_STATE_FILES.iter().map(|name| git_dir.join(name)),
        cutoff,
    )
}

fn has_recent_files(worktree: &Path, cutoff: SystemTime) -> Result<bool> {
    let listing = git::output(git::at(worktree).args([
        "ls-files",
        "--cached",
        "--deleted",
        "--others",
        "--exclude-standard",
        "-t",
        "-z",
    ]))?;
    let (deleted, files) = split_deleted(&listing)?;
    let worktree_files = files.into_iter().map(|name| worktree.join(name));
    let deletion_folders = deleted.into_iter().filter_map(|name| {
        worktree
            .join(name)
            .ancestors()
            .skip(1)
            .find(|folder| fs::symlink_metadata(folder).is_ok())
            .map(Path::to_path_buf)
    });
    any_modified_after(worktree_files.chain(deletion_folders), cutoff)
}

fn any_modified_after(paths: impl Iterator<Item = PathBuf>, cutoff: SystemTime) -> Result<bool> {
    for path in paths {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.modified()? > cutoff => return Ok(true),
            Ok(_) => {}
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(false)
}

/// Splits `git ls-files -t` output into the paths git tagged as deleted and every other path.
fn split_deleted(listing: &[u8]) -> Result<(Vec<&OsStr>, Vec<&OsStr>)> {
    let mut deleted = Vec::new();
    let mut files = Vec::new();
    for entry in listing
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let (tag, name) = entry.split_at_checked(2).unwrap_or((entry, &[]));
        let name = OsStr::from_bytes(name);
        if tag == DELETED_TAG {
            deleted.push(name);
        } else if LISTED_TAGS.contains(&tag) {
            files.push(name);
        } else {
            bail!(
                "git ls-files listed {:?} with an unknown tag",
                String::from_utf8_lossy(entry)
            );
        }
    }
    Ok((deleted, files))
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

    use crate::gh::State;
    use crate::progress::{self, Silent};
    use crate::removal::{self, Summary};
    use crate::test_support::{
        DEADLINE, Fixture, GitHub, Recorder, Reply, SUBMODULE, Script, commit, git, init_submodules,
    };

    fn plan_from(fixture: &Fixture, entries: Vec<Entry>) -> Plan {
        let mut plan = Plan::default();
        let cutoff = SystemTime::now() + Duration::from_secs(60);
        let mut repository = Repository::new(
            fixture.repo.clone(),
            Ok(entries),
            std::slice::from_ref(&fixture.home),
            cutoff,
        );
        landed::fetch_default_branches(repository.default_branch_to_fetch(), DEADLINE, &Silent);
        plan_repository(
            repository,
            &fixture.home,
            &mut landed::Rule::new(&mut GitHub::default()),
            &mut plan,
        );
        plan
    }

    fn plan_under(root: &Path, home: &Path) -> Plan {
        plan(
            &[root.to_owned()],
            Duration::ZERO,
            SystemTime::now() + Duration::from_secs(60),
            home,
            DEADLINE,
            &mut GitHub::default(),
            &Silent,
        )
    }

    fn remove_all(plan: &Plan, home: &Path) -> Summary {
        let mut summary = Summary::default();
        removal::run(plan, home, &mut Script::new([Reply::Yes]), &mut summary).unwrap();
        summary
    }

    #[test]
    fn removes_the_worktrees_under_the_roots_of_a_main_checkout_outside_them() {
        let fixture = Fixture::new();
        let root = fixture.home.join("worktrees");
        let first = fixture.worktree("a-feature");
        let later = fixture.worktree("z-later");
        let outside = fixture.worktree_at(&fixture.home.join("elsewhere/outside"), "outside");
        fixture.worktree_at(&root.join("nested/moved"), "moved");
        let moved_parent = fixture.home.join("elsewhere/moved-parent");
        fs::rename(root.join("nested"), &moved_parent).unwrap();
        symlink(&moved_parent, root.join("nested")).unwrap();
        fs::write(fixture.repo.join(".git/info/exclude"), "*.local\n").unwrap();
        fs::write(outside.join("settings.local"), "kept\n").unwrap();
        fs::write(moved_parent.join("moved/settings.local"), "kept\n").unwrap();

        let plan = plan_under(&root, &fixture.home);
        let summary = remove_all(&plan, &fixture.home);

        assert!(summary.failures.is_empty(), "{summary}");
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
    fn keeps_and_reports_the_stale_records_under_the_roots_of_a_main_checkout_outside_them() {
        let fixture = Fixture::new();
        let root = fixture.home.join("worktrees");
        fixture.worktree("live");
        let under = fixture.worktree("stale");
        let outside = fixture.worktree_at(&fixture.home.join("elsewhere/outside"), "outside");
        fs::remove_dir_all(&under).unwrap();
        fs::remove_dir_all(&outside).unwrap();

        let plan = plan_under(&root, &fixture.home);
        let summary = remove_all(&plan, &fixture.home);

        assert!(plan.records_to_prune.is_empty(), "{plan}");
        assert_eq!(plan.skipped.len(), 1, "{plan}");
        assert_eq!(plan.skipped[0].identity.path, under, "{plan}");
        assert!(!plan.to_string().contains("elsewhere"), "{plan}");
        assert_eq!(summary.pruned, 0, "{summary}");
        let listing = git(&fixture.repo, &["worktree", "list", "--porcelain"]);
        assert_eq!(listing.matches("prunable").count(), 2, "{listing}");
    }

    #[test]
    fn keeps_and_reports_a_worktree_it_cannot_resolve_for_a_main_checkout_outside_the_roots() {
        let fixture = Fixture::new();
        let root = fixture.home.join("worktrees");
        fixture.worktree("live");
        let gone = fixture.worktree_at(&fixture.home.join("elsewhere/gone/parent"), "gone");
        fs::remove_dir_all(fixture.home.join("elsewhere/gone")).unwrap();

        let plan = plan_under(&root, &fixture.home);

        assert!(plan.records_to_prune.is_empty(), "{plan}");
        assert_eq!(plan.skipped.len(), 1, "{plan}");
        assert_eq!(plan.skipped[0].identity.path, gone, "{plan}");
        assert_eq!(plan.skipped[0].reason, "can't resolve the folder", "{plan}");
    }

    #[test]
    fn removes_the_worktrees_of_a_bare_repository_and_keeps_its_folder() {
        let fixture = Fixture::new();
        let root = fixture.home.join("code");
        let bare = root.join("app.git");
        fs::create_dir_all(&bare).unwrap();
        git(&bare, &["init", "-q", "--bare", "-b", "main"]);
        git(
            &fixture.repo,
            &["push", "-q", &bare.to_string_lossy(), "main"],
        );
        let feature = root.join("a-feature");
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

        let plan = plan_under(&root, &fixture.home);
        let summary = remove_all(&plan, &fixture.home);

        assert!(summary.failures.is_empty(), "{summary}");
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
        fixture.worktree("landed");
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
        let sizes = events.split_off(events.len() - 2);
        assert_eq!(
            events,
            [
                r#"Checking repositories ["app"]"#,
                "started 0",
                "finished 0",
                r#"Fetching repositories ["app"]"#,
                "started 0",
                "finished 0",
                r#"Looking up pull requests ["app"]"#,
                "started 0",
                "finished 0",
                r#"Measuring sizes ["app landed", "app work"]"#,
            ]
        );
        assert_eq!(sorted(sizes), ["finished 0", "finished 1"]);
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

    fn sorted(mut events: Vec<String>) -> Vec<String> {
        events.sort();
        events
    }

    #[test]
    fn judges_landing_by_the_head_in_the_worktree_list() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "work.txt", "work");
        let entries = list(&fixture.repo).unwrap();
        git(&worktree, &["reset", "-q", "--hard", "main"]);

        let plan = plan_from(&fixture, entries);

        assert!(plan.to_remove.is_empty(), "{plan}");
        assert_eq!(
            plan.reviews[0].reasons,
            ["not in the default branch"],
            "{plan}"
        );
    }

    #[test]
    fn a_head_that_moved_after_the_worktree_list_cannot_authorize_removal() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let entries = list(&fixture.repo).unwrap();
        commit(&worktree, "work.txt", "work");
        let plan = plan_from(&fixture, entries);
        assert_eq!(plan.to_remove.len(), 1, "{plan}");
        let mut summary = Summary::default();

        removal::run(
            &plan,
            &fixture.home,
            &mut Script::new([Reply::Yes]),
            &mut summary,
        )
        .unwrap();

        assert!(worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed, 0);
        let failure = format!("{:#}", summary.failures[0].error);
        assert!(failure.contains("HEAD moved"), "{failure}");
    }

    #[test]
    fn reviews_a_landed_worktree_whose_submodule_was_deinitialized() {
        let fixture = Fixture::new();
        fixture.commit_submodule(SUBMODULE);
        let worktree = fixture.worktree("feature");
        init_submodules(&worktree);
        git(&worktree, &["submodule", "deinit", "-q", "--all"]);

        let plan = fixture.plan();

        assert!(plan.to_remove.is_empty(), "{plan}");
        assert_eq!(plan.reviews[0].reasons, ["has submodules"], "{plan}");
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
            ["not in the default branch", "has changes"],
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
        assert_eq!(review.reasons, ["has changes"], "{plan}");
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
    fn split_deleted_separates_deletions_from_cached_skipped_unmerged_and_untracked_paths() {
        let listing = b"H kept\0R gone\0S sparse\0M conflict\0? new\0H gone\0";

        let (deleted, files) = split_deleted(listing).unwrap();

        assert_eq!(deleted, ["gone"]);
        assert_eq!(files, ["kept", "sparse", "conflict", "new", "gone"]);
    }

    #[test]
    fn split_deleted_fails_on_a_tag_it_does_not_know() {
        assert!(split_deleted(b"H kept\0K killed\0").is_err());
        assert!(split_deleted(b"H\0").is_err());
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

            assert!(!has_recent_git_state(&git_dir, modified).unwrap(), "{name}");
            assert!(
                has_recent_git_state(&git_dir, modified - Duration::from_nanos(1)).unwrap(),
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

        assert!(!has_recent_git_state(&git_dir, after_head).unwrap());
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
