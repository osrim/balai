use std::fmt;
use std::mem;
use std::ops::Add;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::Result;

use super::{Detail, Part, PlansOn, Section, Target, Title, View};
use crate::config::{Config, ScanFolder};
use crate::detached;
use crate::gh;
use crate::merged::PullRequests;
use crate::plan::{self, Candidate, Failed, Listing, Plan};
use crate::progress::Progress;
use crate::prompt::{Applying, Launch, Prompt};
use crate::removal::{self, Summary};
use crate::review;
use crate::run_record::{Held, LeftBehind, Reason};
use crate::screen::Render;
use crate::size::Size;
use crate::style;
use crate::term::Decision;
use crate::worktrees::Discovery;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The linked worktrees under the scan folders: merged ones to remove, and reviews to ask about.
pub struct Worktrees<'a> {
    scan_folders: &'a [ScanFolder],
    idle_days: u32,
    confirm_delete: bool,
    fetches: bool,
    /// Looks up pull requests with gh; without it, judges from local Git state alone.
    looks_up_pull_requests: bool,
    /// The config file balai read, which a scan folder hint names.
    config_path: &'a Path,
    home: &'a Path,
    /// Taken by the plan.
    discovery: Discovery,
    plan: Plan,
    answers: Answers,
    summary: Summary,
    part: Part,
}

impl<'a> Worktrees<'a> {
    pub fn new(
        config: &'a Config,
        config_path: &'a Path,
        home: &'a Path,
        discovery: Discovery,
        part: Part,
    ) -> Self {
        let worktrees = &config.targets.worktrees;
        Self {
            scan_folders: &config.scan_folders,
            idle_days: worktrees.idle_days,
            confirm_delete: worktrees.confirm_delete,
            fetches: match part {
                Part::Asked => true,
                Part::Unasked => worktrees.unattended_fetch,
                Part::Held => false,
            },
            looks_up_pull_requests: part != Part::Held,
            config_path,
            home,
            discovery,
            plan: Plan::default(),
            answers: Answers::default(),
            summary: Summary::default(),
            part,
        }
    }
}

impl Target for Worktrees<'_> {
    fn name(&self) -> &str {
        "worktrees"
    }

    fn in_repositories(&self) -> bool {
        true
    }

    fn plans_on(&self) -> PlansOn {
        PlansOn::Caller
    }

    fn plan(&mut self, progress: &dyn Progress) {
        let cutoff = SystemTime::now()
            .checked_sub(DAY * self.idle_days)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let deadline = detached::deadline();
        self.plan = crate::worktrees::plan(
            mem::take(&mut self.discovery),
            self.scan_folders,
            cutoff,
            self.home,
            self.fetches.then_some(deadline),
            self.looks_up_pull_requests
                .then_some(&mut gh::Cli { deadline } as &mut dyn PullRequests),
            progress,
        );
    }

    fn sections(&self, view: View) -> Vec<Section<'_>> {
        let listing = Listing {
            plan: &self.plan,
            home: self.home,
            scan_folders: self.scan_folders,
            config: self.config_path,
            idle_days: self.idle_days,
            width: view.width,
            dry_run: view.dry_run,
            detail: view.detail,
        };
        listing.sections()
    }

    fn title(&self) -> Title {
        Title {
            name: super::title(self.name()),
            detail: self.plan.detail(self.home),
        }
    }

    fn ask(&mut self, prompt: &mut dyn Prompt, launch: &mut dyn Launch) -> Result<()> {
        self.summary = Summary::for_plan(&self.plan);
        let asked = if self.part == Part::Asked {
            ask(
                &self.plan,
                self.home,
                self.confirm_delete,
                prompt,
                launch,
                &mut self.summary,
            )
        } else {
            removal::ask(&self.plan, prompt, &mut self.summary).map(|remove_merged| Answers {
                remove_merged,
                reviews: review::Answers::default(),
            })
        };
        self.answers = asked?;
        Ok(())
    }

    fn apply(&mut self, applying: &mut dyn Applying) {
        let answers = mem::take(&mut self.answers);
        remove(&self.plan, self.home, answers, applying, &mut self.summary);
    }

    fn result(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Outcome {
            worktrees: self,
            width: view.width,
            detail: view.detail,
        })
    }

    fn failed(&self) -> Failed<'_> {
        let plan = &self.plan;
        Failed {
            unanswered: &plan.unanswered,
            default_branches: &plan.default_branches,
            failures: &plan.failures,
            then: self.summary.failures(),
            repositories: plan.repositories(),
            home: self.home,
        }
    }

    fn planned_size(&self) -> Option<Size> {
        let plan = &self.plan;
        plan.to_remove
            .iter()
            .chain(plan.reviews.iter().map(|review| &review.candidate))
            .map(|candidate| candidate.size)
            .reduce(Add::add)
    }

    fn freed(&self) -> Option<Size> {
        (self.summary.removed() > 0).then_some(self.summary.freed())
    }

    fn left_behind(&self) -> LeftBehind {
        let (plan, summary, home) = (&self.plan, &self.summary, self.home);
        let left_in_place =
            |candidates: &mut dyn Iterator<Item = &Candidate>, reason| -> Vec<Held> {
                candidates
                    .filter(|candidate| summary.left_in_place(candidate))
                    .map(|candidate| {
                        Held::path(
                            self.name(),
                            &candidate.identity.path,
                            candidate.size,
                            reason,
                        )
                    })
                    .collect()
            };
        let held = left_in_place(&mut plan.to_remove.iter(), Reason::AnsweredNo);
        let kept_review = if self.part == Part::Asked {
            Reason::AnsweredNo
        } else {
            Reason::KeptUnattended
        };
        LeftBehind {
            failed_steps: self.failed().steps(),
            skipped_checks: plan
                .skipped_checks
                .iter()
                .map(|check| check.cause(home))
                .collect(),
            reviews: left_in_place(
                &mut plan.reviews.iter().map(|review| &review.candidate),
                kept_review,
            ),
            held,
        }
    }
}

/// The answers to the merged question and to the reviews.
#[derive(Default)]
pub struct Answers {
    remove_merged: bool,
    reviews: review::Answers,
}

/// Asks the merged question, then about each review; removes nothing.
pub fn ask(
    plan: &Plan,
    home: &Path,
    confirm_delete: bool,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
    summary: &mut Summary,
) -> Result<Answers> {
    let remove_merged = removal::ask(plan, prompt, summary)?;
    let reviews = review::ask_each(
        plan,
        remove_merged,
        confirm_delete,
        home,
        prompt,
        launch,
        summary,
    )?;
    Ok(Answers {
        remove_merged,
        reviews,
    })
}

/// Removes what the answers allow: the merged worktrees, then the reviews answered Delete.
pub fn remove(
    plan: &Plan,
    home: &Path,
    answers: Answers,
    applying: &mut dyn Applying,
    summary: &mut Summary,
) {
    let removes =
        (answers.remove_merged && !plan.to_remove.is_empty()) || answers.reviews.deletes();
    if answers.remove_merged {
        removal::run(plan, home, applying, summary);
    }
    review::apply(plan, home, answers.reviews, applying, summary);
    if removes {
        applying.progress().end(summary.row());
    }
}

struct Outcome<'a> {
    worktrees: &'a Worktrees<'a>,
    width: usize,
    detail: Detail,
}

impl Render for Outcome<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let Worktrees {
            plan,
            summary,
            home,
            idle_days,
            ..
        } = self.worktrees;
        removal::Report {
            summary,
            repositories: &plan.repositories(),
            home,
            width: self.width,
            detail: self.detail,
        }
        .render(f, decision)?;
        let muted = |mark| (mark, style::MUTED);
        if plan.seen.active > 0 {
            let recent = format!(
                "Kept {} used in the last {}",
                plan.seen.active,
                plan::idle_period(*idle_days)
            );
            plan::write_row(
                f,
                decision,
                self.width,
                muted(style::KEPT_MARK),
                &recent,
                "",
            )?;
        }
        if !plan.skipped.is_empty() {
            let left_alone = format!("Left {} alone", plan.skipped.len());
            plan::write_row(
                f,
                decision,
                self.width,
                muted(style::SKIP_MARK),
                &left_alone,
                "",
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::config;
    use crate::display;
    use crate::prompt::Choice;
    use crate::screen::Styled;
    use crate::test_support::{
        Fixture, Launched, Reply, Script, answer_then_apply, commit, git, text,
    };

    fn adapter<'a>(config: &'a Config, fixture: &'a Fixture, part: Part) -> Worktrees<'a> {
        Worktrees {
            plan: fixture.plan(),
            ..Worktrees::new(
                config,
                Path::new("/unread/config.toml"),
                &fixture.home,
                Discovery::default(),
                part,
            )
        }
    }

    fn two_merged_and_three_reviews(fixture: &Fixture) {
        fixture.worktree("merged-one");
        fixture.worktree("merged-two");
        for name in ["first", "second", "third"] {
            let worktree = fixture.worktree(name);
            commit(&worktree, &format!("{name}.txt"), name);
        }
    }

    fn held(candidates: &[&Candidate], reason: Reason) -> Vec<Held> {
        candidates
            .iter()
            .map(|candidate| Held {
                target: "worktrees".to_owned(),
                candidate: text(&candidate.identity.path),
                size: candidate.size,
                reason,
            })
            .collect()
    }

    fn merged(worktrees: &Worktrees) -> Vec<Held> {
        held(
            &worktrees.plan.to_remove.iter().collect::<Vec<_>>(),
            Reason::AnsweredNo,
        )
    }

    fn reviews<'a>(worktrees: &'a Worktrees, indexes: &[usize]) -> Vec<&'a Candidate> {
        indexes
            .iter()
            .map(|&index| &worktrees.plan.reviews[index].candidate)
            .collect()
    }

    #[test]
    fn a_no_and_one_deleted_review_leave_the_merged_worktrees_and_the_kept_reviews_behind() {
        let fixture = Fixture::new();
        two_merged_and_three_reviews(&fixture);
        let config = config::defaults(&fixture.home);
        let mut worktrees = adapter(&config, &fixture, Part::Asked);

        let (script, asked) = answer_then_apply(
            &mut worktrees,
            vec![
                Reply::No,
                Reply::Pick(Choice::Keep),
                Reply::Pick(Choice::Delete),
                Reply::Yes,
                Reply::Pick(Choice::Keep),
            ],
        );

        asked.unwrap();
        assert!(script.is_done(), "the script has replies left");
        let left = worktrees.left_behind();
        let kept = reviews(&worktrees, &[0, 2]);
        assert_eq!(left.held.len(), 2);
        assert_eq!(left.held, merged(&worktrees));
        assert_eq!(left.reviews, held(&kept, Reason::AnsweredNo));
        assert_eq!(left.failed_steps, Vec::<String>::new());
        let deleted = &worktrees.plan.reviews[1].candidate;
        assert!(!deleted.identity.path.exists());
        assert_eq!(worktrees.freed(), Some(deleted.size));
        assert!(!worktrees.has_failed_steps());
        let view = View {
            width: 80,
            dry_run: false,
            detail: Detail::Verbose,
            plan_view: false,
        };
        let outcome = Styled::new(&*worktrees.outcome(view), Decision::PLAIN).to_string();
        let folders = |candidates: &[&Candidate]| -> String {
            candidates
                .iter()
                .map(|candidate| {
                    let folder = display::folder(&candidate.identity.path, &fixture.home);
                    format!("    {folder}\n")
                })
                .collect()
        };
        let expected = format!(
            "  - Kept 2 merged\n{}  - Kept 2 you decided on\n{}",
            folders(&worktrees.plan.to_remove.iter().collect::<Vec<_>>()),
            folders(&kept)
        );
        assert!(outcome.ends_with(&expected), "{outcome}");
    }

    #[test]
    fn a_merged_worktree_that_changed_since_the_plan_is_a_failed_step_and_not_held() {
        let fixture = Fixture::new();
        let changed = fixture.worktree("first");
        fixture.worktree("second");
        let config = config::defaults(&fixture.home);
        let mut worktrees = adapter(&config, &fixture, Part::Asked);
        git(&changed, &["switch", "-q", "-c", "other"]);

        answer_then_apply(&mut worktrees, vec![Reply::Yes])
            .1
            .unwrap();

        assert!(changed.exists());
        let left = worktrees.left_behind();
        assert_eq!(left.held, Vec::new());
        assert_eq!(left.failed_steps.len(), 1, "{:?}", left.failed_steps);
        assert!(
            left.failed_steps[0].starts_with("app first: "),
            "{:?}",
            left.failed_steps
        );
        assert!(worktrees.has_failed_steps());
    }

    #[test]
    fn a_review_whose_card_cant_be_read_is_a_failed_step_and_not_a_kept_review() {
        let fixture = Fixture::new();
        for name in ["first", "second"] {
            let worktree = fixture.worktree(name);
            commit(&worktree, &format!("{name}.txt"), name);
        }
        let config = config::defaults(&fixture.home);
        let mut worktrees = adapter(&config, &fixture, Part::Asked);
        let unreadable = worktrees.plan.reviews[0].candidate.identity.path.clone();
        let head = git(&unreadable, &["rev-parse", "--git-path", "HEAD"]);
        fs::write(unreadable.join(head.trim()), "not a ref\n").unwrap();

        answer_then_apply(&mut worktrees, vec![Reply::Pick(Choice::Keep)])
            .1
            .unwrap();

        let left = worktrees.left_behind();
        assert_eq!(
            left.reviews,
            held(&reviews(&worktrees, &[1]), Reason::AnsweredNo)
        );
        assert_eq!(left.failed_steps.len(), 1, "{:?}", left.failed_steps);
        assert!(
            left.failed_steps[0].starts_with("app first: "),
            "{:?}",
            left.failed_steps
        );
    }

    #[test]
    fn an_unattended_yes_holds_no_merged_worktree_and_keeps_every_review() {
        let fixture = Fixture::new();
        two_merged_and_three_reviews(&fixture);
        let config = config::defaults(&fixture.home);
        let mut worktrees = adapter(&config, &fixture, Part::Unasked);

        let (script, asked) = answer_then_apply(&mut worktrees, vec![Reply::Yes]);

        asked.unwrap();
        assert!(script.is_done(), "the script has replies left");
        let left = worktrees.left_behind();
        assert_eq!(left.held, Vec::new());
        assert_eq!(
            left.reviews,
            held(&reviews(&worktrees, &[0, 1, 2]), Reason::KeptUnattended)
        );
    }

    /// A merged worktree and a review that a second repository lists at the merged one's folder.
    fn merged_and_review_at_one_folder<'a>(
        fixture: &'a Fixture,
        part: Part,
        config: &'a Config,
    ) -> Worktrees<'a> {
        fixture.worktree("merged");
        let review = fixture.worktree("review");
        commit(&review, "review.txt", "review");
        let mut worktrees = adapter(config, fixture, part);
        let shared = worktrees.plan.to_remove[0].identity.path.clone();
        let identity = &mut worktrees.plan.reviews[0].candidate.identity;
        identity.path = shared;
        identity.repo = fixture.home.join("projects/api");
        worktrees
    }

    fn verbose_outcome(worktrees: &Worktrees) -> String {
        let view = View {
            width: 80,
            dry_run: false,
            detail: Detail::Verbose,
            plan_view: false,
        };
        Styled::new(&*worktrees.outcome(view), Decision::PLAIN).to_string()
    }

    #[test]
    fn a_review_at_a_removed_merged_worktree_s_folder_is_counted_kept_but_neither_listed_nor_recorded()
     {
        let fixture = Fixture::new();
        let config = config::defaults(&fixture.home);
        let mut worktrees = merged_and_review_at_one_folder(&fixture, Part::Unasked, &config);

        answer_then_apply(&mut worktrees, vec![Reply::Yes])
            .1
            .unwrap();

        let left = worktrees.left_behind();
        assert_eq!(left.held, Vec::new());
        assert_eq!(left.reviews, Vec::new());
        let outcome = verbose_outcome(&worktrees);
        assert!(outcome.ends_with("\n  - Kept 1 undecided\n"), "{outcome}");
    }

    #[test]
    fn an_unreadable_review_at_a_merged_worktree_s_folder_unlists_it_but_the_record_holds_it() {
        let fixture = Fixture::new();
        let config = config::defaults(&fixture.home);
        let mut worktrees = merged_and_review_at_one_folder(&fixture, Part::Asked, &config);
        let shared = worktrees.plan.to_remove[0].identity.path.clone();
        let head = git(&shared, &["rev-parse", "--git-path", "HEAD"]);
        fs::write(shared.join(head.trim()), "not a ref\n").unwrap();

        answer_then_apply(&mut worktrees, vec![Reply::No])
            .1
            .unwrap();

        let left = worktrees.left_behind();
        assert_eq!(left.held, merged(&worktrees));
        assert_eq!(left.reviews, Vec::new());
        assert_eq!(left.failed_steps.len(), 1, "{:?}", left.failed_steps);
        let outcome = verbose_outcome(&worktrees);
        assert!(
            outcome.contains("\n  - Kept 1 merged\n  x api review: "),
            "{outcome}"
        );
    }

    #[test]
    fn an_unattended_no_holds_every_merged_worktree() {
        let fixture = Fixture::new();
        two_merged_and_three_reviews(&fixture);
        let config = config::defaults(&fixture.home);
        let mut worktrees = adapter(&config, &fixture, Part::Unasked);

        answer_then_apply(&mut worktrees, vec![Reply::No])
            .1
            .unwrap();

        let left = worktrees.left_behind();
        assert_eq!(left.held.len(), 2);
        assert_eq!(left.held, merged(&worktrees));
        assert_eq!(worktrees.freed(), None);
    }

    #[test]
    fn a_held_worktrees_target_neither_fetches_nor_looks_up_pull_requests() {
        let fixture = Fixture::new();
        let mut config = config::defaults(&fixture.home);
        config.targets.worktrees.unattended_fetch = true;

        let worktrees = adapter(&config, &fixture, Part::Held);

        assert!(!worktrees.fetches);
        assert!(!worktrees.looks_up_pull_requests);
    }

    #[test]
    fn an_unasked_worktrees_target_fetches_only_with_unattended_fetch() {
        let fixture = Fixture::new();
        let mut config = config::defaults(&fixture.home);

        let without = adapter(&config, &fixture, Part::Unasked);
        assert!(!without.fetches);
        assert!(without.looks_up_pull_requests);

        config.targets.worktrees.unattended_fetch = true;
        let with = adapter(&config, &fixture, Part::Unasked);
        assert!(with.fetches);
        assert!(with.looks_up_pull_requests);
    }

    #[test]
    fn an_asked_worktrees_target_fetches_and_looks_up_pull_requests() {
        let fixture = Fixture::new();
        let config = config::defaults(&fixture.home);

        let worktrees = adapter(&config, &fixture, Part::Asked);

        assert!(worktrees.fetches);
        assert!(worktrees.looks_up_pull_requests);
    }

    #[test]
    fn asking_again_starts_over_so_a_review_deleted_then_kept_is_left_behind() {
        let fixture = Fixture::new();
        let worktree = fixture.worktree("feature");
        commit(&worktree, "feature.txt", "feature");
        let config = config::defaults(&fixture.home);
        let mut worktrees = adapter(&config, &fixture, Part::Asked);
        let mut first = Script::new([Reply::Pick(Choice::Delete), Reply::Yes]);
        worktrees.ask(&mut first, &mut Launched::default()).unwrap();

        answer_then_apply(&mut worktrees, vec![Reply::Pick(Choice::Keep)])
            .1
            .unwrap();

        assert!(worktree.exists());
        assert_eq!(
            worktrees.left_behind().reviews,
            held(&reviews(&worktrees, &[0]), Reason::AnsweredNo)
        );
        assert_eq!(worktrees.freed(), None);
    }
}
