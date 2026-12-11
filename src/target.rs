pub mod command;
pub mod containers;
pub mod entries;
pub mod git_tmp;
pub mod paths;
pub mod worktrees;
pub mod worktrunk_trash;

use std::fmt;
use std::ops::Add;

use anyhow::Result;

use crate::display::{self, join_and};
use crate::progress::Progress;
use crate::prompt::{Applying, Launch, Prompt};
use crate::run_record::LeftBehind;
use crate::screen::Render;
use crate::size::Size;
use crate::style;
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
    /// The plan as balai prints it on stdout.
    fn listing(&self, view: View) -> Box<dyn Render + '_>;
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

/// The plan's line that names the targets `--repo` left out; empty when it left out none.
pub struct LeftOut<'a> {
    pub names: &'a [String],
    pub width: usize,
}

impl Render for LeftOut<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        if self.names.is_empty() {
            return Ok(());
        }
        let muted = decision.style(style::MUTED);
        writeln!(f)?;
        let names: Vec<String> = self.names.iter().map(|name| whole(name)).collect();
        let line = format!("Not run with --repo: {}.", join_and(&names));
        for line in display::wrap(&line, self.width) {
            writeln!(f, "{muted}{line}{muted:#}")?;
        }
        Ok(())
    }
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

        fn listing(&self, _: View) -> Box<dyn Render + '_> {
            Box::new(String::new())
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
        Styled::new(&LeftOut { names, width }, Decision::PLAIN).to_string()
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
