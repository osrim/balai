use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::ScanFolder;
use crate::detached;
use crate::discovery::FailedRead;
use crate::display::{self, count, join_and, plural};
use crate::gh::{self, PullRequest, State, Unavailable};
use crate::git;
use crate::identity::Identity;
use crate::merged::{self, PullRequestSkip, UncheckedOrigin};
use crate::scope::Scope;
use crate::screen::Render;
use crate::size::Size;
use crate::target::{Action, Detail, Heading, Section, Verb, command};
use anstyle::Style;
use console::measure_text_width;

use crate::style::{self, Glyph};
use crate::term::Decision;

#[derive(Debug, Default)]
pub struct Plan {
    pub to_remove: Vec<Candidate>,
    pub reviews: Vec<Review>,
    pub skipped: Vec<Skipped>,
    pub records_to_prune: Vec<StaleRecord>,
    pub skipped_checks: Vec<SkippedCheck>,
    pub failures: Vec<Failure>,
    /// Failed steps that each name a host instead of a path.
    pub unanswered: Vec<Unanswered>,
    /// Each repository's resolved default branch, protected even when its fetch failed.
    pub default_branches: BTreeMap<PathBuf, String>,
    /// What `gh auth status` answered in this run, `None` when it wasn't asked.
    pub gh_answer: Option<Result<(), Unavailable>>,
    pub seen: Seen,
    /// Set when `--repo` limited the run.
    pub scope: Option<Scope>,
}

/// What balai looked at, including what the plan does not list.
#[derive(Debug, Default, Clone, Copy)]
pub struct Seen {
    pub repositories: usize,
    /// Linked worktrees, main checkouts left out.
    pub worktrees: usize,
    /// Linked worktrees changed since the cutoff.
    pub active: usize,
}

#[derive(Debug)]
pub struct Candidate {
    pub identity: Identity,
    pub size: Size,
}

#[derive(Debug)]
pub struct Review {
    pub candidate: Candidate,
    pub reasons: Vec<ReviewReason>,
    pub pull_request: Option<PullRequest>,
    pub unchecked_origin: Option<UncheckedOrigin>,
    pub default_branch: Option<String>,
    pub github_repository: Option<String>,
}

#[derive(Debug)]
pub struct Skipped {
    pub identity: Identity,
    pub reason: String,
}

/// A check balai couldn't run, listed under Skipped checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkippedCheck {
    /// Skipped for this many worktrees, which stay under Review.
    PullRequests {
        cause: PullRequestSkip,
        worktrees: usize,
    },
    ScanFolderNotFound(PathBuf),
    ScanFolderWithoutRepositories(ScanFolder),
    GitNotFound,
    ToolConfigUnreadable(FailedRead),
}

#[derive(Debug)]
pub struct StaleRecord {
    pub repo: PathBuf,
    pub path: PathBuf,
}

#[derive(Debug)]
pub struct Failure {
    pub step: Step,
    pub error: anyhow::Error,
}

/// A host that gave no answer within the deadline, and the repositories it left unchecked.
#[derive(Debug, Clone, PartialEq)]
pub struct Unanswered {
    pub call: Call,
    pub host: String,
    pub deadline: Duration,
    pub repositories: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Call {
    Fetch,
    PullRequestLookup,
}

impl fmt::Display for Unanswered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let deadline = detached::seconds(self.deadline);
        let count = self.repositories.len();
        let repositories = if count == 1 {
            "1 repository"
        } else {
            &format!("{count} repositories")
        };
        match self.call {
            Call::Fetch => writeln!(
                f,
                "{}: git fetch got no answer within {deadline}\n    {repositories} not fetched: {}",
                self.host,
                self.names()
            ),
            Call::PullRequestLookup => writeln!(
                f,
                "pull request lookup: gh got no answer from {} within {deadline}\n    \
{repositories} not looked up: {}",
                self.host,
                self.names()
            ),
        }
    }
}

impl Unanswered {
    fn names(&self) -> String {
        let names: Vec<String> = self
            .repositories
            .iter()
            .map(|repository| {
                repository
                    .file_name()
                    .unwrap_or(repository.as_os_str())
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        display::two_and_more(&names)
    }
}

/// What a failed step acted on, which its Failed entry names.
#[derive(Debug)]
pub enum Step {
    /// A configured scan folder.
    ScanFolder(PathBuf),
    Repository(PathBuf),
    /// The fetch of a repository's default branch from `origin`.
    Fetch(PathBuf),
    Worktree(Identity),
    /// A file or folder a target removes outside the worktree rules, such as a trash entry.
    Path(PathBuf),
    /// A command balai runs, by its command target's name or its container runtime's name.
    Command(String),
}

impl Failure {
    /// The step's message, and the tool's own output when git or gh failed.
    fn message(&self) -> (String, Option<&str>) {
        let mut messages = Vec::new();
        for cause in self.error.chain() {
            let failed = if let Some(failed) = cause.downcast_ref::<git::Failed>() {
                Some(("git failed".to_owned(), &failed.stderr))
            } else if let Some(failed) = cause.downcast_ref::<gh::Failed>() {
                Some(("gh failed".to_owned(), &failed.stderr))
            } else {
                cause
                    .downcast_ref::<command::Failed>()
                    .map(|failed| (failed.to_string(), &failed.output))
            };
            if let Some((tool_failed, output)) = failed {
                if messages.is_empty() {
                    messages.push(tool_failed);
                }
                return (messages.join(": "), Some(output));
            }
            messages.push(cause.to_string());
        }
        (messages.join(": "), None)
    }
}

#[cfg(test)]
impl Step {
    pub fn path(&self) -> &Path {
        match self {
            Self::ScanFolder(path)
            | Self::Repository(path)
            | Self::Fetch(path)
            | Self::Path(path) => path,
            Self::Worktree(identity) => &identity.path,
            Self::Command(name) => Path::new(name),
        }
    }
}

impl Review {
    pub fn is_merged(&self) -> bool {
        self.reasons == [ReviewReason::Changes]
    }

    /// The reasons as the plan and the review card word them.
    pub fn reason(&self) -> String {
        let merged = self.is_merged();
        let number = self.pull_request.as_ref().and_then(PullRequest::number);
        let pull_request = |state: &str| match number {
            Some(number) => format!("pull request #{number} {state}"),
            None => format!("pull request {state}"),
        };
        let worded: Vec<String> = self
            .reasons
            .iter()
            .map(|&reason| match reason {
                ReviewReason::Changes if merged => "merged, uncommitted changes".to_owned(),
                ReviewReason::Changes => "uncommitted changes".to_owned(),
                ReviewReason::Submodules => "has submodules".to_owned(),
                ReviewReason::PullRequestOpen => pull_request("open"),
                ReviewReason::PullRequestClosed => pull_request("closed without merging"),
                ReviewReason::NotMerged
                | ReviewReason::FetchFailed
                | ReviewReason::NoCommits
                | ReviewReason::OutsideScanFolders
                | ReviewReason::DefaultBranchNotFound => reason.label().to_owned(),
            })
            .collect();
        worded.join(", ")
    }

    fn concerns(&self) -> Vec<ReviewReason> {
        let mut concerns: Vec<ReviewReason> = self
            .reasons
            .iter()
            .copied()
            .filter(|reason| reason.mark().is_some())
            .collect();
        concerns.sort();
        concerns
    }

    /// The row's tag names what deleting would put most at risk.
    fn tag(&self) -> Tag {
        let marked = self.concerns().into_iter().find_map(|concern| {
            let (mark, role) = concern.mark()?;
            Some((mark, role, concern.label()))
        });
        let (mark, role, label) = marked.unwrap_or((style::EMPTY_MARK, Style::new(), "review"));
        Tag {
            mark,
            role,
            label: label.to_owned(),
        }
    }

    /// What the tag leaves out: the pull request number, the other reasons, a skipped check.
    fn detail(&self) -> String {
        let number = self.pull_request.as_ref().and_then(PullRequest::number);
        let mut parts = Vec::new();
        let mut concerns = self.concerns().into_iter();
        if let Some(first) = concerns.next()
            && first.is_pull_request()
            && let Some(number) = number
        {
            parts.push(format!("#{number}"));
        }
        if self.is_merged() {
            parts.push("merged".to_owned());
        }
        if let Some(pull_request) = &self.pull_request
            && pull_request.state == State::Merged
            && let Some(number) = number
        {
            parts.push(format!("PR #{number} merged"));
        }
        for concern in concerns {
            match number {
                Some(number) if concern == ReviewReason::PullRequestOpen => {
                    parts.push(format!("PR #{number} open"));
                }
                Some(number) if concern == ReviewReason::PullRequestClosed => {
                    parts.push(format!("PR #{number} closed"));
                }
                _ => parts.push(concern.label().to_owned()),
            }
        }
        parts.extend(
            self.reasons
                .iter()
                .filter(|reason| reason.mark().is_none())
                .map(|reason| reason.label().to_owned()),
        );
        if let Some(origin) = &self.unchecked_origin {
            let host = origin.host.as_deref().map(display::escaped);
            parts.push(match host {
                Some(host) => format!("no PR check on {host}"),
                None => "no PR check, local remote".to_owned(),
            });
        }
        parts.join(" · ")
    }
}

/// Why a worktree is a review. The order ranks what deleting would lose, most at risk first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReviewReason {
    Changes,
    Submodules,
    NotMerged,
    FetchFailed,
    PullRequestOpen,
    NoCommits,
    PullRequestClosed,
    OutsideScanFolders,
    DefaultBranchNotFound,
}

impl ReviewReason {
    fn label(self) -> &'static str {
        match self {
            Self::Changes => "uncommitted",
            Self::Submodules => "submodules",
            Self::NotMerged => "not merged",
            Self::FetchFailed => "fetch failed",
            Self::PullRequestOpen => "PR open",
            Self::NoCommits => "no commits",
            Self::PullRequestClosed => "PR closed",
            Self::OutsideScanFolders => "outside your folders",
            Self::DefaultBranchNotFound => "default branch not found",
        }
    }

    fn is_pull_request(self) -> bool {
        matches!(self, Self::PullRequestOpen | Self::PullRequestClosed)
    }

    fn mark(self) -> Option<(Glyph, Style)> {
        match self {
            Self::Changes | Self::Submodules => Some((style::CHANGES_MARK, style::WARN)),
            Self::NotMerged => Some((style::EMPTY_MARK, Style::new())),
            Self::FetchFailed => Some((style::FAIL_MARK, style::FAIL)),
            Self::PullRequestOpen => Some((style::OPEN_MARK, style::OPEN)),
            Self::NoCommits | Self::OutsideScanFolders => Some((style::EMPTY_MARK, style::MUTED)),
            Self::PullRequestClosed => Some((style::CLOSED_MARK, style::CLOSED)),
            Self::DefaultBranchNotFound => None,
        }
    }
}

impl Plan {
    /// Each repository the plan lists, failed ones included, in plan order.
    pub fn repositories(&self) -> Vec<&Path> {
        let listed = self
            .to_remove
            .iter()
            .map(|candidate| &candidate.identity.repo)
            .chain(
                self.reviews
                    .iter()
                    .map(|review| &review.candidate.identity.repo),
            )
            .chain(self.skipped.iter().map(|skipped| &skipped.identity.repo))
            .chain(self.records_to_prune.iter().map(|record| &record.repo))
            .chain(
                self.failures
                    .iter()
                    .filter_map(|failure| match &failure.step {
                        Step::ScanFolder(_) | Step::Path(_) | Step::Command(_) => None,
                        Step::Repository(repo) | Step::Fetch(repo) => Some(repo),
                        Step::Worktree(identity) => Some(&identity.repo),
                    }),
            );
        let mut repositories: Vec<&Path> = Vec::new();
        for repo in listed {
            if !repositories.contains(&repo.as_path()) {
                repositories.push(repo);
            }
        }
        repositories
    }

    /// Adds everything `other` holds after what this plan holds.
    pub fn append(&mut self, other: Plan) {
        let Plan {
            to_remove,
            reviews,
            skipped,
            records_to_prune,
            skipped_checks,
            failures,
            unanswered,
            default_branches,
            gh_answer: _,
            seen,
            scope: _,
        } = other;
        self.to_remove.extend(to_remove);
        self.reviews.extend(reviews);
        self.skipped.extend(skipped);
        self.records_to_prune.extend(records_to_prune);
        self.skipped_checks.extend(skipped_checks);
        self.failures.extend(failures);
        self.unanswered.extend(unanswered);
        self.default_branches.extend(default_branches);
        self.seen.repositories += seen.repositories;
        self.seen.worktrees += seen.worktrees;
        self.seen.active += seen.active;
    }

    /// Puts the reviews whose deletion would lose the most first, so the plan and the questions agree.
    pub fn sort_reviews(&mut self) {
        self.reviews.sort_by_key(|review| {
            let risk = review.concerns().first().copied();
            let outside_only = risk == Some(ReviewReason::OutsideScanFolders);
            (outside_only, risk.is_none(), risk)
        });
    }

    pub fn has_failed_steps(&self) -> bool {
        !(self.failures.is_empty() && self.unanswered.is_empty())
    }

    pub fn repositories_with_stale_records(&self) -> Vec<&Path> {
        let mut repositories: Vec<&Path> = Vec::new();
        for record in &self.records_to_prune {
            if !repositories.contains(&record.repo.as_path()) {
                repositories.push(&record.repo);
            }
        }
        repositories
    }

    /// Why removing this merged worktree keeps its branch, or `None` when it deletes it.
    pub fn kept_branch(&self, candidate: &Candidate) -> Option<&'static str> {
        let identity = &candidate.identity;
        let branch = identity.lossy_branch()?;
        let default_branch = self.default_branches.get(&identity.repo);
        if merged::is_default_branch(&branch, default_branch.map(String::as_str)) {
            return Some("default branch");
        }
        self.reviews
            .iter()
            .map(|review| &review.candidate.identity)
            .chain(self.skipped.iter().map(|skipped| &skipped.identity))
            .any(|other| other.repo == identity.repo && other.reference == identity.reference)
            .then_some("checked out elsewhere")
    }

    /// The branches in `repo` that removing the merged worktrees deletes.
    pub fn merged_branches_in(&self, repo: &Path) -> Vec<&[u8]> {
        self.to_remove
            .iter()
            .filter(|candidate| {
                candidate.identity.repo == repo && self.kept_branch(candidate).is_none()
            })
            .filter_map(|candidate| candidate.identity.branch_bytes())
            .collect()
    }

    fn branches_to_delete(&self) -> usize {
        let mut branches: Vec<(&Path, &[u8])> = Vec::new();
        for candidate in &self.to_remove {
            let identity = &candidate.identity;
            if let Some(reference) = identity.reference.as_deref()
                && self.kept_branch(candidate).is_none()
                && !branches.contains(&(identity.repo.as_path(), reference))
            {
                branches.push((&identity.repo, reference));
            }
        }
        branches.len()
    }

    /// The Remove heading; the merged question is this heading and a question mark.
    pub fn remove_heading(&self) -> Option<String> {
        let mut clauses = Vec::new();
        if !self.to_remove.is_empty() {
            let total: Size = self.to_remove.iter().map(|candidate| candidate.size).sum();
            let worktrees = count(self.to_remove.len(), "merged worktree");
            clauses.push(format!("remove {worktrees} ({total})"));
            if let Some(branches) = self.their_branches(false) {
                clauses.push(format!("delete {branches}"));
            }
        }
        if let Some(prune) = self.prune_clause() {
            clauses.push(prune);
        }
        (!clauses.is_empty()).then(|| display::sentence_case(&join_and(&clauses)))
    }

    /// What a yes to the merged question does, as the plan's heading says it; `None` when the
    /// plan has no such question.
    fn removal(&self) -> Option<Action> {
        let stale = self.repositories_with_stale_records();
        let in_stale = format!("in {}", plural(stale.len(), "repository", "repositories"));
        if self.to_remove.is_empty() {
            return (!stale.is_empty()).then(|| Action {
                verb: Verb::CleanUp,
                object: format!("git's records of deleted worktrees {in_stale}"),
                size: None,
                more: Vec::new(),
            });
        }
        let total: Size = self.to_remove.iter().map(|candidate| candidate.size).sum();
        let mut more: Vec<String> = self
            .their_branches(true)
            .map(|branches| format!("and {branches}"))
            .into_iter()
            .collect();
        if !stale.is_empty() {
            more.push(format!("tidies git's records {in_stale}"));
        }
        Some(Action {
            verb: Verb::Remove,
            object: count(self.to_remove.len(), "merged worktree"),
            size: Some(total.to_string()),
            more,
        })
    }

    fn reviews_size(&self) -> Size {
        self.reviews
            .iter()
            .map(|review| review.candidate.size)
            .sum()
    }

    /// The branches deleted with the merged worktrees: `their 4 branches`, `its branch` or `1 of
    /// their 2 branches`, counted in the plan and not in the question; `None` when none goes.
    fn their_branches(&self, counted: bool) -> Option<String> {
        let worktrees = self.to_remove.len();
        Some(match self.branches_to_delete() {
            0 => return None,
            1 if worktrees == 1 => "its branch".to_owned(),
            n if n == worktrees && counted => format!("their {n} branches"),
            n if n == worktrees => "their branches".to_owned(),
            n => format!("{n} of their branches"),
        })
    }

    fn prune_clause(&self) -> Option<String> {
        match self.repositories_with_stale_records().len() {
            0 => None,
            n => Some(format!(
                "clean up git's records of deleted worktrees in {}",
                plural(n, "repository", "repositories")
            )),
        }
    }

    /// What `balai clean` would do with this plan, as clauses; empty when it would do nothing.
    /// Without `asks_reviews`, as for an unattended run, the reviews add no clause.
    pub fn dry_run_work(&self, asks_reviews: bool) -> Vec<String> {
        let mut parts = Vec::new();
        if !self.to_remove.is_empty() {
            parts.push(format!(
                "remove {}",
                count(self.to_remove.len(), "worktree")
            ));
        }
        parts.extend(self.prune_clause());
        match self.reviews.len() {
            0 => {}
            _ if !asks_reviews => {}
            n if self.to_remove.is_empty() => {
                parts.push(format!("decide on {}", count(n, "worktree")))
            }
            n => parts.push(format!("decide on {n}")),
        }
        parts
    }
}

/// Test messages show the plan's data; balai prints it as a `Listing`.
#[cfg(test)]
impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:#?}")
    }
}

/// The plan as balai prints it on stdout.
#[derive(Clone, Copy)]
pub struct Listing<'a> {
    pub plan: &'a Plan,
    pub home: &'a Path,
    pub scan_folders: &'a [ScanFolder],
    /// The config file balai read, which a scan folder hint names.
    pub config: &'a Path,
    pub idle_days: u32,
    pub width: usize,
    pub dry_run: bool,
    pub detail: Detail,
    /// The plan view's body: no title, as its header has one.
    pub plan_view: bool,
}

/// The note after a dry run's plan, for stderr; empty when `balai clean` would do nothing.
pub struct DryRunFooter<'a> {
    /// What each target would do, as clauses.
    pub work: &'a [String],
    /// The `--repo` values, which the command it suggests repeats.
    pub repos: &'a [OsString],
    /// Suggests `--unattended` too.
    pub unattended: bool,
    pub verbose: bool,
    pub width: usize,
}

const BRANCH_WIDTH_LIMIT: usize = 40;
const GAP: &str = "  ";
const SMALL: u64 = 1_000_000;
const LARGE: u64 = 100_000_000;

/// A worktree's line in the plan, and its folder under `--verbose`.
struct Row {
    tag: Option<Tag>,
    repository: String,
    branch: String,
    size: Option<Size>,
    detail: String,
    folder: String,
}

/// A row's mark and label, in one colour.
struct Tag {
    mark: Glyph,
    role: Style,
    label: String,
}

impl<'a> Listing<'a> {
    /// The plan in sections: its title, the merged worktrees, the reviews, the worktrees it
    /// leaves alone or doesn't show, and the checks and steps that failed.
    pub fn sections(self) -> Vec<Section<'a>> {
        let plan = self.plan;
        let removal = plan.removal();
        let has_rows = removal.is_some() || !plan.reviews.is_empty() || !plan.skipped.is_empty();
        let scope = plan.scope.as_ref().filter(|_| has_rows);
        let mut sections = Vec::new();
        if !self.plan_view || scope.is_some() {
            sections.push(Section::new(Heading::Title, move |f, decision| {
                self.write_title(f, decision, scope)
            }));
        }
        if let Some(removal) = removal {
            sections.push(Section::new(
                Heading::Action(removal),
                move |f, decision| self.write_removals(f, decision),
            ));
        }
        if !plan.reviews.is_empty() {
            let reviews = Heading::Reviews {
                count: plan.reviews.len(),
                size: plan.reviews_size(),
            };
            sections.push(Section::new(reviews, move |f, decision| {
                self.write_reviews(f, decision)
            }));
        }
        if self.detail == Detail::Verbose && !plan.skipped.is_empty() {
            sections.push(Section::new(Heading::Plain, move |f, decision| {
                self.write_left_alone(f, decision)
            }));
        }
        if !has_rows {
            sections.push(Section::new(Heading::Plain, move |f, _| {
                self.write_nothing_to_clean(f)
            }));
        } else if let Some(not_listed) = self.not_listed() {
            sections.push(Section::new(Heading::Plain, move |f, decision| {
                let muted = decision.style(style::MUTED);
                for line in display::wrap(&not_listed, self.width) {
                    writeln!(f, "{muted}{line}{muted:#}")?;
                }
                Ok(())
            }));
        }
        if !plan.skipped_checks.is_empty() {
            sections.push(Section::new(Heading::Plain, move |f, decision| {
                write_skipped_checks(f, decision, &plan.skipped_checks, self.home, self.config)
            }));
        }
        if plan.has_failed_steps() {
            sections.push(Section::new(Heading::Plain, move |f, decision| {
                let failed = Failed {
                    unanswered: &plan.unanswered,
                    default_branches: &plan.default_branches,
                    failures: &plan.failures,
                    then: &[],
                    repositories: plan.repositories(),
                    home: self.home,
                };
                failed.render(f, decision)
            }));
        }
        sections
    }
}

/// The Skipped checks section: each check with its effect and its hint, pull request checks first.
pub fn write_skipped_checks(
    f: &mut fmt::Formatter<'_>,
    decision: Decision,
    checks: &[SkippedCheck],
    home: &Path,
    config: &Path,
) -> fmt::Result {
    write_couldnt_check(f, decision)?;
    let (pull_requests, others): (Vec<_>, Vec<_>) = checks
        .iter()
        .partition(|check| matches!(check, SkippedCheck::PullRequests { .. }));
    for check in pull_requests.into_iter().chain(others) {
        writeln!(f, "  {}", check.cause(home))?;
        match check {
            SkippedCheck::PullRequests { worktrees, .. } => {
                let wait = if *worktrees == 1 { "waits" } else { "wait" };
                writeln!(
                    f,
                    "    {} {wait} for your decision",
                    count(*worktrees, "worktree")
                )?;
            }
            SkippedCheck::ToolConfigUnreadable(failed_read) => {
                for line in failed_read.lines().iter().skip(1) {
                    writeln!(f, "  {line}")?;
                }
            }
            _ => {}
        }
        if let Some(hint) = check.hint(home, config) {
            write_hint(f, decision, &hint)?;
        }
    }
    Ok(())
}

/// The heading of a section that lists what a target couldn't check.
pub fn write_couldnt_check(f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
    let heading = decision.style(style::HEADING);
    writeln!(f, "{heading}Couldn't check{heading:#}")
}

/// A section's first line: its mark, its bold heading, and faint details after it.
/// Details that don't fit after the heading go on the lines under it.
pub fn write_heading(
    f: &mut fmt::Formatter<'_>,
    decision: Decision,
    width: usize,
    (mark, role): (Glyph, Style),
    heading: &str,
    details: &str,
) -> fmt::Result {
    let role = decision.style(role);
    let bold = decision.style(style::HEADING);
    let muted = decision.style(style::MUTED);
    write!(
        f,
        "{role}{}{role:#} {bold}{heading}{bold:#}",
        decision.glyph(mark)
    )?;
    if details.is_empty() {
        return writeln!(f);
    }
    let length = 2 + heading.chars().count() + GAP.len() + details.chars().count();
    if length <= width {
        return writeln!(f, "{GAP}{muted}{details}{muted:#}");
    }
    writeln!(f)?;
    for line in display::wrap(details, width.saturating_sub(GAP.len())) {
        writeln!(f, "{GAP}{muted}{line}{muted:#}")?;
    }
    Ok(())
}

/// The Failed section of the plan and of the summary.
pub struct Failed<'a> {
    pub unanswered: &'a [Unanswered],
    /// The plan's default branches, which the hint of an unanswered fetch names.
    pub default_branches: &'a BTreeMap<PathBuf, String>,
    pub failures: &'a [Failure],
    /// The removal's failed steps, after the plan's.
    pub then: &'a [Failure],
    /// The repositories on screen, so two with one folder name are told apart.
    pub repositories: Vec<&'a Path>,
    pub home: &'a Path,
}

impl Render for Failed<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let heading = decision.style(style::FAIL_HEADING);
        let fail = decision.style(style::FAIL);
        let mark = decision.glyph(style::FAIL_MARK);
        writeln!(f, "{heading}Failed{heading:#}")?;
        for unanswered in self.unanswered {
            let shown = display::escaped_lines(&unanswered.to_string());
            write!(f, "  {fail}{mark}{fail:#} {shown}")?;
            write_hint(
                f,
                decision,
                &unanswered.hint(self.home, self.default_branches),
            )?;
        }
        for failure in self.failures.iter().chain(self.then) {
            let (message, output) = failure.message();
            let mut message = display::lines(&message).map(display::escaped);
            let first = message.next().unwrap_or_default();
            writeln!(
                f,
                "  {fail}{mark}{fail:#} {}: {first}",
                self.subject(&failure.step)
            )?;
            let folder = match &failure.step {
                Step::Worktree(identity) => Some(display::folder(&identity.path, self.home)),
                Step::ScanFolder(_)
                | Step::Repository(_)
                | Step::Fetch(_)
                | Step::Path(_)
                | Step::Command(_) => None,
            };
            for line in message.chain(folder).chain(
                output
                    .into_iter()
                    .flat_map(display::lines)
                    .map(display::escaped),
            ) {
                writeln!(f, "    {line}")?;
            }
            if let Some(hint) = failure.hint() {
                write_hint(f, decision, hint)?;
            }
        }
        Ok(())
    }
}

impl Failed<'_> {
    pub fn is_empty(&self) -> bool {
        self.unanswered.is_empty() && self.failures.is_empty() && self.then.is_empty()
    }

    /// The steps that failed after the plan, which a summary under a printed plan lists alone.
    pub fn after_the_plan(self) -> Self {
        Self {
            unanswered: &[],
            failures: &[],
            ..self
        }
    }
}

/// The Failed section after a blank line; nothing without a failed step.
pub struct FailedSection<'a>(pub Failed<'a>);

impl Render for FailedSection<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        if self.0.is_empty() {
            return Ok(());
        }
        writeln!(f)?;
        self.0.render(f, decision)
    }
}

pub fn write_hint(f: &mut fmt::Formatter<'_>, decision: Decision, hint: &str) -> fmt::Result {
    let muted = decision.style(style::MUTED);
    writeln!(f, "    {muted}hint:{muted:#} {hint}")
}

// What skipped checks and failed steps say, in one place.

impl PullRequestSkip {
    pub fn reason(self) -> String {
        match self {
            Self::Gh(Unavailable::NotFound) => "gh isn't installed".to_owned(),
            Self::Gh(Unavailable::CantRun) => "gh can't run".to_owned(),
            Self::Gh(Unavailable::LoginUnconfirmed) => {
                "gh isn't logged in to github.com".to_owned()
            }
            Self::Gh(Unavailable::NoAnswer(deadline)) => format!(
                "gh auth status got no answer within {}",
                detached::seconds(deadline)
            ),
            Self::BranchNotUtf8 => "branch name isn't valid UTF-8".to_owned(),
        }
    }
}

impl SkippedCheck {
    pub fn cause(&self, home: &Path) -> String {
        match self {
            Self::PullRequests { cause, .. } => format!("pull requests: {}", cause.reason()),
            Self::ScanFolderNotFound(scan_folder) => {
                format!("folder not found: {}", display::folder(scan_folder, home))
            }
            Self::ScanFolderWithoutRepositories(scan_folder) => {
                let depth = scan_folder.depth.get();
                format!(
                    "no repositories {depth} {} down: {}",
                    if depth == 1 { "level" } else { "levels" },
                    display::folder(&scan_folder.path, home)
                )
            }
            Self::GitNotFound => "worktrees: can't find git".to_owned(),
            Self::ToolConfigUnreadable(failed_read) => failed_read.lines().remove(0),
        }
    }

    fn hint(&self, home: &Path, config: &Path) -> Option<String> {
        let hint = match self {
            Self::PullRequests { cause, .. } => match cause {
                PullRequestSkip::Gh(Unavailable::NotFound) => {
                    "install gh from https://cli.github.com or add it to PATH, then run balai again"
                }
                PullRequestSkip::Gh(Unavailable::CantRun) => {
                    "run gh --version to see why, then run balai again"
                }
                PullRequestSkip::Gh(Unavailable::LoginUnconfirmed) => {
                    "run gh auth login, then run balai again"
                }
                PullRequestSkip::Gh(Unavailable::NoAnswer(_)) => {
                    "run gh auth status, then run balai again"
                }
                PullRequestSkip::BranchNotUtf8 => {
                    "rename the branch with git branch -m, then run balai again"
                }
            },
            Self::ScanFolderNotFound(_) => {
                return Some(format!(
                    "fix scan_folders in {}",
                    display::folder(config, home)
                ));
            }
            Self::ScanFolderWithoutRepositories(scan_folder) if scan_folder.depth.get() == 1 => {
                "if repositories sit deeper, set a depth for it in the config"
            }
            Self::ScanFolderWithoutRepositories(_) => {
                "if repositories sit deeper, raise its depth in the config"
            }
            Self::GitNotFound => "add /usr/bin to PATH, then run balai again",
            Self::ToolConfigUnreadable(_) => return None,
        };
        Some(hint.to_owned())
    }
}

impl Unanswered {
    fn hint(&self, home: &Path, default_branches: &BTreeMap<PathBuf, String>) -> String {
        match self.call {
            Call::Fetch => {
                let Some(first) = self.repositories.first() else {
                    return "check your network, then run balai again".to_owned();
                };
                let branch = default_branches
                    .get(first)
                    .map(|reference| {
                        let name = reference
                            .strip_prefix("refs/remotes/origin/")
                            .unwrap_or(reference);
                        format!(" {}", display::shell_word(name))
                    })
                    .unwrap_or_default();
                format!(
                    "check your network, or run git -C {} fetch origin{branch}",
                    display::shell_folder(first, home)
                )
            }
            Call::PullRequestLookup => {
                "run gh pr list in one of them, then run balai again".to_owned()
            }
        }
    }
}

impl Failure {
    fn hint(&self) -> Option<&'static str> {
        match self.step {
            Step::Fetch(_) => {
                Some("check the URL of origin and your network, then run balai again")
            }
            Step::ScanFolder(_)
            | Step::Repository(_)
            | Step::Worktree(_)
            | Step::Path(_)
            | Step::Command(_) => None,
        }
    }
}

impl Failed<'_> {
    /// Each failed step on one line, as the run record keeps it.
    pub fn steps(&self) -> Vec<String> {
        let first_line = |text: &str| display::lines(text).next().unwrap_or_default().to_owned();
        let unanswered = self
            .unanswered
            .iter()
            .map(|unanswered| first_line(&unanswered.to_string()));
        let failures = self.failures.iter().chain(self.then).map(|failure| {
            let (message, _) = failure.message();
            format!("{}: {}", self.subject(&failure.step), first_line(&message))
        });
        unanswered.chain(failures).collect()
    }

    fn subject(&self, step: &Step) -> String {
        let repository = |repo| display::repository(repo, &self.repositories, self.home);
        match step {
            Step::ScanFolder(path) | Step::Path(path) => display::folder(path, self.home),
            Step::Command(name) => name.clone(),
            Step::Repository(repo) | Step::Fetch(repo) => repository(repo),
            Step::Worktree(identity) => format!(
                "{} {}",
                repository(&identity.repo),
                display::escaped(display::branch(identity.lossy_branch().as_deref()))
            ),
        }
    }
}

impl Listing<'_> {
    /// The selected repositories as their repository lines name them, told apart from each other too.
    fn scope_names(&self, scope: &Scope) -> Vec<String> {
        let mut shown = self.plan.repositories();
        shown.extend(scope.selected.iter().map(PathBuf::as_path));
        scope
            .selected
            .iter()
            .map(|repo| display::repository(repo, &shown, self.home))
            .collect()
    }

    fn repository(&self, repo: &Path) -> String {
        display::repository(repo, &self.plan.repositories(), self.home)
    }

    /// The plan's title outside the plan view, then the repositories `scope` limits it to.
    fn write_title(
        &self,
        f: &mut fmt::Formatter<'_>,
        decision: Decision,
        scope: Option<&Scope>,
    ) -> fmt::Result {
        let title = decision.style(style::TITLE);
        let muted = decision.style(style::MUTED);
        if !self.plan_view {
            write!(f, "{title}Clean{title:#}")?;
            if self.dry_run {
                write!(f, "{GAP}{muted}dry run, nothing will be removed{muted:#}")?;
            }
            writeln!(f)?;
        }
        if let Some(scope) = scope {
            let lead = format!(
                "Only {} of {}:",
                scope.selected.len(),
                plural(scope.found, "repository", "repositories")
            );
            let names = display::comma_separated(&self.scope_names(scope));
            let units = lead.split(' ').chain(names.iter().map(String::as_str));
            for line in display::wrap_units(units, self.width, 0) {
                writeln!(f, "{muted}{line}{muted:#}")?;
            }
        }
        Ok(())
    }

    /// The merged worktrees and stale records under their heading, which is all the short plan
    /// shows of them.
    fn write_removals(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let plan = self.plan;
        if self.detail == Detail::Short {
            return Ok(());
        }
        let rows: Vec<Row> = plan
            .to_remove
            .iter()
            .map(|candidate| {
                let kept = plan
                    .kept_branch(candidate)
                    .map(|why| format!("keeps the branch ({why})"))
                    .unwrap_or_default();
                self.row(&candidate.identity, None, Some(candidate.size), kept)
            })
            .collect();
        self.write_rows(f, decision, &rows)?;
        if !plan.records_to_prune.is_empty() {
            let repo_style = decision.style(style::REPO);
            let muted = decision.style(style::MUTED);
            writeln!(f, "  Records of deleted worktrees")?;
            for repo in plan.repositories_with_stale_records() {
                writeln!(f, "    {repo_style}{}{repo_style:#}", self.repository(repo))?;
                for record in plan
                    .records_to_prune
                    .iter()
                    .filter(|record| record.repo == repo)
                {
                    let folder = display::folder(&record.path, self.home);
                    writeln!(f, "      {muted}{folder}{muted:#}")?;
                }
            }
        }
        Ok(())
    }

    /// Each review under the reviews heading, which is all the short plan shows of them.
    fn write_reviews(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        if self.detail == Detail::Short {
            return Ok(());
        }
        let rows: Vec<Row> = self
            .plan
            .reviews
            .iter()
            .map(|review| {
                self.row(
                    &review.candidate.identity,
                    Some(review.tag()),
                    Some(review.candidate.size),
                    review.detail(),
                )
            })
            .collect();
        self.write_rows(f, decision, &rows)
    }

    fn write_left_alone(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let skipped = &self.plan.skipped;
        write_heading(
            f,
            decision,
            self.width,
            (style::SKIP_MARK, style::MUTED),
            &format!("Leave {} alone", count(skipped.len(), "worktree")),
            "",
        )?;
        let rows: Vec<Row> = skipped
            .iter()
            .map(|skipped| self.row(&skipped.identity, None, None, skipped.reason.clone()))
            .collect();
        self.write_rows(f, decision, &rows)
    }

    fn row(
        &self,
        identity: &Identity,
        tag: Option<Tag>,
        size: Option<Size>,
        detail: String,
    ) -> Row {
        Row {
            tag,
            repository: self.repository(&identity.repo),
            branch: display::escaped(display::branch(identity.lossy_branch().as_deref())),
            size,
            detail: display::escaped(&detail),
            folder: display::folder(&identity.path, self.home),
        }
    }

    /// One line per row in columns sized for the section, and each folder under `--verbose`.
    fn write_rows(
        &self,
        f: &mut fmt::Formatter<'_>,
        decision: Decision,
        rows: &[Row],
    ) -> fmt::Result {
        let repo_style = decision.style(style::REPO);
        let muted = decision.style(style::MUTED);
        let widest = |width: fn(&Row) -> Option<usize>| rows.iter().filter_map(width).max();
        let label = widest(|row| row.tag.as_ref().map(|tag| tag.label.chars().count()));
        let repository = widest(|row| Some(row.repository.chars().count())).unwrap_or(0);
        let branch = widest(|row| Some(row.branch.chars().count()))
            .unwrap_or(0)
            .min(BRANCH_WIDTH_LIMIT);
        let sizes: Vec<Option<String>> = rows
            .iter()
            .map(|row| row.size.map(|size| size.to_string()))
            .collect();
        let size = sizes
            .iter()
            .flatten()
            .map(|size| size.chars().count())
            .max();
        let folder_indent = 2 + label.map_or(0, |label| label + 2 + GAP.len());
        let under_width = self.width.saturating_sub(folder_indent);
        for (row, row_size) in rows.iter().zip(&sizes) {
            let mut head = String::from(GAP);
            if let (Some(tag), Some(label)) = (&row.tag, label) {
                let role = decision.style(tag.role);
                head.push_str(&format!(
                    "{role}{} {:<label$}{role:#}{GAP}",
                    decision.glyph(tag.mark),
                    tag.label
                ));
            }
            head.push_str(&format!(
                "{repo_style}{:<repository$}{repo_style:#}{GAP}{:<branch$}",
                row.repository, row.branch
            ));
            let size_cell = |width: usize| {
                let text = row_size.as_deref().unwrap_or_default();
                let role = decision.style(size_role(row.size));
                format!("{role}{text:>width$}{role:#}")
            };
            let inline = match size {
                Some(width) => format!("{head}{GAP}{}", size_cell(width)),
                None => head.clone(),
            };
            let (line, size_under) = if measure_text_width(inline.trim_end()) <= self.width {
                (inline, None)
            } else {
                (head, row_size.as_ref().map(|_| size_cell(0)))
            };
            let line = line.trim_end();
            let detail = row.detail.as_str();
            let fits = |used: usize, room: usize| used + GAP.len() + detail.chars().count() <= room;
            match size_under {
                None if detail.is_empty() => writeln!(f, "{line}")?,
                None if fits(measure_text_width(line), self.width) => {
                    writeln!(f, "{line}{GAP}{muted}{detail}{muted:#}")?;
                }
                None => {
                    writeln!(f, "{line}")?;
                    write_faint(f, decision, folder_indent, under_width, detail)?;
                }
                Some(size_text) => {
                    writeln!(f, "{line}")?;
                    if !detail.is_empty() && fits(measure_text_width(&size_text), under_width) {
                        writeln!(
                            f,
                            "{:folder_indent$}{size_text}{GAP}{muted}{detail}{muted:#}",
                            ""
                        )?;
                    } else {
                        writeln!(f, "{:folder_indent$}{size_text}", "")?;
                        write_faint(f, decision, folder_indent, under_width, detail)?;
                    }
                }
            }
            if self.detail == Detail::Verbose {
                writeln!(f, "{:folder_indent$}{muted}{}{muted:#}", "", row.folder)?;
            }
        }
        Ok(())
    }

    fn idle_period(&self) -> String {
        count(usize::try_from(self.idle_days).unwrap_or(usize::MAX), "day")
    }

    /// What the listing leaves out: skipped worktrees unless `--verbose`, and recent ones.
    fn not_listed(&self) -> Option<String> {
        let mut parts = Vec::new();
        let skipped = self.plan.skipped.len();
        if self.detail != Detail::Verbose && skipped > 0 {
            parts.push(format!("{skipped} left alone"));
        }
        let active = self.plan.seen.active;
        if active > 0 {
            let period = match self.idle_days {
                1 => "day".to_owned(),
                _ => self.idle_period(),
            };
            parts.push(format!("{active} used in the last {period}"));
        }
        (!parts.is_empty()).then(|| format!("Not shown: {}", parts.join(", ")))
    }

    fn write_nothing_to_clean(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let seen = self.plan.seen;
        if self.found_no_repository() {
            return writeln!(
                f,
                "No repositories found. Run balai setup to choose where to look."
            );
        }
        let idle = self.idle_period();
        let scan_folders: Vec<String> = self
            .scan_folders
            .iter()
            .map(|scan_folder| display::folder(&scan_folder.path, self.home))
            .collect();
        if let Some(scope) = &self.plan.scope {
            let headline = format!(
                "Nothing to clean in {}. {}, all used in the last {idle}.",
                join_and(&self.scope_names(scope)),
                count(seen.worktrees, "worktree")
            );
            for line in display::wrap(&headline, self.width) {
                writeln!(f, "{line}")?;
            }
            return Ok(());
        }
        writeln!(
            f,
            "Nothing to clean. {} in {} under {},",
            count(seen.worktrees, "worktree"),
            plural(seen.repositories, "repository", "repositories"),
            join_and(&scan_folders)
        )?;
        writeln!(f, "all used in the last {idle}.")
    }

    /// Unlike a zero repository count, false when a broken checkout or a missing git hid one.
    fn found_no_repository(&self) -> bool {
        self.scan_folders.iter().all(|scan_folder| {
            self.plan.skipped_checks.iter().any(|check| match check {
                SkippedCheck::ScanFolderNotFound(skipped) => *skipped == scan_folder.path,
                SkippedCheck::ScanFolderWithoutRepositories(skipped) => skipped == scan_folder,
                _ => false,
            })
        })
    }
}

impl Render for DryRunFooter<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        if self.work.is_empty() {
            return Ok(());
        }
        let command_style = decision.style(style::COMMAND);
        let muted = decision.style(style::MUTED);
        let mut command = String::from("balai clean");
        if self.unattended {
            command.push_str(" --unattended");
        }
        for repo in self.repos {
            let value = display::shell_word(&repo.to_string_lossy());
            command.push_str(&format!(" --repo {}", display::escaped(&value)));
        }
        let command = format!("{command_style}{command}{command_style:#}");
        let work = format!("to {}.", join_and(self.work));
        let units = "Dry run complete, nothing removed. Run"
            .split(' ')
            .chain([command.as_str()])
            .chain(work.split(' '));
        writeln!(f)?;
        for line in display::wrap_units(units, self.width, 0) {
            writeln!(f, "{line}")?;
        }
        if !self.verbose {
            writeln!(f, "{muted}Add --verbose to see every item.{muted:#}")?;
        }
        Ok(())
    }
}

/// `text` wrapped at `width`, faint, each line indented by `indent`.
fn write_faint(
    f: &mut fmt::Formatter<'_>,
    decision: Decision,
    indent: usize,
    width: usize,
    text: &str,
) -> fmt::Result {
    let muted = decision.style(style::MUTED);
    for line in display::wrap(text, width) {
        writeln!(f, "{:indent$}{muted}{line}{muted:#}", "")?;
    }
    Ok(())
}

fn size_role(size: Option<Size>) -> Style {
    match size.map(|size| size.bytes) {
        Some(bytes) if bytes < SMALL => style::MUTED,
        Some(bytes) if bytes >= LARGE => style::STRONG,
        _ => Style::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gh::State;
    use crate::screen::Styled;
    use crate::target::{Printed, View};
    use crate::test_support::{
        Fixture, STYLED, UNICODE_PLAIN, assert_snapshot, scan_folder, sgr_codes, strip,
    };
    use anyhow::Context;

    const HOME: &str = "/Users/dev";
    const CONFIG: &str = "/Users/dev/.config/balai/config.toml";

    impl Render for Listing<'_> {
        fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
            let view = View {
                width: self.width,
                dry_run: self.dry_run,
                detail: self.detail,
                plan_view: self.plan_view,
            };
            Printed(self.sections(), view).render(f, decision)
        }
    }

    fn identity(repo: &str, branch: Option<&str>, path: &str) -> Identity {
        Identity {
            path: PathBuf::from(path),
            repo: PathBuf::from(format!("/Users/dev/projects/{repo}")),
            head: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
            reference: branch.map(|branch| format!("refs/heads/{branch}").into_bytes()),
        }
    }

    fn size(bytes: u64) -> Size {
        Size {
            bytes,
            is_lower_bound: false,
        }
    }

    fn merged(repo: &str, branch: &str, path: &str, bytes: u64) -> Candidate {
        Candidate {
            identity: identity(repo, Some(branch), path),
            size: size(bytes),
        }
    }

    fn review(
        repo: &str,
        branch: Option<&str>,
        path: &str,
        bytes: u64,
        reasons: &[ReviewReason],
        pull_request: Option<(State, u32)>,
    ) -> Review {
        Review {
            candidate: Candidate {
                identity: identity(repo, branch, path),
                size: size(bytes),
            },
            reasons: reasons.to_vec(),
            pull_request: pull_request.map(|(state, number)| PullRequest {
                state,
                head: "0123456789abcdef0123456789abcdef01234567".to_owned(),
                url: format!("https://github.com/acme/{repo}/pull/{number}"),
            }),
            unchecked_origin: None,
            default_branch: Some("refs/remotes/origin/main".to_owned()),
            github_repository: Some(format!("acme/{repo}")),
        }
    }

    fn merged_rows() -> Vec<Candidate> {
        vec![
            merged(
                "balai",
                "feat/deliver-mvp-milestone-issues",
                "/Users/dev/worktrees/balai/t3-9d360a56-fe4ff326ff0aa0e8",
                2_200_000,
            ),
            merged(
                "infra",
                "feat/alerts-v2",
                "/Users/dev/worktrees/infra/t3-5a6b7c8d-1e2f3a4b5c6d7e8f",
                401_400,
            ),
            merged(
                "infra",
                "chore/bump-terraform-1.9",
                "/Users/dev/worktrees/infra/t3-77ab02c4-9e1d3f6a2b8c4e01",
                319_500,
            ),
            merged(
                "webapp",
                "fix/login-redirect",
                "/Users/dev/.cursor/worktrees/webapp/k3f9x",
                42_000_000,
            ),
        ]
    }

    /// The UX-4 rich fixture of SPEC section 10: three repositories, ten worktrees.
    fn rich() -> Plan {
        let mut plan = Plan {
            to_remove: merged_rows(),
            reviews: vec![
                review(
                    "balai",
                    Some("feat/start-balai-cli"),
                    "/Users/dev/worktrees/balai/t3-1dda59de-7c40b2e19a6f8d35",
                    1_900_000,
                    &[ReviewReason::Changes],
                    None,
                ),
                review(
                    "balai",
                    Some("fix/size-lower-bound"),
                    "/Users/dev/worktrees/balai/t3-4be7a1c0-3d92f6e8a1b07c54",
                    2_000_000,
                    &[ReviewReason::PullRequestOpen],
                    Some((State::Open, 67)),
                ),
                review(
                    "infra",
                    Some("spike/eks-karpenter"),
                    "/Users/dev/worktrees/infra/t3-0f4e5d6c-2a1b9e8d7c6f5a43",
                    475_100,
                    &[ReviewReason::PullRequestClosed],
                    Some((State::Closed, 74)),
                ),
                review(
                    "webapp",
                    None,
                    "/Users/dev/.codex/worktrees/8c1e/webapp",
                    40_000_000,
                    &[ReviewReason::NotMerged],
                    None,
                ),
                review(
                    "webapp",
                    Some("oscar/checkout-v2"),
                    "/Users/dev/conductor/workspaces/webapp/lisbon",
                    39_400_000,
                    &[ReviewReason::PullRequestOpen, ReviewReason::Changes],
                    Some((State::Open, 64)),
                ),
            ],
            skipped: vec![Skipped {
                identity: identity(
                    "balai",
                    Some("chore/inquire-switch"),
                    "/Users/dev/worktrees/balai/t3-c0ffee12-88aa7d3e5f19b260",
                ),
                reason: "locked (t3code session)".to_owned(),
            }],
            ..Plan::default()
        };
        plan.sort_reviews();
        plan
    }

    /// Screen 25: a failed fetch, a wrapped reason, and the Failed section.
    fn failed_fetch() -> Plan {
        Plan {
            to_remove: vec![merged(
                "webapp",
                "fix/login-redirect",
                "/Users/dev/.cursor/worktrees/webapp/k3f9x",
                42_000_000,
            )],
            reviews: vec![
                review(
                    "infra",
                    Some("feat/alerts-v2"),
                    "/Users/dev/worktrees/infra/t3-5a6b7c8d-1e2f3a4b5c6d7e8f",
                    401_400,
                    &[ReviewReason::FetchFailed],
                    None,
                ),
                review(
                    "infra",
                    Some("spike/eks-karpenter"),
                    "/Users/dev/worktrees/infra/t3-0f4e5d6c-2a1b9e8d7c6f5a43",
                    475_100,
                    &[ReviewReason::FetchFailed, ReviewReason::PullRequestClosed],
                    Some((State::Closed, 74)),
                ),
            ],
            failures: vec![Failure {
                step: Step::Fetch(PathBuf::from("/Users/dev/projects/infra")),
                error: anyhow::Error::new(git::Failed {
                    stderr: "fatal: '/Users/dev/remotes/infra.git' does not appear to be a git \
repository\nfatal: Could not read from remote repository.\n\nPlease make sure you have the \
correct access rights\nand the repository exists."
                        .to_owned(),
                })
                .context("can't fetch main from origin"),
            }],
            ..Plan::default()
        }
    }

    fn show(plan: &Plan, decision: Decision, dry_run: bool, detail: Detail) -> String {
        let scan_folders = [scan_folder("/Users/dev/projects")];
        let listing = Listing {
            plan,
            home: Path::new(HOME),
            scan_folders: &scan_folders,
            config: Path::new(CONFIG),
            idle_days: 3,
            width: 80,
            dry_run,
            detail,
            plan_view: false,
        };
        Styled::new(&listing, decision).to_string()
    }

    /// A dry run's plan.
    fn listing(plan: &Plan, decision: Decision) -> String {
        show(plan, decision, true, Detail::Short)
    }

    fn plain(plan: &Plan) -> String {
        listing(plan, Decision::PLAIN)
    }

    fn verbose(plan: &Plan) -> String {
        show(plan, Decision::PLAIN, true, Detail::Verbose)
    }

    /// The plan as the plan view lists it, each worktree on its row.
    fn items(plan: &Plan, decision: Decision) -> String {
        show(plan, decision, false, Detail::Items)
    }

    fn failed(failures: &[Failure], repositories: &[&Path], decision: Decision) -> String {
        let failed = Failed {
            unanswered: &[],
            default_branches: &BTreeMap::new(),
            failures,
            then: &[],
            repositories: repositories.to_vec(),
            home: Path::new(HOME),
        };
        Styled::new(&failed, decision).to_string()
    }

    const VERBOSE_HINT: &str = "Add --verbose to see every item.\n";

    fn footer(plan: &Plan) -> String {
        let footer = DryRunFooter {
            work: &plan.dry_run_work(true),
            repos: &[],
            unattended: false,
            verbose: false,
            width: 80,
        };
        Styled::new(&footer, Decision::PLAIN).to_string()
    }

    /// Asserts the ASCII rendering matches its snapshot, keeps every word when styled, and fits
    /// 80 columns except for folder lines and the Failed section, where tool output keeps its
    /// own lines.
    fn assert_screen(name: &str, plan: &Plan, screen: &str) {
        assert_snapshot(name, screen);
        assert_eq!(strip(&listing(plan, STYLED)), listing(plan, UNICODE_PLAIN));
        for line in screen.lines().take_while(|line| *line != "Failed") {
            let folder = line.trim_start();
            let is_folder = folder.starts_with("~/") || folder.starts_with('/');
            assert!(
                is_folder || line.chars().count() <= 80,
                "{name}: {line:?} passes 80 columns"
            );
        }
    }

    #[test]
    fn escapes_control_characters_in_repository_and_branch_names() {
        let plan = Plan {
            to_remove: vec![merged(
                "ap\np",
                "fix\tsize",
                "/Users/dev/worktrees/app/one",
                1_000,
            )],
            ..Plan::default()
        };

        let listing = verbose(&plan);

        assert!(
            listing.contains("\n  ap\\np  fix\\tsize  1.0 kB\n  ~/worktrees/app/one\n"),
            "{listing}"
        );
    }

    #[test]
    fn renders_screen_10_the_dry_run_with_its_footer() {
        let plan = rich();

        assert_screen(
            "plan-10-dry-run.txt",
            &plan,
            &(plain(&plan) + &footer(&plan)),
        );
    }

    #[test]
    fn renders_screen_10_with_every_worktree_and_its_folder_under_verbose() {
        let plan = rich();

        assert_screen("plan-10-dry-run-verbose.txt", &plan, &verbose(&plan));
    }

    #[test]
    fn renders_screen_11_whose_question_is_the_remove_heading() {
        let plan = rich();
        let heading = plan.remove_heading().unwrap();

        assert_eq!(
            heading,
            "Remove 4 merged worktrees (44.9 MB) and delete their branches"
        );
        assert_screen(
            "plan-11-merged-question.txt",
            &plan,
            &format!("{}\n? {heading}? (y/N) \n", items(&plan, Decision::PLAIN)),
        );
    }

    #[test]
    fn renders_screen_23_what_balai_looked_at_when_nothing_is_idle() {
        let plan = Plan {
            seen: Seen {
                repositories: 3,
                worktrees: 14,
                active: 14,
            },
            ..Plan::default()
        };

        assert_screen("plan-23-empty.txt", &plan, &plain(&plan));
        assert_eq!(footer(&plan), "");
    }

    #[test]
    fn counts_the_worktrees_not_idle_after_the_worktree_sections_and_before_the_checks() {
        let mut plan = failed_fetch();
        plan.skipped = rich().skipped;
        plan.skipped_checks = vec![SkippedCheck::ScanFolderNotFound(PathBuf::from(
            "/Users/dev/code",
        ))];
        plan.seen.active = 1;
        let not_listed = "\n\nNot shown: 1 left alone, 1 used in the last 3 days\n\n";

        let shown = plain(&plan);
        assert!(
            shown.contains(&format!("{not_listed}Couldn't check\n")),
            "{shown}"
        );

        plan.skipped_checks.clear();
        let shown = plain(&plan);
        assert!(shown.contains(&format!("{not_listed}Failed\n")), "{shown}");
        let shown = verbose(&plan);
        assert!(
            shown.contains("\n\nNot shown: 1 used in the last 3 days\n\nFailed\n"),
            "{shown}"
        );
    }

    #[test]
    fn the_not_listed_line_takes_the_plural_and_the_configured_days_and_wraps() {
        let mut plan = rich();
        plan.seen.active = 83;
        let scan_folders = [scan_folder("/Users/dev/projects")];
        let listing = |width| {
            let listing = Listing {
                plan: &plan,
                home: Path::new(HOME),
                scan_folders: &scan_folders,
                config: Path::new(CONFIG),
                idle_days: 1,
                width,
                dry_run: true,
                detail: Detail::Short,
                plan_view: false,
            };
            Styled::new(&listing, STYLED).to_string()
        };

        assert!(
            strip(&listing(80)).ends_with("\n\nNot shown: 1 left alone, 83 used in the last day\n"),
            "{}",
            listing(80)
        );
        assert!(
            strip(&listing(40))
                .ends_with("\n\nNot shown: 1 left alone, 83 used in the\nlast day\n"),
            "{}",
            listing(40)
        );
    }

    fn pull_requests(cause: PullRequestSkip, worktrees: usize) -> SkippedCheck {
        SkippedCheck::PullRequests { cause, worktrees }
    }

    /// The lines under the Couldn't check heading of a plan that holds only `checks`.
    fn skipped_checks(checks: Vec<SkippedCheck>, config: &str, decision: Decision) -> String {
        let plan = Plan {
            skipped_checks: checks,
            ..Plan::default()
        };
        let listing = Listing {
            plan: &plan,
            home: Path::new(HOME),
            scan_folders: &[],
            config: Path::new(config),
            idle_days: 3,
            width: 80,
            dry_run: true,
            detail: Detail::Short,
            plan_view: false,
        };
        let shown = Styled::new(&listing, decision).to_string();
        let (_, checks) = shown
            .split_once("Couldn't check")
            .unwrap_or_else(|| panic!("no Couldn't check in {shown:?}"));
        checks
            .split_once('\n')
            .map_or("", |(_, lines)| lines)
            .to_owned()
    }

    #[test]
    fn renders_screen_24_each_skipped_check_with_its_effect_and_its_hint() {
        let mut plan = rich();
        plan.to_remove.clear();
        plan.skipped.clear();
        plan.reviews.drain(..3);
        plan.skipped_checks = vec![
            SkippedCheck::ScanFolderNotFound(PathBuf::from("/Users/dev/code")),
            SkippedCheck::ScanFolderWithoutRepositories(scan_folder("/Users/dev/work")),
            pull_requests(PullRequestSkip::Gh(Unavailable::LoginUnconfirmed), 2),
        ];

        assert_screen("plan-24-skipped-checks.txt", &plan, &plain(&plan));
    }

    #[test]
    fn each_pull_request_cause_says_its_worktrees_stay_under_review_and_gives_its_hint() {
        let cases = [
            (
                PullRequestSkip::Gh(Unavailable::NotFound),
                "gh isn't installed",
                Some(
                    "install gh from https://cli.github.com or add it to PATH, then run balai again",
                ),
            ),
            (
                PullRequestSkip::Gh(Unavailable::CantRun),
                "gh can't run",
                Some("run gh --version to see why, then run balai again"),
            ),
            (
                PullRequestSkip::Gh(Unavailable::LoginUnconfirmed),
                "gh isn't logged in to github.com",
                Some("run gh auth login, then run balai again"),
            ),
            (
                PullRequestSkip::Gh(Unavailable::NoAnswer(Duration::from_secs(30))),
                "gh auth status got no answer within 30 s",
                Some("run gh auth status, then run balai again"),
            ),
            (
                PullRequestSkip::BranchNotUtf8,
                "branch name isn't valid UTF-8",
                Some("rename the branch with git branch -m, then run balai again"),
            ),
        ];
        for (cause, worded, hint) in cases {
            let hint = hint
                .map(|hint| format!("    hint: {hint}\n"))
                .unwrap_or_default();

            assert_eq!(
                skipped_checks(vec![pull_requests(cause, 3)], CONFIG, Decision::PLAIN),
                format!(
                    "  pull requests: {worded}\n    3 worktrees wait for your decision\n{hint}"
                ),
                "{cause:?}"
            );
        }
    }

    #[test]
    fn one_worktree_stays_under_review_in_the_singular() {
        let shown = skipped_checks(
            vec![pull_requests(PullRequestSkip::BranchNotUtf8, 1)],
            CONFIG,
            Decision::PLAIN,
        );

        assert_eq!(
            shown,
            "  pull requests: branch name isn't valid UTF-8\n    1 worktree waits for your decision\n    \
hint: rename the branch with git branch -m, then run balai again\n"
        );
    }

    /// Reviews in a GitLab repository, a repository with a local origin, and a GitHub one.
    fn unchecked_origins() -> Plan {
        let unchecked = |repo, branch, path, host: Option<&str>| Review {
            unchecked_origin: Some(UncheckedOrigin {
                host: host.map(str::to_owned),
            }),
            github_repository: None,
            ..review(
                repo,
                Some(branch),
                path,
                1_200_000,
                &[ReviewReason::NotMerged],
                None,
            )
        };
        Plan {
            to_remove: vec![merged(
                "alpha",
                "fix/typo",
                "/Users/dev/worktrees/alpha/typo",
                300_000,
            )],
            reviews: vec![
                unchecked(
                    "alpha",
                    "feat/search",
                    "/Users/dev/worktrees/alpha/search",
                    Some("gitlab.com"),
                ),
                unchecked(
                    "alpha",
                    "feat/export",
                    "/Users/dev/worktrees/alpha/export",
                    Some("gitlab.com"),
                ),
                unchecked(
                    "notes",
                    "draft/outline",
                    "/Users/dev/worktrees/notes/outline",
                    None,
                ),
                review(
                    "webapp",
                    Some("oscar/checkout-v2"),
                    "/Users/dev/conductor/workspaces/webapp/lisbon",
                    39_400_000,
                    &[ReviewReason::PullRequestOpen],
                    Some((State::Open, 64)),
                ),
            ],
            ..Plan::default()
        }
    }

    #[test]
    fn renders_screen_33_a_review_row_names_an_origin_without_pull_request_checks() {
        let plan = unchecked_origins();

        let shown = verbose(&plan);

        assert_screen("plan-33-unchecked-origin.txt", &plan, &shown);
        assert!(!shown.contains("Couldn't check"), "{shown}");
        assert!(shown.contains("o not merged  alpha"), "{shown}");
        assert!(shown.contains("  no PR check on gitlab.com\n"), "{shown}");
        assert!(shown.contains("  no PR check, local remote\n"), "{shown}");
    }

    fn outside_and_the_reviews_it_follows() -> Plan {
        let reviewed = |branch, reasons, pull_request| {
            let path = format!("/Users/dev/worktrees/app/{branch}");
            review("app", Some(branch), &path, 1_000, reasons, pull_request)
        };
        let mut plan = Plan {
            reviews: vec![
                reviewed("outside", &[ReviewReason::OutsideScanFolders], None),
                reviewed("gone", &[ReviewReason::DefaultBranchNotFound], None),
                reviewed(
                    "closed",
                    &[ReviewReason::PullRequestClosed],
                    Some((State::Closed, 74)),
                ),
                reviewed("empty", &[ReviewReason::NoCommits], None),
            ],
            ..Plan::default()
        };
        plan.sort_reviews();
        plan
    }

    #[test]
    fn outside_every_scan_folder_sorts_after_every_other_review() {
        let plan = outside_and_the_reviews_it_follows();

        let branches: Vec<String> = plan
            .reviews
            .iter()
            .map(|review| {
                review
                    .candidate
                    .identity
                    .lossy_branch()
                    .unwrap()
                    .into_owned()
            })
            .collect();

        assert_eq!(branches, ["empty", "closed", "gone", "outside"], "{plan}");
    }

    #[test]
    fn outside_scan_folders_is_muted_like_no_commits() {
        let plan = outside_and_the_reviews_it_follows();

        let shown = items(&plan, STYLED);

        let tag_style = |label: &str| {
            let line = shown
                .lines()
                .find(|line| line.contains(label))
                .unwrap_or_else(|| panic!("no {label:?} in {shown:?}"));
            line[..line.find(label).unwrap()].to_owned()
        };
        assert_eq!(
            tag_style("outside your folders"),
            tag_style("no commits"),
            "{shown:?}"
        );
    }

    #[test]
    fn a_review_detail_is_faint_after_its_size() {
        let plan = unchecked_origins();

        let shown = items(&plan, STYLED);

        assert!(
            shown.contains("1.2 MB  \u{1b}[2mno PR check on gitlab.com\u{1b}[0m\n"),
            "{shown:?}"
        );
    }

    #[test]
    fn the_scan_folder_hint_names_the_config_file_balai_read() {
        let missing = || {
            vec![SkippedCheck::ScanFolderNotFound(PathBuf::from(
                "/Volumes/code",
            ))]
        };

        assert_eq!(
            skipped_checks(
                missing(),
                "/Volumes/dotfiles/balai/config.toml",
                Decision::PLAIN
            ),
            "  folder not found: /Volumes/code\n    \
hint: fix scan_folders in /Volumes/dotfiles/balai/config.toml\n"
        );
        assert!(
            skipped_checks(missing(), CONFIG, Decision::PLAIN)
                .ends_with("    hint: fix scan_folders in ~/.config/balai/config.toml\n")
        );
    }

    #[test]
    fn a_missing_git_has_a_hint() {
        assert_eq!(
            skipped_checks(vec![SkippedCheck::GitNotFound], CONFIG, Decision::PLAIN),
            "  worktrees: can't find git\n    hint: add /usr/bin to PATH, then run balai again\n"
        );
    }

    #[test]
    fn the_hint_label_is_faint_and_its_text_the_default_colour() {
        let shown = skipped_checks(
            vec![pull_requests(
                PullRequestSkip::Gh(Unavailable::LoginUnconfirmed),
                2,
            )],
            CONFIG,
            STYLED,
        );

        assert!(
            shown.ends_with("    \x1b[2mhint:\x1b[0m run gh auth login, then run balai again\n"),
            "{shown:?}"
        );
        assert_eq!(sgr_codes(&shown), ["2", "0"]);
        let failed = listing(&failed_fetch(), STYLED);
        assert!(
            failed.contains("\n    \x1b[2mhint:\x1b[0m check the URL of origin and your network, then run balai again\n"),
            "{failed:?}"
        );
    }

    #[test]
    fn each_unanswered_host_has_a_hint_and_the_fetch_hint_names_the_first_repository() {
        let infra = PathBuf::from("/Users/dev/team projects/infra");
        let unanswered = |call, repositories: &[&Path]| Unanswered {
            call,
            host: "github.com".to_owned(),
            deadline: Duration::from_secs(30),
            repositories: repositories.iter().map(|repo| repo.to_path_buf()).collect(),
        };
        let plan = Plan {
            unanswered: vec![
                unanswered(
                    Call::Fetch,
                    &[&infra, Path::new("/Users/dev/projects/webapp")],
                ),
                unanswered(Call::PullRequestLookup, &[&infra]),
            ],
            default_branches: BTreeMap::from([(
                infra.clone(),
                "refs/remotes/origin/trunk".to_owned(),
            )]),
            ..Plan::default()
        };

        assert_eq!(
            listing(&plan, Decision::PLAIN)
                .split_once("Failed\n")
                .map(|(_, failed)| failed),
            Some(
                "  x github.com: git fetch got no answer within 30 s\n    \
2 repositories not fetched: infra and webapp\n    \
hint: check your network, or run git -C ~/'team projects/infra' fetch origin trunk\n  \
x pull request lookup: gh got no answer from github.com within 30 s\n    \
1 repository not looked up: infra\n    \
hint: run gh pr list in one of them, then run balai again\n"
            )
        );
    }

    #[test]
    fn only_a_failed_fetch_has_a_hint_under_failed() {
        let failure = |step| Failure {
            step,
            error: anyhow::anyhow!("broken"),
        };
        let repo = || PathBuf::from("/Users/dev/projects/app");

        let shown = failed(
            &[
                failure(Step::Repository(repo())),
                failure(Step::Fetch(repo())),
            ],
            &[],
            Decision::PLAIN,
        );

        assert_eq!(
            shown,
            "Failed\n  x app: broken\n  x app: broken\n    \
hint: check the URL of origin and your network, then run balai again\n"
        );
    }

    #[test]
    fn renders_screen_25_with_a_wrapped_reason_and_git_s_lines_under_the_failed_fetch() {
        let plan = failed_fetch();

        assert_screen(
            "plan-25-failed-fetch.ascii.txt",
            &plan,
            &(plain(&plan) + &footer(&plan)),
        );
        assert_snapshot(
            "plan-25-failed-fetch.txt",
            &(listing(&plan, UNICODE_PLAIN) + &footer(&plan)),
        );
    }

    fn worktree_failure(error: anyhow::Error) -> Failure {
        Failure {
            step: Step::Worktree(identity(
                "infra",
                Some("chore/bump-terraform-1.9"),
                "/Users/dev/worktrees/infra/t3-77ab02c4-9e1d3f6a2b8c4e01",
            )),
            error,
        }
    }

    #[test]
    fn control_characters_in_a_failure_s_message_and_in_git_s_lines_are_escaped() {
        let error = anyhow::Error::new(git::Failed {
            stderr: "fatal: '/Users/dev/remotes/a\x1b[2J.git' does not exist\n\x1b[2Jsecond"
                .to_owned(),
        })
        .context("can't remove /Users/dev/b\x1b[2J");

        let shown = failed(&[worktree_failure(error)], &[], Decision::PLAIN);

        assert_eq!(
            shown,
            "Failed\n  x infra chore/bump-terraform-1.9: can't remove /Users/dev/b\\u{1b}[2J\n    \
~/worktrees/infra/t3-77ab02c4-9e1d3f6a2b8c4e01\n    \
fatal: '/Users/dev/remotes/a\\u{1b}[2J.git' does not exist\n    \\u{1b}[2Jsecond\n"
        );
    }

    #[test]
    fn control_characters_in_a_skipped_worktree_s_reason_are_escaped() {
        let plan = Plan {
            skipped: vec![Skipped {
                identity: identity("balai", Some("feature"), "/Users/dev/worktrees/feature"),
                reason: "locked (\x1b[2J)".to_owned(),
            }],
            ..Plan::default()
        };

        let shown = verbose(&plan);

        assert!(shown.contains("feature  locked (\\u{1b}[2J)\n"), "{shown}");
        assert!(!shown.contains('\x1b'), "{shown:?}");
    }

    #[test]
    fn control_characters_in_an_unanswered_host_and_its_repositories_are_escaped() {
        let plan = Plan {
            unanswered: vec![Unanswered {
                call: Call::PullRequestLookup,
                host: "git\x1b[2J.example.com".to_owned(),
                deadline: Duration::from_secs(30),
                repositories: vec![PathBuf::from("/Users/dev/projects/in\x1b[2Jfra")],
            }],
            ..Plan::default()
        };

        let shown = listing(&plan, Decision::PLAIN);

        assert!(
            shown.contains(
                "x pull request lookup: gh got no answer from git\\u{1b}[2J.example.com within 30 s\n    \
1 repository not looked up: in\\u{1b}[2Jfra\n"
            ),
            "{shown}"
        );
        assert!(!shown.contains('\x1b'), "{shown:?}");
    }

    #[test]
    fn a_failed_worktree_names_its_repository_and_branch_then_its_folder_then_git_s_lines() {
        let error = anyhow::Error::new(git::Failed {
            stderr: "fatal: first line\n\nsecond line".to_owned(),
        })
        .context("can't remove it");
        let repositories = [Path::new("/Users/dev/projects/infra")];

        let shown = failed(&[worktree_failure(error)], &repositories, UNICODE_PLAIN);

        assert_eq!(
            shown,
            "Failed\n  ✗ infra chore/bump-terraform-1.9: can't remove it\n    \
~/worktrees/infra/t3-77ab02c4-9e1d3f6a2b8c4e01\n    fatal: first line\n    second line\n"
        );
    }

    #[test]
    fn a_failed_detached_worktree_and_a_git_error_without_context() {
        let mut failure = worktree_failure(
            git::Failed {
                stderr: "fatal: refused".to_owned(),
            }
            .into(),
        );
        if let Step::Worktree(identity) = &mut failure.step {
            identity.reference = None;
        }

        let shown = failed(&[failure], &[], Decision::PLAIN);

        assert_eq!(
            shown,
            "Failed\n  x infra (detached HEAD): git failed\n    \
~/worktrees/infra/t3-77ab02c4-9e1d3f6a2b8c4e01\n    fatal: refused\n"
        );
    }

    #[test]
    fn a_multi_line_message_keeps_its_later_lines_indented_under_the_entry() {
        let failure = Failure {
            step: Step::Repository(PathBuf::from("/Users/dev/projects/app")),
            error: anyhow::anyhow!("first\nsecond  \n\nthird").context("can't list worktrees"),
        };

        let shown = failed(&[failure], &[], Decision::PLAIN);

        assert_eq!(
            shown,
            "Failed\n  x app: can't list worktrees: first\n    second\n    third\n"
        );
    }

    #[test]
    fn a_failed_scan_folder_is_named_by_its_folder() {
        let failure = |path: &str| Failure {
            step: Step::ScanFolder(PathBuf::from(path)),
            error: anyhow::anyhow!("Permission denied (os error 13)"),
        };

        let shown = failed(
            &[failure("/Users/dev/projects"), failure("/Volumes/work")],
            &[],
            Decision::PLAIN,
        );

        assert_eq!(
            shown,
            "Failed\n  x ~/projects: Permission denied (os error 13)\n  \
x /Volumes/work: Permission denied (os error 13)\n"
        );
    }

    #[test]
    fn a_real_multi_line_git_error_sits_indented_under_its_entry() {
        let fixture = Fixture::new();
        let missing = fixture.home.join("missing");
        let error = git::output(git::at(&fixture.repo).arg("fetch").arg(&missing))
            .context("can't fetch main from origin")
            .unwrap_err();
        let failure = Failure {
            step: Step::Repository(fixture.repo.clone()),
            error,
        };

        let shown = failed(&[failure], &[], Decision::PLAIN);

        let lines: Vec<&str> = shown.lines().collect();
        assert_eq!(
            lines[..2],
            ["Failed", "  x app: can't fetch main from origin"]
        );
        assert!(lines.len() > 3, "{shown}");
        assert!(lines[2].starts_with("    fatal: "), "{shown}");
        for line in &lines[2..] {
            assert!(
                line.starts_with("    ") && line.trim() == line.trim_start(),
                "{shown}"
            );
            assert!(!line.trim().is_empty(), "{shown}");
        }
    }

    #[test]
    fn a_repository_that_only_failed_still_tells_apart_two_with_one_folder_name() {
        let mut plan = Plan {
            to_remove: vec![merged("app", "one", "/Users/dev/worktrees/one", 840)],
            ..Plan::default()
        };
        plan.failures.push(Failure {
            step: Step::Repository(PathBuf::from("/Users/dev/work/app")),
            error: anyhow::anyhow!("broken"),
        });

        let shown = verbose(&plan);

        assert!(shown.contains("\n  ~/projects/app  one"), "{shown}");
        assert!(shown.contains("\n  x ~/work/app: broken\n"), "{shown}");
    }

    #[test]
    fn renders_screen_32_the_same_lines_when_piped() {
        let plan = rich();

        assert_screen("plan-32-piped.txt", &plan, &plain(&plan));
    }

    #[test]
    fn the_title_is_bold_magenta_headings_bold_and_the_failed_heading_bold_red() {
        let mut plan = rich();
        plan.failures = failed_fetch().failures;
        let styled = show(&plan, STYLED, true, Detail::Verbose);

        for span in [
            "\x1b[1m\x1b[35mClean\x1b[0m  \x1b[2mdry run, nothing will be removed\x1b[0m\n",
            "\x1b[32m✓\x1b[0m \x1b[1mWould remove 4 merged worktrees\x1b[0m",
            "\x1b[33m?\x1b[0m \x1b[1mDecide on 5 worktrees\x1b[0m",
            "\x1b[33m✎ uncommitted\x1b[0m  \x1b[36mbalai \x1b[0m",
            "\x1b[34m↗ PR open    \x1b[0m",
        ] {
            assert!(styled.contains(span), "{span:?} not in {styled:?}");
        }
        assert!(
            styled.contains("\n\x1b[1m\x1b[31mFailed\x1b[0m\n  \x1b[31m✗\x1b[0m infra: "),
            "{styled:?}"
        );
    }

    #[test]
    fn a_size_under_1_mb_is_faint_and_one_of_100_mb_or_more_bold() {
        let plan = Plan {
            reviews: vec![
                review("app", Some("small"), "/w/small", 999_000, &[], None),
                review("app", Some("medium"), "/w/medium", 1_000_000, &[], None),
                review("app", Some("large"), "/w/large", 100_000_000, &[], None),
            ],
            ..Plan::default()
        };

        let styled = items(&plan, STYLED);

        for span in [
            "  \x1b[2m999.0 kB\x1b[0m\n",
            "medium    1.0 MB\n",
            "  \x1b[1m100.0 MB\x1b[0m\n",
        ] {
            assert!(styled.contains(span), "{span:?} not in {styled:?}");
        }
    }

    #[test]
    fn a_branch_over_40_characters_pushes_its_row_and_the_columns_stay() {
        let long = "feature/a-branch-name-that-is-longer-than-forty";
        let plan = Plan {
            to_remove: vec![
                merged("app", long, "/Users/dev/worktrees/app/long", 2_200_000),
                merged("app", "short", "/Users/dev/worktrees/app/short", 401_400),
            ],
            ..Plan::default()
        };

        let shown = verbose(&plan);

        assert!(
            shown.contains(&format!("\n  app  {long}    2.2 MB\n")),
            "{shown}"
        );
        assert!(
            shown.contains(&format!("\n  app  {:<40}  401.4 kB\n", "short")),
            "{shown}"
        );
    }

    #[test]
    fn a_review_detail_names_the_merged_pull_request_a_worktree_is_merged_by() {
        let dirty = review(
            "app",
            Some("b"),
            "/w",
            1,
            &[ReviewReason::Changes],
            Some((State::Merged, 7)),
        );

        assert_eq!(dirty.detail(), "merged · PR #7 merged");
    }

    #[test]
    fn a_detail_that_does_not_fit_the_width_goes_under_the_row() {
        let plan = Plan {
            reviews: vec![Review {
                unchecked_origin: Some(UncheckedOrigin {
                    host: Some("git.internal.example.com".to_owned()),
                }),
                ..review(
                    "payments",
                    Some("feat/refunds"),
                    "/Users/dev/worktrees/payments/refunds",
                    1_000,
                    &[ReviewReason::NotMerged],
                    None,
                )
            }],
            ..Plan::default()
        };
        let listing = Listing {
            plan: &plan,
            home: Path::new(HOME),
            scan_folders: &[],
            config: Path::new(CONFIG),
            idle_days: 3,
            width: 48,
            dry_run: true,
            detail: Detail::Items,
            plan_view: false,
        };

        let shown = Styled::new(&listing, Decision::PLAIN).to_string();

        assert!(
            shown.contains(
                "\n  o not merged  payments  feat/refunds  1.0 kB\n\
                 \x20               no PR check on\n\
                 \x20               git.internal.example.com\n"
            ),
            "{shown}"
        );
    }

    #[test]
    fn rows_too_wide_for_48_columns_put_their_size_and_detail_under_them() {
        let plan = unchecked_origins();
        let listing = Listing {
            plan: &plan,
            home: Path::new(HOME),
            scan_folders: &[],
            config: Path::new(CONFIG),
            idle_days: 3,
            width: 48,
            dry_run: true,
            detail: Detail::Items,
            plan_view: false,
        };

        let shown = Styled::new(&listing, Decision::PLAIN).to_string();

        for line in shown.lines() {
            assert!(
                line.chars().count() <= 48,
                "{line:?} passes 48 columns:\n{shown}"
            );
        }
        assert!(
            shown.contains(
                "\n  o not merged  alpha   feat/search\n\
                 \x20               1.2 MB\n\
                 \x20               no PR check on gitlab.com\n"
            ),
            "{shown}"
        );
    }

    #[test]
    fn a_review_row_tags_its_riskiest_reason_and_lists_the_rest() {
        let plan = failed_fetch();

        let shown = items(&plan, Decision::PLAIN);

        let row = shown.lines().find(|line| line.contains("spike")).unwrap();
        assert!(row.starts_with("  x fetch failed  infra"), "{shown}");
        assert!(row.ends_with("475.1 kB  PR #74 closed"), "{shown}");
    }

    #[test]
    fn a_remove_row_on_the_default_branch_keeps_it_and_the_heading_leaves_it_out() {
        let mut plan = Plan {
            to_remove: vec![
                merged("app", "trunk", "/Users/dev/worktrees/app/trunk", 2_200_000),
                merged(
                    "app",
                    "feature",
                    "/Users/dev/worktrees/app/feature",
                    401_400,
                ),
            ],
            ..Plan::default()
        };
        plan.default_branches.insert(
            PathBuf::from("/Users/dev/projects/app"),
            "refs/remotes/origin/trunk".to_owned(),
        );

        let shown = verbose(&plan);

        assert!(
            shown.contains(
                "\n+ Would remove 2 merged worktrees  2.6 MB · and 1 of their branches\n"
            ),
            "{shown}"
        );
        assert!(
            shown.contains("\n  app  trunk      2.2 MB  keeps the branch (default branch)\n"),
            "{shown}"
        );
        assert!(shown.contains("\n  app  feature  401.4 kB\n"), "{shown}");
    }

    #[test]
    fn a_remove_row_whose_branch_a_review_has_checked_out_keeps_it() {
        let plan = Plan {
            to_remove: vec![merged("app", "shared", "/Users/dev/worktrees/app/one", 840)],
            reviews: vec![review(
                "app",
                Some("shared"),
                "/Users/dev/worktrees/app/two",
                840,
                &[ReviewReason::Changes],
                None,
            )],
            ..Plan::default()
        };

        let shown = verbose(&plan);

        assert!(
            shown.contains("\n+ Would remove 1 merged worktree  840 B\n"),
            "{shown}"
        );
        assert!(
            shown.contains("\n  app  shared  840 B  keeps the branch (checked out elsewhere)\n"),
            "{shown}"
        );
    }

    #[test]
    fn two_remove_rows_on_one_branch_delete_it_once() {
        let plan = Plan {
            to_remove: vec![
                merged("app", "shared", "/Users/dev/worktrees/app/one", 840),
                merged("app", "shared", "/Users/dev/worktrees/app/two", 840),
            ],
            ..Plan::default()
        };

        assert_eq!(
            plan.remove_heading().unwrap(),
            "Remove 2 merged worktrees (1.7 kB) and delete 1 of their branches"
        );
    }

    fn stale(repo: &str, name: &str) -> StaleRecord {
        StaleRecord {
            repo: PathBuf::from(format!("/Users/dev/projects/{repo}")),
            path: PathBuf::from(format!("/Users/dev/worktrees/{repo}/{name}")),
        }
    }

    #[test]
    fn stale_records_join_the_heading_by_repository_count_and_list_under_remove() {
        let mut plan = Plan {
            to_remove: merged_rows(),
            records_to_prune: vec![
                stale("balai", "t3-0a1b2c3d-gone"),
                stale("infra", "t3-4d5e6f70-gone"),
                stale("balai", "t3-99999999-gone"),
            ],
            ..Plan::default()
        };

        let shown = verbose(&plan);

        assert!(
            shown.contains(
                "\n+ Would remove 4 merged worktrees\n  \
44.9 MB · and their 4 branches · tidies git's records in 2 repositories\n"
            ),
            "{shown}"
        );
        let compact = plain(&plan);
        assert!(
            compact.ends_with(
                "\n+ Would remove 4 merged worktrees\n  \
44.9 MB · and their 4 branches · tidies git's records in 2 repositories\n"
            ),
            "{compact}"
        );
        assert!(
            shown.ends_with(
                "  Records of deleted worktrees\n    balai\n      ~/worktrees/balai/t3-0a1b2c3d-gone\n      \
~/worktrees/balai/t3-99999999-gone\n    infra\n      ~/worktrees/infra/t3-4d5e6f70-gone\n"
            ),
            "{shown}"
        );

        plan.to_remove.truncate(1);
        plan.to_remove[0].identity.reference = None;
        assert_eq!(
            plan.remove_heading().unwrap(),
            "Remove 1 merged worktree (2.2 MB) and clean up git's records of deleted worktrees in 2 \
             repositories"
        );

        plan.to_remove.clear();
        plan.records_to_prune.truncate(1);
        assert_eq!(
            plan.remove_heading().unwrap(),
            "Clean up git's records of deleted worktrees in 1 repository"
        );
        assert!(
            plain(&plan).ends_with(
                "\n+ Would clean up git's records of deleted worktrees in 1 repository\n"
            )
        );
        assert!(
            verbose(&plan).contains("\n+ Would clean up git's records of deleted worktrees in 1 repository\n  Records of deleted worktrees\n")
        );
    }

    #[test]
    fn names_a_review_by_whether_it_is_merged_its_changes_and_its_pull_request_number() {
        let worded = |reasons: &[ReviewReason], pull_request| {
            review("app", Some("b"), "/w", 1, reasons, pull_request).reason()
        };

        assert_eq!(
            worded(&[ReviewReason::Changes], None),
            "merged, uncommitted changes"
        );
        assert_eq!(
            worded(&[ReviewReason::Changes], Some((State::Merged, 9))),
            "merged, uncommitted changes"
        );
        assert_eq!(
            worded(&[ReviewReason::NotMerged, ReviewReason::Changes], None),
            "not merged, uncommitted changes"
        );
        assert_eq!(
            worded(
                &[ReviewReason::PullRequestOpen, ReviewReason::Changes],
                Some((State::Open, 64))
            ),
            "pull request #64 open, uncommitted changes"
        );
        assert_eq!(
            worded(
                &[ReviewReason::PullRequestClosed],
                Some((State::Closed, 74))
            ),
            "pull request #74 closed without merging"
        );
        assert_eq!(
            worded(&[ReviewReason::PullRequestOpen], None),
            "pull request open"
        );
        assert_eq!(
            worded(&[ReviewReason::PullRequestClosed], None),
            "pull request closed without merging"
        );
    }

    #[test]
    fn a_review_whose_default_branch_was_not_found_says_so_in_its_detail_under_the_review_tag() {
        let shown = |reasons: &[ReviewReason], pull_request| {
            let review = review("app", Some("b"), "/w", 1, reasons, pull_request);
            (review.tag().label, review.detail(), review.reason())
        };
        let told = |tag: &str, detail: &str, reason: &str| {
            (tag.to_owned(), detail.to_owned(), reason.to_owned())
        };

        assert_eq!(
            shown(&[ReviewReason::DefaultBranchNotFound], None),
            told(
                "review",
                "default branch not found",
                "default branch not found"
            )
        );
        assert_eq!(
            shown(
                &[
                    ReviewReason::DefaultBranchNotFound,
                    ReviewReason::PullRequestOpen
                ],
                Some((State::Open, 64))
            ),
            told(
                "PR open",
                "#64 · default branch not found",
                "default branch not found, pull request #64 open"
            )
        );
        assert_eq!(
            shown(
                &[ReviewReason::DefaultBranchNotFound, ReviewReason::Changes],
                None
            ),
            told(
                "uncommitted",
                "default branch not found",
                "default branch not found, uncommitted changes"
            )
        );
    }

    #[test]
    fn the_footer_names_each_part_that_applies() {
        let mut plan = rich();
        plan.records_to_prune = vec![stale("balai", "gone")];

        assert_eq!(
            footer(&plan),
            format!(
                "\nDry run complete, nothing removed. Run balai clean to remove 4 worktrees, clean\n\
up git's records of deleted worktrees in 1 repository and decide on 5.\n{VERBOSE_HINT}"
            )
        );

        plan.records_to_prune.clear();
        plan.reviews.truncate(1);
        assert_eq!(
            footer(&plan),
            format!(
                "\nDry run complete, nothing removed. Run balai clean to remove 4 worktrees and\n\
decide on 1.\n{VERBOSE_HINT}"
            )
        );

        plan.to_remove.truncate(1);
        plan.reviews.clear();
        assert_eq!(
            footer(&plan),
            format!(
                "\nDry run complete, nothing removed. Run balai clean to remove 1 worktree.\n{VERBOSE_HINT}"
            )
        );

        plan.to_remove.clear();
        assert_eq!(footer(&plan), "");
    }

    #[test]
    fn the_empty_state_names_each_scan_folder_and_singular_counts() {
        let plan = Plan {
            seen: Seen {
                repositories: 1,
                worktrees: 1,
                active: 1,
            },
            ..Plan::default()
        };
        let scan_folders = [
            scan_folder("/Users/dev/projects"),
            scan_folder("/Volumes/work"),
        ];
        let listing = Listing {
            plan: &plan,
            home: Path::new(HOME),
            scan_folders: &scan_folders,
            config: Path::new(CONFIG),
            idle_days: 1,
            width: 80,
            dry_run: true,
            detail: Detail::Short,
            plan_view: false,
        };

        assert_eq!(
            Styled::new(&listing, Decision::PLAIN).to_string(),
            "Clean  dry run, nothing will be removed\n\
\n\
Nothing to clean. 1 worktree in 1 repository under ~/projects and /Volumes/work,\n\
all used in the last 1 day.\n"
        );
    }

    fn empty_state(plan: &Plan, scan_folders: &[ScanFolder]) -> String {
        let listing = Listing {
            plan,
            home: Path::new(HOME),
            scan_folders,
            config: Path::new(CONFIG),
            idle_days: 3,
            width: 80,
            dry_run: true,
            detail: Detail::Short,
            plan_view: false,
        };
        Styled::new(&listing, Decision::PLAIN).to_string()
    }

    #[test]
    fn scan_folders_without_repositories_head_the_plan_with_no_repositories_found() {
        let scan_folders = [
            scan_folder("/Users/dev/code"),
            scan_folder("/Users/dev/empty"),
        ];
        let plan = Plan {
            skipped_checks: vec![
                SkippedCheck::ScanFolderNotFound(scan_folders[0].path.clone()),
                SkippedCheck::ScanFolderWithoutRepositories(scan_folders[1].clone()),
            ],
            ..Plan::default()
        };

        let shown = empty_state(&plan, &scan_folders);

        assert_eq!(
            shown.lines().nth(2),
            Some("No repositories found. Run balai setup to choose where to look."),
            "{shown}"
        );
        assert!(shown.contains("\n\nCouldn't check\n"), "{shown}");
    }

    #[test]
    fn zero_repositories_after_a_failure_keep_nothing_to_clean() {
        let scan_folders = [scan_folder("/Users/dev/projects")];
        let broken = Plan {
            failures: vec![Failure {
                step: Step::Repository(PathBuf::from("/Users/dev/projects/broken")),
                error: anyhow::anyhow!("not a git repository"),
            }],
            ..Plan::default()
        };
        let without_git = Plan {
            skipped_checks: vec![SkippedCheck::GitNotFound],
            ..Plan::default()
        };

        for plan in [broken, without_git] {
            let shown = empty_state(&plan, &scan_folders);

            assert!(
                shown.contains(
                    "\n\nNothing to clean. 0 worktrees in 0 repositories under ~/projects,\n"
                ),
                "{shown}"
            );
        }
    }

    #[test]
    fn names_two_repositories_with_one_folder_name_by_their_paths() {
        let mut work = merged("app", "two", "/Users/dev/worktrees/two", 840);
        work.identity.repo = PathBuf::from("/Users/dev/work/app");
        let plan = Plan {
            to_remove: vec![merged("app", "one", "/Users/dev/worktrees/one", 840), work],
            ..Plan::default()
        };

        let shown = verbose(&plan);

        assert!(shown.contains("\n  ~/projects/app  one"), "{shown}");
        assert!(shown.contains("\n  ~/work/app      two"), "{shown}");
    }

    #[test]
    fn the_scope_line_wraps_and_tells_apart_two_selected_repositories_with_one_name() {
        let shared = PathBuf::from("/Users/dev/work/app");
        let plan = Plan {
            to_remove: vec![merged("app", "done", "/Users/dev/worktrees/app/one", 1_000)],
            scope: Some(Scope {
                selected: vec![
                    PathBuf::from("/Users/dev/projects/app"),
                    shared,
                    PathBuf::from("/Users/dev/projects/infrastructure"),
                ],
                found: 38,
            }),
            ..Plan::default()
        };
        let scan_folders = [scan_folder("/Users/dev/projects")];
        let listing = Listing {
            plan: &plan,
            home: Path::new(HOME),
            scan_folders: &scan_folders,
            config: Path::new(CONFIG),
            idle_days: 3,
            width: 48,
            dry_run: true,
            detail: Detail::Short,
            plan_view: false,
        };

        let shown = Styled::new(&listing, Decision::PLAIN).to_string();

        assert!(
            shown.starts_with(
                "Clean  dry run, nothing will be removed\n\
                 Only 3 of 38 repositories: ~/projects/app,\n\
                 ~/work/app, infrastructure\n\
                 \n\
                 + Would remove 1 merged worktree\n  \
                 1.0 kB · and its branch\n"
            ),
            "{shown}"
        );
    }

    #[test]
    fn the_dry_run_footer_keeps_the_command_and_its_repo_flags_on_one_line() {
        let plan = Plan {
            reviews: vec![review(
                "app",
                Some("work"),
                "/Users/dev/worktrees/app/one",
                1,
                &[],
                None,
            )],
            ..Plan::default()
        };
        let repos = [OsString::from("my app"), OsString::from("infra")];
        let footer = |width| {
            let footer = DryRunFooter {
                work: &plan.dry_run_work(true),
                repos: &repos,
                unattended: false,
                verbose: false,
                width,
            };
            Styled::new(&footer, Decision::PLAIN).to_string()
        };

        assert_eq!(
            footer(48),
            format!(
                "\nDry run complete, nothing removed. Run\n\
                 balai clean --repo 'my app' --repo infra to\n\
                 decide on 1 worktree.\n{VERBOSE_HINT}"
            )
        );
        assert_eq!(
            footer(30),
            format!(
                "\nDry run complete, nothing\n\
                 removed. Run\n\
                 balai clean --repo 'my app' --repo infra\n\
                 to decide on 1 worktree.\n{VERBOSE_HINT}"
            )
        );
    }
}
