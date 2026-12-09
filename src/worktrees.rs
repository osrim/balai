use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};

use crate::gh::{PullRequest, State};
use crate::git;
use crate::identity::Identity;
use crate::landed::{self, Origin, PullRequestRule};
use crate::plan::{Candidate, Failure, Plan, Review, Skipped, SkippedCheck, StaleRecord, Step};
use crate::safety;
use crate::size;

const GIT_STATE_FILES: [&str; 3] = ["HEAD", "index", "logs/HEAD"];

pub fn plan(roots: &[PathBuf], idle_period: Duration, now: SystemTime, home: &Path) -> Plan {
    let cutoff = now
        .checked_sub(idle_period)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut plan = Plan::default();
    let mut pull_request_rule = PullRequestRule::default();
    for repo in find_repositories(roots, &mut plan) {
        match list(&repo) {
            Ok(entries) => {
                plan.seen.repositories += 1;
                plan.seen.worktrees += entries.len().saturating_sub(1);
                plan_repository(
                    &repo,
                    entries,
                    cutoff,
                    home,
                    &mut pull_request_rule,
                    &mut plan,
                );
            }
            Err(error) => plan.failures.push(Failure {
                step: Step::Repository(repo),
                error,
            }),
        }
    }
    plan.skipped_checks
        .extend(pull_request_rule.skipped_checks());
    plan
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
                    if common_dirs.insert(common_dir) {
                        repositories.push(child);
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

fn is_git_metadata_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
}

fn looks_like_repository(dir: &Path) -> bool {
    let is_checkout = fs::symlink_metadata(dir.join(".git")).is_ok();
    let is_bare = dir.join("HEAD").is_file() && dir.join("objects").is_dir();
    is_checkout || is_bare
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
    repo: &Path,
    entries: Vec<Entry>,
    cutoff: SystemTime,
    home: &Path,
    pull_request_rule: &mut PullRequestRule,
    plan: &mut Plan,
) {
    let idle: Vec<Idle> = entries
        .into_iter()
        .skip(1)
        .filter_map(|entry| plan_worktree_entry(repo, entry, cutoff, plan))
        .collect();
    if idle.is_empty() {
        return;
    }
    let (resolved_default, failed) = match landed::fetched_default_branch(repo) {
        Ok(Some(branch)) => (
            Some(branch.reference),
            branch.fetch.err().map(|error| Failure {
                step: Step::Fetch(repo.to_owned()),
                error,
            }),
        ),
        Ok(None) => (None, None),
        Err(error) => (
            None,
            Some(Failure {
                step: Step::Repository(repo.to_owned()),
                error,
            }),
        ),
    };
    let default_branch = match failed {
        None => resolved_default.clone().ok_or("default branch not found"),
        Some(failure) => {
            plan.failures.push(failure);
            Err("fetch failed")
        }
    };
    let origin = landed::origin(repo).unwrap_or_else(|error| {
        plan.failures.push(Failure {
            step: Step::Repository(repo.to_owned()),
            error,
        });
        Origin::Missing
    });
    if let Some(reference) = resolved_default {
        plan.default_branches.insert(repo.to_owned(), reference);
    }
    for Idle { identity, git_dir } in idle {
        let (mut reasons, pull_request) =
            match review_reasons(&identity, &default_branch, &origin, pull_request_rule) {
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
            match has_submodules(&identity.path, &git_dir) {
                Ok(false) => {
                    plan.to_remove.push(candidate(identity));
                    continue;
                }
                Ok(true) => reasons.push("has submodules"),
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
            default_branch: default_branch.clone().ok(),
            github_repository: match &origin {
                Origin::GitHub(repository) => Some(repository.clone()),
                Origin::Missing | Origin::NotGitHub => None,
            },
        });
    }
}

fn candidate(identity: Identity) -> Candidate {
    Candidate {
        size: size::measure(&identity.path),
        identity,
    }
}

fn plan_worktree_entry(
    repo: &Path,
    entry: Entry,
    cutoff: SystemTime,
    plan: &mut Plan,
) -> Option<Idle> {
    let Entry {
        identity,
        locked,
        prunable,
    } = entry;
    if prunable {
        plan.records_to_prune.push(StaleRecord {
            repo: repo.to_owned(),
            path: identity.path,
        });
        return None;
    }
    if locked.is_some() && !identity.path.exists() {
        plan.skipped.push(Skipped {
            identity,
            reason: "locked, folder missing".to_owned(),
        });
        return None;
    }
    let idle_git_dir = git_dir(&identity.path)
        .and_then(|git_dir| Ok(is_idle(&identity.path, &git_dir, cutoff)?.then_some(git_dir)));
    match idle_git_dir {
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

fn review_reasons(
    identity: &Identity,
    default_branch: &Result<String, &'static str>,
    origin: &Origin,
    pull_request_rule: &mut PullRequestRule,
) -> Result<(Vec<&'static str>, Option<PullRequest>)> {
    let worktree = &identity.path;
    let mut reasons = Vec::new();
    let mut pull_request = None;
    let in_default_branch = match (default_branch, &identity.head) {
        (Ok(_), None) => {
            reasons.push("no commits");
            false
        }
        (Ok(reference), Some(head)) => landed::commit_is_in(worktree, head, reference)?,
        (Err(reason), _) => {
            reasons.push(*reason);
            false
        }
    };
    if identity.head.is_some() && !in_default_branch {
        match pull_request_rule.pull_request(identity, origin)? {
            None if default_branch.is_ok() => reasons.push("not in the default branch"),
            None => {}
            Some(found) => {
                match found.state {
                    State::Merged => reasons.clear(),
                    State::Open => reasons.push("pull request open"),
                    State::Closed => reasons.push("pull request closed without merging"),
                }
                pull_request = Some(found);
            }
        }
    }
    if !is_clean(worktree)? {
        reasons.push("has changes");
    }
    Ok((reasons, pull_request))
}

fn is_clean(worktree: &Path) -> Result<bool> {
    let status = git::output(git::at(worktree).args([
        "--no-optional-locks",
        "status",
        "--porcelain",
        "--untracked-files=normal",
        "--ignore-submodules=none",
    ]))?;
    Ok(status.is_empty())
}

/// Mirrors the check behind git refusing `worktree remove` without `--force`.
pub fn has_submodules(worktree: &Path, git_dir: &Path) -> Result<bool> {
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

fn lock_reason(reason: &str) -> String {
    if reason.is_empty() {
        "locked".to_owned()
    } else {
        format!("locked ({reason})")
    }
}

pub fn git_dir(worktree: &Path) -> Result<PathBuf> {
    Ok(path_from_line(&git::output(
        git::at(worktree).args(["rev-parse", "--absolute-git-dir"]),
    )?))
}

fn is_idle(worktree: &Path, git_dir: &Path, cutoff: SystemTime) -> Result<bool> {
    let deleted = git::output(git::at(worktree).args(["ls-files", "--deleted", "-z"]))?;
    let files = git::output(git::at(worktree).args([
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
    ]))?;
    let worktree_files = names(&files).map(|name| worktree.join(name));
    let deletion_folders = names(&deleted).filter_map(|name| {
        worktree
            .join(name)
            .ancestors()
            .skip(1)
            .find(|folder| fs::symlink_metadata(folder).is_ok())
            .map(Path::to_path_buf)
    });
    let git_state = GIT_STATE_FILES.iter().map(|name| git_dir.join(name));
    for path in worktree_files.chain(deletion_folders).chain(git_state) {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.modified()? > cutoff => return Ok(false),
            Ok(_) => {}
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

fn names(output: &[u8]) -> impl Iterator<Item = &OsStr> {
    output
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(OsStr::from_bytes)
}

fn path_from_line(output: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(
        output.strip_suffix(b"\n").unwrap_or(output),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::removal::{self, Summary};
    use crate::test_support::{Fixture, Reply, Script, commit, git, init_submodules};

    fn plan_from(fixture: &Fixture, entries: Vec<Entry>) -> Plan {
        let mut plan = Plan::default();
        plan_repository(
            &fixture.repo,
            entries,
            SystemTime::now() + Duration::from_secs(60),
            &fixture.home,
            &mut PullRequestRule::default(),
            &mut plan,
        );
        plan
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
        fixture.commit_submodule();
        let worktree = fixture.worktree("feature");
        init_submodules(&worktree);
        git(&worktree, &["submodule", "deinit", "-q", "--all"]);

        let plan = fixture.plan();

        assert!(plan.to_remove.is_empty(), "{plan}");
        assert_eq!(plan.reviews[0].reasons, ["has submodules"], "{plan}");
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
