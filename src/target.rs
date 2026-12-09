pub mod entries;
pub mod worktrees;
pub mod worktrunk_trash;

use std::fmt;

use anyhow::Result;

use crate::display::{self, join_and};
use crate::progress::Progress;
use crate::prompt::{Launch, Prompt};
use crate::screen::Render;
use crate::style;
use crate::term::Decision;

/// How the run prints each target's plan and outcome.
#[derive(Debug, Clone, Copy)]
pub struct View {
    pub width: usize,
    pub dry_run: bool,
    pub verbose: bool,
}

/// A kind of thing balai cleans. A run plans it and lists the plan, then applies the plan and
/// sums up the outcome; a dry run stops after the listing.
pub trait Target {
    /// How the plan names the target when `--repo` leaves it out.
    fn name(&self) -> &'static str;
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
    /// Asks the target's questions and removes what the answers allow; fails with
    /// `Interrupted` when Ctrl-C stops a question.
    fn apply(&mut self, prompt: &mut dyn Prompt, launch: &mut dyn Launch) -> Result<()>;
    /// What the run removed and kept, and the steps that failed, for stdout after the questions.
    fn outcome(&self, view: View) -> Box<dyn Render + '_>;
    /// Whether a step failed, while planning or applying the plan.
    fn has_failed_steps(&self) -> bool;
}

/// The targets a run plans, and the names of those `--repo` left out: with `limited`, every
/// target outside repositories sits out.
pub fn limit_to_repositories<'a>(
    targets: Vec<Box<dyn Target + 'a>>,
    limited: bool,
) -> (Vec<Box<dyn Target + 'a>>, Vec<&'static str>) {
    let (kept, left_out): (Vec<_>, Vec<_>) = targets
        .into_iter()
        .partition(|target| !limited || target.in_repositories());
    let names = left_out.iter().map(|target| target.name()).collect();
    (kept, names)
}

/// The plan's line that names the targets `--repo` left out; empty when it left out none.
pub struct LeftOut<'a> {
    pub names: &'a [&'static str],
    pub width: usize,
}

impl Render for LeftOut<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        if self.names.is_empty() {
            return Ok(());
        }
        let names: Vec<String> = self.names.iter().map(|&name| name.to_owned()).collect();
        let muted = decision.style(style::MUTED);
        writeln!(f)?;
        let line = format!("Left out by --repo: {}.", join_and(&names));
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

    impl Target for Fake {
        fn name(&self) -> &'static str {
            self.name
        }

        fn in_repositories(&self) -> bool {
            self.in_repositories
        }

        fn plan(&mut self, _: &dyn Progress) {}

        fn listing(&self, _: View) -> Box<dyn Render + '_> {
            Box::new(String::new())
        }

        fn dry_run_work(&self) -> Vec<String> {
            Vec::new()
        }

        fn apply(&mut self, _: &mut dyn Prompt, _: &mut dyn Launch) -> Result<()> {
            Ok(())
        }

        fn outcome(&self, _: View) -> Box<dyn Render + '_> {
            Box::new(String::new())
        }

        fn has_failed_steps(&self) -> bool {
            false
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

    fn names(targets: &[Box<dyn Target>]) -> Vec<&'static str> {
        targets.iter().map(|target| target.name()).collect()
    }

    fn line(names: &[&'static str], width: usize) -> String {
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
            "\nLeft out by --repo: Codex checkouts and T3 Code logs.\n"
        );
        assert_eq!(
            line(&left_out, 30),
            "\nLeft out by --repo: Codex\ncheckouts and T3 Code logs.\n"
        );
    }
}
