use std::env;
use std::fmt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};

use super::entries;
use super::{Detail, Target, View};
use crate::config::CommandTarget;
use crate::detached;
use crate::display;
use crate::plan::{self, FailedSection, Failure, Step};
use crate::progress::{End, Phase, Progress};
use crate::prompt::{Applying, Launch, Prompt};
use crate::run_record::{Held, LeftBehind};
use crate::screen::Render;
use crate::size::Size;
use crate::style;
use crate::term::Decision;

const DRY_RUN: &str = "Checking what would be removed";
const RUNNING: &str = "Running";

/// How long a dry run and a command may take.
#[derive(Debug, Clone, Copy)]
pub struct Deadlines {
    pub dry_run: Duration,
    pub command: Duration,
}

/// A tool's own cleanup command, which runs when its program is on `PATH`.
pub struct Cleanup<'a> {
    target: &'a CommandTarget,
    home: &'a Path,
    deadlines: Deadlines,
    /// The target's name as the config gives it.
    name: String,
    /// The command as the plan shows it.
    command: String,
    /// What headings and questions call it: a built-in's command, or the name a user gave theirs.
    title: String,
    plan: Planned,
    /// The dry run that failed while planning.
    plan_failures: Vec<Failure>,
    ran: Ran,
}

#[derive(Debug, PartialEq)]
enum Planned {
    /// Not planned yet, or its dry run showed nothing to do or failed.
    Nothing,
    /// Its program isn't on `PATH`.
    NotInstalled,
    /// What the plan shows of what the command would do: the dry run's output, or the command.
    Run(String),
}

#[derive(Debug, Default)]
enum Ran {
    #[default]
    NotAsked,
    Declined,
    /// Answered yes, to run once every target is asked.
    Approved,
    Succeeded(String),
    Failed(Vec<Failure>),
}

/// A command that exited with an error, with what it wrote.
#[derive(Debug)]
pub struct Failed {
    pub command: String,
    pub status: ExitStatus,
    pub output: String,
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.status.code(), self.status.signal()) {
            (Some(code), _) => write!(f, "{} exited with code {code}", self.command),
            (None, Some(signal)) => write!(f, "{} ended by signal {signal}", self.command),
            (None, None) => write!(f, "{} failed", self.command),
        }
    }
}

impl std::error::Error for Failed {}

impl<'a> Cleanup<'a> {
    pub fn new(target: &'a CommandTarget, home: &'a Path, deadlines: Deadlines) -> Self {
        Self {
            target,
            home,
            deadlines,
            name: display::escaped(&target.name),
            command: shown(&target.command),
            title: if super::label(&target.name).is_some() {
                shown(&target.command)
            } else {
                display::escaped(&target.name)
            },
            plan: Planned::Nothing,
            plan_failures: Vec::new(),
            ran: Ran::default(),
        }
    }

    /// The skipped check when the target's program isn't on `PATH`.
    fn not_installed(&self) -> String {
        let program = display::escaped(&self.target.requires);
        format!("{}: {program} isn't installed", self.title)
    }

    fn failure(&self, error: anyhow::Error) -> Failure {
        Failure {
            step: Step::Command(self.name.clone()),
            error,
        }
    }
}

impl Target for Cleanup<'_> {
    fn name(&self) -> &str {
        &self.name
    }

    fn in_repositories(&self) -> bool {
        false
    }

    fn plan(&mut self, progress: &dyn Progress) {
        if !is_installed(&self.target.requires) {
            self.plan = Planned::NotInstalled;
            let program = display::escaped(&self.target.requires);
            progress.end(End::Skipped(format!(
                "{} · skipped, {program} isn't installed",
                self.title
            )));
            return;
        }
        let Some(dry_run) = &self.target.dry_run else {
            self.plan = Planned::Run(self.command.clone());
            return;
        };
        progress.phase(Phase::Counted {
            activity: DRY_RUN,
            items: vec![self.title.clone()],
        });
        let end =
            match execute(dry_run, Some(self.home), self.deadlines.dry_run).map(Written::joined) {
                Ok(output) if display::lines(&output).next().is_none() => {
                    End::Done(format!("{} · nothing to do", self.title))
                }
                Ok(output) => {
                    self.plan = Planned::Run(output);
                    End::Done(format!("{} · found work", self.title))
                }
                Err(error) => {
                    self.plan_failures.push(self.failure(error));
                    End::Failed(format!("{} · dry run failed", self.title))
                }
            };
        progress.finished(0);
        progress.end(end);
    }

    fn listing(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Listing {
            cleanup: self,
            width: view.width,
            dry_run: view.dry_run,
            lists_items: view.detail != Detail::Short,
        })
    }

    fn dry_run_work(&self) -> Vec<String> {
        match self.plan {
            Planned::Run(_) => vec![format!("run {}", self.title)],
            Planned::Nothing | Planned::NotInstalled => Vec::new(),
        }
    }

    fn questions(&self) -> usize {
        usize::from(matches!(self.plan, Planned::Run(_)))
    }

    fn ask(&mut self, prompt: &mut dyn Prompt, _: &mut dyn Launch) -> Result<()> {
        if !matches!(self.plan, Planned::Run(_)) {
            return Ok(());
        }
        self.ran = match prompt.confirm(&format!("Run {}?", self.command))? {
            true => Ran::Approved,
            false => Ran::Declined,
        };
        Ok(())
    }

    fn apply(&mut self, applying: &mut dyn Applying) {
        if !matches!(self.ran, Ran::Approved) {
            return;
        }
        applying.start_progress(Phase::Counted {
            activity: RUNNING,
            items: vec![self.title.clone()],
        });
        applying.progress().started(0);
        let command = execute(
            &self.target.command,
            Some(self.home),
            self.deadlines.command,
        );
        let row;
        (self.ran, row) = match command.map(Written::joined) {
            Ok(output) => (
                Ran::Succeeded(output),
                End::Done(format!("Ran {}", self.title)),
            ),
            Err(error) => (
                Ran::Failed(vec![self.failure(error)]),
                End::Failed(format!("{} · failed", self.title)),
            ),
        };
        applying.progress().finished(0);
        applying.progress().end(row);
    }

    fn outcome(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Outcome {
            plan_failures: if view.plan_view {
                &self.plan_failures
            } else {
                &[]
            },
            cleanup: self,
            width: view.width,
            lists_output: view.detail != Detail::Short,
        })
    }

    fn failures_before_removal(&self) -> Box<dyn Render + '_> {
        Box::new(FailedSection(entries::failed(
            &self.plan_failures,
            &[],
            self.home,
        )))
    }

    fn planned_size(&self) -> Option<Size> {
        matches!(self.plan, Planned::Run(_)).then_some(Size::UNKNOWN)
    }

    fn freed(&self) -> Option<Size> {
        matches!(self.ran, Ran::Succeeded(_)).then_some(Size::UNKNOWN)
    }

    fn has_failed_steps(&self) -> bool {
        !self.plan_failures.is_empty() || matches!(self.ran, Ran::Failed(_))
    }

    fn left_behind(&self) -> LeftBehind {
        let ran_failures = match &self.ran {
            Ran::Failed(failures) => failures.as_slice(),
            Ran::NotAsked | Ran::Declined | Ran::Approved | Ran::Succeeded(_) => &[],
        };
        let failed_steps = entries::failed(&self.plan_failures, ran_failures, self.home).steps();
        let skipped_checks = match self.plan {
            Planned::NotInstalled => vec![self.not_installed()],
            Planned::Nothing | Planned::Run(_) => Vec::new(),
        };
        let held = match self.ran {
            Ran::Declined => vec![Held::answered_no(
                &self.name,
                shown(&self.target.command),
                Size::UNKNOWN,
            )],
            Ran::NotAsked | Ran::Approved | Ran::Succeeded(_) | Ran::Failed(_) => Vec::new(),
        };
        LeftBehind {
            failed_steps,
            skipped_checks,
            held,
            ..LeftBehind::default()
        }
    }
}

/// Whether `program` names an executable file in a folder on `PATH`, or is a path to one.
fn is_installed(program: &str) -> bool {
    let folders = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&folders).any(|folder| {
        folder
            .join(program)
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    })
}

/// The arguments as a shell would take them, with control characters escaped.
fn shown(arguments: &[String]) -> String {
    let words: Vec<String> = arguments
        .iter()
        .map(|argument| display::shell_word(argument))
        .collect();
    display::escaped(&words.join(" "))
}

/// What a program wrote.
pub struct Written {
    pub stdout: String,
    pub stderr: String,
}

impl Written {
    /// Stdout, then stderr.
    fn joined(self) -> String {
        self.stdout + &self.stderr
    }
}

/// Runs a program and its arguments without a shell, in `folder` or else balai's own working
/// folder, within `deadline`, and returns what it wrote; a non-zero exit fails with `Failed`,
/// which holds stdout, then stderr.
pub fn execute(arguments: &[String], folder: Option<&Path>, deadline: Duration) -> Result<Written> {
    let shown = shown(arguments);
    let (program, rest) = arguments
        .split_first()
        .expect("the config refuses an empty command");
    let mut command = Command::new(program);
    command.args(rest);
    if let Some(folder) = folder {
        command.current_dir(folder);
    }
    let output = detached::run(&mut command, deadline, || false)
        .with_context(|| format!("can't run {shown}"))?
        .ok_or_else(|| {
            anyhow!(
                "{shown} didn't finish within {}",
                detached::seconds(deadline)
            )
        })?;
    let written = Written {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    if !output.status.success() {
        return Err(Failed {
            command: shown,
            status: output.status,
            output: written.joined(),
        }
        .into());
    }
    Ok(written)
}

/// The plan's sections for one command target: what it would do, the check it skipped, and
/// the dry run that failed.
struct Listing<'a> {
    cleanup: &'a Cleanup<'a>,
    width: usize,
    dry_run: bool,
    /// Shows the dry run's output under the heading.
    lists_items: bool,
}

impl Render for Listing<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let cleanup = self.cleanup;
        match &cleanup.plan {
            Planned::Nothing => {}
            Planned::Run(shown) => {
                writeln!(f)?;
                plan::write_action(
                    f,
                    decision,
                    (self.width, self.dry_run),
                    &format!("Run {}", cleanup.title),
                    "size unknown until it runs",
                )?;
                if self.lists_items {
                    for line in display::lines(shown) {
                        writeln!(f, "  {}", display::escaped(line))?;
                    }
                }
            }
            Planned::NotInstalled => {
                writeln!(f)?;
                let heading = decision.style(style::HEADING);
                writeln!(f, "{heading}Couldn't check{heading:#}")?;
                let program = display::escaped(&cleanup.target.requires);
                writeln!(f, "  {}", cleanup.not_installed())?;
                plan::write_hint(
                    f,
                    decision,
                    &format!(
                        "install {program} or add it to PATH, or set enabled = false in \
                         [targets.{}]",
                        cleanup.name
                    ),
                )?;
            }
        }
        if !cleanup.plan_failures.is_empty() {
            writeln!(f)?;
            entries::failed(&cleanup.plan_failures, &[], cleanup.home).render(f, decision)?;
        }
        Ok(())
    }
}

/// What running the command gave, after the questions; empty when it asked nothing.
struct Outcome<'a> {
    plan_failures: &'a [Failure],
    cleanup: &'a Cleanup<'a>,
    width: usize,
    /// Shows the command's output under its result.
    lists_output: bool,
}

impl Render for Outcome<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let name = &self.cleanup.title;
        match &self.cleanup.ran {
            Ran::NotAsked => {}
            Ran::Declined | Ran::Approved => {
                writeln!(f)?;
                writeln!(f, "Skipped {name}")?;
            }
            Ran::Succeeded(output) => {
                writeln!(f)?;
                let heading = decision.style(style::HEADING);
                for line in display::wrap_hanging(&format!("Ran {name}"), self.width, 2) {
                    writeln!(f, "{heading}{line}{heading:#}")?;
                }
                if self.lists_output {
                    let muted = decision.style(style::MUTED);
                    for line in display::lines(output) {
                        writeln!(f, "  {muted}{}{muted:#}", display::escaped(line))?;
                    }
                }
            }
            Ran::Failed(_) => {}
        }
        let removal = match &self.cleanup.ran {
            Ran::Failed(failures) => &failures[..],
            _ => &[],
        };
        FailedSection(entries::failed(
            self.plan_failures,
            removal,
            self.cleanup.home,
        ))
        .render(f, decision)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::progress::Silent;
    use crate::screen::Styled;
    use crate::test_support::{Recorder, Reply, Script, answer_then_apply};

    const VIEW: View = View {
        width: 80,
        dry_run: false,
        detail: Detail::Items,
        plan_view: false,
    };
    const DEADLINES: Deadlines = Deadlines {
        dry_run: Duration::from_secs(20),
        command: Duration::from_secs(20),
    };
    const HOME: &str = "/";

    fn words(arguments: &[&str]) -> Vec<String> {
        arguments.iter().map(|&word| word.to_owned()).collect()
    }

    fn sh(script: &str) -> Vec<String> {
        words(&["sh", "-c", script])
    }

    fn target(command: Vec<String>, dry_run: Option<Vec<String>>) -> CommandTarget {
        CommandTarget {
            name: "tool-clean".to_owned(),
            unattended: false,
            requires: command[0].clone(),
            command,
            dry_run,
        }
    }

    fn planned(target: &CommandTarget, deadlines: Deadlines) -> Cleanup<'_> {
        let mut cleanup = Cleanup::new(target, Path::new(HOME), deadlines);
        cleanup.plan(&Silent);
        cleanup
    }

    fn render(value: &dyn Render) -> String {
        Styled::new(value, Decision::PLAIN).to_string()
    }

    fn apply(cleanup: &mut Cleanup, replies: Vec<Reply>) -> (Script, Result<()>) {
        answer_then_apply(cleanup, replies)
    }

    #[test]
    fn the_plan_shows_the_dry_run_output_and_the_question_names_the_command() {
        let target = target(
            sh("echo removed"),
            Some(sh("echo would remove node@20; echo from stderr >&2")),
        );
        let mut cleanup = planned(&target, DEADLINES);

        assert_eq!(
            render(&*cleanup.listing(VIEW)),
            "\n+ Run tool-clean  size unknown until it runs\n  would remove node@20\n  \
             from stderr\n"
        );
        assert_eq!(cleanup.dry_run_work(), ["run tool-clean"]);
        assert_eq!(cleanup.planned_size(), Some(Size::UNKNOWN));

        let (script, applied) = apply(&mut cleanup, vec![Reply::No]);

        applied.unwrap();
        assert_eq!(script.questions, ["Run sh -c 'echo removed'?"]);
        assert_eq!(cleanup.freed(), None);
        assert_eq!(
            cleanup.left_behind().held,
            [Held::answered_no(
                "tool-clean",
                "sh -c 'echo removed'",
                Size::UNKNOWN
            )]
        );
    }

    #[test]
    fn a_target_without_a_dry_run_shows_the_command_it_would_run() {
        let target = target(words(&["printf", "%s", "a b"]), None);

        let cleanup = planned(&target, DEADLINES);

        assert_eq!(
            render(&*cleanup.listing(VIEW)),
            "\n+ Run tool-clean  size unknown until it runs\n  printf %s 'a b'\n"
        );
    }

    #[test]
    fn a_dry_run_without_output_adds_nothing_and_asks_nothing() {
        let target = target(sh("echo removed"), Some(sh("true")));
        let mut cleanup = planned(&target, DEADLINES);

        let (script, applied) = apply(&mut cleanup, Vec::new());

        applied.unwrap();
        assert!(script.questions.is_empty());
        assert_eq!(render(&*cleanup.listing(VIEW)), "");
        assert!(cleanup.dry_run_work().is_empty());
        assert_eq!(cleanup.planned_size(), None);
        assert_eq!(render(&*cleanup.outcome(VIEW)), "");
        assert!(!cleanup.has_failed_steps());
    }

    #[test]
    fn a_target_whose_program_is_not_installed_is_a_skipped_check() {
        let mut target = target(sh("echo removed"), None);
        target.requires = "balai-test-not-installed".to_owned();
        let mut cleanup = planned(&target, DEADLINES);

        let (script, applied) = apply(&mut cleanup, Vec::new());

        applied.unwrap();
        assert!(script.questions.is_empty());
        assert_eq!(
            render(&*cleanup.listing(VIEW)),
            "\nCouldn't check\n  tool-clean: balai-test-not-installed isn't installed\n    \
             hint: install balai-test-not-installed or add it to PATH, or set enabled = false \
             in [targets.tool-clean]\n"
        );
        assert!(cleanup.dry_run_work().is_empty());
        assert!(!cleanup.has_failed_steps());
        assert_eq!(
            cleanup.left_behind().skipped_checks,
            ["tool-clean: balai-test-not-installed isn't installed"]
        );
    }

    #[test]
    fn planning_leaves_a_row_for_each_dry_run_and_each_program_not_installed() {
        let mut not_installed = target(sh("echo removed"), None);
        not_installed.requires = "balai-test-not-installed".to_owned();
        let cases = [
            (
                target(sh("echo removed"), Some(sh("echo would remove node@20"))),
                Some(r#"Done("tool-clean · found work")"#),
            ),
            (
                target(sh("echo removed"), Some(sh("true"))),
                Some(r#"Done("tool-clean · nothing to do")"#),
            ),
            (
                target(sh("echo removed"), Some(sh("exit 3"))),
                Some(r#"Failed("tool-clean · dry run failed")"#),
            ),
            (
                not_installed,
                Some(
                    r#"Skipped("tool-clean · skipped, balai-test-not-installed isn't installed")"#,
                ),
            ),
            (target(sh("echo removed"), None), None),
        ];
        for (target, row) in cases {
            let recorder = Recorder::default();

            Cleanup::new(&target, Path::new(HOME), DEADLINES).plan(&recorder);

            let events = recorder.events();
            assert_eq!(events.last().map(String::as_str), row, "{events:?}");
        }
    }

    #[test]
    fn a_file_that_is_not_executable_is_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("tool");
        fs::write(&program, "#!/bin/sh\n").unwrap();

        assert!(!is_installed(program.to_str().unwrap()));
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_installed(program.to_str().unwrap()));
        assert!(is_installed("sh"));
    }

    #[test]
    fn a_dry_run_that_fails_is_a_failed_step_with_its_output_and_asks_nothing() {
        let target = target(
            sh("echo removed"),
            Some(sh("echo broken config >&2; exit 3")),
        );
        let mut cleanup = planned(&target, DEADLINES);

        let (script, applied) = apply(&mut cleanup, Vec::new());

        applied.unwrap();
        assert!(script.questions.is_empty());
        assert_eq!(
            render(&*cleanup.listing(VIEW)),
            "\nFailed\n  x tool-clean: sh -c 'echo broken config >&2; exit 3' exited with code 3\n    \
             broken config\n"
        );
        assert!(cleanup.dry_run_work().is_empty());
        assert!(cleanup.has_failed_steps());
    }

    #[test]
    fn a_dry_run_past_its_deadline_is_a_failed_step() {
        let target = target(sh("echo removed"), Some(sh("sleep 20")));
        let deadlines = Deadlines {
            dry_run: Duration::from_secs(1),
            ..DEADLINES
        };

        let cleanup = planned(&target, deadlines);

        assert_eq!(
            render(&*cleanup.listing(VIEW)),
            "\nFailed\n  x tool-clean: sh -c 'sleep 20' didn't finish within 1 s\n"
        );
        assert!(cleanup.has_failed_steps());
    }

    #[test]
    fn yes_runs_the_command_without_a_shell_and_the_summary_shows_its_output() {
        let target = target(words(&["printf", "%s|\\n", "a b", "$HOME; rm -rf x"]), None);
        let mut cleanup = planned(&target, DEADLINES);

        let (script, applied) = apply(&mut cleanup, vec![Reply::Yes]);

        applied.unwrap();
        assert_eq!(
            script.events.events().last().map(String::as_str),
            Some(r#"Done("Ran tool-clean")"#)
        );
        assert_eq!(
            render(&*cleanup.outcome(VIEW)),
            "\nRan tool-clean\n  a b|\n  $HOME; rm -rf x|\n"
        );
        assert_eq!(cleanup.freed(), Some(Size::UNKNOWN));
        assert!(!cleanup.has_failed_steps());
    }

    #[test]
    fn no_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");
        let target = target(
            words(&["touch", marker.to_str().unwrap()]),
            Some(sh("echo would run")),
        );
        let mut cleanup = planned(&target, DEADLINES);

        let (_, applied) = apply(&mut cleanup, vec![Reply::No]);

        applied.unwrap();
        assert!(!marker.exists());
        assert_eq!(render(&*cleanup.outcome(VIEW)), "\nSkipped tool-clean\n");
    }

    #[test]
    fn a_command_that_exits_with_an_error_is_a_failed_step_with_its_output() {
        let target = target(sh("echo removing; echo disk full >&2; exit 1"), None);
        let mut cleanup = planned(&target, DEADLINES);

        let (script, applied) = apply(&mut cleanup, vec![Reply::Yes]);

        applied.unwrap();
        assert_eq!(
            script.events.events().last().map(String::as_str),
            Some(r#"Failed("tool-clean · failed")"#)
        );
        assert_eq!(
            render(&*cleanup.outcome(VIEW)),
            "\nFailed\n  x tool-clean: sh -c 'echo removing; echo disk full >&2; exit 1' exited \
             with code 1\n    removing\n    disk full\n"
        );
        assert_eq!(cleanup.freed(), None);
        assert!(cleanup.has_failed_steps());
    }

    #[test]
    fn a_command_past_its_deadline_is_a_failed_step() {
        let target = target(sh("sleep 20"), None);
        let deadlines = Deadlines {
            command: Duration::from_secs(1),
            ..DEADLINES
        };
        let mut cleanup = planned(&target, deadlines);

        let (_, applied) = apply(&mut cleanup, vec![Reply::Yes]);

        applied.unwrap();
        assert_eq!(
            render(&*cleanup.outcome(VIEW)),
            "\nFailed\n  x tool-clean: sh -c 'sleep 20' didn't finish within 1 s\n"
        );
        assert!(cleanup.has_failed_steps());
    }

    #[test]
    fn the_dry_run_and_the_command_run_from_the_home_folder() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        assert_ne!(env::current_dir().unwrap(), home);
        let target = target(sh("pwd -P"), Some(sh("pwd -P")));
        let mut cleanup = Cleanup::new(&target, &home, DEADLINES);
        cleanup.plan(&Silent);

        let (_, applied) = apply(&mut cleanup, vec![Reply::Yes]);

        applied.unwrap();
        let shown = home.display();
        assert_eq!(
            render(&*cleanup.listing(VIEW)),
            format!("\n+ Run tool-clean  size unknown until it runs\n  {shown}\n")
        );
        assert_eq!(
            render(&*cleanup.outcome(VIEW)),
            format!("\nRan tool-clean\n  {shown}\n")
        );
    }

    #[test]
    fn a_name_and_output_with_control_characters_are_escaped() {
        let mut target = target(sh("echo removed"), Some(sh("printf 'a\\033[2Jb\\n'")));
        target.name = "tool\x1b[2J".to_owned();

        let cleanup = planned(&target, DEADLINES);

        assert_eq!(cleanup.name(), "tool\\u{1b}[2J");
        assert_eq!(
            render(&*cleanup.listing(VIEW)),
            "\n+ Run tool\\u{1b}[2J  size unknown until it runs\n  a\\u{1b}[2Jb\n"
        );
    }
}
