use std::env;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, IsTerminal};
use std::mem;
use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, bail};
use rustix::termios;

use crate::cli::{CleanArgs, FAILED, STOPPED_BY_CTRL_C, SUCCEEDED, WRONG_ARGUMENTS, exit_code};
use crate::config::{self, Config, Which};
use crate::detached;
use crate::discovery::FailedRead;
use crate::display;
use crate::error::Report;
use crate::lock;
use crate::plan::{Plan, SkippedCheck};
use crate::plan_view;
use crate::progress::{End, Phase};
use crate::prompt::{self, Asked, Interrupted};
use crate::run_log::RunLog;
use crate::run_record::{self, LeftBehind, Record, SetupError};
use crate::scope::NoMatch;
use crate::screen::{Render, Screen, Styled};
use crate::size::Size;
use crate::style;
use crate::target::command::{Cleanup, Deadlines};
use crate::target::containers::{Containers, Runtime};
use crate::target::git_tmp::GitTmp;
use crate::target::paths::Paths;
use crate::target::worktrees::Worktrees;
use crate::target::worktrunk_trash::WorktrunkTrash;
use crate::target::{
    self, Completion, Detail, FreedTotal, Group, Heading, Part, PlanTotal, Printed, Target, View,
};
use crate::term::{self, Decision};
use crate::terminal::{CLEAN, Terminal, require_terminal, stderr_columns};
use crate::weekly_check;
use crate::worktrees;

/// A command target's command may take this many fetch deadlines, as it removes what its
/// dry run only lists.
const COMMAND_DEADLINES: u32 = 10;
/// How `balai clean` ended, which decides where a run started from the home screen goes next.
pub enum Cleaned {
    /// Left the plan view with `q`, so nothing was removed.
    Quit(u8),
    /// Removed what it could and printed the summary; `details` is the summary as `--verbose`
    /// prints it.
    Summarized { code: u8, details: String },
    /// Ended before a summary, or ran dry.
    Ended(u8),
}

impl Cleaned {
    pub fn code(self) -> u8 {
        match self {
            Self::Quit(code) | Self::Summarized { code, .. } | Self::Ended(code) => code,
        }
    }
}

/// What a run does with its plan: asks and removes, removes without asking, or removes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Interactive,
    Automatic,
    DryRun(Whose),
}

/// The run whose plan a dry run prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whose {
    Interactive,
    Automatic,
}

impl Kind {
    fn of(args: &CleanArgs) -> Self {
        match (args.dry_run, args.unattended) {
            (false, false) => Self::Interactive,
            (false, true) => Self::Automatic,
            (true, false) => Self::DryRun(Whose::Interactive),
            (true, true) => Self::DryRun(Whose::Automatic),
        }
    }

    fn plans_as_automatic(self) -> bool {
        matches!(self, Self::Automatic | Self::DryRun(Whose::Automatic))
    }

    /// The run record's word for the run, which a dry run does not write.
    fn recorded_as(self) -> Option<run_record::Run> {
        match self {
            Self::Interactive => Some(run_record::Run::Interactive),
            Self::Automatic => Some(run_record::Run::Unattended),
            Self::DryRun(_) => None,
        }
    }

    fn detail(self, verbose: bool) -> Detail {
        if verbose {
            Detail::Verbose
        } else if self == Self::Automatic {
            Detail::Items
        } else {
            Detail::Short
        }
    }
}

pub fn clean(args: &CleanArgs, env: &term::Env, screen: &mut Screen) -> anyhow::Result<Cleaned> {
    let kind = Kind::of(args);
    detached::end_calls_on_interrupt().context("can't watch for Ctrl-C")?;
    if kind.plans_as_automatic() {
        screen.leave_no_rows();
    }
    let home = env::home_dir().context("can't find your home folder")?;
    let recorded = if let Some(recorded_as) = kind.recorded_as() {
        let Some(lock) = lock::acquire(&home)? else {
            if kind == Kind::Automatic {
                let held = format!("{}, so this automatic run removes nothing", lock::HELD);
                screen.show(&format!("{held}\n"))?;
                if let Err(failed) = RunLog::one_line(&home, &held) {
                    screen.show(&failed)?;
                    return Ok(Cleaned::Ended(FAILED));
                }
                return Ok(Cleaned::Ended(SUCCEEDED));
            }
            bail!(lock::held());
        };
        if kind == Kind::Automatic {
            screen.log_to(RunLog::start(&home));
        }
        Some((lock, recorded_as))
    } else {
        None
    };
    let config_path = config::path(env::var_os("XDG_CONFIG_HOME").as_deref(), &home);
    let mut config = match config::read(&config_path, &home) {
        Ok(config) => config,
        Err(error) => {
            if let Some((_, recorded_as)) = recorded {
                // shortcut: a record it can't write is dropped, so the setup error alone shows.
                let _ = SetupError::new(SystemTime::now(), recorded_as, &error).write(&home);
            }
            return Err(error);
        }
    };
    let mut failed_reads = Vec::new();
    if kind == Kind::Interactive {
        require_terminal(
            io::stdin().is_terminal() && io::stderr().is_terminal(),
            env,
            &CLEAN,
        )?;
        let discovers = config.discovery.tools || config.discovery.home;
        if args.repos.is_empty() && discovers && weekly_check::is_due(&home, SystemTime::now()) {
            let mut terminal = Terminal { screen, env };
            match weekly_check::run(&mut terminal, &mut config, &config_path, &home) {
                Err(error) if error.is::<Interrupted>() => {
                    return Ok(Cleaned::Ended(STOPPED_BY_CTRL_C));
                }
                checked => failed_reads = checked?,
            }
        }
    }
    let stdout_columns = io::stdout()
        .is_terminal()
        .then(|| termios::tcgetwinsize(io::stdout()).ok())
        .flatten()
        .map(|size| size.ws_col);
    let view = View {
        width: env.width(stdout_columns),
        dry_run: matches!(kind, Kind::DryRun(_)),
        detail: kind.detail(args.verbose),
        plan_view: false,
    };
    let wrong_repos = |no_match: NoMatch, screen: &mut Screen| {
        let width = env.width(stderr_columns());
        screen.show_fatal(&Report(&no_match.error(&config.scan_folders, &home, width)))?;
        anyhow::Ok(Cleaned::Ended(WRONG_ARGUMENTS))
    };
    let planner = Planner {
        config: &config,
        config_path: &config_path,
        failed_reads,
        repos: &args.repos,
        home: &home,
        kind,
    };
    let Some((_lock, recorded_as)) = recorded else {
        let run = match planner.plan(env, screen) {
            Ok(run) => run,
            Err(no_match) => return wrong_repos(no_match, screen),
        };
        run.print_plan(view, screen)?;
        if view.detail != Detail::Verbose && run.plans_work(view) {
            screen.show(&VERBOSE_HINT)?;
        }
        return Ok(Cleaned::Ended(exit_code(!run.has_failed_steps())));
    };
    let mut run = match planner.plan(env, screen) {
        Ok(run) => run,
        Err(no_match) => return wrong_repos(no_match, screen),
    };
    let questions: usize = run
        .targets
        .iter()
        .map(|target| target::questions(&target.sections(view), kind == Kind::Interactive))
        .sum();
    if kind == Kind::Automatic || questions == 0 {
        run.print_plan(view, screen)?;
        for target in &mut run.targets {
            target.ask(&mut prompt::Unattended, &mut prompt::System)?;
        }
    } else {
        let view = View {
            plan_view: true,
            ..view
        };
        match run.ask_in_plan_view(view, questions, screen)? {
            Asked::Answered => {}
            Asked::Quit => return Ok(Cleaned::Quit(run.quit(false, view, screen)?)),
            Asked::Stopped => return Ok(Cleaned::Ended(run.quit(true, view, screen)?)),
        }
    }
    let view = View {
        plan_view: kind == Kind::Interactive && questions > 0,
        ..view
    };
    let mut terminal = Terminal { screen, env };
    for target in &mut run.targets {
        target.apply(&mut terminal);
    }
    let freed = target::run_total(run.targets.iter().map(|target| target.freed()));
    let summary = Summary {
        targets: &run.targets,
        view,
        completion: (questions > 0).then(|| run.has_failed_steps()),
        freed,
    };
    screen.print(&summary)?;
    let full = Summary {
        view: View {
            detail: Detail::Verbose,
            ..view
        },
        ..summary
    };
    let details = Styled::new(&full, screen.decisions().0).to_string();
    let mut left_behind = run.left_behind()?;
    // shortcut: a log write that fails after the record, such as the exit code's, misses it.
    left_behind.extend(screen.log_failed_step().map(|step| LeftBehind {
        failed_steps: vec![step],
        ..LeftBehind::default()
    }));
    Record::finished(
        recorded_as,
        SystemTime::now(),
        freed.unwrap_or(Size::ZERO),
        left_behind,
    )
    .write(&home)
    .with_context(|| {
        format!(
            "can't write the run record {}",
            display::folder(&run_record::path(&home), &home)
        )
    })?;
    Ok(Cleaned::Summarized {
        code: exit_code(!run.has_failed_steps()),
        details,
    })
}

/// The muted line after a dry run's short plan.
const VERBOSE_HINT: Muted = Muted("Add --verbose to see every item.");

struct Muted(&'static str);

impl Render for Muted {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let muted = decision.style(style::MUTED);
        writeln!(f, "{muted}{}{muted:#}", self.0)
    }
}

/// The plan's first line: `Clean`, and in a dry run that it removes nothing.
struct RunTitle {
    dry_run: bool,
}

impl Render for RunTitle {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let title = decision.style(style::TITLE);
        let muted = decision.style(style::MUTED);
        write!(f, "{title}Clean{title:#}")?;
        if self.dry_run {
            write!(f, "  {muted}dry run, nothing will be removed{muted:#}")?;
        }
        writeln!(f)
    }
}

/// The end of a run: the heading when it asked questions, each target's outcome, and the total.
struct Summary<'a, 'b> {
    targets: &'a [Box<dyn Target + 'b>],
    view: View,
    /// Whether a step failed, when the run asked questions and so heads its summary.
    completion: Option<bool>,
    freed: Option<Size>,
}

impl Render for Summary<'_, '_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        if let Some(failed) = self.completion {
            Completion(failed).render(f, decision)?;
        }
        for target in self.targets {
            target.outcome(self.view).render(f, decision)?;
        }
        FreedTotal(self.freed).render(f, decision)
    }
}
/// What a run cleans with: the config, and the `--repo` values that limit it.
struct Planner<'a> {
    config: &'a Config,
    config_path: &'a Path,
    /// The tool configs the weekly check couldn't read, which the plan lists as skipped checks.
    failed_reads: Vec<FailedRead>,
    repos: &'a [OsString],
    home: &'a Path,
    kind: Kind,
}

/// A target the run plans, and its part in the run.
struct Selected<'a> {
    target: config::Enabled<'a>,
    part: Part,
    /// Whether its plan reports what the discovery found, which one repository target does.
    reports_discovery: bool,
}

/// The targets a run of this kind plans, in the order of `enabled`.
fn select<'a>(kind: Kind, enabled: Vec<config::Enabled<'a>>) -> Vec<Selected<'a>> {
    let mut discovery_reported = false;
    enabled
        .into_iter()
        .filter_map(|target| {
            let part = if !kind.plans_as_automatic() {
                Part::Asked
            } else if target.unattended {
                Part::Unasked
            } else {
                // shortcut: a command target with a dry run and the container target, when they
                // don't run unattended, stay unplanned, so the run starts none of their programs,
                // and the record lacks them.
                let starts_a_program = match target.which {
                    Which::Containers => true,
                    Which::Command(command_target) => command_target.dry_run.is_some(),
                    _ => false,
                };
                if kind != Kind::Automatic || starts_a_program {
                    return None;
                }
                Part::Held
            };
            let in_repositories = matches!(
                target.which,
                Which::Worktrees | Which::WorktrunkTrash | Which::GitTmp
            );
            let reports_discovery = in_repositories
                && part != Part::Held
                && !mem::replace(&mut discovery_reported, true);
            Some(Selected {
                target,
                part,
                reports_discovery,
            })
        })
        .collect()
}

/// The targets one run plans, in the order it asks about them.
struct Run<'a> {
    targets: Vec<Box<dyn Target + 'a>>,
    /// The targets `--repo` left out.
    left_out: Vec<String>,
    /// The targets an unattended run plans only for the run record, which holds their candidates.
    not_unattended: Vec<Box<dyn Target + 'a>>,
}

impl<'a> Planner<'a> {
    /// Plans every target that runs, with the live line on screen, which the first write after
    /// it clears.
    fn plan(&self, env: &term::Env, screen: &mut Screen) -> Result<Run<'a>, NoMatch> {
        let scan_folders = self
            .config
            .scan_folders
            .iter()
            .map(|scan_folder| display::folder(&scan_folder.path, self.home))
            .collect();
        screen.start_progress(env, Phase::Discovery { scan_folders });
        let mut discovery = worktrees::discover(&self.config.scan_folders, self.repos)?;
        screen.progress().end(End::Done(format!(
            "Found {} in {}",
            display::plural(discovery.repositories.len(), "repository", "repositories"),
            display::count(self.config.scan_folders.len(), "scan folder")
        )));
        discovery.found.skipped_checks.splice(
            0..0,
            self.failed_reads
                .iter()
                .cloned()
                .map(SkippedCheck::ToolConfigUnreadable),
        );
        let deadlines = Deadlines {
            dry_run: detached::deadline(),
            command: COMMAND_DEADLINES * detached::deadline(),
        };
        let mut planned: Vec<Box<dyn Target + 'a>> = Vec::new();
        let mut not_unattended: Vec<Box<dyn Target + 'a>> = Vec::new();
        for selected in select(self.kind, self.config.targets.enabled()) {
            let found = if selected.reports_discovery {
                mem::take(&mut discovery.found)
            } else {
                Plan::default()
            };
            let repositories = || discovery.repositories.clone();
            let target: Box<dyn Target + 'a> = match selected.target.which {
                Which::Worktrees => Box::new(Worktrees::new(
                    self.config,
                    self.config_path,
                    self.home,
                    worktrees::Discovery {
                        found,
                        repositories: repositories(),
                    },
                    selected.part,
                )),
                Which::WorktrunkTrash => Box::new(WorktrunkTrash::new(
                    repositories(),
                    found,
                    self.home,
                    self.config_path,
                )),
                Which::GitTmp => Box::new(GitTmp::new(
                    repositories(),
                    found,
                    self.home,
                    self.config_path,
                )),
                Which::Paths(path_target) => Box::new(Paths::new(path_target, self.home)),
                Which::Command(command_target) => {
                    Box::new(Cleanup::new(command_target, self.home, deadlines))
                }
                Which::Containers => {
                    Box::new(Containers::new(Runtime::all(), self.home, deadlines))
                }
            };
            if selected.part == Part::Held {
                not_unattended.push(target);
            } else {
                planned.push(target);
            }
        }
        let limited = !self.repos.is_empty();
        let (mut targets, left_out) = target::limit_to_repositories(planned, limited);
        let (mut not_unattended, _) = target::limit_to_repositories(not_unattended, limited);
        target::plan_all(
            targets.iter_mut().chain(&mut not_unattended).collect(),
            screen.progress(),
        );
        Ok(Run {
            targets,
            left_out,
            not_unattended,
        })
    }
}

impl Run<'_> {
    /// The plan on the normal screen: the title, each target's group, and the total, or that
    /// there is nothing to clean.
    fn print_plan(&self, view: View, screen: &mut Screen) -> io::Result<()> {
        screen.print(&RunTitle {
            dry_run: view.dry_run,
        })?;
        for target in &self.targets {
            screen.print(&*target.listing(view))?;
        }
        let left_out = target::left_out(&self.left_out, view.width);
        if let Some(left_out) = left_out {
            screen.print(&"\n".to_owned())?;
            screen.print(&Printed(vec![left_out], view))?;
        }
        if !self.plans_work(view) {
            return screen.print(&"\nNothing to clean.\n".to_owned());
        }
        screen.print(&PlanTotal(self.planned_size()))
    }

    /// Whether a target plans to remove or run something, or has worktrees to decide on.
    fn plans_work(&self, view: View) -> bool {
        self.targets.iter().any(|target| {
            target.sections(view).iter().any(|section| {
                matches!(
                    section.heading,
                    Heading::Action(_) | Heading::Reviews { .. }
                )
            })
        })
    }

    /// The size of everything the plan lists; `None` when it lists nothing.
    fn planned_size(&self) -> Option<Size> {
        target::run_total(self.targets.iter().map(|target| target.planned_size()))
    }

    fn has_failed_steps(&self) -> bool {
        self.targets.iter().any(|target| target.has_failed_steps())
    }

    /// What the run record keeps of every target, once the run's targets are applied.
    fn left_behind(&mut self) -> anyhow::Result<Vec<LeftBehind>> {
        let mut left_behind: Vec<_> = self
            .targets
            .iter()
            .map(|target| target.left_behind())
            .collect();
        for target in &mut self.not_unattended {
            target.ask(&mut prompt::Declining, &mut prompt::System)?;
            left_behind.push(target.left_behind().not_unattended());
        }
        Ok(left_behind)
    }

    /// Erases the live line and asks every question in the plan view, which closes when the
    /// questions end.
    fn ask_in_plan_view(
        &mut self,
        view: View,
        questions: usize,
        screen: &mut Screen,
    ) -> anyhow::Result<Asked> {
        screen.err()?;
        let with_questions = self
            .targets
            .iter()
            .filter(|target| target::questions(&target.sections(view), true) > 0)
            .count();
        let title = plan_view::title(
            target::run_total(self.targets.iter().map(|target| target.planned_size())),
            with_questions,
        );
        let sections_at = |view: View| {
            let left_out = target::left_out(&self.left_out, view.width);
            self.targets
                .iter()
                .map(|target| (Some(target.title()), target.sections(view)))
                .chain([(None, left_out.into_iter().collect())])
                .collect()
        };
        let mut plan_view =
            plan_view::PlanView::open(screen.decisions().1, title, questions, view, sections_at)?;
        let asked = prompt::ask_every(&mut self.targets, &mut plan_view, &mut prompt::System);
        drop(plan_view);
        asked
    }

    /// After a quit, removes nothing: prints the steps that failed so far, then says so.
    fn quit(&self, stopped: bool, view: View, screen: &mut Screen) -> anyhow::Result<u8> {
        for target in &self.targets {
            screen.print(&Group::new(target.title(), view.width, target.failed()))?;
        }
        screen.print(&"\nNothing removed.\n".to_owned())?;
        if stopped {
            screen.print(&"Stopped.\n".to_owned())?;
            return Ok(STOPPED_BY_CTRL_C);
        }
        Ok(exit_code(!self.has_failed_steps()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn kind(automatic: bool, dry_run: bool) -> Kind {
        Kind::of(&CleanArgs {
            dry_run,
            verbose: false,
            repos: Vec::new(),
            unattended: automatic,
        })
    }

    const KINDS: [Kind; 4] = [
        Kind::Interactive,
        Kind::Automatic,
        Kind::DryRun(Whose::Interactive),
        Kind::DryRun(Whose::Automatic),
    ];

    #[test]
    fn unattended_with_dry_run_is_a_dry_run_of_the_automatic_run() {
        assert_eq!(kind(false, false), Kind::Interactive);
        assert_eq!(kind(true, false), Kind::Automatic);
        assert_eq!(kind(false, true), Kind::DryRun(Whose::Interactive));
        assert_eq!(kind(true, true), Kind::DryRun(Whose::Automatic));
        assert_eq!(
            KINDS.map(Kind::plans_as_automatic),
            [false, true, false, true]
        );
    }

    #[test]
    fn a_dry_run_takes_no_lock_and_writes_no_run_record() {
        assert_eq!(Kind::DryRun(Whose::Interactive).recorded_as(), None);
        assert_eq!(Kind::DryRun(Whose::Automatic).recorded_as(), None);
    }

    #[test]
    fn an_automatic_run_is_recorded_as_unattended_and_an_interactive_run_as_interactive() {
        assert_eq!(
            Kind::Automatic.recorded_as(),
            Some(run_record::Run::Unattended)
        );
        assert_eq!(
            Kind::Interactive.recorded_as(),
            Some(run_record::Run::Interactive)
        );
    }

    #[test]
    fn an_automatic_run_lists_items_and_its_dry_run_stays_short() {
        assert_eq!(
            KINDS.map(|kind| kind.detail(false)),
            [Detail::Short, Detail::Items, Detail::Short, Detail::Short]
        );
    }

    #[test]
    fn verbose_lists_everything_in_every_kind() {
        assert_eq!(KINDS.map(|kind| kind.detail(true)), [Detail::Verbose; 4]);
    }

    fn command_target(dry_run: Option<&str>) -> config::CommandTarget {
        config::CommandTarget {
            name: "prune".to_owned(),
            unattended: false,
            command: vec!["prune".to_owned()],
            requires: "prune".to_owned(),
            dry_run: dry_run.map(|program| vec![program.to_owned()]),
        }
    }

    fn enabled<'a>(name: &'a str, automatic: bool, which: Which<'a>) -> config::Enabled<'a> {
        config::Enabled {
            name,
            unattended: automatic,
            which,
        }
    }

    fn repository_targets(unattended: [bool; 3]) -> Vec<config::Enabled<'static>> {
        vec![
            enabled("worktrees", unattended[0], Which::Worktrees),
            enabled("worktrunk-trash", unattended[1], Which::WorktrunkTrash),
            enabled("git-tmp", unattended[2], Which::GitTmp),
        ]
    }

    fn parts<'a>(selected: &[Selected<'a>]) -> Vec<(&'a str, Part)> {
        selected
            .iter()
            .map(|selected| (selected.target.name, selected.part))
            .collect()
    }

    fn reporting<'a>(selected: &[Selected<'a>]) -> Vec<&'a str> {
        selected
            .iter()
            .filter(|selected| selected.reports_discovery)
            .map(|selected| selected.target.name)
            .collect()
    }

    #[test]
    fn an_interactive_run_asks_about_every_enabled_target_in_the_configs_order() {
        let (with_dry_run, without) = (command_target(Some("list")), command_target(None));
        let all = || {
            let mut all = repository_targets([true, false, true]);
            all.extend([
                enabled("with-dry-run", false, Which::Command(&with_dry_run)),
                enabled("without", true, Which::Command(&without)),
                enabled("containers", false, Which::Containers),
            ]);
            all
        };
        let asked = [
            ("worktrees", Part::Asked),
            ("worktrunk-trash", Part::Asked),
            ("git-tmp", Part::Asked),
            ("with-dry-run", Part::Asked),
            ("without", Part::Asked),
            ("containers", Part::Asked),
        ];

        assert_eq!(parts(&select(Kind::Interactive, all())), asked);
        assert_eq!(
            parts(&select(Kind::DryRun(Whose::Interactive), all())),
            asked
        );
    }

    #[test]
    fn an_automatic_run_holds_the_targets_that_dont_run_unattended() {
        let (old, tmp) = (path_target(), path_target());
        let mut all = repository_targets([false, true, false]);
        all.extend([
            enabled("old", true, Which::Paths(&old)),
            enabled("tmp", false, Which::Paths(&tmp)),
        ]);

        assert_eq!(
            parts(&select(Kind::Automatic, all)),
            [
                ("worktrees", Part::Held),
                ("worktrunk-trash", Part::Unasked),
                ("git-tmp", Part::Held),
                ("old", Part::Unasked),
                ("tmp", Part::Held),
            ]
        );
    }

    #[test]
    fn a_dry_run_of_the_automatic_run_leaves_those_targets_out() {
        let (tmp, without) = (path_target(), command_target(None));
        let mut all = repository_targets([false, true, false]);
        all.extend([
            enabled("tmp", false, Which::Paths(&tmp)),
            enabled("without", false, Which::Command(&without)),
            enabled("containers", true, Which::Containers),
        ]);

        assert_eq!(
            parts(&select(Kind::DryRun(Whose::Automatic), all)),
            [
                ("worktrunk-trash", Part::Unasked),
                ("containers", Part::Unasked)
            ]
        );
    }

    #[test]
    fn a_command_target_with_a_dry_run_is_never_held() {
        let (with_dry_run, without) = (command_target(Some("list")), command_target(None));
        let commands = |unattended| {
            vec![
                enabled("with-dry-run", unattended, Which::Command(&with_dry_run)),
                enabled("without", unattended, Which::Command(&without)),
            ]
        };

        assert_eq!(
            parts(&select(Kind::Automatic, commands(false))),
            [("without", Part::Held)]
        );
        assert_eq!(
            parts(&select(Kind::Automatic, commands(true))),
            [("with-dry-run", Part::Unasked), ("without", Part::Unasked)]
        );
    }

    #[test]
    fn the_container_target_is_never_held() {
        let containers = |unattended| vec![enabled("containers", unattended, Which::Containers)];

        assert_eq!(parts(&select(Kind::Automatic, containers(false))), []);
        assert_eq!(
            parts(&select(Kind::Automatic, containers(true))),
            [("containers", Part::Unasked)]
        );
    }

    #[test]
    fn the_first_repository_target_that_runs_reports_the_discovery() {
        let tmp = path_target();
        let with_paths = |unattended| {
            let mut all = vec![enabled("tmp", true, Which::Paths(&tmp))];
            all.extend(repository_targets(unattended));
            all
        };

        for kind in KINDS {
            let selected = select(kind, with_paths([true, true, true]));
            assert_eq!(reporting(&selected), ["worktrees"], "{kind:?}");
        }
        for kind in [Kind::Automatic, Kind::DryRun(Whose::Automatic)] {
            let selected = select(kind, with_paths([false, false, true]));
            assert_eq!(reporting(&selected), ["git-tmp"], "{kind:?}");
            let selected = select(kind, with_paths([false, false, false]));
            assert_eq!(reporting(&selected), [""; 0], "{kind:?}");
        }
    }

    #[test]
    fn a_held_worktrees_target_leaves_the_discovery_to_the_next_repository_target() {
        let selected = select(Kind::Automatic, repository_targets([false, true, true]));

        assert_eq!(
            parts(&selected),
            [
                ("worktrees", Part::Held),
                ("worktrunk-trash", Part::Unasked),
                ("git-tmp", Part::Unasked),
            ]
        );
        assert_eq!(reporting(&selected), ["worktrunk-trash"]);
    }

    fn path_target() -> config::PathTarget {
        config::PathTarget {
            name: "old".to_owned(),
            unattended: false,
            patterns: Vec::new(),
            older_than: std::time::Duration::ZERO,
            files_only: false,
        }
    }
}
