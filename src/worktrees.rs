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
use crate::landed::{self, Origin, PullRequestRule};
use crate::plan::{Candidate, Failure, Plan, Review, Skipped, StaleRecord};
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
            Ok(entries) => plan_repository(
                &repo,
                entries,
                cutoff,
                home,
                &mut pull_request_rule,
                &mut plan,
            ),
            Err(error) => plan.failures.push(Failure { path: repo, error }),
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
                    .push(format!("project root not found: {}", root.display()));
                continue;
            }
            Err(error) => {
                plan.failures.push(Failure {
                    path: root.clone(),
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
        children.sort();
        for child in children {
            match common_dir_within(&child, root) {
                Ok(common_dir) => {
                    if common_dirs.insert(common_dir) {
                        repositories.push(child);
                    }
                }
                Err(error) if git::is_not_installed(&error) => {
                    plan.skipped_checks
                        .push("worktrees: git isn't installed".to_owned());
                    return Vec::new();
                }
                Err(error) => plan.failures.push(Failure { path: child, error }),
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

/// Counts the records `git worktree prune` removed, including any that went stale after the plan.
pub fn prune_records(repo: &Path) -> Result<usize> {
    let records = common_dir(repo)?.join("worktrees");
    let before = record_names(&records)?;
    git::output(git::at(repo).args(["worktree", "prune"]))?;
    let after = record_names(&records)?;
    Ok(before.difference(&after).count())
}

fn record_names(records: &Path) -> Result<HashSet<OsString>> {
    let names = match fs::read_dir(records) {
        Ok(entries) => entries.map(|entry| Ok(entry?.file_name())).collect(),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(HashSet::new()),
        Err(error) => Err(error),
    };
    names.with_context(|| format!("can't read {}", records.display()))
}

#[derive(Debug, PartialEq)]
struct Entry {
    path: PathBuf,
    head: String,
    branch: Option<String>,
    reference: Option<Vec<u8>>,
    locked: Option<String>,
    prunable: bool,
}

fn list(repo: &Path) -> Result<Vec<Entry>> {
    let output = git::output(git::at(repo).args(["worktree", "list", "--porcelain", "-z"]))?;
    Ok(parse_list(&output))
}

fn parse_list(output: &[u8]) -> Vec<Entry> {
    let mut entries = Vec::new();
    for field in output.split(|byte| *byte == 0) {
        let (key, value) = match field.iter().position(|byte| *byte == b' ') {
            Some(space) => (&field[..space], &field[space + 1..]),
            None => (field, &[][..]),
        };
        match key {
            b"worktree" => entries.push(Entry {
                path: PathBuf::from(OsStr::from_bytes(value)),
                head: String::new(),
                branch: None,
                reference: None,
                locked: None,
                prunable: false,
            }),
            b"HEAD" => {
                if let Some(entry) = entries.last_mut() {
                    entry.head = String::from_utf8_lossy(value).into_owned();
                }
            }
            b"branch" => {
                if let Some(entry) = entries.last_mut() {
                    let reference = String::from_utf8_lossy(value);
                    entry.branch = reference.strip_prefix("refs/heads/").map(str::to_owned);
                    entry.reference = Some(value.to_owned());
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

fn plan_repository(
    repo: &Path,
    entries: Vec<Entry>,
    cutoff: SystemTime,
    home: &Path,
    pull_request_rule: &mut PullRequestRule,
    plan: &mut Plan,
) {
    let idle: Vec<Entry> = entries
        .into_iter()
        .skip(1)
        .filter_map(|entry| plan_worktree_entry(repo, entry, cutoff, plan))
        .collect();
    if idle.is_empty() {
        return;
    }
    let default_branch = match landed::fetched_default_branch(repo) {
        Ok(Some(reference)) => Ok(reference),
        Ok(None) => Err("default branch not found"),
        Err(error) => {
            plan.failures.push(Failure {
                path: repo.to_owned(),
                error,
            });
            Err("fetch failed")
        }
    };
    let origin = landed::origin(repo).unwrap_or_else(|error| {
        plan.failures.push(Failure {
            path: repo.to_owned(),
            error,
        });
        Origin::Missing
    });
    for entry in idle {
        match review_reasons(&entry.path, &default_branch, &origin, pull_request_rule) {
            Ok((reasons, _)) if reasons.is_empty() => {
                if let Err(refusal) = safety::removable(&entry.path, home) {
                    plan.skipped.push(Skipped {
                        path: entry.path,
                        reason: format!("{refusal:#}"),
                    });
                    continue;
                }
                plan.to_remove.push(candidate(repo, entry, &default_branch));
            }
            Ok((reasons, pull_request)) => plan.reviews.push(Review {
                candidate: candidate(repo, entry, &default_branch),
                reasons,
                pull_request,
                default_branch: default_branch.clone().ok(),
                github_repository: match &origin {
                    Origin::GitHub(repository) => Some(repository.clone()),
                    Origin::Missing | Origin::NotGitHub => None,
                },
            }),
            Err(error) => plan.failures.push(Failure {
                path: entry.path,
                error,
            }),
        }
    }
}

fn candidate(repo: &Path, entry: Entry, default_branch: &Result<String, &str>) -> Candidate {
    let delete_branch = entry
        .branch
        .as_deref()
        .is_some_and(|branch| !landed::is_default_branch(branch, default_branch.as_deref().ok()));
    Candidate {
        size: size::measure(&entry.path),
        path: entry.path,
        repo: repo.to_owned(),
        head: entry.head,
        branch: entry.branch,
        reference: entry.reference,
        delete_branch,
    }
}

fn plan_worktree_entry(
    repo: &Path,
    entry: Entry,
    cutoff: SystemTime,
    plan: &mut Plan,
) -> Option<Entry> {
    if entry.prunable {
        plan.records_to_prune.push(StaleRecord {
            repo: repo.to_owned(),
            path: entry.path,
        });
        return None;
    }
    if entry.locked.is_some() && !entry.path.exists() {
        plan.skipped.push(Skipped {
            path: entry.path,
            reason: "locked, folder missing".to_owned(),
        });
        return None;
    }
    match is_idle(&entry.path, cutoff) {
        Ok(false) => None,
        Ok(true) => match entry.locked {
            Some(reason) => {
                plan.skipped.push(Skipped {
                    path: entry.path,
                    reason: lock_reason(&reason),
                });
                None
            }
            None => Some(entry),
        },
        Err(error) => {
            plan.failures.push(Failure {
                path: entry.path,
                error,
            });
            None
        }
    }
}

fn review_reasons(
    worktree: &Path,
    default_branch: &Result<String, &'static str>,
    origin: &Origin,
    pull_request_rule: &mut PullRequestRule,
) -> Result<(Vec<&'static str>, Option<PullRequest>)> {
    let mut reasons = Vec::new();
    let mut pull_request = None;
    let has_commits = landed::has_commits(worktree)?;
    let in_default_branch = match default_branch {
        Ok(_) if !has_commits => {
            reasons.push("no commits");
            false
        }
        Ok(reference) => landed::head_is_in(worktree, reference)?,
        Err(reason) => {
            reasons.push(*reason);
            false
        }
    };
    if has_commits && !in_default_branch {
        match pull_request_rule.pull_request(worktree, origin)? {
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

fn lock_reason(reason: &str) -> String {
    if reason.is_empty() {
        "locked".to_owned()
    } else {
        format!("locked ({reason})")
    }
}

fn is_idle(worktree: &Path, cutoff: SystemTime) -> Result<bool> {
    let deleted = git::output(git::at(worktree).args(["ls-files", "--deleted", "-z"]))?;
    let files = git::output(git::at(worktree).args([
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
    ]))?;
    let git_dir = path_from_line(&git::output(
        git::at(worktree).args(["rev-parse", "--absolute-git-dir"]),
    )?);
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

    #[test]
    fn parse_list_reads_paths_heads_branches_locks_and_prunable_markers() {
        let output = b"worktree /repo\0HEAD abc\0branch refs/heads/main\0\0\
worktree /wt/locked\0HEAD def\0detached\0locked\0\0\
worktree /wt/usb\0HEAD def\0detached\0locked on a USB drive\0\0\
worktree /wt/gone\0HEAD 123\0branch refs/heads/gone\0prunable gitdir file points to non-existent location\0\0";

        assert_eq!(
            parse_list(output),
            [
                Entry {
                    path: PathBuf::from("/repo"),
                    head: "abc".to_owned(),
                    branch: Some("main".to_owned()),
                    reference: Some(b"refs/heads/main".to_vec()),
                    locked: None,
                    prunable: false,
                },
                Entry {
                    path: PathBuf::from("/wt/locked"),
                    head: "def".to_owned(),
                    branch: None,
                    reference: None,
                    locked: Some(String::new()),
                    prunable: false,
                },
                Entry {
                    path: PathBuf::from("/wt/usb"),
                    head: "def".to_owned(),
                    branch: None,
                    reference: None,
                    locked: Some("on a USB drive".to_owned()),
                    prunable: false,
                },
                Entry {
                    path: PathBuf::from("/wt/gone"),
                    head: "123".to_owned(),
                    branch: Some("gone".to_owned()),
                    reference: Some(b"refs/heads/gone".to_vec()),
                    locked: None,
                    prunable: true,
                },
            ]
        );
    }

    #[test]
    fn parse_list_keeps_a_newline_in_a_path() {
        let entries = parse_list(b"worktree /repo\0\0worktree /wt/odd\nname\0\0");

        assert_eq!(entries[1].path, PathBuf::from("/wt/odd\nname"));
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
