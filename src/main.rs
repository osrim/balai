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
use config::Config;
use console::{Key, Term};
use discovery::FailedRead;
use error::{Hinted, Report};
use plan::{DryRunFooter, Plan, SkippedCheck};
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
use target::worktrunk_trash::WorktrunkTrash;
use target::{Completion, Detail, FreedTotal, LeftOut, PlanTotal, Target, View};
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

fn clean(args: &CleanArgs, env: &term::Env, screen: &mut Screen) -> anyhow::Result<Cleaned> {
    detached::end_calls_on_interrupt().context("can't watch for Ctrl-C")?;
    if args.unattended {
        screen.leave_no_rows();
    }
    let home = env::home_dir().context("can't find your home folder")?;
    let lock = if args.dry_run {
        None
    } else {
        let Some(lock) = lock::acquire(&home)? else {
            if args.unattended {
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
        if args.unattended {
            screen.log_to(RunLog::start(&home));
        }
        Some(lock)
    };
    let kind = if args.unattended {
        run_record::Run::Unattended
    } else {
        run_record::Run::Interactive
    };
    let config_path = config::path(env::var_os("XDG_CONFIG_HOME").as_deref(), &home);
    let mut config = match config::read(&config_path, &home) {
        Ok(config) => config,
        Err(error) => {
            if lock.is_some() {
                // shortcut: a record it can't write is dropped, so the setup error alone shows.
                let _ = SetupError::new(SystemTime::now(), kind, &error).write(&home);
            }
            return Err(error);
        }
    };
    let mut failed_reads = Vec::new();
    if !args.dry_run && !args.unattended {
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
        dry_run: args.dry_run,
        detail: if args.verbose {
            Detail::Verbose
        } else if args.unattended && !args.dry_run {
            Detail::Items
        } else {
            Detail::Short
        },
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
        unattended: args.unattended,
        dry_run: args.dry_run,
    };
    if args.dry_run {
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
            unattended: args.unattended,
            verbose: view.detail == Detail::Verbose,
            width: view.width,
        })?;
        return Ok(Cleaned::Ended(exit_code(!run.has_failed_steps())));
    }
    let mut run = match planner.plan(env, screen) {
        Ok(run) => run,
        Err(no_match) => return wrong_repos(no_match, screen),
    };
    let questions: usize = run.targets.iter().map(|target| target.questions()).sum();
    if args.unattended || questions == 0 {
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
        plan_view: !args.unattended && questions > 0,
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
        kind,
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
    unattended: bool,
    dry_run: bool,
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
    /// Whether a target the config turns on runs in this run: an unattended run runs only the
    /// targets set to run unattended.
    fn runs(&self, runs_unattended: bool) -> bool {
        !self.unattended || runs_unattended
    }

    /// Whether a target the run leaves out is planned for the run record.
    fn records(&self, runs_unattended: bool) -> bool {
        !self.runs(runs_unattended) && !self.dry_run
    }

    /// Plans every target that runs, with the live line on screen, which the first write after
    /// it clears.
    fn plan(&self, env: &term::Env, screen: &mut Screen) -> Result<Run<'a>, NoMatch> {
        let targets = &self.config.targets;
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
        let repositories = discovery.repositories.clone();
        let mut planned: Vec<Box<dyn Target + 'a>> = Vec::new();
        let mut not_unattended: Vec<Box<dyn Target + 'a>> = Vec::new();
        let worktrees_target = |discovery| {
            Box::new(target::worktrees::Worktrees::new(
                self.config,
                self.config_path,
                self.home,
                discovery,
                self.unattended,
            ))
        };
        let mut unreported_discovery = if self.runs(targets.worktrees.unattended) {
            planned.push(worktrees_target(discovery));
            Plan::default()
        } else {
            if self.records(targets.worktrees.unattended) {
                not_unattended.push(worktrees_target(worktrees::Discovery {
                    found: Plan::default(),
                    repositories: repositories.clone(),
                }));
            }
            discovery.found
        };
        let mut discovery_for = |runs: bool| {
            if runs {
                mem::take(&mut unreported_discovery)
            } else {
                Plan::default()
            }
        };
        let worktrunk_trash = &targets.worktrunk_trash;
        if worktrunk_trash.enabled {
            let runs = self.runs(worktrunk_trash.unattended);
            let trash = Box::new(WorktrunkTrash::new(
                repositories.clone(),
                discovery_for(runs),
                self.home,
                self.config_path,
            ));
            if runs {
                planned.push(trash);
            } else if self.records(worktrunk_trash.unattended) {
                not_unattended.push(trash);
            }
        }
        let git_tmp = &targets.git_tmp;
        if git_tmp.enabled {
            let runs = self.runs(git_tmp.unattended);
            let git_tmp_target = Box::new(GitTmp::new(
                repositories,
                discovery_for(runs),
                self.home,
                self.config_path,
            ));
            if runs {
                planned.push(git_tmp_target);
            } else if self.records(git_tmp.unattended) {
                not_unattended.push(git_tmp_target);
            }
        }
        for path_target in &targets.paths {
            let paths = Box::new(Paths::new(path_target, self.home));
            if self.runs(path_target.unattended) {
                planned.push(paths);
            } else if self.records(path_target.unattended) {
                not_unattended.push(paths);
            }
        }
        // shortcut: a command target with a dry run and the container target, when they don't run
        // unattended, stay unplanned, so the run starts none of their programs, and the record lacks them.
        let deadlines = Deadlines {
            dry_run: detached::deadline(),
            command: COMMAND_DEADLINES * detached::deadline(),
        };
        for command_target in &targets.commands {
            let cleanup = Box::new(Cleanup::new(command_target, self.home, deadlines));
            if self.runs(command_target.unattended) {
                planned.push(cleanup);
            } else if self.records(command_target.unattended) && command_target.dry_run.is_none() {
                not_unattended.push(cleanup);
            }
        }
        let containers = &targets.containers;
        if containers.enabled && self.runs(containers.unattended) {
            planned.push(Box::new(Containers::new(
                Runtime::all(),
                self.home,
                deadlines,
            )));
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
        screen.print(&LeftOut {
            names: &self.left_out,
            width: view.width,
        })?;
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
            .filter(|target| target.questions() > 0)
            .count();
        let title = plan_view::title(
            target::run_total(self.targets.iter().map(|target| target.planned_size())),
            with_questions,
        );
        let plans_at = |width, detail| {
            let view = View {
                width,
                detail,
                ..view
            };
            let mut plans: Vec<Box<dyn Render + '_>> = self
                .targets
                .iter()
                .map(|target| target.listing(view))
                .collect();
            plans.push(Box::new(LeftOut {
                names: &self.left_out,
                width,
            }));
            plans
        };
        let mut plan_view =
            plan_view::PlanView::open(screen.decisions().1, title, questions, plans_at)?;
        let asked = prompt::ask_every(&mut self.targets, &mut plan_view, &mut prompt::System);
        drop(plan_view);
        asked
    }

    /// After a quit, removes nothing: prints the steps that failed so far, then says so.
    fn quit(&self, stopped: bool, screen: &mut Screen) -> anyhow::Result<u8> {
        for target in &self.targets {
            screen.print(&*target.failures_before_removal())?;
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
