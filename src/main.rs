mod cli;
mod config;
mod detached;
mod discovery;
mod display;
mod error;
mod fetch;
mod gh;
mod git;
mod glob;
mod home;
mod home_scan;
mod identity;
mod keys;
mod lock;
mod merged;
mod notice;
mod plan;
mod plan_view;
mod pool;
mod progress;
mod prompt;
mod question;
mod removal;
mod review;
mod run_log;
mod run_record;
mod safety;
mod schedule;
mod scope;
mod screen;
mod setup;
mod size;
mod style;
mod target;
mod term;
mod weekly_check;
mod worktree_removal;
mod worktrees;

#[cfg(test)]
mod test_support;

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::mem;
use std::path::Path;
use std::process::ExitCode;
use std::time::SystemTime;

use anyhow::{Context, bail};
use cli::{CleanArgs, Command};
use config::{Config, Which};
use console::{Key, Term};
use discovery::FailedRead;
use error::{Hinted, Report};
use plan::{DryRunFooter, FailedSection, Plan, SkippedCheck};
use progress::{End, Phase, Progress};
use prompt::{Applying, Asked, Interrupted, Left};
use question::{Field, Pressed};
use run_log::RunLog;
use run_record::{LeftBehind, Record, SetupError};
use rustix::termios::{self, QueueSelector};
use scope::NoMatch;
use screen::{Render, Screen, Styled};
use size::Size;
use target::command::{Cleanup, Deadlines};
use target::containers::{Containers, Runtime};
use target::git_tmp::GitTmp;
use target::paths::Paths;
use target::worktrees::Worktrees;
use target::worktrunk_trash::WorktrunkTrash;
use target::{Completion, Detail, FreedTotal, Part, PlanTotal, Printed, Target, View};
use term::Decision;

const SUCCEEDED: u8 = 0;
const FAILED: u8 = 1;
const WRONG_ARGUMENTS: u8 = 2;
const STOPPED_BY_CTRL_C: u8 = 130;
/// A command target's command may take this many fetch deadlines, as it removes what its
/// dry run only lists.
const COMMAND_DEADLINES: u32 = 10;

fn main() -> ExitCode {
    let env = term::Env::from_process();
    let mut screen = Screen::new(&env);
    let (stdout, stderr) = screen.decisions();
    let ran = match cli::parse(stdout, stderr).command {
        None => home::run(&env, &mut screen),
        Some(Command::Clean(args)) => clean(&args, &env, &mut screen).map(Cleaned::code),
        Some(Command::Setup) => setup::run(&env, &mut screen),
        Some(Command::Completion { shell }) => print_completion(shell),
    };
    let exit_code = ran.unwrap_or_else(|error| {
        let _ = screen.show_fatal(&Report(&error));
        FAILED
    });
    ExitCode::from(screen.finish_log(exit_code))
}

fn print_completion(shell: cli::Shell) -> anyhow::Result<u8> {
    io::stdout().write_all(&cli::completion(shell))?;
    Ok(SUCCEEDED)
}

/// How `balai clean` ended, which decides where a run started from the home screen goes next.
enum Cleaned {
    /// Left the plan view with `q`, so nothing was removed.
    Quit(u8),
    /// Removed what it could and printed the summary; `details` is the summary as `--verbose`
    /// prints it.
    Summarized { code: u8, details: String },
    /// Ended before a summary, or ran dry.
    Ended(u8),
}

impl Cleaned {
    fn code(self) -> u8 {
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

fn clean(args: &CleanArgs, env: &term::Env, screen: &mut Screen) -> anyhow::Result<Cleaned> {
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
        let work: Vec<String> = run
            .targets
            .iter()
            .flat_map(|target| target.dry_run_work())
            .collect();
        screen.show(&DryRunFooter {
            work: &work,
            repos: &args.repos,
            unattended: kind.plans_as_automatic(),
            verbose: view.detail == Detail::Verbose,
            width: view.width,
        })?;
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
            Asked::Quit => return Ok(Cleaned::Quit(run.quit(false, screen)?)),
            Asked::Stopped => return Ok(Cleaned::Ended(run.quit(true, screen)?)),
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

/// A command that asks questions, and what it says when it has no terminal to ask in.
struct Interactive {
    command: &'static str,
    why: &'static str,
    no_terminal_hint: &'static str,
    dumb_terminal_hint: &'static str,
}

const CLEAN: Interactive = Interactive {
    command: "balai clean",
    why: "asks before it removes anything",
    no_terminal_hint: "run balai clean --dry-run to see what it would remove",
    dumb_terminal_hint: "run balai clean --dry-run to see what it would remove",
};

const HOME: Interactive = Interactive {
    command: "balai",
    why: "shows a menu",
    no_terminal_hint: "run balai --help to see the commands",
    dumb_terminal_hint: CLEAN.dumb_terminal_hint,
};

const SETUP: Interactive = Interactive {
    command: "balai setup",
    why: "asks about each setting",
    no_terminal_hint: "run balai setup in a terminal",
    dumb_terminal_hint: "run balai setup in a terminal that sets TERM",
};

fn require_terminal(
    has_terminal: bool,
    env: &term::Env,
    interactive: &Interactive,
) -> anyhow::Result<()> {
    let command = interactive.command;
    if !has_terminal {
        bail!(Hinted::new(
            format!("{command} {}, so run it in a terminal", interactive.why),
            interactive.no_terminal_hint,
        ));
    }
    if !env.can_move_cursor() {
        let term = if env.term_is_set() {
            "TERM=dumb"
        } else {
            "TERM is unset"
        };
        bail!(Hinted::new(
            format!("{command} needs a terminal that can move the cursor ({term})"),
            interactive.dumb_terminal_hint,
        ));
    }
    Ok(())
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
        for target in targets.iter_mut().chain(&mut not_unattended) {
            target.plan(screen.progress());
        }
        Ok(Run {
            targets,
            left_out,
            not_unattended,
        })
    }
}

impl Run<'_> {
    fn print_plan(&self, view: View, screen: &mut Screen) -> io::Result<()> {
        for target in &self.targets {
            screen.print(&*target.listing(view))?;
        }
        let left_out = target::left_out(&self.left_out, view.width);
        screen.print(&Printed(left_out.into_iter().collect(), view))?;
        screen.print(&PlanTotal(target::run_total(
            self.targets.iter().map(|target| target.planned_size()),
        )))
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
                .map(|target| target.sections(view))
                .chain([left_out.into_iter().collect()])
                .collect()
        };
        let mut plan_view =
            plan_view::PlanView::open(screen.decisions().1, title, questions, view, sections_at)?;
        let asked = prompt::ask_every(&mut self.targets, &mut plan_view, &mut prompt::System);
        drop(plan_view);
        asked
    }

    /// After a quit, removes nothing: prints the steps that failed so far, then says so.
    fn quit(&self, stopped: bool, screen: &mut Screen) -> anyhow::Result<u8> {
        for target in &self.targets {
            screen.print(&FailedSection(target.failed()))?;
        }
        screen.print(&"\nNothing removed.\n".to_owned())?;
        if stopped {
            screen.print(&"Stopped.\n".to_owned())?;
            return Ok(STOPPED_BY_CTRL_C);
        }
        Ok(exit_code(!self.has_failed_steps()))
    }
}

fn stderr_columns() -> Option<u16> {
    termios::tcgetwinsize(io::stderr())
        .ok()
        .map(|size| size.ws_col)
}

fn exit_code(succeeded: bool) -> u8 {
    if succeeded { SUCCEEDED } else { FAILED }
}

struct Terminal<'a> {
    screen: &'a mut Screen,
    env: &'a term::Env,
}

impl Applying for Terminal<'_> {
    fn report(&mut self, value: &dyn Render) {
        self.screen
            .record(value)
            .expect("failed printing to stdout");
    }

    fn records_to_terminal(&self) -> bool {
        self.screen.stdout_is_terminal()
    }

    fn leaves_rows(&self) -> bool {
        self.screen.leaves_rows(self.env)
    }

    fn start_progress(&mut self, phase: Phase) {
        self.screen.start_progress(self.env, phase);
    }

    fn progress(&self) -> &dyn Progress {
        self.screen.progress()
    }
}

impl Terminal<'_> {
    /// The terminal columns the questions wrap at.
    fn width(&self) -> usize {
        self.env.width(stderr_columns())
    }

    /// Redraws the question after each key until one answers it, then leaves the answered line.
    fn ask<F: Field>(&mut self, question: &str, mut field: F) -> anyhow::Result<F::Answer> {
        let decision = self.screen.decisions().1;
        self.open_frame(&field.lines(question, self.width(), Decision::PLAIN))?;
        let answer = loop {
            self.draw(&field.lines(question, self.width(), decision))?;
            match field.press(&read_key()?) {
                Pressed::Waiting => {}
                Pressed::Answered(answer) => break Ok(answer),
                Pressed::Stopped => break Err(anyhow::Error::new(Interrupted)),
                Pressed::Left => break Err(anyhow::Error::new(Left)),
            }
        };
        let label = match &answer {
            Ok(answer) => F::label(answer),
            Err(error) if error.is::<Left>() => "left".to_owned(),
            Err(_) => "stopped".to_owned(),
        };
        let lines = question::answered(question, &label, self.width(), decision);
        let err = self.screen.err()?;
        write!(err, "{RESTORE_CURSOR}{ERASE_BELOW}")?;
        for line in lines {
            writeln!(err, "{line}")?;
        }
        answer
    }

    // Reserve room below the prompt so a redraw can grow without moving the saved cursor.
    fn open_frame(&mut self, lines: &[String]) -> anyhow::Result<()> {
        termios::tcflush(io::stdin(), QueueSelector::IFlush)
            .context("can't discard the keys typed before the question")?;
        let columns = termios::tcgetwinsize(io::stderr()).map_or(0, |size| size.ws_col);
        let below = frame_rows(lines, columns) - 1;
        let err = self.screen.err()?;
        if below > 0 {
            write!(err, "{}\x1b[{below}A", "\n".repeat(below))?;
        }
        write!(err, "{SAVE_CURSOR}")?;
        err.flush()?;
        Ok(())
    }

    fn draw(&mut self, lines: &[String]) -> anyhow::Result<()> {
        let err = self.screen.err()?;
        write!(err, "{RESTORE_CURSOR}{ERASE_BELOW}{}", lines.join("\n"))?;
        err.flush()?;
        Ok(())
    }
}

fn read_key() -> anyhow::Result<Key> {
    let term = Term::stderr();
    if !term.is_term() {
        bail!("can't read a key: stderr is not a terminal");
    }
    term.read_key_raw().context("can't read a key")
}

const SAVE_CURSOR: &str = "\x1b7";
const RESTORE_CURSOR: &str = "\x1b8";
const ERASE_BELOW: &str = "\x1b[J";

fn frame_rows(lines: &[String], columns: u16) -> usize {
    let columns = if columns == 0 {
        80
    } else {
        usize::from(columns)
    };
    lines
        .iter()
        .map(|line| line.chars().count().div_ceil(columns).max(1))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::assert_error_screen;

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|&text| text.to_owned()).collect()
    }

    fn env(vars: &[(&str, &str)]) -> term::Env {
        term::Env::read(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
    }

    const XTERM: (&str, &str) = ("TERM", "xterm-256color");

    fn kind(unattended: bool, dry_run: bool) -> Kind {
        Kind::of(&CleanArgs {
            dry_run,
            verbose: false,
            repos: Vec::new(),
            unattended,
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

    fn enabled<'a>(name: &'a str, unattended: bool, which: Which<'a>) -> config::Enabled<'a> {
        config::Enabled {
            name,
            unattended,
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

    #[test]
    fn a_terminal_that_can_move_the_cursor_can_run_clean() {
        assert!(require_terminal(true, &env(&[XTERM]), &CLEAN).is_ok());
    }

    #[test]
    fn no_terminal_renders_as_screen_30() {
        let error = require_terminal(false, &env(&[XTERM]), &CLEAN).unwrap_err();

        assert_error_screen("error-30-no-terminal.txt", &error);
    }

    #[test]
    fn a_dumb_terminal_renders_as_screen_30() {
        let error = require_terminal(true, &env(&[("TERM", "dumb")]), &CLEAN).unwrap_err();

        assert_error_screen("error-30-term-dumb.txt", &error);
    }

    #[test]
    fn an_unset_or_empty_term_is_named_as_unset() {
        for vars in [&[][..], &[("TERM", "")]] {
            let error = require_terminal(true, &env(vars), &CLEAN).unwrap_err();

            assert_eq!(
                error.to_string(),
                "balai clean needs a terminal that can move the cursor (TERM is unset)"
            );
        }
    }

    #[test]
    fn a_frame_counts_one_row_per_line_that_fits() {
        assert_eq!(frame_rows(&lines(&["? Remove? (y/N) "]), 80), 1);
        assert_eq!(frame_rows(&lines(&["? Pick ", "> Keep it", ""]), 80), 3);
    }

    #[test]
    fn a_frame_counts_the_rows_of_a_wrapped_line() {
        assert_eq!(frame_rows(&lines(&[&"x".repeat(60), ""]), 60), 2);
        assert_eq!(frame_rows(&lines(&[&"x".repeat(120)]), 60), 2);
        assert_eq!(frame_rows(&lines(&[&"x".repeat(121)]), 60), 3);
    }

    #[test]
    fn a_frame_assumes_80_columns_when_the_width_is_unknown() {
        assert_eq!(frame_rows(&lines(&[&"x".repeat(81)]), 0), 2);
    }
}
