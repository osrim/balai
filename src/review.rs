use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use anyhow::{Context, Result};
use console::measure_text_width;

use crate::display::{self, count};
use crate::gh::{PullRequest, Unavailable};
use crate::git;
use crate::identity::Identity;
use crate::notice;
use crate::plan::{Plan, Review, ReviewReason};
use crate::progress::{Phase, READING_LOSSES, READING_WORKTREE, Reading};
use crate::prompt::{self, Applying, Choice, Launch, LaunchError, Prompt};
use crate::removal::{self, Summary};
use crate::screen::{Reflow, Render};
use crate::size::Size;
use crate::style;
use crate::term::Decision;
use crate::worktree_removal::{self, Authorization, Losses, Outcome};

const QUESTION: &str = "What should happen to this worktree?";
pub const DELETE_QUESTION: &str = "Delete this worktree?";
const SHOWN_FILES: usize = 5;
const CANT_READ_LOSSES: &str = "can't read what deleting would discard";

/// The answers to the reviews, which `apply` carries out.
#[derive(Default)]
pub struct Answers {
    /// The folders of the reviews answered Keep.
    kept: Vec<PathBuf>,
    deletions: Vec<Deletion>,
}

impl Answers {
    pub fn deletes(&self) -> bool {
        !self.deletions.is_empty()
    }
}

/// A review answered Delete, with what deleting discarded when the person chose it.
struct Deletion {
    review: usize,
    losses: Losses,
    repository: String,
    branch: String,
}

/// How one review was answered.
enum Answer {
    Keep,
    /// Keeps this review and every one after it.
    KeepRest,
    /// With what deleting discards, and the later reviews of the repository deleted with it.
    Delete(Losses, Vec<Covered>),
    /// Reading what deleting discards failed, so the review stays, listed under Failed.
    Failed(anyhow::Error),
}

/// A later review answered Delete with an earlier one, which its turn skips.
struct Covered {
    review: usize,
    /// What deleting discards; reading it failed for a review that stays, listed under Failed.
    losses: Result<Losses>,
}

/// Asks about each review in plan order, removing nothing; opens what the person asks to see.
/// A yes to `remove_merged` counts commits as if the merged branches were already deleted.
/// Without `confirm_delete`, Delete asks again only for a loss the card didn't show.
pub fn ask_each(
    plan: &Plan,
    remove_merged: bool,
    confirm_delete: bool,
    home: &Path,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
    summary: &mut Summary,
) -> Result<Answers> {
    let repositories = plan.repositories();
    let total = plan.reviews.len();
    let mut answers = Answers::default();
    let mut covered: Vec<usize> = Vec::new();
    let mut as_planned: Vec<Option<bool>> = vec![None; total];
    for (index, review) in plan.reviews.iter().enumerate() {
        if covered.contains(&index) {
            continue;
        }
        summary.question_asked();
        let departing = if remove_merged {
            plan.merged_branches_in(&review.candidate.identity.repo)
        } else {
            Vec::new()
        };
        let heading = Heading {
            number: index + 1,
            total,
            repository: display::repository(&review.candidate.identity.repo, &repositories, home),
            branch: branch(review),
        };
        let reading = Reading {
            activity: READING_WORKTREE,
            count: Some((index + 1, total)),
            current: display::folder(&review.candidate.identity.path, home),
        };
        let width = prompt.width();
        let read = prompt::read(prompt, &reading, || {
            let card = card(review, heading, &departing, confirm_delete, home, width)?;
            let rest = match card.changed {
                true => Vec::new(),
                false => rest_of_repository(plan, index, &covered, &mut as_planned),
            };
            anyhow::Ok((card, rest))
        })?;
        let (card, rest) = match read {
            Ok(read) => read,
            Err(error) => {
                summary.review_unreadable(review, error);
                continue;
            }
        };
        prompt.review(&card.heading.to_string(), &card);
        let unanswered = total - index - 1 - covered.iter().filter(|&&at| at > index).count();
        let choices = choices(review, &card, unanswered, rest.len(), plan.gh_answer);
        let asking = Asking {
            review,
            departing: &departing,
            confirm_delete,
            rest: &rest,
        };
        match ask(&asking, &card, &choices, home, prompt, launch)? {
            Answer::Keep => answers.kept.push(review.candidate.identity.path.clone()),
            Answer::KeepRest => {
                answers.kept.push(review.candidate.identity.path.clone());
                break;
            }
            Answer::Delete(losses, others) => {
                for other in others {
                    covered.push(other.review);
                    let review = &plan.reviews[other.review];
                    match other.losses {
                        Ok(losses) => answers.deletions.push(Deletion {
                            review: other.review,
                            losses,
                            repository: card.heading.repository.clone(),
                            branch: branch(review),
                        }),
                        Err(error) => summary.review_unreadable(review, error),
                    }
                }
                answers.deletions.push(Deletion {
                    review: index,
                    losses,
                    repository: card.heading.repository,
                    branch: card.heading.branch,
                });
            }
            Answer::Failed(error) => summary.review_unreadable(review, error),
        }
    }
    answers.deletions.sort_by_key(|deletion| deletion.review);
    Ok(answers)
}

/// The later reviews of the repository of the review at `index` that are still to be asked,
/// whose checkout was as planned when first checked, which `as_planned` keeps by plan index.
fn rest_of_repository<'a>(
    plan: &'a Plan,
    index: usize,
    covered: &[usize],
    as_planned: &mut [Option<bool>],
) -> Vec<(usize, &'a Review)> {
    let repo = &plan.reviews[index].candidate.identity.repo;
    plan.reviews
        .iter()
        .enumerate()
        .skip(index + 1)
        .filter(|(later, review)| {
            let identity = &review.candidate.identity;
            !covered.contains(later)
                && identity.repo == *repo
                && *as_planned[*later]
                    .get_or_insert_with(|| matches!(identity.change_at(&identity.path), Ok(None)))
        })
        .collect()
}

fn branch(review: &Review) -> String {
    display::branch(review.candidate.identity.lossy_branch().as_deref()).to_owned()
}

/// Deletes the reviews answered Delete, each only if it still holds what the person confirmed.
pub fn apply(
    plan: &Plan,
    home: &Path,
    answers: Answers,
    applying: &mut dyn Applying,
    summary: &mut Summary,
) {
    summary.reviews_kept(answers.kept);
    if answers.deletions.is_empty() {
        return;
    }
    let leaves_rows = applying.leaves_rows();
    applying.start_progress(Phase::Removal {
        items: answers
            .deletions
            .iter()
            .map(|deletion| format!("{} {}", deletion.repository, deletion.branch))
            .collect(),
    });
    for (index, deletion) in answers.deletions.into_iter().enumerate() {
        let review = &plan.reviews[deletion.review];
        let candidate = &review.candidate;
        applying.progress().started(index);
        let reviewed = Authorization::Reviewed {
            confirmed: &deletion.losses,
        };
        let outcome = worktree_removal::remove(&candidate.identity, reviewed, home);
        let result = match &outcome {
            Outcome::Kept(error) => Err(removal::reason(error)),
            Outcome::Removed { .. } | Outcome::RemovedWithBranchError(_) => Ok(candidate.size),
        };
        applying.progress().finished(index);
        summary.review_deletion_ended(review, outcome);
        if !leaves_rows {
            applying.report(&DeleteEnded {
                repository: &deletion.repository,
                branch: &deletion.branch,
                result,
            });
        }
    }
}

/// A review being asked about, with the branches the approved merged removals delete.
struct Asking<'a> {
    review: &'a Review,
    departing: &'a [&'a [u8]],
    confirm_delete: bool,
    /// The later reviews of its repository that Delete the rest deletes with it, by plan index.
    rest: &'a [(usize, &'a Review)],
}

/// Asks about one review until it is answered.
fn ask(
    asking: &Asking,
    card: &Card,
    choices: &[Choice],
    home: &Path,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
) -> Result<Answer> {
    let review = asking.review;
    loop {
        let answer = match prompt.choose(QUESTION, choices)? {
            Choice::Keep => return Ok(Answer::Keep),
            Choice::KeepWithNext(_) => return Ok(Answer::KeepRest),
            Choice::Delete => delete(asking, card, &[], home, prompt)?,
            Choice::DeleteRest { .. } => delete(asking, card, asking.rest, home, prompt)?,
            choice => {
                if let Some(command) = opener(review, &choice) {
                    let target = target(review, &choice, home);
                    match launch.launch(command) {
                        Ok(()) => prompt.note(&format!("  Opened {target}\n")),
                        Err(error) => prompt.note(&OpenFailed {
                            target: &target,
                            error: &error,
                        }),
                    }
                }
                None
            }
        };
        if let Some(answer) = answer {
            return Ok(answer);
        }
    }
}

/// Offers the branch page only when gh confirmed a login, as `gh browse` needs one, and Delete
/// the rest only beside Delete, when `rest` later reviews of the repository are unanswered.
fn choices(
    review: &Review,
    card: &Card,
    after: usize,
    rest: usize,
    gh_answer: Option<Result<(), Unavailable>>,
) -> Vec<Choice> {
    [
        Choice::Keep,
        Choice::KeepWithNext(after),
        Choice::OpenPullRequest,
        Choice::OpenBranch,
        Choice::OpenFolder,
        Choice::Delete,
        Choice::DeleteRest {
            others: rest,
            repository: card.heading.repository.clone(),
        },
    ]
    .into_iter()
    .filter(|choice| match choice {
        Choice::Keep => true,
        Choice::KeepWithNext(after) => *after > 0,
        Choice::Delete => !card.changed,
        Choice::DeleteRest { others, .. } => !card.changed && *others > 0,
        Choice::OpenBranch => gh_answer == Some(Ok(())) && opener(review, choice).is_some(),
        _ => opener(review, choice).is_some(),
    })
    .collect()
}

fn opener(review: &Review, choice: &Choice) -> Option<Command> {
    match choice {
        Choice::OpenPullRequest => review
            .pull_request
            .as_ref()
            .map(|pull_request| open(pull_request.url.as_ref())),
        Choice::OpenBranch => {
            let (None, Some(repository), Some(Ok(branch))) = (
                &review.pull_request,
                &review.github_repository,
                review.candidate.identity.branch_utf8(),
            ) else {
                return None;
            };
            let mut command = Command::new("gh");
            command.args(["browse", "--repo", repository, "--branch", branch]);
            Some(command)
        }
        Choice::OpenFolder => Some(open(review.candidate.identity.path.as_ref())),
        Choice::Delete | Choice::DeleteRest { .. } | Choice::Keep | Choice::KeepWithNext(_) => None,
    }
}

/// What an open showed: gh computes the branch page's address, so it is named, not quoted.
fn target(review: &Review, choice: &Choice, home: &Path) -> String {
    let identity = &review.candidate.identity;
    match (choice, &review.pull_request) {
        (Choice::OpenPullRequest, Some(pull_request)) => pull_request.url.clone(),
        (Choice::OpenBranch, _) => {
            format!(
                "{} on GitHub",
                display::branch(identity.lossy_branch().as_deref())
            )
        }
        _ => display::folder(&identity.path, home),
    }
}

fn open(target: &OsStr) -> Command {
    let mut command = Command::new("open");
    command.arg(target);
    command
}

/// Shows what deleting this review and the `rest` of its repository discards, and asks to
/// confirm, unless the person turned that off, the card showed it all and there is no `rest`;
/// `None` when the answer is no, which goes back to the choices.
fn delete(
    asking: &Asking,
    card: &Card,
    rest: &[(usize, &Review)],
    home: &Path,
    prompt: &mut dyn Prompt,
) -> Result<Option<Answer>> {
    let identity = &asking.review.candidate.identity;
    let reading = Reading {
        activity: READING_LOSSES,
        count: None,
        current: card.folder.clone(),
    };
    let (read, others) = prompt::read(prompt, &reading, || {
        let read = |identity| {
            Losses::read(identity, asking.departing)
                .map_err(|error| error.context(format!("{CANT_READ_LOSSES}, so it was kept")))
        };
        let others: Vec<(&Review, Covered)> = rest
            .iter()
            .filter(|(_, other)| {
                let identity = &other.candidate.identity;
                !matches!(identity.change_at(&identity.path), Ok(Some(_)))
            })
            .map(|&(review, other)| {
                let losses = read(&other.candidate.identity);
                (other, Covered { review, losses })
            })
            .collect();
        (read(identity), others)
    })?;
    let losses = match read {
        Ok(losses) => losses,
        Err(error) => {
            prompt.note(&DeleteEnded {
                repository: &card.heading.repository,
                branch: &card.heading.branch,
                result: Err(CANT_READ_LOSSES.to_owned()),
            });
            return Ok(Some(Answer::Failed(error)));
        }
    };
    let mut deleting = DefaultHasher::new();
    (&identity.path, &losses).hash(&mut deleting);
    if rest.is_empty() && !asking.confirm_delete && card.shows_every_loss(&losses, asking.review) {
        prompt.delete_unasked(deleting.finish())?;
        return Ok(Some(Answer::Delete(losses, Vec::new())));
    }
    let width = prompt.width();
    let mut deletings = vec![Deleting::of(
        identity,
        card.folder.clone(),
        &losses,
        &card.uncommitted,
        width,
    )];
    for (other, covered) in &others {
        let other = &other.candidate.identity;
        other.path.hash(&mut deleting);
        match &covered.losses {
            Ok(losses) => {
                losses.hash(&mut deleting);
                let folder = display::folder(&other.path, home);
                deletings.push(Deleting::of(other, folder, losses, &[], width));
            }
            Err(_) => prompt.note(&DeleteEnded {
                repository: &card.heading.repository,
                branch: display::branch(other.lossy_branch().as_deref()),
                result: Err(CANT_READ_LOSSES.to_owned()),
            }),
        }
    }
    for deleting in &deletings {
        prompt.note(deleting);
    }
    if !prompt.confirm_delete(deletings.len(), deleting.finish())? {
        return Ok(None);
    }
    let others = others.into_iter().map(|(_, covered)| covered).collect();
    Ok(Some(Answer::Delete(losses, others)))
}

/// The question that asks to delete `worktrees` worktrees.
pub fn delete_question(worktrees: usize) -> String {
    match worktrees {
        1 => DELETE_QUESTION.to_owned(),
        n => format!("Delete these {n} worktrees?"),
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Change {
    state: &'static str,
    path: String,
}

fn changes(status: &[u8]) -> Vec<Change> {
    worktree_removal::entries(status)
        .map(|(x, y, path)| Change {
            state: match if x == b' ' { y } else { x } {
                b'?' => "untracked",
                b'R' => "renamed",
                b'A' | b'C' => "added",
                b'D' => "deleted",
                _ => "modified",
            },
            path: display::escaped(&String::from_utf8_lossy(path)),
        })
        .collect()
}

#[derive(Clone)]
struct Heading {
    number: usize,
    total: usize,
    repository: String,
    branch: String,
}

impl fmt::Display for Heading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Heading {
            number,
            total,
            repository,
            branch,
        } = self;
        write!(f, "Worktree {number} of {total}  {repository} {branch}")
    }
}

#[derive(Clone)]
struct Card {
    heading: Heading,
    folder: String,
    reason: String,
    /// `None` for a branch with no commits.
    last_commit: Option<String>,
    last_change: String,
    ahead: Option<(String, Vec<Commit>)>,
    pull_request: Option<String>,
    /// The `git status` the card read, which `uncommitted` lists.
    status: Vec<u8>,
    /// What deleting discarded when the card was read, without `confirm_delete` and when readable.
    losses: Option<Losses>,
    uncommitted: Vec<Change>,
    only_here: usize,
    detached: bool,
    /// The checkout's HEAD or branch differs from the plan's.
    changed: bool,
    width: usize,
}

impl Card {
    /// Whether `losses` are what the card read, with every uncommitted file in its rows.
    fn shows_every_loss(&self, losses: &Losses, review: &Review) -> bool {
        self.losses.as_ref() == Some(losses)
            && losses.status() == self.status
            && self.uncommitted.len() <= SHOWN_FILES
            && (!self.detached || losses.in_no_branch() == self.only_here)
            && (!losses.submodules() || review.reasons.contains(&ReviewReason::Submodules))
    }

    fn warning(&self) -> Option<String> {
        match (self.only_here, self.detached) {
            (0, _) => None,
            (1, false) => Some("1 commit exists only in this worktree's branch".to_owned()),
            (n, false) => Some(format!("{n} commits exist only in this worktree's branch")),
            (1, true) => Some("1 commit is in no branch, deleting loses it".to_owned()),
            (n, true) => Some(format!("{n} commits are in no branch, deleting loses them")),
        }
    }
}

/// Reads history at the planned tip, or shows only the plan's facts when the checkout changed;
/// counts commits as if the `departing` branches were already deleted.
fn card(
    review: &Review,
    heading: Heading,
    departing: &[&[u8]],
    confirm_delete: bool,
    home: &Path,
    width: usize,
) -> Result<Card> {
    let identity = &review.candidate.identity;
    let worktree = &identity.path;
    let mut card = Card {
        heading,
        folder: display::folder(worktree, home),
        reason: review.reason(),
        last_commit: None,
        last_change: last_change(review.last_change),
        ahead: None,
        pull_request: review.pull_request.as_ref().map(pull_request),
        status: Vec::new(),
        losses: None,
        uncommitted: Vec::new(),
        only_here: 0,
        detached: identity.branch_bytes().is_none(),
        changed: identity.change_at(worktree)?.is_some(),
        width,
    };
    if card.changed {
        return Ok(card);
    }
    card.status = worktree_removal::status(worktree)?;
    card.uncommitted = changes(&card.status);
    if !confirm_delete {
        card.losses = Losses::read(identity, departing).ok();
    }
    if let Some(tip) = &identity.head {
        card.last_commit = Some(last_commit(worktree, tip)?);
        if let Some(default_branch) = &review.default_branch {
            let ahead = commits(worktree, &format!("{default_branch}..{tip}"))?;
            if !ahead.is_empty() || !review.is_merged() {
                card.ahead = Some((short_name(default_branch).to_owned(), ahead));
            }
        }
        let excluded: Vec<&[u8]> = identity
            .branch_bytes()
            .into_iter()
            .chain(departing.iter().copied())
            .collect();
        card.only_here = worktree_removal::only_here(worktree, tip, &excluded)?;
    }
    Ok(card)
}

#[derive(Clone)]
struct Commit {
    hash: String,
    subject: String,
}

fn commits(worktree: &Path, range: &str) -> Result<Vec<Commit>> {
    let output = git::output(git::at(worktree).args([
        "log",
        "--no-show-signature",
        "--format=%h%x00%s",
        range,
        "--",
    ]))?;
    String::from_utf8_lossy(&output)
        .lines()
        .map(|line| {
            let (hash, subject) = line
                .split_once('\0')
                .context("unexpected output from git log")?;
            Ok(Commit {
                hash: hash.to_owned(),
                subject: display::escaped(subject),
            })
        })
        .collect()
}

fn short_name(reference: &str) -> &str {
    reference
        .strip_prefix("refs/heads/")
        .or_else(|| {
            let remote_branch = reference.strip_prefix("refs/remotes/")?;
            Some(remote_branch.split_once('/')?.1)
        })
        .unwrap_or(reference)
}

fn pull_request(pull_request: &PullRequest) -> String {
    let PullRequest { state, url, .. } = pull_request;
    match pull_request.number() {
        Some(number) => format!("#{number} {state}, {url}"),
        None => format!("{state}, {url}"),
    }
}

impl Reflow for Card {
    fn at(&self, width: usize) -> Box<dyn Render + '_> {
        Box::new(Self {
            width,
            ..self.clone()
        })
    }
}

impl Render for Card {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let warn = decision.style(style::WARN);
        writeln!(f, "  {}", self.folder)?;
        let mut details: Vec<(String, String, &[Commit])> =
            vec![("Why it's here".to_owned(), self.reason.clone(), &[])];
        if !self.changed {
            let last_commit = self.last_commit.as_deref().unwrap_or("no commits");
            details.push(("Last commit".to_owned(), last_commit.to_owned(), &[]));
        }
        details.push(("Last change".to_owned(), self.last_change.clone(), &[]));
        if let Some((default_branch, ahead)) = &self.ahead {
            details.push((
                format!("Not in {default_branch}"),
                count(ahead.len(), "commit"),
                ahead,
            ));
        }
        if let Some(pull_request) = &self.pull_request {
            details.push(("Pull request".to_owned(), pull_request.clone(), &[]));
        }
        if !self.uncommitted.is_empty() {
            let files = count(self.uncommitted.len(), "file");
            details.push((
                "Uncommitted".to_owned(),
                format!("{files}, lost if you delete"),
                &[],
            ));
        }
        let label_width = details
            .iter()
            .map(|(label, ..)| measure_text_width(label) + 2)
            .max()
            .unwrap_or_default();
        let rows_column = 2 + label_width + 2;
        for (label, value, commits) in &details {
            let padding = label_width - measure_text_width(label);
            let lead = format!("  {label}{:padding$}", "");
            in_column(f, &lead, 2 + label_width, value, self.width)?;
            for Commit { hash, subject } in *commits {
                let lead = format!("{:rows_column$}{hash}  ", "");
                let column = rows_column + measure_text_width(hash) + 2;
                in_column(f, &lead, column, subject, self.width)?;
            }
        }
        file_rows(f, &" ".repeat(rows_column), self.uncommitted.iter())?;
        let warning = format!("  {warn}!{warn:#} ");
        let warning_column = "  ! ".len();
        if let Some(text) = self.warning() {
            in_column(f, &warning, warning_column, &text, self.width)?;
        }
        if self.changed {
            let text = "This worktree changed since balai looked, so it can't be deleted now";
            in_column(f, &warning, warning_column, text, self.width)?;
        }
        Ok(())
    }
}

/// `text` after `lead`, which ends at `column`, wrapped at spaces and continued in that column;
/// a word too long for the column takes its own lines at the card's indent instead, split to fit.
fn in_column(
    f: &mut fmt::Formatter<'_>,
    lead: &str,
    column: usize,
    text: &str,
    width: usize,
) -> fmt::Result {
    let room = width.saturating_sub(column);
    let mut lines = display::wrap(text, room).into_iter().peekable();
    match lines.next_if(|line| measure_text_width(line) <= room) {
        Some(first) => writeln!(f, "{lead}{first}")?,
        None => writeln!(f, "{}", lead.trim_end())?,
    }
    for line in lines {
        if measure_text_width(&line) > room {
            for piece in display::split_to_width(&line, width.saturating_sub(2)) {
                writeln!(f, "  {piece}")?;
            }
        } else {
            writeln!(f, "{:column$}{line}", "")?;
        }
    }
    Ok(())
}

fn file_rows<'a>(
    f: &mut fmt::Formatter<'_>,
    indent: &str,
    files: impl ExactSizeIterator<Item = &'a Change>,
) -> fmt::Result {
    let more = files.len().saturating_sub(SHOWN_FILES);
    for change in files.take(SHOWN_FILES) {
        writeln!(f, "{indent}{:<9}  {}", change.state, change.path)?;
    }
    if more > 0 {
        writeln!(f, "{indent}and {more} more")?;
    }
    Ok(())
}

#[derive(Clone)]
struct Deleting {
    folder: String,
    uncommitted: usize,
    not_on_card: Vec<Change>,
    in_no_branch: usize,
    submodules: bool,
    branch: Option<String>,
    width: usize,
}

impl Deleting {
    /// What deleting the worktree at `folder` discards, listing the files its card didn't show of
    /// the `listed` ones.
    fn of(
        identity: &Identity,
        folder: String,
        losses: &Losses,
        listed: &[Change],
        width: usize,
    ) -> Self {
        let shown = &listed[..listed.len().min(SHOWN_FILES)];
        let uncommitted = changes(losses.status());
        Self {
            folder,
            uncommitted: uncommitted.len(),
            not_on_card: uncommitted
                .into_iter()
                .filter(|change| !shown.iter().any(|shown| shown.path == change.path))
                .collect(),
            in_no_branch: losses.in_no_branch(),
            submodules: losses.submodules(),
            branch: identity.lossy_branch().map(Cow::into_owned),
            width,
        }
    }
}

impl Reflow for Deleting {
    fn at(&self, width: usize) -> Box<dyn Render + '_> {
        Box::new(Self {
            width,
            ..self.clone()
        })
    }
}

impl Render for Deleting {
    fn render(&self, f: &mut fmt::Formatter<'_>, _: Decision) -> fmt::Result {
        let removes = ["Deletes", &self.folder];
        for line in display::wrap_units(removes, self.width.saturating_sub(2), 0) {
            writeln!(f, "  {line}")?;
        }
        let mut removed = Vec::new();
        match self.in_no_branch {
            0 => {}
            1 => removed.push("its 1 commit that is in no branch".to_owned()),
            n => removed.push(format!("its {n} commits that are in no branch")),
        }
        if self.submodules {
            removed.push("its submodules, with any commits only they hold".to_owned());
        }
        let lost = if self.uncommitted > 0 {
            removed.insert(
                0,
                format!("its {}", count(self.uncommitted, "uncommitted file")),
            );
            Some(format!("and {}, for good", and_list(&removed)))
        } else if removed.is_empty() {
            None
        } else {
            Some(format!("and {}", and_list(&removed)))
        };
        let prose = match (lost, &self.branch) {
            (Some(lost), Some(_)) => Some(format!("{lost}. Keeps the branch.")),
            (Some(lost), None) => Some(format!("{lost}.")),
            (None, Some(branch)) => {
                Some(format!("Keeps the branch {branch}, so its commits stay."))
            }
            (None, None) => None,
        };
        for line in prose
            .iter()
            .flat_map(|prose| display::wrap(prose, self.width.saturating_sub(2)))
        {
            writeln!(f, "  {line}")?;
        }
        if self.not_on_card.is_empty() {
            return Ok(());
        }
        writeln!(f, "  Also lost:")?;
        for change in &self.not_on_card {
            writeln!(f, "    {:<9}  {}", change.state, change.path)?;
        }
        Ok(())
    }
}

fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [item] => item.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

struct DeleteEnded<'a> {
    repository: &'a str,
    branch: &'a str,
    result: Result<Size, String>,
}

impl Reflow for DeleteEnded<'_> {
    fn at(&self, _: usize) -> Box<dyn Render + '_> {
        Box::new(self)
    }
}

impl Render for DeleteEnded<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let Self {
            repository,
            branch,
            result,
        } = self;
        match result {
            Ok(size) => {
                let done = decision.style(style::DONE);
                let mark = decision.glyph(style::DONE_MARK);
                writeln!(
                    f,
                    "  {done}{mark}{done:#} deleted  {repository}  {branch}  {size}"
                )
            }
            Err(reason) => {
                let fail = decision.style(style::FAIL);
                let mark = decision.glyph(style::FAIL_MARK);
                writeln!(
                    f,
                    "  {fail}{mark}{fail:#} failed   {repository}  {branch}  {reason}"
                )
            }
        }
    }
}

struct OpenFailed<'a> {
    target: &'a str,
    error: &'a LaunchError,
}

impl Reflow for OpenFailed<'_> {
    fn at(&self, _: usize) -> Box<dyn Render + '_> {
        Box::new(self)
    }
}

impl Render for OpenFailed<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let fail = decision.style(style::FAIL);
        let mark = decision.glyph(style::FAIL_MARK);
        writeln!(f, "  {fail}{mark}{fail:#} can't open {}", self.target)?;
        let details = match self.error {
            LaunchError::CantRun { program, error } => {
                vec![format!("can't run {program}: {error}")]
            }
            LaunchError::Failed {
                program,
                status,
                stderr,
            } => {
                let written: Vec<String> = display::lines(&String::from_utf8_lossy(stderr))
                    .map(display::escaped)
                    .collect();
                if written.is_empty() {
                    vec![format!("{program} failed ({status})")]
                } else {
                    written
                }
            }
        };
        for line in details {
            writeln!(f, "    {line}")?;
        }
        Ok(())
    }
}

/// `at` on the Mac's clock, as `12 days ago (2026-12-02)`.
fn last_change(at: SystemTime) -> String {
    let at = notice::local(at);
    let days = display::count(
        usize::try_from(notice::local(SystemTime::now()).days_after(at)).unwrap_or(usize::MAX),
        "day",
    );
    format!("{days} ago ({})", at.iso_date())
}

fn last_commit(worktree: &Path, tip: &str) -> Result<String> {
    let output = git::output(git::at(worktree).args([
        "log",
        "--no-show-signature",
        "-1",
        "--format=%cs%x00%s",
        tip,
        "--",
    ]))?;
    let output = String::from_utf8_lossy(output.trim_ascii_end());
    let (date, subject) = output
        .split_once('\0')
        .context("unexpected output from git log")?;
    Ok(format!("{} ({date})", display::escaped(subject)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use crate::gh::State;
    use crate::progress::{Phase, Progress};
    use crate::prompt::{Interrupted, Launch};
    use crate::screen::Styled;
    use crate::target::{Detail, worktrees};
    use crate::test_support::{
        DEADLINE, Fixture, GitHub, Launched, Reply, STYLED, SUBMODULE, Script, UNICODE_PLAIN,
        assert_snapshot, commit, git, init_submodules, report, strip, text,
        worktree_on_non_utf8_branch,
    };

    const PULL_REQUEST_URL: &str = "https://github.com/acme/app/pull/7";

    mod screens {
        use super::*;

        fn heading(number: usize, repository: &str, branch: &str) -> Heading {
            Heading {
                number,
                total: 5,
                repository: repository.to_owned(),
                branch: branch.to_owned(),
            }
        }

        fn change(state: &'static str, path: &str) -> Change {
            Change {
                state,
                path: path.to_owned(),
            }
        }

        fn ahead(hash: &str, subject: &str) -> Commit {
            Commit {
                hash: hash.to_owned(),
                subject: subject.to_owned(),
            }
        }

        fn start_balai_cli() -> Card {
            Card {
                heading: heading(1, "balai", "feat/start-balai-cli"),
                folder: "~/worktrees/balai/t3-1dda59de-7c40b2e19a6f8d35".to_owned(),
                reason: "merged, uncommitted changes".to_owned(),
                last_commit: Some("Wire the clean command (2026-12-06)".to_owned()),
                last_change: "2 days ago (2026-12-12)".to_owned(),
                ahead: None,
                pull_request: None,
                status: Vec::new(),
                losses: None,
                uncommitted: vec![
                    change("modified", "src/main.rs"),
                    change("modified", "src/plan.rs"),
                    change("untracked", "notes/todo.md"),
                ],
                only_here: 0,
                detached: false,
                changed: false,
                width: 80,
            }
        }

        fn size_lower_bound() -> Card {
            Card {
                heading: heading(2, "balai", "fix/size-lower-bound"),
                folder: "~/worktrees/balai/t3-4be7a1c0-3d92f6e8a1b07c54".to_owned(),
                reason: "pull request #67 open".to_owned(),
                last_commit: Some("Bound the size walk (2026-12-08)".to_owned()),
                last_change: "6 days ago (2026-12-08)".to_owned(),
                ahead: Some((
                    "main".to_owned(),
                    vec![
                        ahead("b81f0d4", "Bound the size walk"),
                        ahead("3a7c92e", "Count sizes as a lower bound"),
                    ],
                )),
                pull_request: Some(pull_request(&PullRequest {
                    state: State::Open,
                    head: String::new(),
                    url: "https://github.com/acme/balai/pull/67".to_owned(),
                })),
                status: Vec::new(),
                losses: None,
                uncommitted: Vec::new(),
                only_here: 2,
                detached: false,
                changed: false,
                width: 80,
            }
        }

        fn detached_webapp() -> Card {
            Card {
                heading: heading(4, "webapp", "(detached HEAD)"),
                folder: "~/.codex/worktrees/8c1e/webapp".to_owned(),
                reason: "not in the default branch".to_owned(),
                last_commit: Some("Try the new checkout flow (2026-12-04)".to_owned()),
                last_change: "10 days ago (2026-12-04)".to_owned(),
                ahead: Some((
                    "main".to_owned(),
                    vec![ahead("d4e8a17", "Try the new checkout flow")],
                )),
                pull_request: None,
                status: Vec::new(),
                losses: None,
                uncommitted: Vec::new(),
                only_here: 1,
                detached: true,
                changed: false,
                width: 80,
            }
        }

        fn deleting(card: &Card) -> Deleting {
            Deleting {
                folder: card.folder.clone(),
                uncommitted: card.uncommitted.len(),
                not_on_card: Vec::new(),
                in_no_branch: if card.detached { card.only_here } else { 0 },
                submodules: false,
                branch: (!card.detached).then(|| card.heading.branch.clone()),
                width: 80,
            }
        }

        fn render(parts: &[Box<dyn Render + '_>], decision: Decision) -> String {
            parts
                .iter()
                .map(|part| Styled::new(part.as_ref(), decision).to_string())
                .collect()
        }

        /// The ASCII render equals the golden file, and styles never change a word.
        fn assert_screen(name: &str, parts: &[Box<dyn Render + '_>]) -> String {
            let ascii = render(parts, Decision::PLAIN);
            let unicode = render(parts, UNICODE_PLAIN);
            assert_snapshot(&format!("{name}.ascii.txt"), &ascii);
            assert_eq!(strip(&render(parts, STYLED)), unicode);
            unicode
        }

        #[test]
        fn screen_13_shows_the_card_of_a_review_with_uncommitted_files() {
            let parts = [Box::new(start_balai_cli()) as _];

            let unicode = assert_screen("review-13-card", &parts);

            assert_eq!(unicode, render(&parts, Decision::PLAIN));
        }

        #[test]
        fn screen_14_names_the_folder_and_the_files_lost() {
            let card = start_balai_cli();
            let parts: [Box<dyn Render>; 2] =
                [Box::new(start_balai_cli()), Box::new(deleting(&card))];

            let unicode = assert_screen("review-14-delete-confirm", &parts);

            assert_eq!(unicode, render(&parts, Decision::PLAIN));
        }

        #[test]
        fn screen_16_says_what_it_opened() {
            let parts: [Box<dyn Render>; 2] = [
                Box::new(size_lower_bound()),
                Box::new("  Opened https://github.com/acme/balai/pull/67\n".to_owned()),
            ];

            let unicode = assert_screen("review-16-pr", &parts);

            assert_eq!(unicode, render(&parts, Decision::PLAIN));
        }

        #[test]
        fn screen_17_names_the_lost_commit_and_the_deleted_line() {
            let card = detached_webapp();
            let parts: [Box<dyn Render>; 3] = [
                Box::new(detached_webapp()),
                Box::new(deleting(&card)),
                Box::new(DeleteEnded {
                    repository: "webapp",
                    branch: "(detached HEAD)",
                    result: Ok(Size {
                        bytes: 40_000_000,
                        is_lower_bound: false,
                    }),
                }),
            ];

            let unicode = assert_screen("review-17-delete-clean", &parts);

            assert_snapshot("review-17-delete-clean.txt", &unicode);
        }

        #[test]
        fn the_warning_label_is_yellow_and_the_deleted_mark_green() {
            let card = styled_render(&size_lower_bound());
            let deleted = styled_render(&DeleteEnded {
                repository: "app",
                branch: "feature",
                result: Ok(Size::default()),
            });

            assert!(card.contains("  \x1b[33m!\x1b[0m 2 commits"), "{card:?}");
            assert_eq!(deleted, "  \x1b[32m✓\x1b[0m deleted  app  feature  0 B\n");
        }

        fn styled_render(value: &dyn Render) -> String {
            Styled::new(value, STYLED).to_string()
        }

        #[test]
        fn lists_five_uncommitted_files_then_the_count_of_the_rest() {
            let mut card = start_balai_cli();
            card.uncommitted = (1..=7)
                .map(|n| change("added", &format!("file{n}.txt")))
                .collect();

            let shown = Styled::new(&card, Decision::PLAIN).to_string();

            assert!(
                shown.contains("  Uncommitted    7 files, lost if you delete\n"),
                "{shown}"
            );
            assert!(
                shown.contains("                   added      file5.txt\n"),
                "{shown}"
            );
            assert!(!shown.contains("file6.txt"), "{shown}");
            assert!(
                shown.contains("\n                   and 2 more\n"),
                "{shown}"
            );
        }

        #[test]
        fn the_card_wraps_a_long_value_and_a_warning_at_spaces_in_their_own_column() {
            let mut card = size_lower_bound();
            card.reason = "not in the default branch, uncommitted changes".to_owned();
            card.width = 48;

            let shown = Styled::new(&card, Decision::PLAIN).to_string();

            assert!(
                shown.contains(
                    "\n  Why it's here  not in the default branch,\n                 uncommitted changes\n"
                ),
                "{shown}"
            );
            assert!(
                shown.contains("\n  ! 2 commits exist only in this worktree's\n    branch\n"),
                "{shown}"
            );
            assert!(
                shown.contains("\n  https://github.com/acme/balai/pull/67\n"),
                "{shown}"
            );
            assert!(
                shown.lines().all(|line| line.chars().count() <= 48),
                "{shown}"
            );
        }

        #[test]
        fn the_card_wraps_a_long_commit_subject_in_the_subject_column() {
            let mut card = detached_webapp();
            card.ahead = Some((
                "main".to_owned(),
                vec![ahead(
                    "d4e8a17",
                    "Try the new checkout flow behind a flag for the beta testers",
                )],
            ));
            card.width = 48;

            let shown = Styled::new(&card, Decision::PLAIN).to_string();

            assert!(
                shown.contains(
                    "\n                   d4e8a17  Try the new checkout\n                            flow behind a flag\n                            for the beta testers\n"
                ),
                "{shown}"
            );
            assert!(
                shown.lines().all(|line| line.chars().count() <= 48),
                "{shown}"
            );
        }

        #[test]
        fn a_card_with_no_commits_ahead_lists_none_under_the_count() {
            let mut card = size_lower_bound();
            card.ahead = Some(("main".to_owned(), Vec::new()));

            let shown = Styled::new(&card, Decision::PLAIN).to_string();

            assert!(
                shown.contains("\n  Not in main    0 commits\n  Pull request   #67"),
                "{shown}"
            );
        }

        #[test]
        fn the_card_lines_up_values_after_a_wide_default_branch_name() {
            let mut card = size_lower_bound();
            card.ahead = card
                .ahead
                .map(|(_, commits)| ("主要開発".to_owned(), commits));

            let shown = Styled::new(&card, Decision::PLAIN).to_string();

            assert!(
                shown.contains("\n  Not in 主要開発  2 commits\n"),
                "{shown}"
            );
            assert!(shown.contains("\n  Pull request     #67 open,"), "{shown}");
        }

        #[test]
        fn a_changed_checkout_wraps_its_warning_in_its_own_column() {
            let mut card = start_balai_cli();
            card.changed = true;
            card.width = 48;

            let shown = Styled::new(&card, Decision::PLAIN).to_string();

            assert!(
                shown.ends_with(
                    "  ! This worktree changed since balai looked, so\n    it can't be deleted now\n"
                ),
                "{shown}"
            );
        }

        fn deleting_lines(deleting: &Deleting) -> String {
            Styled::new(deleting, Decision::PLAIN).to_string()
        }

        #[test]
        fn the_second_question_names_every_loss_in_one_sentence() {
            let mut every = Deleting {
                folder: "~/worktrees/app".to_owned(),
                uncommitted: 2,
                not_on_card: Vec::new(),
                in_no_branch: 3,
                submodules: true,
                branch: None,
                width: 80,
            };
            let all = "  Deletes ~/worktrees/app\n  and its 2 uncommitted files, its 3 commits that are in no branch and its\n  \
submodules, with any commits only they hold, for good.\n";
            assert_eq!(deleting_lines(&every), all);

            every.uncommitted = 0;
            every.in_no_branch = 0;
            every.branch = Some("feature".to_owned());
            assert_eq!(
                deleting_lines(&every),
                "  Deletes ~/worktrees/app\n  and its submodules, with any commits only \
they hold. Keeps the branch.\n"
            );
        }

        #[test]
        fn the_second_question_wraps_at_spaces_and_moves_the_folder_whole_to_its_own_line() {
            let mut narrow = Deleting {
                folder: "~/worktrees/alpha-merged-dirty".to_owned(),
                uncommitted: 1,
                not_on_card: Vec::new(),
                in_no_branch: 0,
                submodules: false,
                branch: Some("merged-dirty".to_owned()),
                width: 48,
            };

            assert_eq!(
                deleting_lines(&narrow),
                "  Deletes ~/worktrees/alpha-merged-dirty\n  and its 1 uncommitted file, for good. Keeps\n  \
the branch.\n"
            );

            narrow.folder = "~/worktrees/balai/t3-1dda59de-7c40b2e19a6f8d35-and-more".to_owned();
            assert!(
                deleting_lines(&narrow).starts_with(
                    "  Deletes\n  ~/worktrees/balai/t3-1dda59de-7c40b2e19a6f8d35-and-more\n"
                ),
                "{}",
                deleting_lines(&narrow)
            );

            narrow.folder = "~/team projects/app".to_owned();
            narrow.width = 26;
            assert!(
                deleting_lines(&narrow).starts_with("  Deletes\n  ~/team projects/app\n"),
                "{}",
                deleting_lines(&narrow)
            );
        }

        #[test]
        fn the_second_question_of_a_clean_review_names_the_kept_branch() {
            let clean = Deleting {
                folder: "~/worktrees/app".to_owned(),
                uncommitted: 0,
                not_on_card: Vec::new(),
                in_no_branch: 0,
                submodules: false,
                branch: Some("feature".to_owned()),
                width: 80,
            };

            assert_eq!(
                deleting_lines(&clean),
                "  Deletes ~/worktrees/app\n  Keeps the branch feature, so its commits stay.\n"
            );
        }

        #[test]
        fn the_second_question_of_a_clean_detached_review_names_only_the_folder() {
            let clean = Deleting {
                folder: "~/worktrees/app".to_owned(),
                uncommitted: 0,
                not_on_card: Vec::new(),
                in_no_branch: 0,
                submodules: false,
                branch: None,
                width: 80,
            };

            assert_eq!(deleting_lines(&clean), "  Deletes ~/worktrees/app\n");
        }

        #[test]
        fn reads_the_state_of_each_uncommitted_file() {
            let status =
                b" M src/main.rs\0A  new.rs\0 D gone.rs\0R  to.rs\0from.rs\0?? notes/todo.md\0";

            assert_eq!(
                changes(status),
                [
                    change("modified", "src/main.rs"),
                    change("added", "new.rs"),
                    change("deleted", "gone.rs"),
                    change("renamed", "to.rs"),
                    change("untracked", "notes/todo.md"),
                ]
            );
        }

        #[test]
        fn names_the_pull_request_by_its_number() {
            let closed = PullRequest {
                state: State::Closed,
                head: String::new(),
                url: "https://github.com/acme/infra/pull/74".to_owned(),
            };

            assert_eq!(
                pull_request(&closed),
                "#74 closed, https://github.com/acme/infra/pull/74"
            );
        }

        #[test]
        fn a_commit_subject_too_long_for_its_column_takes_its_own_line_within_the_width() {
            let path = "packages/payments/src/features/checkout/checkout_session_v2.rs";
            let mut card = size_lower_bound();
            card.ahead = Some(("main".to_owned(), vec![ahead("b81f0d4", path)]));

            let lines = Styled::new(&card, Decision::PLAIN).to_string();

            assert!(lines.contains(&format!("b81f0d4\n  {path}\n")), "{lines}");
            assert!(
                lines.lines().all(|line| measure_text_width(line) <= 80),
                "{lines}"
            );
        }

        #[test]
        fn a_commit_subject_word_wider_than_the_card_splits_within_the_width() {
            let path = "packages/payments/src/features/checkout/integration/checkout_session_reconciliation.rs";
            let mut card = size_lower_bound();
            card.ahead = Some(("main".to_owned(), vec![ahead("b81f0d4", path)]));

            let lines = Styled::new(&card, Decision::PLAIN).to_string();

            let (head, tail) = path.split_at(78);
            assert!(
                lines.contains(&format!("b81f0d4\n  {head}\n  {tail}\n")),
                "{lines}"
            );
            assert!(
                lines.lines().all(|line| measure_text_width(line) <= 80),
                "{lines}"
            );
        }

        #[test]
        fn names_the_default_branch_by_its_short_name() {
            assert_eq!(short_name("refs/heads/main"), "main");
            assert_eq!(short_name("refs/remotes/origin/release/2"), "release/2");
        }
    }

    fn feature_with_two_commits(fixture: &Fixture) -> std::path::PathBuf {
        let worktree = fixture.worktree("feature");
        commit(&worktree, "one.txt", "first change");
        commit(&worktree, "two.txt", "second change");
        worktree
    }

    fn open_pull_request() -> Option<PullRequest> {
        Some(PullRequest {
            state: State::Open,
            head: String::new(),
            url: PULL_REQUEST_URL.to_owned(),
        })
    }

    /// Asks every question, then removes what the answers allow unless Ctrl-C stopped a
    /// question, as a run does.
    fn answer_then_remove(
        plan: &Plan,
        home: &Path,
        prompt: &mut (impl Prompt + Applying),
        launch: &mut dyn Launch,
    ) -> Result<Summary> {
        let mut summary = Summary::for_plan(plan);
        match worktrees::ask(plan, home, true, prompt, launch, &mut summary) {
            Ok(answers) => worktrees::remove(plan, home, answers, prompt, &mut summary),
            Err(error) if error.is::<Interrupted>() => {}
            Err(error) => return Err(error),
        }
        Ok(summary)
    }

    fn run(fixture: &Fixture, plan: &Plan, prompt: &mut (impl Prompt + Applying)) -> Summary {
        answer_then_remove(plan, &fixture.home, prompt, &mut Launched::default()).unwrap()
    }

    fn run_script(fixture: &Fixture, plan: &Plan, script: &mut Script) -> (Summary, Launched) {
        let mut launched = Launched::default();
        let summary = run_launching(fixture, plan, script, &mut launched);
        (summary, launched)
    }

    fn run_launching(
        fixture: &Fixture,
        plan: &Plan,
        script: &mut Script,
        launched: &mut Launched,
    ) -> Summary {
        let summary = answer_then_remove(plan, &fixture.home, script, launched).unwrap();
        assert!(script.is_done(), "the script has replies left");
        summary
    }

    /// Today's date on the Mac's clock, as `date` prints it.
    fn today() -> String {
        let output = Command::new("date").arg("+%F").output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn failure(summary: &Summary) -> String {
        format!("{:#}", summary.failures()[0].error)
    }

    #[test]
    fn shows_the_heading_folder_reason_last_commit_and_commits_ahead() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let date = git(&worktree, &["log", "-1", "--format=%cs"]);
        let second = git(&worktree, &["rev-parse", "--short", "HEAD"]);
        let first = git(&worktree, &["rev-parse", "--short", "HEAD~"]);
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        let expected = format!(
            "\nWorktree 1 of 1  app feature\n  ~/worktrees/feature\n  Why it's here  not \
merged\n  Last commit    second change ({})\n  Last change    0 days ago ({})\n  Not in main    \
2 commits\n                   {}  second change\n                   {}  first change\n  ! \
2 commits exist only in this worktree's branch\n",
            date.trim(),
            today(),
            second.trim(),
            first.trim()
        );
        assert_eq!(script.shown, expected);
    }

    #[test]
    fn lists_signed_commits_when_git_shows_signatures() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        let key = fixture.home.join("signing-key");
        let generated = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .unwrap();
        assert!(generated.success());
        std::fs::write(worktree.join("signed.txt"), "signed\n").unwrap();
        git(&worktree, &["add", "."]);
        git(
            &worktree,
            &[
                "-c",
                "gpg.format=ssh",
                "-c",
                "gpg.ssh.program=ssh-keygen",
                "-c",
                &format!("user.signingkey={}", key.display()),
                "commit",
                "-q",
                "-S",
                "-m",
                "signed change",
            ],
        );
        git(&worktree, &["config", "log.showSignature", "true"]);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        assert!(
            script.shown.contains("Last commit    signed change ("),
            "{}",
            script.shown
        );
        assert!(script.shown.contains("1 commit\n"), "{}", script.shown);
    }

    #[test]
    fn control_characters_in_the_last_commit_s_subject_are_escaped() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "clear.txt", "clear\x1b[2J the screen");
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        assert!(
            script.shown.contains("clear\\u{1b}[2J the screen ("),
            "{}",
            script.shown
        );
        assert!(!script.shown.contains('\x1b'), "{:?}", script.shown);
    }

    #[test]
    fn control_characters_in_the_subjects_of_commits_ahead_are_escaped() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "clear.txt", "clear\x1b[2J the screen");
        commit(&worktree, "after.txt", "after");
        let hash = git(&worktree, &["rev-parse", "--short", "HEAD~"]);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        let row = format!("   {}  clear\\u{{1b}}[2J the screen\n", hash.trim());
        assert!(script.shown.contains(&row), "{}", script.shown);
        assert!(!script.shown.contains('\x1b'), "{:?}", script.shown);
    }

    #[test]
    fn counts_reviews_in_plan_order() {
        let fixture = Fixture::new();
        for name in ["first", "second"] {
            let worktree = fixture.worktree(name);
            commit(&worktree, &format!("{name}.txt"), name);
        }
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep), Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        let headings: Vec<&str> = script
            .shown
            .lines()
            .filter(|line| line.starts_with("Worktree "))
            .collect();
        let expected: Vec<String> = plan
            .reviews
            .iter()
            .enumerate()
            .map(|(index, review)| {
                let branch = review.candidate.identity.lossy_branch().unwrap();
                format!("Worktree {} of 2  app {branch}", index + 1)
            })
            .collect();
        assert_eq!(headings, expected);
    }

    fn three_reviews(fixture: &Fixture) -> Plan {
        for name in ["first", "second", "third"] {
            let worktree = fixture.worktree(name);
            commit(&worktree, &format!("{name}.txt"), name);
        }
        fixture.plan()
    }

    #[test]
    fn offers_keeping_the_ones_after_it_second_on_every_card_but_the_last() {
        let fixture = Fixture::new();
        let plan = three_reviews(&fixture);
        let mut script = Script::new([
            Reply::Pick(Choice::Keep),
            Reply::Pick(Choice::Keep),
            Reply::Pick(Choice::Keep),
        ]);

        run_script(&fixture, &plan, &mut script);

        let second_choices: Vec<Choice> = script
            .offered
            .iter()
            .map(|offered| offered[1].clone())
            .collect();
        assert_eq!(
            second_choices,
            [
                Choice::KeepWithNext(2),
                Choice::KeepWithNext(1),
                Choice::OpenFolder
            ]
        );
    }

    #[test]
    fn keeping_the_ones_after_it_builds_and_asks_no_later_card() {
        let fixture = Fixture::new();
        let plan = three_reviews(&fixture);
        let last = &plan.reviews[2].candidate.identity.path;
        let head = git(last, &["rev-parse", "--git-path", "HEAD"]);
        fs::write(last.join(head.trim()), "not a ref\n").unwrap();
        let mut script = Script::new([
            Reply::Pick(Choice::Keep),
            Reply::Pick(Choice::KeepWithNext(1)),
        ]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert_eq!(script.questions, [QUESTION, QUESTION]);
        assert!(!script.shown.contains("Review 3 of 3"), "{}", script.shown);
        assert!(summary.failures().is_empty(), "{summary}");
        assert_eq!((summary.kept_reviews(), summary.unreviewed()), (2, 1));
        for review in &plan.reviews {
            assert!(review.candidate.identity.path.exists());
        }
        assert!(
            report(&summary).ends_with("- Kept 2 you decided on\n- Kept 1 undecided\n"),
            "{summary}"
        );
    }

    fn merged_and_three_reviews(fixture: &Fixture) -> Plan {
        fixture.worktree("merged-one");
        fixture.worktree("merged-two");
        let plan = three_reviews(fixture);
        assert_eq!((plan.to_remove.len(), plan.reviews.len()), (2, 3), "{plan}");
        plan
    }

    /// The summary after `replies`, with the result of the run: whether Ctrl-C stopped it.
    fn summary_after(replies: Vec<Reply>) -> String {
        let fixture = Fixture::new();
        let plan = merged_and_three_reviews(&fixture);
        let mut script = Script::new(replies);
        let (summary, _) = run_script(&fixture, &plan, &mut script);
        assert!(summary.failures().is_empty(), "{summary}");
        report(&summary)
    }

    #[test]
    fn the_kept_line_counts_every_worktree_each_exit_left_in_place() {
        let keep = || Reply::Pick(Choice::Keep);
        let cases = [
            (
                vec![Reply::Yes, keep(), keep(), keep()],
                "- Kept 3 you decided on",
            ),
            (
                vec![Reply::Yes, Reply::Pick(Choice::KeepWithNext(2))],
                "- Kept 1 you decided on\n- Kept 2 undecided",
            ),
            (
                vec![Reply::No, keep(), keep(), keep()],
                "- Kept 2 merged\n- Kept 3 you decided on",
            ),
            (
                vec![Reply::No, Reply::Pick(Choice::KeepWithNext(2))],
                "- Kept 2 merged\n- Kept 1 you decided on\n- Kept 2 undecided",
            ),
        ];
        for (replies, ending) in cases {
            let shown = summary_after(replies);

            assert!(shown.ends_with(&format!("{ending}\n")), "{shown}");
        }
    }

    #[test]
    fn the_verbose_summary_lists_each_kept_worktree_under_the_row_that_counts_it() {
        let fixture = Fixture::new();
        let plan = merged_and_three_reviews(&fixture);
        let mut script = Script::new([Reply::No, Reply::Pick(Choice::KeepWithNext(2))]);
        let (summary, _) = run_script(&fixture, &plan, &mut script);
        let report = removal::Report {
            summary: &summary,
            repositories: &[],
            home: &fixture.home,
            width: 200,
            detail: Detail::Verbose,
        };

        let shown = Styled::new(&report, Decision::PLAIN).to_string();

        let folders: Vec<String> = plan
            .to_remove
            .iter()
            .chain(plan.reviews.iter().map(|review| &review.candidate))
            .map(|candidate| {
                format!(
                    "  {}\n",
                    display::folder(&candidate.identity.path, &fixture.home)
                )
            })
            .collect();
        let expected = format!(
            "- Kept 2 merged\n{}{}- Kept 1 you decided on\n{}- Kept 2 undecided\n{}{}",
            folders[0], folders[1], folders[2], folders[3], folders[4]
        );
        assert!(shown.ends_with(&expected), "{shown}");
    }

    #[test]
    fn ctrl_c_at_the_delete_question_leaves_the_card_unreviewed() {
        let fixture = Fixture::new();
        let plan = merged_and_three_reviews(&fixture);
        let mut script = Script::new([Reply::Yes, Reply::Pick(Choice::Delete), Reply::Interrupt]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert_eq!((summary.kept_reviews(), summary.unreviewed()), (0, 3));
    }

    #[test]
    fn ctrl_c_after_a_yes_and_a_delete_removes_nothing() {
        let fixture = Fixture::new();
        let plan = merged_and_three_reviews(&fixture);
        let mut script = Script::new([
            Reply::Yes,
            Reply::Pick(Choice::Delete),
            Reply::Yes,
            Reply::Interrupt,
        ]);

        run_script(&fixture, &plan, &mut script);

        let planned = plan.to_remove.iter();
        for candidate in planned.chain(plan.reviews.iter().map(|review| &review.candidate)) {
            assert!(candidate.identity.path.exists(), "{candidate:?}");
        }
        assert_eq!(script.reported, "");
    }

    #[test]
    fn removal_applies_only_the_answers_given() {
        let fixture = Fixture::new();
        let plan = merged_and_three_reviews(&fixture);
        let mut script = Script::new([
            Reply::No,
            Reply::Pick(Choice::Delete),
            Reply::Yes,
            Reply::Pick(Choice::Delete),
            Reply::No,
            Reply::Pick(Choice::Keep),
            Reply::Pick(Choice::Keep),
        ]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert!(
            plan.to_remove
                .iter()
                .all(|merged| merged.identity.path.exists())
        );
        let exists: Vec<bool> = plan
            .reviews
            .iter()
            .map(|review| review.candidate.identity.path.exists())
            .collect();
        assert_eq!(exists, [false, true, true]);
        assert_eq!(
            (
                summary.removed_reviews(),
                summary.kept_reviews(),
                summary.kept_merged()
            ),
            (1, 2, 2)
        );
    }

    #[test]
    fn a_card_that_fails_to_build_is_counted_only_under_failed() {
        let fixture = Fixture::new();
        let plan = three_reviews(&fixture);
        let first = &plan.reviews[0].candidate.identity.path;
        let head = git(first, &["rev-parse", "--git-path", "HEAD"]);
        fs::write(first.join(head.trim()), "not a ref\n").unwrap();
        let mut script = Script::new([Reply::Pick(Choice::Keep), Reply::Pick(Choice::Keep)]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert_eq!(summary.failures().len(), 1, "{summary}");
        assert!(
            report(&summary).starts_with("- Kept 2 you decided on\n"),
            "{}",
            report(&summary)
        );
    }

    #[test]
    fn shows_the_pull_request_number_state_and_url() {
        let fixture = Fixture::new();
        feature_with_two_commits(&fixture);
        let mut plan = fixture.plan();
        plan.reviews[0].pull_request = open_pull_request();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        let expected = format!("  Pull request   #7 open, {PULL_REQUEST_URL}\n");
        assert!(script.shown.contains(&expected), "{}", script.shown);
    }

    #[test]
    fn lists_the_uncommitted_files_with_their_state() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        fs::write(worktree.join("one.txt"), "edited\n").unwrap();
        fs::create_dir(worktree.join("notes")).unwrap();
        fs::write(worktree.join("notes/todo.md"), "todo\n").unwrap();
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(
            shown.contains(
                "  Uncommitted    2 files, lost if you delete\n                   modified   one.txt\n                   untracked  notes/todo.md\n"
            ),
            "{shown}"
        );
    }

    #[test]
    fn a_merged_card_leaves_out_ahead_of_main_at_0_commits() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("merged");
        fs::write(worktree.join("notes.txt"), "notes\n").unwrap();
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(
            shown.contains("  Why it's here  merged, uncommitted changes\n"),
            "{shown}"
        );
        assert!(!shown.contains("Not in main"), "{shown}");
    }

    #[test]
    fn does_not_count_commits_that_another_branch_or_a_remote_has() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        git(&fixture.repo, &["branch", "copy", "feature"]);
        let pushed = fixture.worktree("pushed");
        commit(&pushed, "pushed.txt", "pushed change");
        git(
            &fixture.repo,
            &["update-ref", "refs/remotes/origin/pushed", "pushed"],
        );
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep), Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        assert!(!script.shown.contains("Warning"), "{}", script.shown);
        assert!(worktree.exists());
    }

    fn detached_with_a_loose_commit(fixture: &Fixture) -> std::path::PathBuf {
        let path = fixture.home.join("worktrees/detached");
        git(
            &fixture.repo,
            &["worktree", "add", "-q", "--detach", &text(&path)],
        );
        commit(&path, "loose.txt", "loose change");
        path
    }

    #[test]
    fn labels_a_detached_review_and_warns_about_commits_in_no_branch() {
        let fixture = Fixture::new();
        detached_with_a_loose_commit(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(
            shown.contains("Worktree 1 of 1  app (detached HEAD)\n"),
            "{shown}"
        );
        assert!(
            shown.contains("  ! 1 commit is in no branch, deleting loses it\n"),
            "{shown}"
        );
    }

    #[test]
    fn warns_about_commits_only_in_a_branch_whose_name_is_not_utf8() {
        let Some((fixture, worktree)) = worktree_on_non_utf8_branch() else {
            return;
        };
        commit(&worktree, "work.txt", "work");
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(
            shown.contains("  ! 1 commit exists only in this worktree's branch\n"),
            "{shown}"
        );
    }

    #[test]
    fn delete_names_the_commit_in_no_branch_of_a_detached_review() {
        let fixture = Fixture::new();
        let worktree = detached_with_a_loose_commit(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete), Reply::Yes]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(
            shown.ends_with(
                "  Deletes ~/worktrees/detached\n  and its 1 commit that is in no branch.\n"
            ),
            "{shown}"
        );
        assert!(!worktree.exists(), "{summary}");
        assert!(
            script
                .reported
                .starts_with("  + deleted  app  (detached HEAD)  "),
            "{}",
            script.reported
        );
    }

    fn unborn_worktree(fixture: &Fixture) -> std::path::PathBuf {
        let worktree = fixture.worktree("starter");
        git(&worktree, &["switch", "-q", "--orphan", "empty"]);
        worktree
    }

    #[test]
    fn asks_about_an_unborn_worktree_with_every_choice_and_keep_leaves_it() {
        let fixture = Fixture::new();
        let worktree = unborn_worktree(&fixture);
        let mut plan = fixture.plan();
        plan.gh_answer = Some(Ok(()));
        plan.reviews[0].github_repository = Some("acme/app".to_owned());
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert_eq!(script.questions, [QUESTION], "{summary}");
        assert_eq!(
            script.offered[0],
            [
                Choice::Keep,
                Choice::OpenBranch,
                Choice::OpenFolder,
                Choice::Delete
            ]
        );
        assert!(shown.contains("Worktree 1 of 1  app empty\n"), "{shown}");
        assert!(shown.contains("  Why it's here  no commits\n"), "{shown}");
        assert!(shown.contains("  Last commit    no commits\n"), "{shown}");
        assert!(!shown.contains("Not in main"), "{shown}");
        assert!(!shown.contains("Warning"), "{shown}");
        assert!(summary.failures().is_empty(), "{summary}");
        assert!(worktree.exists());
    }

    #[test]
    fn delete_removes_an_unborn_worktree_with_changes() {
        let fixture = Fixture::new();
        let worktree = unborn_worktree(&fixture);
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete), Reply::Yes]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(
            shown.contains("  Why it's here  no commits, uncommitted changes\n"),
            "{shown}"
        );
        assert!(summary.failures().is_empty(), "{summary}");
        assert_eq!(summary.removed(), 1, "{summary}");
        assert!(!worktree.exists());
        assert!(fixture.has_branch("starter"));
    }

    #[test]
    fn where_rows_replace_the_lines_a_delete_leaves_one_row_for_the_target_and_no_line() {
        let fixture = Fixture::new();
        let worktree = unborn_worktree(&fixture);
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete), Reply::Yes]);
        script.on_terminal = true;
        script.leaves_rows = true;

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert_eq!(script.reported, "");
        let events = script.events.events();
        assert_eq!(
            events[events.len() - 4..],
            [
                r#"Removing worktrees ["app empty"]"#.to_owned(),
                "started 0".to_owned(),
                "finished 0".to_owned(),
                format!(
                    r#"Done("Deleted 1 worktree you chose · {}")"#,
                    summary.freed()
                ),
            ]
        );
    }

    #[test]
    fn where_rows_replace_the_lines_a_failed_removal_leaves_a_failed_row_after_the_rest() {
        let fixture = Fixture::new();
        let failing = fixture.worktree("failing");
        fixture.worktree("other");
        let plan = fixture.plan();
        commit(&failing, "late.txt", "late");
        let mut script = Script::new([Reply::Yes]);
        script.on_terminal = true;
        script.leaves_rows = true;

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert_eq!(script.reported, "");
        assert!(!fixture.home.join("worktrees/other").exists());
        assert_eq!(
            script.events.events().last(),
            Some(&format!(
                r#"Failed("Removed 1 merged worktree · {} · 1 failed")"#,
                summary.freed()
            ))
        );
    }

    #[test]
    fn delete_keeps_an_unborn_worktree_that_got_its_first_commit_while_asked() {
        let fixture = Fixture::new();
        let worktree = unborn_worktree(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenFolder),
            Reply::Pick(Choice::Delete),
            Reply::Yes,
        ]);
        let mut first_commit = OnLaunch(|| commit(&worktree, "first.txt", "first commit"));

        let summary =
            answer_then_remove(&plan, &fixture.home, &mut script, &mut first_commit).unwrap();

        assert!(worktree.exists());
        assert!(fixture.has_branch("empty"));
        assert_eq!(summary.removed(), 0);
        assert!(failure(&summary).contains("new commit since"), "{summary}");
    }

    #[test]
    fn delete_keeps_an_unborn_worktree_switched_to_another_unborn_branch_while_asked() {
        let fixture = Fixture::new();
        let worktree = unborn_worktree(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenFolder),
            Reply::Pick(Choice::Delete),
            Reply::Yes,
        ]);
        let mut switch = OnLaunch(|| {
            git(&worktree, &["switch", "-q", "--orphan", "other"]);
        });

        let summary = answer_then_remove(&plan, &fixture.home, &mut script, &mut switch).unwrap();

        assert!(worktree.exists());
        assert_eq!(summary.removed(), 0);
        assert!(failure(&summary).contains("switched branch"), "{summary}");
    }

    #[test]
    fn keep_leaves_the_worktree_and_reports_nothing_removed() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        let (summary, launched) = run_script(&fixture, &plan, &mut script);

        assert!(worktree.exists());
        assert_eq!(summary.removed(), 0);
        assert_eq!(summary.kept_reviews(), 1);
        assert!(launched.commands.is_empty());
        assert_eq!(report(&summary), "- Kept 1 you decided on\n", "{summary}");
    }

    #[test]
    fn no_at_the_second_question_keeps_the_worktree_and_asks_again() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let plan = fixture.plan();
        let mut script = Script::new([
            Reply::Pick(Choice::Delete),
            Reply::No,
            Reply::Pick(Choice::Keep),
        ]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert_eq!(script.questions, [QUESTION, DELETE_QUESTION, QUESTION]);
        assert!(worktree.join("draft.txt").exists());
        assert_eq!(summary.removed(), 0);
        assert!(summary.failures().is_empty(), "{summary}");
    }

    #[test]
    fn the_second_question_wraps_at_the_prompt_s_width() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete), Reply::Yes]);
        script.width = 48;

        run_script(&fixture, &plan, &mut script);

        assert!(
            script.shown.ends_with(
                "  Deletes ~/worktrees/feature\n  and its 1 uncommitted file, for good. Keeps\n  \
the branch.\n"
            ),
            "{}",
            script.shown
        );
    }

    #[test]
    fn yes_removes_a_worktree_with_changes_and_keeps_its_branch() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete), Reply::Yes]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert!(
            script.shown.ends_with(
                "  Deletes ~/worktrees/feature\n  and its 1 \
uncommitted file, for good. Keeps the branch.\n"
            ),
            "{}",
            script.shown
        );
        assert_eq!(script.questions, [QUESTION, DELETE_QUESTION]);
        assert!(!worktree.exists());
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed(), 1, "{summary}");
        assert_eq!(summary.removed_reviews(), 1, "{summary}");
        assert_eq!(summary.kept_reviews(), 0, "{summary}");
        assert!(summary.deleted_branches().is_empty(), "{summary}");
        assert!(summary.freed().bytes > 0);
        assert!(summary.failures().is_empty(), "{summary}");
        assert!(
            report(&summary).starts_with("+ Deleted 1 you chose  "),
            "{summary}"
        );
        let size = plan.reviews[0].candidate.size;
        assert_eq!(
            script.reported,
            format!("  + deleted  app  feature  {size}\n")
        );
    }

    #[test]
    fn yes_removes_a_clean_review_and_names_its_kept_branch() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete), Reply::Yes]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert!(
            script
                .shown
                .ends_with("  Keeps the branch feature, so its commits stay.\n"),
            "{}",
            script.shown
        );
        assert!(!worktree.exists(), "{summary}");
        assert!(fixture.has_branch("feature"));
    }

    /// Runs `action` while the next yes-or-no question waits.
    struct WhileConfirming<F: FnMut()> {
        script: Script,
        action: F,
    }

    impl<F: FnMut()> Applying for WhileConfirming<F> {
        fn report(&mut self, value: &dyn Render) {
            self.script.report(value);
        }

        fn records_to_terminal(&self) -> bool {
            self.script.records_to_terminal()
        }

        fn leaves_rows(&self) -> bool {
            self.script.leaves_rows()
        }

        fn start_progress(&mut self, phase: Phase) {
            self.script.start_progress(phase);
        }

        fn progress(&self) -> &dyn Progress {
            self.script.progress()
        }
    }

    impl<F: FnMut()> Prompt for WhileConfirming<F> {
        fn width(&self) -> usize {
            Prompt::width(&self.script)
        }

        fn review(&mut self, heading: &str, card: &dyn Reflow) {
            Prompt::review(&mut self.script, heading, card);
        }

        fn note(&mut self, value: &dyn Reflow) {
            Prompt::note(&mut self.script, value);
        }

        fn confirm(&mut self, question: &str) -> Result<bool> {
            (self.action)();
            self.script.confirm(question)
        }

        fn choose(&mut self, question: &str, choices: &[Choice]) -> Result<Choice> {
            self.script.choose(question, choices)
        }
    }

    #[test]
    fn a_clean_review_is_removed_without_force() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut prompt = WhileConfirming {
            script: Script::new([Reply::Pick(Choice::Delete), Reply::Yes]),
            action: || fs::write(worktree.join("late.txt"), "late\n").unwrap(),
        };

        let summary = run(&fixture, &plan, &mut prompt);

        assert!(worktree.join("late.txt").exists(), "{summary}");
        assert_eq!(summary.removed(), 0);
        assert!(failure(&summary).contains("git failed"), "{summary}");
    }

    #[test]
    fn keeps_a_dirty_review_whose_files_changed_after_yes_was_asked() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let plan = fixture.plan();
        let mut prompt = WhileConfirming {
            script: Script::new([Reply::Pick(Choice::Delete), Reply::Yes]),
            action: || fs::write(worktree.join("late.txt"), "late\n").unwrap(),
        };

        let summary = run(&fixture, &plan, &mut prompt);

        assert!(worktree.join("late.txt").exists(), "{summary}");
        assert_eq!(summary.removed(), 0);
        assert!(
            failure(&summary).contains("changed after you confirmed"),
            "{summary}"
        );
    }

    #[test]
    fn keeps_a_dirty_review_whose_dirty_file_was_edited_after_yes_was_asked() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        fs::write(worktree.join("one.txt"), "edit 1\n").unwrap();
        let plan = fixture.plan();
        let mut prompt = WhileConfirming {
            script: Script::new([Reply::Pick(Choice::Delete), Reply::Yes]),
            action: || fs::write(worktree.join("one.txt"), "edit 2\n").unwrap(),
        };

        let summary = run(&fixture, &plan, &mut prompt);

        assert_eq!(
            fs::read_to_string(worktree.join("one.txt")).unwrap(),
            "edit 2\n",
            "{summary}"
        );
        assert_eq!(summary.removed(), 0);
        assert!(
            failure(&summary).contains("changed after you confirmed"),
            "{summary}"
        );
    }

    #[test]
    fn keeps_a_dirty_review_whose_submodule_was_initialized_after_yes_was_asked() {
        let fixture = Fixture::new();
        fixture.commit_submodule(SUBMODULE);
        let worktree = fixture.worktree("feature");
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let plan = fixture.plan();
        let submodule = worktree.join(SUBMODULE);
        let mut prompt = WhileConfirming {
            script: Script::new([Reply::Pick(Choice::Delete), Reply::Yes]),
            action: || {
                init_submodules(&worktree);
                git(&submodule, &["switch", "-q", "-c", "local"]);
                commit(&submodule, "local.txt", "local only");
                git(&submodule, &["switch", "-q", "--detach", "HEAD~1"]);
            },
        };

        let summary = run(&fixture, &plan, &mut prompt);

        let shown = &prompt.script.shown;
        assert!(!shown.contains("submodules"), "{shown}");
        assert!(submodule.join(".git").exists(), "{summary}");
        assert_eq!(summary.removed(), 0);
        assert!(
            failure(&summary).contains("changed after you confirmed"),
            "{summary}"
        );
    }

    #[test]
    fn keeps_a_review_whose_second_submodule_was_initialized_after_yes_was_asked() {
        const SECOND: &str = "vendor/second";
        let fixture = Fixture::new();
        fixture.commit_submodule(SUBMODULE);
        fixture.commit_submodule(SECOND);
        let worktree = fixture.worktree("feature");
        git(
            &worktree,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
                "-q",
                "--",
                SUBMODULE,
            ],
        );
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let plan = fixture.plan();
        let second = worktree.join(SECOND);
        let mut prompt = WhileConfirming {
            script: Script::new([Reply::Pick(Choice::Delete), Reply::Yes]),
            action: || {
                init_submodules(&worktree);
                git(&second, &["switch", "-q", "-c", "local"]);
                commit(&second, "local.txt", "local only");
                git(&second, &["switch", "-q", "--detach", "HEAD~1"]);
            },
        };

        let summary = run(&fixture, &plan, &mut prompt);

        assert!(second.join(".git").exists(), "{summary}");
        assert_eq!(summary.removed(), 0);
        assert!(
            failure(&summary).contains("changed after you confirmed"),
            "{summary}"
        );
    }

    #[test]
    fn keeps_a_dirty_review_whose_staged_file_was_restaged_after_yes_was_asked() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        fs::write(worktree.join("one.txt"), "staged 1\n").unwrap();
        git(&worktree, &["add", "one.txt"]);
        fs::write(worktree.join("one.txt"), "working\n").unwrap();
        let plan = fixture.plan();
        let mut prompt = WhileConfirming {
            script: Script::new([Reply::Pick(Choice::Delete), Reply::Yes]),
            action: || {
                fs::write(worktree.join("one.txt"), "staged 2\n").unwrap();
                git(&worktree, &["add", "one.txt"]);
                fs::write(worktree.join("one.txt"), "working\n").unwrap();
            },
        };

        let summary = run(&fixture, &plan, &mut prompt);

        assert_eq!(git(&worktree, &["show", ":one.txt"]), "staged 2\n");
        assert_eq!(summary.removed(), 0);
        assert!(
            failure(&summary).contains("changed after you confirmed"),
            "{summary}"
        );
    }

    #[test]
    fn delete_never_opens_a_named_pipe_in_a_dirty_submodule() {
        let fixture = Fixture::new();
        fixture.commit_submodule(SUBMODULE);
        let worktree = fixture.worktree("feature");
        init_submodules(&worktree);
        let submodule = worktree.join(SUBMODULE);
        fs::write(submodule.join("library.txt"), "changed\n").unwrap();
        let pipe = submodule.join("pipe");
        // A read attempt fails immediately for an unprivileged user.
        assert!(
            Command::new("mkfifo")
                .args(["-m", "000"])
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete), Reply::Yes]);
        let summary = run(&fixture, &plan, &mut script);

        assert_eq!(summary.removed(), 1, "{summary}");
        assert!(!worktree.exists(), "{summary}");
    }

    #[test]
    fn deletes_a_detached_review_whose_commit_only_an_approved_merged_branch_holds() {
        let fixture = Fixture::cloned("main");
        fixture.serve_origin_as_github();
        let merged = fixture.worktree("feature");
        commit(&merged, "work.txt", "work");
        let tip = git(&merged, &["rev-parse", "HEAD"]).trim().to_owned();
        let detached = fixture.home.join("worktrees/detached");
        git(
            &fixture.repo,
            &["worktree", "add", "-q", "--detach", &text(&detached), &tip],
        );
        let plan = fixture.plan_with(&mut GitHub::default().with("feature", State::Merged, &tip));
        assert_eq!((plan.to_remove.len(), plan.reviews.len()), (1, 1), "{plan}");
        let mut script = Script::new([Reply::Yes, Reply::Pick(Choice::Delete), Reply::Yes]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(
            shown.contains("  ! 1 commit is in no branch, deleting loses it\n"),
            "{shown}"
        );
        assert!(
            shown.contains("  and its 1 commit that is in no branch.\n"),
            "{shown}"
        );
        assert!(!merged.exists() && !detached.exists(), "{summary}");
    }

    #[test]
    fn keeps_a_detached_review_whose_commit_left_every_branch_after_yes_was_asked() {
        let fixture = Fixture::new();
        let worktree = detached_with_a_loose_commit(&fixture);
        git(&worktree, &["branch", "holder"]);
        let plan = fixture.plan();
        let mut prompt = WhileConfirming {
            script: Script::new([Reply::Pick(Choice::Delete), Reply::Yes]),
            action: || {
                git(&fixture.repo, &["branch", "-q", "-D", "holder"]);
            },
        };

        let summary = run(&fixture, &plan, &mut prompt);

        let shown = &prompt.script.shown;
        assert!(
            shown.ends_with("  Deletes ~/worktrees/detached\n"),
            "{shown}"
        );
        assert!(worktree.exists(), "{summary}");
        assert_eq!(summary.removed(), 0);
        assert!(
            failure(&summary).contains("changed after you confirmed"),
            "{summary}"
        );
    }

    #[test]
    fn names_the_commit_that_left_every_branch_after_the_card_appeared() {
        let fixture = Fixture::new();
        let worktree = detached_with_a_loose_commit(&fixture);
        git(&worktree, &["branch", "holder"]);
        let plan = fixture.plan();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenFolder),
            Reply::Pick(Choice::Delete),
            Reply::No,
            Reply::Pick(Choice::Keep),
        ]);
        let mut delete_holder = OnLaunch(|| {
            git(&fixture.repo, &["branch", "-q", "-D", "holder"]);
        });

        answer_then_remove(&plan, &fixture.home, &mut script, &mut delete_holder).unwrap();

        let shown = &script.shown;
        assert!(!shown.contains("Warning"), "{shown}");
        assert!(
            shown.contains("  and its 1 commit that is in no branch.\n"),
            "{shown}"
        );
        assert!(worktree.exists());
    }

    #[test]
    fn shows_a_filename_with_a_line_break_on_one_row() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        fs::write(worktree.join("new\nline.txt"), "draft\n").unwrap();
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(shown.contains("  untracked  new\\nline.txt\n"), "{shown}");
        assert!(!shown.contains("\nline.txt"), "{shown}");
    }

    #[test]
    fn lists_the_files_the_card_did_not_show_before_delete_it() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        for n in 1..=6 {
            fs::write(worktree.join(format!("draft{n}.txt")), "draft\n").unwrap();
        }
        let plan = fixture.plan();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenFolder),
            Reply::Pick(Choice::Delete),
            Reply::No,
            Reply::Pick(Choice::Keep),
        ]);
        let mut add_file = OnLaunch(|| fs::write(worktree.join("late.txt"), "late\n").unwrap());

        answer_then_remove(&plan, &fixture.home, &mut script, &mut add_file).unwrap();

        let shown = &script.shown;
        assert!(
            shown.contains(
                "  and its 7 uncommitted files, for good. Keeps the branch.\n  Also \
lost:\n    untracked  draft6.txt\n    untracked  late.txt\n"
            ),
            "{shown}"
        );
        assert_eq!(shown.matches("draft5.txt").count(), 1, "{shown}");
    }

    #[test]
    fn names_a_file_added_to_a_clean_review_after_the_card_appeared() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenFolder),
            Reply::Pick(Choice::Delete),
            Reply::No,
            Reply::Pick(Choice::Keep),
        ]);
        let mut add_file = OnLaunch(|| fs::write(worktree.join("late.txt"), "late\n").unwrap());

        let summary = answer_then_remove(&plan, &fixture.home, &mut script, &mut add_file).unwrap();

        assert!(!script.shown.contains("Uncommitted"), "{}", script.shown);
        assert!(
            script
                .shown
                .contains("  and its 1 uncommitted file, for good. Keeps the branch.\n  Also lost:\n    untracked  late.txt\n"),
            "{}",
            script.shown
        );
        assert!(worktree.join("late.txt").exists(), "{summary}");
    }

    #[test]
    fn a_failed_status_read_keeps_the_worktree_under_failed_without_asking() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script =
            Script::new([Reply::Pick(Choice::OpenFolder), Reply::Pick(Choice::Delete)]);
        let index = git(&worktree, &["rev-parse", "--git-path", "index"]);
        let index = worktree.join(index.trim());
        let mut break_index = OnLaunch(|| fs::write(&index, "not an index").unwrap());

        let summary =
            answer_then_remove(&plan, &fixture.home, &mut script, &mut break_index).unwrap();

        assert!(script.is_done());
        assert_eq!(script.questions, [QUESTION, QUESTION]);
        assert!(worktree.exists());
        assert_eq!(summary.removed(), 0);
        assert_eq!(summary.failures()[0].step.path(), worktree);
        assert!(failure(&summary).contains("so it was kept"), "{summary}");
    }

    #[test]
    fn ctrl_c_at_the_second_question_stops_and_keeps_the_worktree() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete), Reply::Interrupt]);

        run_script(&fixture, &plan, &mut script);

        assert!(worktree.exists());
    }

    #[test]
    fn delete_names_and_removes_a_merged_worktree_with_submodules_and_keeps_its_branch() {
        let fixture = Fixture::new();
        fixture.commit_submodule(SUBMODULE);
        let worktree = fixture.worktree("feature");
        init_submodules(&worktree);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Delete), Reply::Yes]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(
            shown.contains("  Why it's here  has submodules\n"),
            "{shown}"
        );
        assert!(
            shown.ends_with(
                "  and its submodules, with any commits only they hold. Keeps the branch.\n"
            ),
            "{shown}"
        );
        assert!(!worktree.exists(), "{summary}");
        assert!(fixture.has_branch("feature"));
        assert_eq!(summary.removed(), 1, "{summary}");
        assert!(summary.failures().is_empty(), "{summary}");
    }

    struct OnLaunch<F: FnMut()>(F);

    impl<F: FnMut()> Launch for OnLaunch<F> {
        fn launch(&mut self, _: Command) -> Result<(), LaunchError> {
            (self.0)();
            Ok(())
        }
    }

    #[test]
    fn delete_keeps_a_worktree_whose_head_moved_while_asked() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenFolder),
            Reply::Pick(Choice::Delete),
            Reply::Yes,
        ]);
        let mut commit_detached = OnLaunch(|| {
            git(&worktree, &["switch", "-q", "--detach"]);
            commit(&worktree, "late.txt", "late change");
        });

        let summary =
            answer_then_remove(&plan, &fixture.home, &mut script, &mut commit_detached).unwrap();

        assert!(worktree.exists());
        assert_eq!(summary.removed(), 0);
        assert!(failure(&summary).contains("new commit since"), "{summary}");
        assert_eq!(
            script.reported,
            "  x failed   app  feature  new commit since balai looked\n"
        );
    }

    #[test]
    fn a_delete_that_cannot_read_what_it_discards_shows_its_failed_line() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script =
            Script::new([Reply::Pick(Choice::OpenFolder), Reply::Pick(Choice::Delete)]);
        let mut vanish = OnLaunch(|| fs::remove_dir_all(&worktree).unwrap());

        let summary = answer_then_remove(&plan, &fixture.home, &mut script, &mut vanish).unwrap();

        assert!(
            script
                .shown
                .ends_with("  x failed   app  feature  can't read what deleting would discard\n"),
            "{}",
            script.shown
        );
        assert!(
            failure(&summary).contains("can't read what deleting would discard, so it was kept"),
            "{summary}"
        );
    }

    #[test]
    fn delete_the_rest_keeps_a_worktree_whose_losses_cannot_be_read_and_lists_it_under_failed() {
        let fixture = Fixture::new();
        feature_with_two_commits(&fixture);
        let other = fixture.worktree("other");
        commit(&other, "other.txt", "other change");
        let plan = fixture.plan();
        let (first, second) = (&plan.reviews[0], &plan.reviews[1]);
        let unreadable = second.candidate.identity.path.clone();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenFolder),
            Reply::Pick(Choice::DeleteRest {
                others: 1,
                repository: "app".to_owned(),
            }),
            Reply::Yes,
        ]);
        let mut vanish = OnLaunch(|| fs::remove_dir_all(&unreadable).unwrap());

        let summary = answer_then_remove(&plan, &fixture.home, &mut script, &mut vanish).unwrap();

        assert!(!first.candidate.identity.path.exists(), "{summary}");
        assert_eq!(summary.removed(), 1, "{summary}");
        assert_eq!(summary.failures().len(), 1, "{summary}");
        assert!(
            failure(&summary).contains("can't read what deleting would discard, so it was kept"),
            "{summary}"
        );
        let failed = format!(
            "  x failed   app  {}  can't read what deleting would discard\n",
            branch(second)
        );
        assert!(script.shown.contains(&failed), "{}", script.shown);
        assert_eq!(script.questions.last().unwrap(), DELETE_QUESTION);
        assert!(script.is_done());
    }

    #[test]
    fn delete_counts_commits_in_no_branch_from_the_tip_on_the_card() {
        let fixture = Fixture::new();
        let worktree = detached_with_a_loose_commit(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenFolder),
            Reply::Pick(Choice::Delete),
            Reply::Yes,
        ]);
        let mut commit_twice = OnLaunch(|| {
            commit(&worktree, "late.txt", "late change");
            commit(&worktree, "later.txt", "later change");
        });

        let summary =
            answer_then_remove(&plan, &fixture.home, &mut script, &mut commit_twice).unwrap();

        let shown = &script.shown;
        assert!(
            shown.contains("  ! 1 commit is in no branch, deleting loses it\n"),
            "{shown}"
        );
        assert!(
            shown.ends_with(
                "  Deletes ~/worktrees/detached\n  and its 1 commit that is in no branch.\n"
            ),
            "{shown}"
        );
        assert!(worktree.exists());
        assert_eq!(summary.removed(), 0);
        assert!(failure(&summary).contains("new commit since"), "{summary}");
    }

    #[test]
    fn delete_keeps_a_worktree_whose_branch_changed_while_asked() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenFolder),
            Reply::Pick(Choice::Delete),
            Reply::Yes,
        ]);
        let mut switch = OnLaunch(|| {
            git(&worktree, &["switch", "-q", "-c", "other"]);
        });

        let summary = answer_then_remove(&plan, &fixture.home, &mut script, &mut switch).unwrap();

        assert!(worktree.exists());
        assert_eq!(summary.removed(), 0);
        assert!(failure(&summary).contains("switched branch"), "{summary}");
    }

    const CHANGED: &str =
        "  ! This worktree changed since balai looked, so it can't be deleted now\n";

    #[test]
    fn a_review_switched_to_another_branch_after_the_plan_warns_and_offers_no_delete() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        git(&worktree, &["switch", "-q", "-c", "other"]);
        commit(&worktree, "other.txt", "a commit on other");
        fs::write(worktree.join("draft.txt"), "unsaved\n").unwrap();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        let expected = format!(
            "\nWorktree 1 of 1  app feature\n  ~/worktrees/feature\n  Why it's here  not \
merged\n  Last change    0 days ago ({})\n{CHANGED}",
            today()
        );
        assert_eq!(script.shown, expected);
        assert_eq!(script.offered, [[Choice::Keep, Choice::OpenFolder]]);
        assert!(worktree.exists());
        assert_eq!(summary.removed(), 0, "{summary}");
        assert!(summary.failures().is_empty(), "{summary}");
    }

    #[test]
    fn a_changed_review_whose_planned_tip_was_pruned_still_warns() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        git(&worktree, &["reset", "-q", "--hard", "HEAD~1"]);
        git(
            &fixture.repo,
            &["reflog", "expire", "--expire=now", "--all"],
        );
        git(&fixture.repo, &["gc", "-q", "--prune=now"]);
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert!(script.shown.ends_with(CHANGED), "{}", script.shown);
        assert!(summary.failures().is_empty(), "{summary}");
        assert!(worktree.exists());
    }

    #[test]
    fn a_review_whose_head_moved_after_the_plan_warns_and_offers_no_delete() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        commit(&worktree, "late.txt", "a late commit");
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(shown.ends_with(CHANGED), "{shown}");
        assert!(!shown.contains("a late commit"), "{shown}");
        assert_eq!(script.offered, [[Choice::Keep, Choice::OpenFolder]]);
        assert!(worktree.exists());
        assert_eq!(summary.removed(), 0, "{summary}");
    }

    #[test]
    fn an_unborn_review_that_got_its_first_commit_after_the_plan_warns_and_offers_no_delete() {
        let fixture = Fixture::new();
        let worktree = unborn_worktree(&fixture);
        let plan = fixture.plan();
        commit(&worktree, "first.txt", "first commit");
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        let shown = &script.shown;
        assert!(shown.ends_with(CHANGED), "{shown}");
        assert_eq!(script.offered, [[Choice::Keep, Choice::OpenFolder]]);
        assert!(worktree.exists());
    }

    #[test]
    fn an_unchanged_review_shows_no_checkout_warning() {
        let fixture = Fixture::new();
        feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        assert!(
            !script.shown.contains("checkout changed"),
            "{}",
            script.shown
        );
        assert_eq!(
            script.offered,
            [[Choice::Keep, Choice::OpenFolder, Choice::Delete]]
        );
    }

    #[test]
    fn a_git_error_while_reading_details_lists_the_review_under_failed_without_asking() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let head = git(&worktree, &["rev-parse", "--git-path", "HEAD"]);
        fs::write(worktree.join(head.trim()), "not a ref\n").unwrap();
        let mut script = Script::new([]);

        let (summary, _) = run_script(&fixture, &plan, &mut script);

        assert!(script.questions.is_empty(), "{:?}", script.questions);
        assert!(worktree.exists());
        assert_eq!(summary.failures().len(), 1, "{summary}");
        assert_eq!(summary.failures()[0].step.path(), worktree);
    }

    #[test]
    fn delete_refuses_a_path_outside_home() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let elsewhere = tempfile::tempdir().unwrap();
        let mut script = Script::new([Reply::Pick(Choice::Delete), Reply::Yes]);
        let mut launched = Launched::default();

        let summary =
            answer_then_remove(&plan, elsewhere.path(), &mut script, &mut launched).unwrap();

        assert!(worktree.exists());
        assert_eq!(summary.removed(), 0);
        assert!(
            failure(&summary).contains("outside your home folder"),
            "{summary}"
        );
    }

    #[test]
    fn opens_the_pull_request_says_so_then_asks_about_the_same_review_again() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let mut plan = fixture.plan();
        plan.reviews[0].pull_request = open_pull_request();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenPullRequest),
            Reply::Pick(Choice::Keep),
        ]);

        let (_, launched) = run_script(&fixture, &plan, &mut script);

        assert_eq!(launched.commands, [["open", PULL_REQUEST_URL]]);
        assert!(
            script
                .shown
                .ends_with(&format!("  Opened {PULL_REQUEST_URL}\n")),
            "{}",
            script.shown
        );
        assert_eq!(script.questions.len(), 2);
        assert_eq!(
            script.offered[0],
            [
                Choice::Keep,
                Choice::OpenPullRequest,
                Choice::OpenFolder,
                Choice::Delete
            ]
        );
        assert!(worktree.exists());
    }

    #[test]
    fn opens_the_branch_on_github_when_there_is_no_pull_request() {
        let fixture = Fixture::new();
        feature_with_two_commits(&fixture);
        let mut plan = fixture.plan();
        plan.gh_answer = Some(Ok(()));
        plan.reviews[0].github_repository = Some("acme/app".to_owned());
        let mut script = Script::new([Reply::Pick(Choice::OpenBranch), Reply::Pick(Choice::Keep)]);

        let (_, launched) = run_script(&fixture, &plan, &mut script);

        assert_eq!(
            launched.commands,
            [["gh", "browse", "--repo", "acme/app", "--branch", "feature"]]
        );
        assert!(
            script.shown.ends_with("  Opened feature on GitHub\n"),
            "{}",
            script.shown
        );
        assert!(!script.offered[0].contains(&Choice::OpenPullRequest));
    }

    #[test]
    fn offers_no_branch_page_for_a_branch_name_that_is_not_utf8() {
        let Some((fixture, worktree)) = worktree_on_non_utf8_branch() else {
            return;
        };
        commit(&worktree, "work.txt", "work");
        let mut plan = fixture.plan();
        plan.gh_answer = Some(Ok(()));
        plan.reviews[0].github_repository = Some("acme/app".to_owned());
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        assert_eq!(
            script.offered[0],
            [Choice::Keep, Choice::OpenFolder, Choice::Delete]
        );
    }

    #[test]
    fn offers_no_browser_choice_without_a_github_remote() {
        let fixture = Fixture::new();
        feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        assert_eq!(
            script.offered[0],
            [Choice::Keep, Choice::OpenFolder, Choice::Delete]
        );
    }

    #[test]
    fn opens_the_folder_then_asks_again() {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([
            Reply::Pick(Choice::OpenFolder),
            Reply::Pick(Choice::Delete),
            Reply::Yes,
        ]);

        let (summary, launched) = run_script(&fixture, &plan, &mut script);

        assert_eq!(launched.commands, [["open".to_owned(), text(&worktree)]]);
        assert!(
            script.shown.contains("  Opened ~/worktrees/feature\n"),
            "{}",
            script.shown
        );
        assert_eq!(summary.removed(), 1, "{summary}");
    }

    #[test]
    fn ctrl_c_stops_the_run_and_leaves_the_current_review_untouched() {
        let fixture = Fixture::new();
        let first = feature_with_two_commits(&fixture);
        let second = fixture.worktree("second");
        commit(&second, "second.txt", "second work");
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Interrupt]);

        run_script(&fixture, &plan, &mut script);

        assert_eq!(script.questions.len(), 1);
        assert!(first.exists());
        assert!(second.exists());
    }

    #[test]
    fn asks_about_reviews_after_the_merged_question_even_after_no() {
        let fixture = Fixture::new();
        let merged = fixture.worktree("merged");
        feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::No, Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        assert!(script.questions[0].starts_with("Remove 1 merged worktree"));
        assert_eq!(script.questions[1], QUESTION);
        assert!(merged.exists());
    }

    #[test]
    fn ctrl_c_at_the_merged_question_removes_nothing_and_asks_no_review() {
        let fixture = Fixture::new();
        let merged = fixture.worktree("merged");
        feature_with_two_commits(&fixture);
        let plan = fixture.plan();
        let mut script = Script::new([Reply::Interrupt]);

        run_script(&fixture, &plan, &mut script);

        assert!(merged.exists());
        assert_eq!(script.questions.len(), 1);
    }

    const NOT_LOGGED_IN: &str =
        "You are not logged into any GitHub hosts. To log in, run: gh auth login\n";

    /// Picks `choice` on a review whose open fails with `stderr`, then keeps it.
    fn after_a_failed_open(choice: Choice, stderr: &str) -> (Script, Summary) {
        let fixture = Fixture::new();
        let worktree = feature_with_two_commits(&fixture);
        let mut plan = fixture.plan();
        plan.gh_answer = Some(Ok(()));
        plan.reviews[0].github_repository = Some("acme/app".to_owned());
        if choice == Choice::OpenPullRequest {
            plan.reviews[0].pull_request = open_pull_request();
        }
        let mut script = Script::new([Reply::Pick(choice), Reply::Pick(Choice::Keep)]);
        let mut launched = Launched::failing_with(stderr);

        let summary = run_launching(&fixture, &plan, &mut script, &mut launched);

        assert_eq!(launched.commands.len(), 1);
        assert!(worktree.exists());
        assert_eq!(script.questions, [QUESTION, QUESTION]);
        assert_eq!(script.offered[0], script.offered[1]);
        assert_eq!(script.offered[1][0], Choice::Keep);
        assert!(summary.failures().is_empty(), "{summary}");
        assert_eq!(summary.kept_reviews(), 1, "{summary}");
        (script, summary)
    }

    #[test]
    fn a_failed_branch_page_names_it_then_the_lines_gh_wrote() {
        let (script, _) = after_a_failed_open(Choice::OpenBranch, NOT_LOGGED_IN);

        assert!(
            script.shown.ends_with(
                "  x can't open feature on GitHub\n    You are not logged into any GitHub hosts. To log in, run: gh auth login\n"
            ),
            "{}",
            script.shown
        );
    }

    #[test]
    fn a_failed_pull_request_names_its_address_then_every_line_open_wrote() {
        let (script, _) = after_a_failed_open(Choice::OpenPullRequest, "first line\nsecond line\n");

        assert!(
            script.shown.ends_with(&format!(
                "  x can't open {PULL_REQUEST_URL}\n    first line\n    second line\n"
            )),
            "{}",
            script.shown
        );
    }

    #[test]
    fn a_failed_folder_names_it_then_the_line_open_wrote() {
        let (script, _) = after_a_failed_open(
            Choice::OpenFolder,
            "The file /Users/dev/worktrees/feature does not exist.\n",
        );

        assert!(
            script.shown.ends_with(
                "  x can't open ~/worktrees/feature\n    The file /Users/dev/worktrees/feature does not exist.\n"
            ),
            "{}",
            script.shown
        );
    }

    mod open_failed {
        use super::*;
        use std::io;
        use std::os::unix::process::ExitStatusExt;
        use std::process::ExitStatus;

        fn failed(stderr: &str) -> LaunchError {
            LaunchError::Failed {
                program: "open".to_owned(),
                status: ExitStatus::from_raw(256),
                stderr: stderr.as_bytes().to_vec(),
            }
        }

        fn rendered(error: &LaunchError, decision: Decision) -> String {
            let failed = OpenFailed {
                target: "~/worktrees/alpha",
                error,
            };
            Styled::new(&failed, decision).to_string()
        }

        #[test]
        fn marks_the_line_with_a_red_cross_and_keeps_the_tool_s_words_plain() {
            let error = failed("The file does not exist.\n");

            assert_eq!(
                rendered(&error, STYLED),
                "  \x1b[31m✗\x1b[0m can't open ~/worktrees/alpha\n    The file does not exist.\n"
            );
            assert_eq!(
                rendered(&error, UNICODE_PLAIN),
                "  ✗ can't open ~/worktrees/alpha\n    The file does not exist.\n"
            );
            assert_eq!(
                rendered(&error, Decision::PLAIN),
                "  x can't open ~/worktrees/alpha\n    The file does not exist.\n"
            );
        }

        #[test]
        fn names_the_exit_status_when_the_tool_wrote_nothing() {
            assert_eq!(
                rendered(&failed(" \n\n"), Decision::PLAIN),
                "  x can't open ~/worktrees/alpha\n    open failed (exit status: 1)\n"
            );
        }

        #[test]
        fn names_the_tool_that_could_not_start() {
            let error = LaunchError::CantRun {
                program: "gh".to_owned(),
                error: io::Error::from_raw_os_error(2),
            };

            assert_eq!(
                rendered(&error, Decision::PLAIN),
                "  x can't open ~/worktrees/alpha\n    can't run gh: No such file or directory (os error 2)\n"
            );
        }

        #[test]
        fn escapes_trims_and_skips_blank_lines_without_rewrapping() {
            let long = "word ".repeat(30);
            let error = failed(&format!("\x1b[31mred\x1b[0m  \n\n{long}\n"));

            assert_eq!(
                rendered(&error, Decision::PLAIN),
                format!(
                    "  x can't open ~/worktrees/alpha\n    \\u{{1b}}[31mred\\u{{1b}}[0m\n    {}\n",
                    long.trim_end()
                )
            );
        }
    }

    /// The choices offered on a review with a branch on GitHub and no pull request.
    fn offered_after_gh_answered(answer: Option<Result<(), Unavailable>>) -> Vec<Choice> {
        let fixture = Fixture::new();
        feature_with_two_commits(&fixture);
        let mut plan = fixture.plan();
        plan.gh_answer = answer;
        plan.reviews[0].github_repository = Some("acme/app".to_owned());
        let mut script = Script::new([Reply::Pick(Choice::Keep)]);

        run_script(&fixture, &plan, &mut script);

        script.offered.remove(0)
    }

    const WITHOUT_THE_BRANCH: [Choice; 3] = [Choice::Keep, Choice::OpenFolder, Choice::Delete];

    #[test]
    fn offers_the_branch_page_after_gh_confirmed_a_login() {
        assert_eq!(
            offered_after_gh_answered(Some(Ok(()))),
            [
                Choice::Keep,
                Choice::OpenBranch,
                Choice::OpenFolder,
                Choice::Delete
            ]
        );
    }

    #[test]
    fn offers_no_branch_page_when_gh_was_not_asked() {
        assert_eq!(offered_after_gh_answered(None), WITHOUT_THE_BRANCH);
    }

    #[test]
    fn offers_no_branch_page_when_gh_is_not_found() {
        assert_eq!(
            offered_after_gh_answered(Some(Err(Unavailable::NotFound))),
            WITHOUT_THE_BRANCH
        );
    }

    #[test]
    fn offers_no_branch_page_when_gh_cannot_run() {
        assert_eq!(
            offered_after_gh_answered(Some(Err(Unavailable::CantRun))),
            WITHOUT_THE_BRANCH
        );
    }

    #[test]
    fn offers_no_branch_page_when_gh_cannot_confirm_a_login() {
        assert_eq!(
            offered_after_gh_answered(Some(Err(Unavailable::LoginUnconfirmed))),
            WITHOUT_THE_BRANCH
        );
    }

    #[test]
    fn offers_no_branch_page_when_gh_gave_no_answer() {
        assert_eq!(
            offered_after_gh_answered(Some(Err(Unavailable::NoAnswer(DEADLINE)))),
            WITHOUT_THE_BRANCH
        );
    }
}
