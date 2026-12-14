pub mod command;
pub mod containers;
pub mod entries;
pub mod git_tmp;
pub mod paths;
pub mod worktrees;
pub mod worktrunk_trash;

use std::fmt;
use std::ops::Add;
use std::thread;

use anstyle::Style;
use anyhow::Result;

use crate::display::{self, join_and};
use crate::plan::{self, Failed};
use crate::progress::{Ordered, Progress};
use crate::prompt::{Applying, Launch, Prompt, Question};
use crate::run_record::LeftBehind;
use crate::screen::{Render, Styled};
use crate::size::Size;
use crate::style::{self, Glyph};
use crate::term::Decision;

/// How the run prints each target's plan and outcome.
#[derive(Debug, Clone, Copy)]
pub struct View {
    pub width: usize,
    pub dry_run: bool,
    pub detail: Detail,
    /// The plan showed in the plan view. The worktrees plan reads it to leave out its title, as
    /// the plan view has a header, and `Target::outcome` reads it to repeat the plan's failed
    /// steps, as the plan view left none in the scrollback.
    pub plan_view: bool,
}

/// The columns a group's rows sit in from its heading.
pub const INDENT: &str = "  ";

impl View {
    /// The view of the rows under a group's heading, which sit `INDENT` columns in.
    pub fn inner(self) -> Self {
        Self {
            width: self.width.saturating_sub(INDENT.len()),
            ..self
        }
    }
}

/// A plan row's verb: `Would keep` in a dry run, `Keep` otherwise.
pub fn planned(dry_run: bool, verb: &str) -> String {
    match dry_run {
        true => format!("Would {verb}"),
        false => display::sentence_case(verb),
    }
}

/// A target's part in a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// The run asks the target's questions.
    Asked,
    /// An automatic run removes what needs no answer and keeps the rest.
    Unasked,
    /// An automatic run plans it only for the run record, which holds its candidates.
    Held,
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

/// The thread `plan_all` plans a target on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PlansOn {
    /// The caller's thread, with live progress.
    Caller,
    /// A thread of its own, for a target that mostly waits on external programs.
    OwnThread,
    /// One thread for every local filesystem target, which plan in turn.
    #[default]
    SharedThread,
}

/// A kind of thing balai cleans. A run plans it and lists the plan, then applies the plan and
/// sums up the outcome; a dry run stops after the listing.
pub trait Target: Send {
    /// The target's key in the config and in `label`.
    fn name(&self) -> &str;
    /// Whether the target cleans inside repositories, which `--repo` limits; `--repo` leaves out
    /// every other target.
    fn in_repositories(&self) -> bool;
    fn plans_on(&self) -> PlansOn {
        PlansOn::SharedThread
    }
    /// The heading over the target's rows in the plan and the summary.
    fn title(&self) -> Title {
        Title {
            name: title(self.name()),
            detail: None,
        }
    }
    /// Finds the candidates and measures their sizes.
    fn plan(&mut self, progress: &dyn Progress);
    /// The plan's rows in sections, in the order balai prints them, at the width under the
    /// target's heading. A section a question asks about has the same heading at every width and
    /// detail.
    fn sections(&self, view: View) -> Vec<Section<'_>>;
    /// The plan as balai prints it on stdout: the target's heading over its rows.
    fn listing(&self, view: View) -> Box<dyn Render + '_> {
        let rows = Printed(self.sections(view.inner()), view.inner());
        Box::new(Group::new(self.title(), view.width, rows))
    }
    /// The size of every candidate the plan lists, a lower bound when one has no size; `None`
    /// when it lists none.
    fn planned_size(&self) -> Option<Size>;
    /// Asks the target's questions and keeps the answers, removing nothing; asking again starts
    /// over.
    fn ask(&mut self, prompt: &mut dyn Prompt, launch: &mut dyn Launch) -> Result<()>;
    /// Removes what the answers allow, once every target is asked.
    fn apply(&mut self, applying: &mut dyn Applying);
    /// What the run removed and kept as rows, without the steps that failed.
    fn result(&self, view: View) -> Box<dyn Render + '_>;
    /// The steps that failed so far: the plan's in `unanswered` and `failures`, those of the
    /// questions and the removal in `then`.
    fn failed(&self) -> Failed<'_>;
    /// The target's heading over the result and the steps that failed, for stdout after the
    /// questions. The plan's failed steps are among them only after the plan view.
    fn outcome(&self, view: View) -> Box<dyn Render + '_> {
        let (skipped, failed) = if view.plan_view {
            let sections = self.sections(view.inner());
            let skipped = sections
                .into_iter()
                .filter(|section| matches!(section.heading, Heading::Skipped))
                .collect();
            (skipped, self.failed())
        } else {
            (Vec::new(), self.failed().after_the_plan())
        };
        let rows = Outcome(
            self.result(view.inner()),
            Printed(skipped, view.inner()),
            failed,
        );
        Box::new(Group::new(self.title(), view.width, rows))
    }
    /// The space the run freed, a lower bound when what it ran reports no size; `None` when it
    /// removed and ran nothing.
    fn freed(&self) -> Option<Size>;
    /// Whether a step failed, while planning or applying the plan.
    fn has_failed_steps(&self) -> bool {
        !self.failed().is_empty()
    }
    /// What the run record keeps of the target after the questions.
    fn left_behind(&self) -> LeftBehind;
}

/// A target's result, then after the plan view its skipped checks, then its failed steps.
struct Outcome<'a>(Box<dyn Render + 'a>, Printed<'a>, Failed<'a>);

impl Render for Outcome<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        self.0.render(f, decision)?;
        self.1.render(f, decision)?;
        self.2.render(f, decision)
    }
}

/// Plans each target on the thread its `plans_on` names, in its own progress slot.
pub fn plan_all(targets: Vec<&mut Box<dyn Target + '_>>, progress: &dyn Progress) {
    let ordered = Ordered::new(progress, targets.len());
    let plan = |index: usize, target: &mut Box<dyn Target + '_>| {
        target.plan(&ordered.slot(index));
        ordered.complete(index);
    };
    let mut on_caller = Vec::new();
    let mut on_shared_thread = Vec::new();
    thread::scope(|scope| {
        for (index, target) in targets.into_iter().enumerate() {
            match target.plans_on() {
                PlansOn::Caller => on_caller.push((index, target)),
                PlansOn::OwnThread => {
                    scope.spawn(move || plan(index, target));
                }
                PlansOn::SharedThread => on_shared_thread.push((index, target)),
            }
        }
        if !on_shared_thread.is_empty() {
            scope.spawn(move || {
                for (index, target) in on_shared_thread {
                    plan(index, target);
                }
            });
        }
        for (index, target) in on_caller {
            plan(index, target);
        }
    });
}

/// How many questions a target with these sections asks at most: one for each action, and one
/// for each review when the run asks about reviews.
pub fn questions(sections: &[Section<'_>], asks_reviews: bool) -> usize {
    sections
        .iter()
        .map(|section| match section.heading {
            Heading::Plain | Heading::Skipped => 0,
            Heading::Action(_) => 1,
            Heading::Reviews { count, .. } if asks_reviews => count,
            Heading::Reviews { .. } => 0,
        })
        .sum()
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
    /// The body holds every line, and no question asks about them.
    Plain,
    /// Like `Plain`: the checks the plan skipped, which the summary repeats after the plan view.
    Skipped,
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
        format!("{} {}", planned(dry_run, self.verb.word()), self.object)
    }
}

impl Heading {
    /// Whether `question` asks about the section under this heading.
    pub fn is_asked_by(&self, question: Question) -> bool {
        match self {
            Heading::Plain | Heading::Skipped => false,
            Heading::Action(_) => matches!(question, Question::Confirm(_)),
            Heading::Reviews { .. } => {
                matches!(question, Question::Choose(..) | Question::ConfirmDelete(..))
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
            Heading::Plain | Heading::Skipped => return (self.section.body)(f, decision),
            Heading::Action(action) => {
                let details = action.size.iter().chain(&action.more);
                (
                    (style::DONE_MARK, style::DONE),
                    action.planned(view.dry_run),
                    details.map(String::as_str).collect::<Vec<_>>().join(" · "),
                )
            }
            Heading::Reviews { count, size } => {
                let heading = match view.detail {
                    Detail::Short if *count == 1 => format!("{count} needs your decision"),
                    Detail::Short => format!("{count} need your decision"),
                    Detail::Items | Detail::Verbose => format!("Decide on {count}"),
                };
                (
                    (style::QUESTION_MARK, style::WARN),
                    heading,
                    size.to_string(),
                )
            }
        };
        plan::write_row(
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

/// Sections as the plan prints them at a view, one after the other.
pub struct Printed<'a>(pub Vec<Section<'a>>, pub View);

impl Render for Printed<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        for section in &self.0 {
            section.lines(self.1, None).render(f, decision)?;
        }
        Ok(())
    }
}

/// The heading of a group of rows: a target's name, and faint context after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Title {
    pub name: String,
    pub detail: Option<String>,
}

impl Title {
    /// The heading at `width` columns; context that doesn't fit after the name goes under it.
    pub fn line(&self, width: usize) -> impl Render + '_ {
        TitleLine { title: self, width }
    }
}

struct TitleLine<'a> {
    title: &'a Title,
    width: usize,
}

impl Render for TitleLine<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let bold = decision.style(style::HEADING);
        let muted = decision.style(style::MUTED);
        let name = &self.title.name;
        write!(f, "{bold}{name}{bold:#}")?;
        let Some(detail) = &self.title.detail else {
            return writeln!(f);
        };
        let length = name.chars().count() + INDENT.len() + detail.chars().count();
        if length <= self.width {
            return writeln!(f, "{INDENT}{muted}{detail}{muted:#}");
        }
        writeln!(f)?;
        for line in display::wrap(detail, self.width.saturating_sub(INDENT.len())) {
            writeln!(f, "{INDENT}{muted}{line}{muted:#}")?;
        }
        Ok(())
    }
}

/// A heading over rows that sit `INDENT` columns in, after a blank line; nothing without rows.
pub struct Group<'a> {
    title: Title,
    width: usize,
    rows: Box<dyn Render + 'a>,
}

impl<'a> Group<'a> {
    /// The group of `rows`, which lay out at the width under the heading.
    pub fn new(title: Title, width: usize, rows: impl Render + 'a) -> Self {
        Self {
            title,
            width,
            rows: Box::new(rows),
        }
    }
}

impl Render for Group<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let rows = Styled::new(&*self.rows, decision).to_string();
        if rows.is_empty() {
            return Ok(());
        }
        writeln!(f)?;
        self.title.line(self.width).render(f, decision)?;
        for line in rows.lines() {
            match line.is_empty() {
                true => writeln!(f)?,
                false => writeln!(f, "{INDENT}{line}")?,
            }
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
    /// The heading over the target's rows.
    pub title: &'static str,
}

pub fn label(name: &str) -> Option<Label> {
    let (one, many, whole, title) = match name {
        "worktrees" => (
            "merged worktree",
            "merged worktrees",
            "merged worktrees",
            "Worktrees",
        ),
        "worktrunk-trash" => (
            "worktree in Worktrunk's trash",
            "worktrees in Worktrunk's trash",
            "Worktrunk's removed worktrees",
            "Worktrunk trash",
        ),
        "git-tmp" => (
            "leftover git fetch file",
            "leftover git fetch files",
            "leftover git fetch files",
            "Leftover git fetch files",
        ),
        "codex-tmp" => (
            "Codex temporary checkout",
            "Codex temporary checkouts",
            "Codex temporary checkouts",
            "Codex temporary checkouts",
        ),
        "t3-logs" => (
            "T3 Code log",
            "T3 Code logs",
            "T3 Code logs",
            "T3 Code logs",
        ),
        "tmp" => (
            "old temporary file",
            "old temporary files",
            "old temporary files",
            "Old temporary files",
        ),
        "brew-autoremove" => ("", "", "Homebrew packages nothing needs", "Homebrew"),
        "mise-prune" => ("", "", "unused mise tool versions", "mise"),
        "containers" => ("", "", "stopped containers and unused images", "Containers"),
        _ => return None,
    };
    Some(Label {
        one,
        many,
        whole,
        title,
    })
}

/// The heading over a target's rows: its label's, or the config name of a target a user adds.
pub fn title(name: &str) -> String {
    label(name).map_or_else(|| name.to_owned(), |label| label.title.to_owned())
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

/// The line that ends the summary: the bytes every target freed; empty when none freed any or
/// balai measured none of what they freed.
pub struct FreedTotal(pub Option<Size>);

impl Render for FreedTotal {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let Some(size) = self.0.and_then(Size::measured) else {
            return Ok(());
        };
        let heading = decision.style(style::HEADING);
        let muted = decision.style(style::MUTED);
        writeln!(f)?;
        writeln!(f, "{heading}Freed{heading:#}  {muted}{size}{muted:#}")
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
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, ThreadId};

    use super::*;
    use crate::plan::{Failure, Step};
    use crate::screen::Styled;

    #[derive(Default)]
    struct Fake {
        name: &'static str,
        in_repositories: bool,
        plans_on: PlansOn,
        plan_failures: Vec<Failure>,
        removal_failures: Vec<Failure>,
        /// The row of a check the plan skipped.
        skipped: Option<&'static str>,
        /// Each planned target's name and the thread it planned on.
        planned_on: Arc<Mutex<Vec<(&'static str, ThreadId)>>>,
    }

    fn failure(path: &str, error: &'static str) -> Failure {
        Failure {
            step: Step::Path(PathBuf::from(path)),
            error: anyhow::anyhow!(error),
        }
    }

    /// A target whose plan couldn't read one folder and whose removal couldn't remove another.
    fn failing() -> Fake {
        Fake {
            name: "t3-logs",
            plan_failures: vec![failure("/Users/dev/unread", "can't read the folder")],
            removal_failures: vec![failure("/Users/dev/logs/a", "can't remove the entry")],
            ..Fake::default()
        }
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

        fn plans_on(&self) -> PlansOn {
            self.plans_on
        }

        fn plan(&mut self, _: &dyn Progress) {
            assert_ne!(self.name, "panics", "planning panicked");
            let planned_on = (self.name, thread::current().id());
            self.planned_on.lock().unwrap().push(planned_on);
        }

        fn sections(&self, _: View) -> Vec<Section<'_>> {
            self.skipped
                .iter()
                .map(|row| Section::new(Heading::Skipped, move |f, _| writeln!(f, "- {row}")))
                .collect()
        }

        fn planned_size(&self) -> Option<Size> {
            None
        }

        fn ask(&mut self, _: &mut dyn Prompt, _: &mut dyn Launch) -> Result<()> {
            Ok(())
        }

        fn apply(&mut self, _: &mut dyn Applying) {}

        fn result(&self, _: View) -> Box<dyn Render + '_> {
            Box::new("+ Removed 1\n".to_owned())
        }

        fn failed(&self) -> Failed<'_> {
            entries::failed(
                &self.plan_failures,
                &self.removal_failures,
                Path::new("/Users/dev"),
            )
        }

        fn freed(&self) -> Option<Size> {
            None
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
                ..Fake::default()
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
            Section::new(Heading::Action(logs()), |f, _| writeln!(f, "  ~/logs/a")),
            Section::new(
                Heading::Reviews {
                    count: 1,
                    size: exact(2_000),
                },
                |_, _| Ok(()),
            ),
            Section::new(Heading::Plain, |f, _| writeln!(f, "- Couldn't check")),
        ]
    }

    #[test]
    fn the_plan_prints_each_section_as_rows_with_its_heading_over_its_body() {
        assert_eq!(
            render(&Printed(sections(), VIEW)),
            "+ Remove 2 T3 Code logs  1.2 kB · and their folder\n  ~/logs/a\n\
             ? 1 needs your decision  2.0 kB\n\
             - Couldn't check\n"
        );
    }

    #[test]
    fn a_group_puts_its_heading_over_its_rows_two_columns_in_after_a_blank_line() {
        let title = Title {
            name: "Worktrees".to_owned(),
            detail: Some("3 in 1 repository".to_owned()),
        };
        let rows = Printed(sections(), VIEW.inner());

        assert_eq!(
            render(&Group::new(title, 80, rows)),
            "\nWorktrees  3 in 1 repository\n\
             \x20 + Remove 2 T3 Code logs  1.2 kB · and their folder\n    ~/logs/a\n\
             \x20 ? 1 needs your decision  2.0 kB\n\
             \x20 - Couldn't check\n"
        );
    }

    #[test]
    fn a_group_s_context_that_does_not_fit_goes_under_its_heading() {
        let title = Title {
            name: "Worktrees".to_owned(),
            detail: Some("12 in 2 of 40 repositories: balai and infra".to_owned()),
        };

        assert_eq!(
            render(&title.line(30)),
            "Worktrees\n  12 in 2 of 40 repositories:\n  balai and infra\n"
        );
    }

    #[test]
    fn a_group_without_rows_prints_nothing() {
        let title = Title {
            name: "Worktrees".to_owned(),
            detail: None,
        };

        assert_eq!(render(&Group::new(title, 80, String::new())), "");
    }

    #[test]
    fn after_a_printed_plan_the_outcome_lists_the_failed_steps_of_the_removal_alone() {
        assert_eq!(
            render(&*failing().outcome(VIEW)),
            "\nT3 Code logs\n  + Removed 1\n  x ~/logs/a: can't remove the entry\n"
        );
    }

    #[test]
    fn after_the_plan_view_the_outcome_lists_the_failed_steps_of_the_plan_first() {
        let view = View {
            plan_view: true,
            ..VIEW
        };

        assert_eq!(
            render(&*failing().outcome(view)),
            "\nT3 Code logs\n  + Removed 1\n\
             \x20 x ~/unread: can't read the folder\n  x ~/logs/a: can't remove the entry\n"
        );
    }

    #[test]
    fn the_outcome_repeats_the_skipped_checks_after_the_plan_view_alone() {
        let target = Fake {
            name: "containers",
            skipped: Some("Docker and Podman aren't running"),
            ..Fake::default()
        };
        let after_the_plan_view = View {
            plan_view: true,
            ..VIEW
        };

        assert_eq!(
            render(&*target.outcome(after_the_plan_view)),
            "\nContainers\n  + Removed 1\n  - Docker and Podman aren't running\n"
        );
        assert_eq!(
            render(&*target.outcome(VIEW)),
            "\nContainers\n  + Removed 1\n"
        );
    }

    #[test]
    fn without_a_failed_step_the_outcome_is_the_result_alone() {
        let target = Fake {
            name: "t3-logs",
            ..Fake::default()
        };

        assert_eq!(
            render(&*target.outcome(VIEW)),
            "\nT3 Code logs\n  + Removed 1\n"
        );
        assert!(!target.has_failed_steps());
    }

    #[test]
    fn a_failed_step_of_the_plan_alone_counts_as_a_failed_step() {
        let target = Fake {
            removal_failures: Vec::new(),
            ..failing()
        };

        assert_eq!(
            render(&*target.outcome(VIEW)),
            "\nT3 Code logs\n  + Removed 1\n"
        );
        assert!(target.has_failed_steps());
    }

    #[test]
    fn a_target_asks_once_for_each_action_and_once_for_each_review_the_run_asks_about() {
        assert_eq!(questions(&sections(), true), 2);
        assert_eq!(questions(&sections(), false), 1);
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
            "+ Would run brew autoremove  size unknown until it runs\n"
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
            "? Decide on 5  2.0 kB\n  app  work\n"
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
            "Not run with --repo: Codex checkouts and T3 Code logs.\n"
        );
        assert_eq!(
            line(&left_out, 30),
            "Not run with --repo: Codex\ncheckouts and T3 Code logs.\n"
        );
    }

    #[test]
    fn the_totals_of_measured_targets_add_their_sizes() {
        let sizes = [Some(exact(44_900_000)), None, Some(exact(1_200_000))];

        assert_eq!(render(&PlanTotal(run_total(sizes))), "\nTotal  46.1 MB\n");
        assert_eq!(render(&FreedTotal(run_total(sizes))), "\nFreed  46.1 MB\n");
    }

    #[test]
    fn a_target_without_a_size_makes_the_plan_total_a_lower_bound_and_the_freed_total_what_was_measured()
     {
        let sizes = [Some(exact(44_900_000)), Some(Size::UNKNOWN)];

        assert_eq!(
            render(&PlanTotal(run_total(sizes))),
            "\nTotal  at least 44.9 MB\n"
        );
        assert_eq!(render(&FreedTotal(run_total(sizes))), "\nFreed  44.9 MB\n");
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
    fn targets_without_a_size_alone_give_a_lower_bound_and_no_freed_total() {
        let total = run_total([Some(Size::UNKNOWN), None, Some(Size::UNKNOWN)]);

        assert_eq!(total, Some(Size::UNKNOWN));
        assert_eq!(render(&PlanTotal(total)), "\nTotal  at least 0 B\n");
        assert_eq!(render(&FreedTotal(total)), "");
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
            "\n\x1b[1mFreed\x1b[0m  \x1b[2m2.0 kB\x1b[0m\n"
        );
    }

    fn planning(targets: &[(&'static str, PlansOn)]) -> Vec<(&'static str, ThreadId)> {
        let planned_on = Arc::default();
        let mut targets: Vec<Box<dyn Target>> = targets
            .iter()
            .map(|&(name, plans_on)| {
                Box::new(Fake {
                    name,
                    plans_on,
                    planned_on: Arc::clone(&planned_on),
                    ..Fake::default()
                }) as Box<dyn Target>
            })
            .collect();
        plan_all(targets.iter_mut().collect(), &crate::progress::Silent);
        planned_on.lock().unwrap().clone()
    }

    #[test]
    fn worktrees_plan_here_each_external_target_on_its_own_thread_and_the_rest_in_turn_on_one() {
        let worktrees = ("worktrees", PlansOn::Caller);
        let others = [
            ("worktrunk-trash", PlansOn::SharedThread),
            ("containers", PlansOn::OwnThread),
            ("git-tmp", PlansOn::SharedThread),
            ("brew-autoremove", PlansOn::OwnThread),
            ("codex-tmp", PlansOn::SharedThread),
        ];
        let first = [&[worktrees][..], &others].concat();
        let held_last = [&others[..], &[worktrees]].concat();
        let omitted = others.to_vec();
        for targets in [first, held_last, omitted] {
            let planned_on = planning(&targets);
            let thread_of = |name| {
                planned_on
                    .iter()
                    .find(|&&(planned, _)| planned == name)
                    .map(|&(_, thread)| thread)
                    .unwrap()
            };
            let names_on = |thread| -> Vec<_> {
                planned_on
                    .iter()
                    .filter(|&&(_, planned)| planned == thread)
                    .map(|&(name, _)| name)
                    .collect()
            };
            let here = thread::current().id();
            let local = thread_of("worktrunk-trash");
            let threads = [
                here,
                local,
                thread_of("containers"),
                thread_of("brew-autoremove"),
            ];

            for (index, thread) in threads.iter().enumerate() {
                assert!(!threads[index + 1..].contains(thread), "{planned_on:?}");
            }
            let expected_here: &[&str] = if targets.contains(&worktrees) {
                &["worktrees"]
            } else {
                &[]
            };
            assert_eq!(names_on(here), expected_here, "{targets:?}");
            assert_eq!(names_on(local), ["worktrunk-trash", "git-tmp", "codex-tmp"]);
        }
    }

    #[test]
    fn a_panic_while_planning_on_another_thread_reaches_the_caller() {
        for plans_on in [PlansOn::OwnThread, PlansOn::SharedThread] {
            let planned = std::panic::catch_unwind(|| {
                planning(&[("worktrees", PlansOn::Caller), ("panics", plans_on)])
            });

            assert!(planned.is_err());
        }
    }
}
