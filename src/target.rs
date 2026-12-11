pub mod command;
pub mod containers;
pub mod entries;
pub mod git_tmp;
pub mod paths;
pub mod worktrees;
pub mod worktrunk_trash;

use std::fmt;
use std::ops::Add;

use anstyle::Style;
use anyhow::Result;

use crate::display::{self, join_and};
use crate::plan;
use crate::progress::Progress;
use crate::prompt::{Applying, Launch, Prompt, Question};
use crate::run_record::LeftBehind;
use crate::screen::Render;
use crate::size::Size;
use crate::style::{self, Glyph};
use crate::term::Decision;

/// How the run prints each target's plan and outcome.
#[derive(Debug, Clone, Copy)]
pub struct View {
    pub width: usize,
    pub dry_run: bool,
    pub detail: Detail,
    /// The plan showed in the plan view, which has a header in place of the plan's title, and
    /// left no failed step in the scrollback for the summary to skip.
    pub plan_view: bool,
}

/// How much of each target the plan and the summary list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Detail {
    /// Each target on one line, without its items or command output.
    Short,
    /// Every item and command output, without worktree folders or the worktrees left alone.
    Items,
    /// Every item, each worktree's folder, and what the plan leaves alone: `--verbose`.
    Verbose,
}

/// A kind of thing balai cleans. A run plans it and lists the plan, then applies the plan and
/// sums up the outcome; a dry run stops after the listing.
pub trait Target {
    /// How the plan names the target when `--repo` leaves it out.
    fn name(&self) -> &str;
    /// Whether the target cleans inside repositories, which `--repo` limits; `--repo` leaves out
    /// every other target.
    fn in_repositories(&self) -> bool;
    /// Finds the candidates and measures their sizes.
    fn plan(&mut self, progress: &dyn Progress);
    /// The plan in sections, in the order balai prints them. A section a question asks about
    /// has the same heading at every width and detail.
    fn sections(&self, view: View) -> Vec<Section<'_>>;
    /// The plan as balai prints it on stdout.
    fn listing(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Printed(self.sections(view), view))
    }
    /// What `balai clean` would do with the plan, as clauses of the note after a dry run's
    /// listing; empty when it would do nothing.
    fn dry_run_work(&self) -> Vec<String>;
    /// The size of every candidate the plan lists, a lower bound when one has no size; `None`
    /// when it lists none.
    fn planned_size(&self) -> Option<Size>;
    /// How many questions `ask` asks at most.
    fn questions(&self) -> usize;
    /// Asks the target's questions and keeps the answers, removing nothing; asking again starts
    /// over.
    fn ask(&mut self, prompt: &mut dyn Prompt, launch: &mut dyn Launch) -> Result<()>;
    /// Removes what the answers allow, once every target is asked.
    fn apply(&mut self, applying: &mut dyn Applying);
    /// What the run removed and kept, and the steps that failed, for stdout after the questions.
    fn outcome(&self, view: View) -> Box<dyn Render + '_>;
    /// The Failed section of the plan and of the questions, after a blank line; nothing when
    /// no such step failed.
    fn failures_before_removal(&self) -> Box<dyn Render + '_>;
    /// The space the run freed, a lower bound when what it ran reports no size; `None` when it
    /// removed and ran nothing.
    fn freed(&self) -> Option<Size>;
    /// Whether a step failed, while planning or applying the plan.
    fn has_failed_steps(&self) -> bool;
    /// What the run record keeps of the target after the questions.
    fn left_behind(&self) -> LeftBehind;
}

/// A part of a target's plan: its heading, and the lines under it.
pub struct Section<'a> {
    pub heading: Heading,
    body: Box<Body<'a>>,
}

type Body<'a> = dyn Fn(&mut fmt::Formatter<'_>, Decision) -> fmt::Result + 'a;

/// A section's first line, and what the questions ask about the section.
// shortcut: a question finds its section by the heading's kind: a second of a kind is never marked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heading {
    /// The body holds the plan's first lines, which no blank line comes before.
    Title,
    /// The body holds every line, and no question asks about them.
    Plain,
    /// What a yes to the target's `Prompt::confirm` removes or runs.
    Action(Action),
    /// The reviews, which the target asks about one at a time with `Prompt::choose` and
    /// `Prompt::confirm_delete`.
    Reviews { count: usize, size: Size },
}

/// What a target removes or runs after a yes, such as `Remove 4 merged worktrees`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub verb: Verb,
    /// What the verb acts on, such as `4 merged worktrees` or `brew autoremove`.
    pub object: String,
    /// The size after the heading and after a yes, or why there is none yet.
    pub size: Option<String>,
    /// What follows the size in the plan alone, such as `and their 4 branches`.
    pub more: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Remove,
    CleanUp,
    Run,
    Prune,
}

impl Verb {
    fn word(self) -> &'static str {
        match self {
            Verb::Remove => "remove",
            Verb::CleanUp => "clean up",
            Verb::Run => "run",
            Verb::Prune => "prune",
        }
    }
}

impl Action {
    /// What a yes does, as the plan view says it once answered.
    pub fn accepted(&self) -> String {
        format!("Will {} {}", self.verb.word(), self.object)
    }

    /// What a no does, as the plan view says it once answered.
    pub fn declined(&self) -> String {
        match self.verb {
            Verb::Remove => format!("Will keep {}", self.object),
            verb => format!("Won't {} {}", verb.word(), self.object),
        }
    }

    /// The heading in the plan, which a dry run words as what it would do.
    fn planned(&self, dry_run: bool) -> String {
        let verb = self.verb.word();
        if dry_run {
            format!("Would {verb} {}", self.object)
        } else {
            format!("{} {}", display::sentence_case(verb), self.object)
        }
    }
}

impl Heading {
    /// Whether `question` asks about the section under this heading.
    pub fn is_asked_by(&self, question: Question) -> bool {
        match self {
            Heading::Title | Heading::Plain => false,
            Heading::Action(_) => matches!(question, Question::Confirm(_)),
            Heading::Reviews { .. } => {
                matches!(question, Question::Choose(..) | Question::ConfirmDelete(_))
            }
        }
    }
}

impl<'a> Section<'a> {
    pub fn new(
        heading: Heading,
        body: impl Fn(&mut fmt::Formatter<'_>, Decision) -> fmt::Result + 'a,
    ) -> Self {
        Self {
            heading,
            body: Box::new(body),
        }
    }

    /// The section as the plan prints it at `view`, with `mark` in place of its heading's own.
    pub fn lines(&self, view: View, mark: Option<(Glyph, Style)>) -> impl Render + '_ {
        SectionLines {
            section: self,
            view,
            mark,
        }
    }
}

struct SectionLines<'a> {
    section: &'a Section<'a>,
    view: View,
    mark: Option<(Glyph, Style)>,
}

impl Render for SectionLines<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let view = self.view;
        let (mark, heading, details) = match &self.section.heading {
            Heading::Title | Heading::Plain => return (self.section.body)(f, decision),
            Heading::Action(action) => {
                let details = action.size.iter().chain(&action.more);
                (
                    (style::DONE_MARK, style::DONE),
                    action.planned(view.dry_run),
                    details.map(String::as_str).collect::<Vec<_>>().join(" · "),
                )
            }
            Heading::Reviews { count, size } => {
                let worktrees = display::count(*count, "worktree");
                let heading = match view.detail {
                    Detail::Short if *count == 1 => format!("{worktrees} needs your decision"),
                    Detail::Short => format!("{worktrees} need your decision"),
                    Detail::Items | Detail::Verbose => format!("Decide on {worktrees}"),
                };
                (
                    (style::QUESTION_MARK, style::WARN),
                    heading,
                    size.to_string(),
                )
            }
        };
        plan::write_heading(
            f,
            decision,
            view.width,
            self.mark.unwrap_or(mark),
            &heading,
            &details,
        )?;
        (self.section.body)(f, decision)
    }
}

/// Sections as the plan prints them at a view: each after a blank line, but the title.
pub struct Printed<'a>(pub Vec<Section<'a>>, pub View);

impl Render for Printed<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        for section in &self.0 {
            if section.heading != Heading::Title {
                writeln!(f)?;
            }
            section.lines(self.1, None).render(f, decision)?;
        }
        Ok(())
    }
}

/// The targets a run plans, and the names of those `--repo` left out: with `limited`, every
/// target outside repositories sits out.
pub fn limit_to_repositories<'a>(
    targets: Vec<Box<dyn Target + 'a>>,
    limited: bool,
) -> (Vec<Box<dyn Target + 'a>>, Vec<String>) {
    let (kept, left_out): (Vec<_>, Vec<_>) = targets
        .into_iter()
        .partition(|target| !limited || target.in_repositories());
    let names = left_out
        .iter()
        .map(|target| target.name().to_owned())
        .collect();
    (kept, names)
}

/// How the interface names a built-in target: one candidate, many, and the target as a whole in a
/// sentence. A target a user adds goes by its config name.
pub struct Label {
    pub one: &'static str,
    pub many: &'static str,
    pub whole: &'static str,
}

pub fn label(name: &str) -> Option<Label> {
    let (one, many, whole) = match name {
        "worktrees" => ("merged worktree", "merged worktrees", "merged worktrees"),
        "worktrunk-trash" => (
            "worktree in Worktrunk's trash",
            "worktrees in Worktrunk's trash",
            "Worktrunk's removed worktrees",
        ),
        "git-tmp" => (
            "leftover git fetch file",
            "leftover git fetch files",
            "leftover git fetch files",
        ),
        "codex-tmp" => (
            "Codex temporary checkout",
            "Codex temporary checkouts",
            "Codex temporary checkouts",
        ),
        "t3-logs" => ("T3 Code log", "T3 Code logs", "T3 Code logs"),
        "tmp" => (
            "old temporary file",
            "old temporary files",
            "old temporary files",
        ),
        "brew-autoremove" => ("", "", "Homebrew packages nothing needs"),
        "mise-prune" => ("", "", "unused mise tool versions"),
        "containers" => ("", "", "stopped containers and unused images"),
        _ => return None,
    };
    Some(Label { one, many, whole })
}

/// The target as a whole in a sentence: its label, or the config name of a target a user adds.
pub fn whole(name: &str) -> String {
    label(name).map_or_else(|| name.to_owned(), |label| label.whole.to_owned())
}

/// The sum of the sizes the targets give, `None` when none gives one.
pub fn run_total(sizes: impl IntoIterator<Item = Option<Size>>) -> Option<Size> {
    sizes.into_iter().flatten().reduce(Add::add)
}

/// The line that ends the plan: the size of what every target lists; empty when it lists nothing.
pub struct PlanTotal(pub Option<Size>);

impl Render for PlanTotal {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let Some(size) = self.0 else {
            return Ok(());
        };
        let heading = decision.style(style::HEADING);
        let muted = decision.style(style::MUTED);
        writeln!(f)?;
        writeln!(f, "{heading}Total{heading:#}  {muted}{size}{muted:#}")
    }
}

/// The heading that starts the summary: `Cleanup complete`, or `Cleanup incomplete` when a step
/// failed.
pub struct Completion(pub bool);

impl Render for Completion {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let (role, text) = match self.0 {
            true => (style::FAIL_HEADING, "Cleanup incomplete"),
            false => (style::HEADING, "Cleanup complete"),
        };
        let role = decision.style(role);
        writeln!(f)?;
        writeln!(f, "{role}{text}{role:#}")
    }
}

/// The line that ends the summary: the space every target freed; empty when none freed any.
pub struct FreedTotal(pub Option<Size>);

impl Render for FreedTotal {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let Some(size) = self.0 else {
            return Ok(());
        };
        let heading = decision.style(style::HEADING);
        writeln!(f)?;
        writeln!(f, "{heading}Freed {size} in total.{heading:#}")
    }
}

/// The plan's section that names the targets `--repo` left out; none when it left out none.
pub fn left_out(names: &[String], width: usize) -> Option<Section<'_>> {
    (!names.is_empty()).then(|| {
        Section::new(Heading::Plain, move |f, decision| {
            let muted = decision.style(style::MUTED);
            let names: Vec<String> = names.iter().map(|name| whole(name)).collect();
            let line = format!("Not run with --repo: {}.", join_and(&names));
            for line in display::wrap(&line, width) {
                writeln!(f, "{muted}{line}{muted:#}")?;
            }
            Ok(())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Styled;

    struct Fake {
        name: &'static str,
        in_repositories: bool,
    }

    const fn exact(bytes: u64) -> Size {
        Size {
            bytes,
            is_lower_bound: false,
        }
    }

    fn render(value: &dyn Render) -> String {
        Styled::new(value, Decision::PLAIN).to_string()
    }

    impl Target for Fake {
        fn name(&self) -> &str {
            self.name
        }

        fn in_repositories(&self) -> bool {
            self.in_repositories
        }

        fn plan(&mut self, _: &dyn Progress) {}

        fn questions(&self) -> usize {
            0
        }

        fn sections(&self, _: View) -> Vec<Section<'_>> {
            Vec::new()
        }

        fn dry_run_work(&self) -> Vec<String> {
            Vec::new()
        }

        fn planned_size(&self) -> Option<Size> {
            None
        }

        fn ask(&mut self, _: &mut dyn Prompt, _: &mut dyn Launch) -> Result<()> {
            Ok(())
        }

        fn apply(&mut self, _: &mut dyn Applying) {}

        fn outcome(&self, _: View) -> Box<dyn Render + '_> {
            Box::new(String::new())
        }

        fn failures_before_removal(&self) -> Box<dyn Render + '_> {
            Box::new(String::new())
        }

        fn freed(&self) -> Option<Size> {
            None
        }

        fn has_failed_steps(&self) -> bool {
            false
        }

        fn left_behind(&self) -> LeftBehind {
            LeftBehind::default()
        }
    }

    fn targets() -> Vec<Box<dyn Target>> {
        [
            ("worktrees", true),
            ("Codex checkouts", false),
            ("Worktrunk trash", true),
            ("T3 Code logs", false),
        ]
        .into_iter()
        .map(|(name, in_repositories)| {
            Box::new(Fake {
                name,
                in_repositories,
            }) as Box<dyn Target>
        })
        .collect()
    }

    fn names(targets: &[Box<dyn Target>]) -> Vec<&str> {
        targets.iter().map(|target| target.name()).collect()
    }

    fn line(names: &[String], width: usize) -> String {
        render(&Printed(left_out(names, width).into_iter().collect(), VIEW))
    }

    const VIEW: View = View {
        width: 80,
        dry_run: false,
        detail: Detail::Short,
        plan_view: false,
    };

    fn logs() -> Action {
        Action {
            verb: Verb::Remove,
            object: "2 T3 Code logs".to_owned(),
            size: Some("1.2 kB".to_owned()),
            more: vec!["and their folder".to_owned()],
        }
    }

    fn brew() -> Action {
        Action {
            verb: Verb::Run,
            object: "brew autoremove".to_owned(),
            size: Some("size unknown until it runs".to_owned()),
            more: Vec::new(),
        }
    }

    fn sections() -> Vec<Section<'static>> {
        vec![
            Section::new(Heading::Title, |f, _| writeln!(f, "Clean")),
            Section::new(Heading::Action(logs()), |f, _| writeln!(f, "  ~/logs/a")),
            Section::new(
                Heading::Reviews {
                    count: 1,
                    size: exact(2_000),
                },
                |_, _| Ok(()),
            ),
            Section::new(Heading::Plain, |f, _| writeln!(f, "Couldn't check")),
        ]
    }

    #[test]
    fn the_plan_prints_each_section_after_a_blank_line_with_its_heading_over_its_body() {
        assert_eq!(
            render(&Printed(sections(), VIEW)),
            "Clean\n\
             \n\
             + Remove 2 T3 Code logs  1.2 kB · and their folder\n  ~/logs/a\n\
             \n\
             ? 1 worktree needs your decision  2.0 kB\n\
             \n\
             Couldn't check\n"
        );
    }

    #[test]
    fn a_dry_run_words_an_action_as_what_it_would_do() {
        let view = View {
            dry_run: true,
            ..VIEW
        };
        let sections = vec![Section::new(Heading::Action(brew()), |_, _| Ok(()))];

        assert_eq!(
            render(&Printed(sections, view)),
            "\n+ Would run brew autoremove  size unknown until it runs\n"
        );
    }

    #[test]
    fn the_reviews_heading_past_the_short_plan_says_decide() {
        let view = View {
            detail: Detail::Items,
            ..VIEW
        };
        let reviews = Heading::Reviews {
            count: 5,
            size: exact(2_000),
        };
        let sections = vec![Section::new(reviews, |f, _| writeln!(f, "  app  work"))];

        assert_eq!(
            render(&Printed(sections, view)),
            "\n? Decide on 5 worktrees  2.0 kB\n  app  work\n"
        );
    }

    #[test]
    fn a_section_takes_another_mark_in_place_of_its_own() {
        let section = Section::new(Heading::Action(brew()), |_, _| Ok(()));
        let marker = (style::SELECTED_MARK, style::SELECTED);

        assert_eq!(
            render(&section.lines(VIEW, Some(marker))),
            "> Run brew autoremove  size unknown until it runs\n"
        );
    }

    #[test]
    fn an_action_says_what_a_yes_and_a_no_do() {
        let stale = Action {
            verb: Verb::CleanUp,
            object: "git's records of deleted worktrees in 2 repositories".to_owned(),
            size: None,
            more: Vec::new(),
        };

        assert_eq!(logs().accepted(), "Will remove 2 T3 Code logs");
        assert_eq!(logs().declined(), "Will keep 2 T3 Code logs");
        assert_eq!(brew().accepted(), "Will run brew autoremove");
        assert_eq!(brew().declined(), "Won't run brew autoremove");
        assert_eq!(
            stale.declined(),
            "Won't clean up git's records of deleted worktrees in 2 repositories"
        );
    }

    #[test]
    fn without_repo_every_target_runs_and_none_is_named() {
        let (kept, left_out) = limit_to_repositories(targets(), false);

        assert_eq!(
            names(&kept),
            [
                "worktrees",
                "Codex checkouts",
                "Worktrunk trash",
                "T3 Code logs"
            ]
        );
        assert_eq!(line(&left_out, 80), "");
    }

    #[test]
    fn repo_keeps_the_targets_in_repositories_and_names_the_others() {
        let (kept, left_out) = limit_to_repositories(targets(), true);

        assert_eq!(names(&kept), ["worktrees", "Worktrunk trash"]);
        assert_eq!(
            line(&left_out, 80),
            "\nNot run with --repo: Codex checkouts and T3 Code logs.\n"
        );
        assert_eq!(
            line(&left_out, 30),
            "\nNot run with --repo: Codex\ncheckouts and T3 Code logs.\n"
        );
    }

    #[test]
    fn the_totals_of_measured_targets_add_their_sizes() {
        let sizes = [Some(exact(44_900_000)), None, Some(exact(1_200_000))];

        assert_eq!(render(&PlanTotal(run_total(sizes))), "\nTotal  46.1 MB\n");
        assert_eq!(
            render(&FreedTotal(run_total(sizes))),
            "\nFreed 46.1 MB in total.\n"
        );
    }

    #[test]
    fn a_target_without_a_size_makes_the_totals_a_lower_bound() {
        let sizes = [Some(exact(44_900_000)), Some(Size::UNKNOWN)];

        assert_eq!(
            render(&PlanTotal(run_total(sizes))),
            "\nTotal  at least 44.9 MB\n"
        );
        assert_eq!(
            render(&FreedTotal(run_total(sizes))),
            "\nFreed at least 44.9 MB in total.\n"
        );
    }

    #[test]
    fn with_no_target_listing_or_freeing_anything_there_is_no_total() {
        assert_eq!(run_total([None, None]), None);
        assert_eq!(render(&PlanTotal(None)), "");
        assert_eq!(render(&FreedTotal(None)), "");
    }

    #[test]
    fn a_single_target_gives_the_run_total() {
        assert_eq!(
            run_total([Some(exact(44_900_000)), None]),
            Some(exact(44_900_000))
        );
    }

    #[test]
    fn targets_without_a_size_alone_give_a_lower_bound() {
        let total = run_total([Some(Size::UNKNOWN), None, Some(Size::UNKNOWN)]);

        assert_eq!(total, Some(Size::UNKNOWN));
        assert_eq!(render(&PlanTotal(total)), "\nTotal  at least 0 B\n");
        assert_eq!(
            render(&FreedTotal(total)),
            "\nFreed at least 0 B in total.\n"
        );
    }

    #[test]
    fn the_totals_are_bold_with_the_plan_size_faint() {
        let total = Some(exact(2_000));
        let colour = Decision {
            colour: true,
            unicode: false,
        };

        assert_eq!(
            Styled::new(&PlanTotal(total), colour).to_string(),
            "\n\x1b[1mTotal\x1b[0m  \x1b[2m2.0 kB\x1b[0m\n"
        );
        assert_eq!(
            Styled::new(&FreedTotal(total), colour).to_string(),
            "\n\x1b[1mFreed 2.0 kB in total.\x1b[0m\n"
        );
    }
}
