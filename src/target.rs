pub mod worktrees;

use anyhow::Result;

use crate::progress::Progress;
use crate::prompt::{Launch, Prompt};
use crate::scope::NoMatch;
use crate::screen::Render;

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
    /// Finds the candidates and measures their sizes; fails when `--repo` names no repository.
    fn plan(&mut self, progress: &dyn Progress) -> Result<(), NoMatch>;
    /// The plan as balai prints it on stdout.
    fn listing(&self, view: View) -> Box<dyn Render + '_>;
    /// What `balai clean` would do with the plan, for stderr after a dry run's listing.
    fn dry_run_note(&self, view: View) -> Box<dyn Render + '_>;
    /// Asks the target's questions and removes what the answers allow; fails with
    /// `Interrupted` when Ctrl-C stops a question.
    fn apply(&mut self, prompt: &mut dyn Prompt, launch: &mut dyn Launch) -> Result<()>;
    /// What the run removed and kept, and the steps that failed, for stdout after the questions.
    fn outcome(&self, view: View) -> Box<dyn Render + '_>;
    /// Whether a step failed, while planning or applying the plan.
    fn has_failed_steps(&self) -> bool;
}
