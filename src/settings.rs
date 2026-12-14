use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use anstyle::Style;
use anyhow::{Context, Result, bail};
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value, value};

use crate::cli::{STOPPED_BY_CTRL_C, SUCCEEDED};
use crate::config::{self, Config, ScanFolder};
use crate::detached;
use crate::discovery::{self, Change, FailedRead, Suggested};
use crate::display;
use crate::progress;
use crate::prompt::{Interrupted, Left};
use crate::question::{
    self, Checklist, Leaving, Lettered, List, Mark, THREE_STATES, TWO_STATES, Typed, YesNo,
};
use crate::schedule::{self, Schedule, Time};
use crate::screen::Screen;
use crate::style;
use crate::target;
use crate::term;
use crate::term::Decision;
use crate::terminal::{self, Terminal};
use crate::weekly_check;

const FOLDERS_QUESTION: &str = "Where are your repositories?";
const TARGETS_QUESTION: &str = "What should the automatic run clean?";
const FETCH_QUESTION: &str = "Fetch first, to catch work merged since your last fetch?";
const FETCH_EXPLANATION: &str = "Without a fetch, the automatic run only sees merges your Mac \
    already knows about, and the rest wait for a later run. With a fetch it sees them all, but an \
    SSH agent that asks for approval, such as 1Password or Secretive, may pop up while you're \
    away.";
const SHELL_AGENT_WARNING: &str = "Automatic fetches won't use your shell's SSH agent. To use \
    it, set IdentityAgent in ~/.ssh/config.";
const ANOTHER_FOLDER: &str = "Add a folder...";
const FOLDER_FIELD: &str = "Folder:";
const DELETE_QUESTION: &str = "Ask again before deleting a worktree?";
const DELETE_EXPLANATION: &str = "With No, balai still asks when deleting would lose something \
    the review card didn't show.";
const SCHEDULE_QUESTION: &str = "Clean automatically?";
const SCHEDULE_EXPLANATION: &str = "Removes merged worktrees and old files on its own. Worktrees \
    that need your decision wait for you.";
const CHOICE_KEYS: &str =
    "up/down to move, enter or a letter to choose, q to leave, ctrl-c to stop";
const TIME_FIELD: &str = "Time (24-hour):";
const IDLE_QUESTION: &str = "Leave worktrees alone for how long after their last change?";
const IDLE_PRESETS: [u32; 3] = [1, 3, 7];
const DAYS_FIELD: &str = "Days:";

/// Asks about the settings, then writes the config and the LaunchAgent, or nothing when the
/// person leaves early.
pub fn run(env: &term::Env, screen: &mut Screen) -> Result<u8> {
    terminal::require_terminal(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        env,
        &terminal::SETTINGS,
    )?;
    detached::end_calls_on_interrupt().context("can't watch for Ctrl-C")?;
    let home = env::home_dir().context("can't find your home folder")?;
    let path = config::path(env::var_os("XDG_CONFIG_HOME").as_deref(), &home);
    let shown = display::folder(&path, &home);
    let text = read_text(&path)?;
    let decision = screen.decisions().1;
    let config = if path.exists() {
        config::read(&path, &home)?
    } else {
        let about = format!(
            "A few questions, then you're set. Nothing is removed here.\n\
             Answers are saved to {shown}"
        );
        screen.show(&format!(
            "{}\n{}\n\n",
            painted("Welcome to balai", style::HEADING, decision),
            painted(&about, style::MUTED, decision)
        ))?;
        config::defaults(&home)
    };
    let mut document: DocumentMut = text.parse().context("can't edit the config")?;
    let current_schedule = schedule::read(&home)?;
    let mut terminal = Terminal { screen, env };
    let answers = match ask(
        &mut terminal,
        &config,
        &document,
        &home,
        current_schedule.as_ref(),
    ) {
        Ok(answers) => answers,
        Err(error) if error.is::<Left>() || error.is::<Interrupted>() => {
            let nothing = painted("Nothing saved.", style::MUTED, decision);
            terminal.screen.show(&format!("{nothing}\n"))?;
            return Ok(if error.is::<Left>() {
                SUCCEEDED
            } else {
                STOPPED_BY_CTRL_C
            });
        }
        Err(error) => return Err(error),
    };
    if read_text(&path)? != text {
        bail!(
            "{shown} changed while Settings was open, so nothing was saved: run balai settings again"
        );
    }
    answers.write_to(&mut document, &config);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).with_context(|| format!("can't create {}", folder.display()))?;
    }
    fs::write(&path, document.to_string()).with_context(|| format!("can't write {shown}"))?;
    weekly_check::write_date(&home)?;
    let saved = painted(&format!("Saved to {shown}"), style::DONE, decision);
    terminal.screen.show(&format!("\n{saved}\n"))?;
    match (&answers.schedule, current_schedule) {
        (Some(Schedule::Custom(kept)), Some(Schedule::Custom(current))) if *kept == current => {}
        (Some(schedule), _) => schedule::turn_on(&home, schedule)?,
        (None, Some(_)) => schedule::turn_off(&home)?,
        (None, None) => {}
    }
    let (dry_run, command) = if answers.schedule.is_some() {
        (
            "See what the automatic run would remove:",
            "balai clean --unattended --dry-run",
        )
    } else {
        ("See what Clean would remove:", "balai clean --dry-run")
    };
    let command = painted(command, style::COMMAND, decision);
    terminal.screen.show(&format!("{dry_run} {command}\n"))?;
    Ok(SUCCEEDED)
}

/// Each line of `text` in `role`, so a line read alone keeps its colour.
fn painted(text: &str, role: Style, decision: Decision) -> String {
    let role = decision.style(role);
    text.lines()
        .map(|line| format!("{role}{line}{role:#}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The config's text, empty when there is no config yet.
fn read_text(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        text => text.with_context(|| format!("can't read {}", path.display())),
    }
}

struct Answers {
    scan_folders: ScanFolderAnswers,
    idle_days: u32,
    confirm_delete: bool,
    /// `None` while the schedule is off.
    schedule: Option<Schedule>,
    /// Asked only while the schedule is on; `None` leaves the keys as they are.
    unattended: Option<Unattended>,
}

/// The `scan_folders` entries, as the config writes them.
struct ScanFolderAnswers {
    /// One per entry in the config, in its order: `None` removes it.
    configured: Vec<Option<Value>>,
    added: Vec<Value>,
}

struct Unattended {
    /// Each target's name and whether it runs unattended.
    targets: Vec<(String, bool)>,
    fetch: bool,
}

/// A row of the schedule question.
#[derive(Clone, Copy)]
enum ScheduleChoice<'a> {
    Off,
    On(&'a Schedule),
    ChangeTime,
}

impl Lettered for ScheduleChoice<'_> {
    fn letter(&self) -> char {
        match self {
            Self::Off => 'o',
            Self::On(Schedule::Weekdays(_)) => 'w',
            Self::On(Schedule::EveryDay(_)) => 'e',
            Self::On(Schedule::Custom(_)) => 'l',
            Self::ChangeTime => 't',
        }
    }
}

impl std::fmt::Display for ScheduleChoice<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str("No, only when I run it"),
            Self::On(schedule) => write!(f, "{schedule}"),
            Self::ChangeTime => f.write_str("Pick another time..."),
        }
    }
}

/// A row of the idle period question.
#[derive(Clone, Copy)]
enum IdleChoice {
    Days(u32),
    Other,
}

impl Lettered for IdleChoice {
    fn letter(&self) -> char {
        match self {
            Self::Days(1) => '1',
            Self::Days(3) => '3',
            Self::Days(7) => '7',
            // shortcut: a value the config holds that is not a preset has no digit of its own.
            Self::Days(_) => 'c',
            Self::Other => 'o',
        }
    }
}

impl std::fmt::Display for IdleChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Days(7) => f.write_str("1 week"),
            Self::Days(days) => f.write_str(&display::count(*days as usize, "day")),
            Self::Other => f.write_str("Other..."),
        }
    }
}

/// A scan folder Settings offers.
struct Row {
    path: PathBuf,
    /// As the list shows it.
    shown: String,
    origin: Origin,
    repositories: Option<usize>,
    mark: Mark,
}

enum Origin {
    /// An entry of the config, as written, with a tool's deeper depth when it is too shallow.
    Configured {
        written: Value,
        depth: NonZeroU32,
        raise: Option<Suggested>,
    },
    Suggested(Suggested),
    Typed(String),
}

fn ask(
    terminal: &mut Terminal,
    config: &Config,
    document: &DocumentMut,
    home: &Path,
    current_schedule: Option<&Schedule>,
) -> Result<Answers> {
    let (rows, failed_reads) = scan_folder_rows(terminal, config, document, home)?;
    let scan_folders = ask_scan_folders(terminal, rows, &failed_reads, home)?;
    let idle_days = ask_idle_days(terminal, config.targets.worktrees.idle_days)?;
    let confirm_delete = ask_confirm_delete(terminal, config)?;
    let schedule = ask_schedule(terminal, current_schedule)?;
    let unattended = match schedule {
        Some(_) => Some(Unattended {
            targets: ask_unattended(terminal, config)?,
            fetch: ask_fetch(terminal, config)?,
        }),
        None => None,
    };
    Ok(Answers {
        scan_folders,
        idle_days,
        confirm_delete,
        schedule,
        unattended,
    })
}

/// The idle period in days, starting on `current`, which the list holds even when it isn't a
/// preset.
fn ask_idle_days(terminal: &mut Terminal, current: u32) -> Result<u32> {
    let mut days = IDLE_PRESETS.to_vec();
    if !days.contains(&current) {
        days.push(current);
        days.sort_unstable();
    }
    let start = days.iter().position(|days| *days == current).unwrap_or(0);
    let choices: Vec<IdleChoice> = days
        .into_iter()
        .map(IdleChoice::Days)
        .chain([IdleChoice::Other])
        .collect();
    loop {
        let list = List::starting_on(&choices, start, CHOICE_KEYS);
        match terminal.ask(IDLE_QUESTION, Leaving(list))? {
            IdleChoice::Days(days) => return Ok(days),
            IdleChoice::Other => {
                if let Some(days) = ask_days(terminal)? {
                    return Ok(days);
                }
            }
        }
    }
}

/// A number of days the person types, asked again until it is a whole number of 1 or more, or
/// `None` when they close the field or leave it empty.
fn ask_days(terminal: &mut Terminal) -> Result<Option<u32>> {
    loop {
        let Some(typed) = terminal.ask(DAYS_FIELD, Typed::default())? else {
            return Ok(None);
        };
        let typed = typed.trim();
        if typed.is_empty() {
            return Ok(None);
        }
        if let Ok(days) = typed.parse::<NonZeroU32>() {
            return Ok(Some(days.get()));
        }
        let refused = format!(
            "{} isn't a number of days. Type a whole number of 1 or more, such as 14",
            display::escaped(typed)
        );
        let decision = terminal.screen.decisions().1;
        let refused = painted(&refused, style::WARN, decision);
        terminal.screen.show(&format!("{refused}\n"))?;
    }
}

/// The schedule, starting on the current one, or `None` for off.
fn ask_schedule(terminal: &mut Terminal, current: Option<&Schedule>) -> Result<Option<Schedule>> {
    let mut time = match current {
        Some(Schedule::Weekdays(time) | Schedule::EveryDay(time)) => *time,
        Some(Schedule::Custom(_)) | None => Time::NOON,
    };
    let custom = current.filter(|schedule| matches!(schedule, Schedule::Custom(_)));
    let mut start = match current {
        None => 0,
        Some(Schedule::Weekdays(_)) => 1,
        Some(Schedule::EveryDay(_)) => 2,
        Some(Schedule::Custom(_)) => 3,
    };
    let lines = display::wrap(SCHEDULE_EXPLANATION, terminal.width()).join("\n");
    let decision = terminal.screen.decisions().1;
    let lines = painted(&lines, style::MUTED, decision);
    terminal.screen.show(&format!("\n{lines}\n"))?;
    loop {
        let presets = [Schedule::Weekdays(time), Schedule::EveryDay(time)];
        let mut choices = vec![ScheduleChoice::Off];
        choices.extend(presets.iter().chain(custom).map(ScheduleChoice::On));
        choices.push(ScheduleChoice::ChangeTime);
        let list = List::starting_on(&choices, start, CHOICE_KEYS);
        match terminal.ask(SCHEDULE_QUESTION, Leaving(list))? {
            ScheduleChoice::Off => return Ok(None),
            ScheduleChoice::On(schedule) => return Ok(Some(schedule.clone())),
            ScheduleChoice::ChangeTime => {
                if let Some(typed) = ask_time(terminal)? {
                    time = typed;
                    if !(1..=2).contains(&start) {
                        start = 1;
                    }
                }
            }
        }
    }
}

/// A time the person types, asked again until it reads as `HH:MM`, or `None` when they close
/// the field or leave it empty.
fn ask_time(terminal: &mut Terminal) -> Result<Option<Time>> {
    loop {
        let Some(typed) = terminal.ask(TIME_FIELD, Typed::default())? else {
            return Ok(None);
        };
        let typed = typed.trim();
        if typed.is_empty() {
            return Ok(None);
        }
        if let Some(time) = Time::parse(typed) {
            return Ok(Some(time));
        }
        let refused = format!(
            "{} isn't a time. Type it as HH:MM, such as 09:30",
            display::escaped(typed)
        );
        let decision = terminal.screen.decisions().1;
        let refused = painted(&refused, style::WARN, decision);
        terminal.screen.show(&format!("{refused}\n"))?;
    }
}

/// The checked scan folders, as the config writes them.
fn ask_scan_folders(
    terminal: &mut Terminal,
    mut rows: Vec<Row>,
    failed_reads: &[FailedRead],
    home: &Path,
) -> Result<ScanFolderAnswers> {
    let notes: Vec<String> = failed_reads.iter().flat_map(FailedRead::lines).collect();
    let decision = terminal.screen.decisions().1;
    if rows.is_empty() {
        let muted = decision.style(style::MUTED);
        for note in &notes {
            terminal.screen.show(&format!("{muted}{note}{muted:#}\n"))?;
        }
    }
    loop {
        if rows.is_empty() {
            match ask_folder(terminal, home)? {
                Folder::Typed(typed) => rows.push(*typed),
                Folder::Empty => break,
                Folder::Closed => return Err(Left.into()),
            }
        }
        let checklist = Checklist::of(folder_rows(&rows, decision))
            .with_notes(notes.clone())
            .with_action(ANOTHER_FOLDER);
        let checked = terminal.ask(FOLDERS_QUESTION, Leaving(checklist))?;
        for (row, mark) in rows.iter_mut().zip(checked.marks) {
            row.mark = mark;
        }
        if checked.action.is_none() {
            break;
        }
        if let Folder::Typed(typed) = ask_folder(terminal, home)? {
            match rows
                .iter_mut()
                .find(|row| same_folder(&row.path, &typed.path))
            {
                Some(row) => row.mark = Mark::Checked,
                None => rows.push(*typed),
            }
        }
    }
    let mut answers = ScanFolderAnswers {
        configured: Vec::new(),
        added: Vec::new(),
    };
    for row in rows {
        match (row.origin, row.mark) {
            (Origin::Configured { .. }, Mark::Unchecked) => answers.configured.push(None),
            (
                Origin::Configured {
                    written,
                    raise: Some(raise),
                    ..
                },
                Mark::Checked,
            ) => answers
                .configured
                .push(Some(with_depth(written, raise.change.depth()))),
            (Origin::Configured { written, .. }, _) => answers.configured.push(Some(written)),
            (Origin::Suggested(suggested), Mark::Checked) => answers.added.push(with_depth(
                suggested.written.as_str().into(),
                suggested.change.depth(),
            )),
            (Origin::Typed(typed), Mark::Checked) => answers.added.push(typed.into()),
            (Origin::Suggested(_) | Origin::Typed(_), _) => {}
        }
    }
    Ok(answers)
}

/// The scan folder `written` with `depth`, as a plain path for depth 1 and a table otherwise.
fn with_depth(written: Value, depth: NonZeroU32) -> Value {
    let depth = Value::from(i64::from(depth.get()));
    match written {
        Value::InlineTable(mut table) => {
            match table.get_mut("depth") {
                Some(old) => replace_keeping_decor(old, depth),
                None => {
                    table.insert("depth", depth);
                }
            }
            Value::InlineTable(table)
        }
        path if depth.as_integer() == Some(1) => path,
        path => {
            let mut table = InlineTable::new();
            table.insert("path", path);
            table.insert("depth", depth);
            table.fmt();
            Value::InlineTable(table)
        }
    }
}

fn replace_keeping_decor(old: &mut Value, new: Value) {
    let decor = old.decor().clone();
    *old = new;
    *old.decor_mut() = decor;
}

fn ask_unattended(terminal: &mut Terminal, config: &Config) -> Result<Vec<(String, bool)>> {
    let targets = config.targets.enabled();
    let lines = targets
        .iter()
        .map(|target| (checklist_row(target.name), target.unattended))
        .collect();
    let checked = terminal.ask(TARGETS_QUESTION, Leaving(Checklist::new(lines)))?;
    Ok(targets
        .iter()
        .zip(checked.marks)
        .map(|(target, mark)| (target.name.to_owned(), mark == Mark::Checked))
        .collect())
}

fn ask_confirm_delete(terminal: &mut Terminal, config: &Config) -> Result<bool> {
    let lines = display::wrap(DELETE_EXPLANATION, terminal.width()).join("\n");
    let decision = terminal.screen.decisions().1;
    let lines = painted(&lines, style::MUTED, decision);
    terminal.screen.show(&format!("\n{lines}\n"))?;
    let confirm_delete = if config.targets.worktrees.confirm_delete {
        YesNo::yes_by_default()
    } else {
        YesNo::default()
    };
    terminal.ask(DELETE_QUESTION, Leaving(confirm_delete))
}

fn ask_fetch(terminal: &mut Terminal, config: &Config) -> Result<bool> {
    let mut explanation = vec![(FETCH_EXPLANATION, style::MUTED)];
    if env::var_os("SSH_AUTH_SOCK").is_some_and(|socket| !is_launchds(Path::new(&socket))) {
        explanation.push((SHELL_AGENT_WARNING, style::WARN));
    }
    let width = terminal.width();
    let decision = terminal.screen.decisions().1;
    for (paragraph, role) in explanation {
        let lines = display::wrap(paragraph, width).join("\n");
        let lines = painted(&lines, role, decision);
        terminal.screen.show(&format!("\n{lines}\n"))?;
    }
    let fetch = if config.targets.worktrees.unattended_fetch {
        YesNo::yes_by_default()
    } else {
        YesNo::default()
    };
    terminal.ask(FETCH_QUESTION, Leaving(fetch))
}

enum Folder {
    Typed(Box<Row>),
    /// The person pressed Enter on an empty field.
    Empty,
    /// The person pressed Esc.
    Closed,
}

/// A folder the person types, asked again until it follows the rules for scan folders.
fn ask_folder(terminal: &mut Terminal, home: &Path) -> Result<Folder> {
    loop {
        let Some(typed) = terminal.ask(FOLDER_FIELD, Typed::default())? else {
            return Ok(Folder::Closed);
        };
        let typed = typed.trim();
        if typed.is_empty() {
            return Ok(Folder::Empty);
        }
        if let Some(path) = config::scan_folder(Path::new(typed), home) {
            return Ok(Folder::Typed(Box::new(Row {
                shown: display::folder(&path, home),
                path,
                origin: Origin::Typed(typed.to_owned()),
                repositories: None,
                mark: Mark::Checked,
            })));
        }
        terminal.screen.show(&format!(
            "{} isn't a full path. Start it with / or ~/\n",
            display::escaped(typed)
        ))?;
    }
}

/// Whether the socket is one launchd made, which a LaunchAgent gets too: macOS's
/// `com.openssh.ssh-agent` puts it in `/private/tmp/com.apple.launchd.*/Listeners`.
fn is_launchds(socket: &Path) -> bool {
    let tmp = socket
        .strip_prefix("/private/tmp")
        .or(socket.strip_prefix("/tmp"));
    let mut parts = tmp.iter().flat_map(|inside| inside.components());
    let folder = parts
        .next()
        .map(|folder| folder.as_os_str().to_string_lossy());
    folder.is_some_and(|folder| folder.starts_with("com.apple.launchd."))
        && parts
            .next()
            .is_some_and(|name| name.as_os_str() == "Listeners")
        && parts.next().is_none()
}

/// The scan folders in the config, checked, then the folders discovery suggests, unchecked, and
/// the tool configs discovery couldn't read.
fn scan_folder_rows(
    terminal: &mut Terminal,
    config: &Config,
    document: &DocumentMut,
    home: &Path,
) -> Result<(Vec<Row>, Vec<FailedRead>)> {
    let sources = discovery::read(
        home,
        &discovery::Environment::from_process(),
        config::Discovery::default(),
        &progress::Silent,
    );
    if sources.home_scan_stopped_early {
        terminal.screen.show(&format!(
            "The scan of the home folder stopped after {} s, so it may have missed some \
             folders.\n",
            discovery::HOME_SCAN_TIME.as_secs()
        ))?;
    }
    let mut suggestions = sources.suggested(&config.scan_folders, &config.never_suggest);
    let mut rows: Vec<Row> = config
        .scan_folders
        .iter()
        .zip(written_scan_folders(document))
        .map(|(scan_folder, written)| {
            let raise = suggestions
                .iter()
                .position(|suggested| {
                    matches!(suggested.change, Change::Raise { .. })
                        && same_folder(&suggested.path, &scan_folder.path)
                })
                .map(|at| suggestions.remove(at));
            let repositories = match &raise {
                Some(raise) => raise.missed.len(),
                None => discovery::repositories(std::slice::from_ref(scan_folder)).len(),
            };
            Row {
                path: scan_folder.path.clone(),
                shown: display::folder(&scan_folder.path, home),
                origin: Origin::Configured {
                    written,
                    depth: scan_folder.depth,
                    raise,
                },
                repositories: Some(repositories),
                mark: Mark::Checked,
            }
        })
        .collect();
    rows.extend(suggestions.into_iter().map(|suggested| Row {
        path: suggested.path.clone(),
        shown: display::escaped(&suggested.written),
        repositories: Some(suggested.missed.len()),
        origin: Origin::Suggested(suggested),
        mark: Mark::Unchecked,
    }));
    Ok((rows, sources.failed_reads))
}

/// The checklist rows, in columns: the folder, the change, the sources and the repositories.
fn folder_rows(rows: &[Row], decision: Decision) -> Vec<question::Row> {
    let muted = decision.style(style::MUTED);
    let columns: Vec<[String; 4]> = rows
        .iter()
        .map(|row| {
            [
                row.shown.clone(),
                row.change(decision),
                row.sources(),
                row.repositories
                    .map(|repositories| {
                        format!("{muted}{}{muted:#}", display::count(repositories, "repo"))
                    })
                    .unwrap_or_default(),
            ]
        })
        .collect();
    rows.iter()
        .zip(display::columns(&columns))
        .map(|(row, text)| {
            let marks: &'static [Mark] = match row.origin {
                Origin::Configured { raise: Some(_), .. } => &THREE_STATES,
                _ => &TWO_STATES,
            };
            question::Row {
                text,
                mark: row.mark,
                marks,
                about: marks.iter().map(|mark| (*mark, row.about(*mark))).collect(),
            }
        })
        .collect()
}

impl Row {
    fn change(&self, decision: Decision) -> String {
        self.suggested()
            .map(|suggested| suggested.change.label(decision))
            .unwrap_or_default()
    }

    /// The suggestion behind the row, `None` for a folder no source names.
    fn suggested(&self) -> Option<&Suggested> {
        match &self.origin {
            Origin::Configured {
                raise: Some(suggested),
                ..
            }
            | Origin::Suggested(suggested) => Some(suggested),
            Origin::Configured { raise: None, .. } | Origin::Typed(_) => None,
        }
    }

    /// The sources column: the known tools that name the folder, or `found in home folder`.
    fn sources(&self) -> String {
        self.suggested().map(Suggested::sources).unwrap_or_default()
    }

    /// The line about the row while it has `mark`.
    fn about(&self, mark: Mark) -> String {
        let depth = match (&self.origin, mark) {
            (Origin::Configured { .. } | Origin::Typed(_), Mark::Unchecked) => None,
            (
                Origin::Configured {
                    raise: Some(raise), ..
                },
                Mark::Checked,
            ) => Some(raise.change.depth()),
            (Origin::Configured { depth, .. }, _) => Some(*depth),
            (Origin::Suggested(suggested), _) => Some(suggested.change.depth()),
            (Origin::Typed(_), _) => Some(NonZeroU32::MIN),
        };
        let sources = self
            .suggested()
            .map(|suggested| match suggested.tools.as_slice() {
                [] => discovery::HOME_SCAN.to_owned(),
                tools => {
                    let tools: Vec<String> = tools.iter().map(|tool| (*tool).to_owned()).collect();
                    format!("used by {}", display::join_and(&tools))
                }
            });
        let parts: Vec<String> = [
            sources,
            self.repositories
                .map(|repositories| display::count(repositories, "repo")),
            depth.map(|depth| {
                format!(
                    "looks {} deep",
                    display::count(depth.get() as usize, "level")
                )
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() {
            format!("{}.", self.shown)
        } else {
            format!("{}: {}.", self.shown, parts.join(", "))
        }
    }
}

/// The `scan_folders` entries as the file writes them, without the comments and spaces around them.
fn written_scan_folders(document: &DocumentMut) -> Vec<Value> {
    document
        .get("scan_folders")
        .map(written_scan_folders_in)
        .unwrap_or_default()
}

/// Reads both a `scan_folders = [...]` array and `[[scan_folders]]` tables.
fn written_scan_folders_in(scan_folders: &Item) -> Vec<Value> {
    let entries: Vec<Value> = match scan_folders {
        Item::ArrayOfTables(tables) => tables
            .iter()
            .map(|table| {
                let mut entry = table.clone().into_inline_table();
                entry.fmt();
                Value::InlineTable(entry)
            })
            .collect(),
        _ => scan_folders
            .as_array()
            .into_iter()
            .flatten()
            .cloned()
            .collect(),
    };
    entries
        .into_iter()
        .map(|mut entry| {
            entry.decor_mut().clear();
            entry
        })
        .collect()
}

fn same_folder(a: &Path, b: &Path) -> bool {
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    a == b || resolved(a) == resolved(b)
}

/// A built-in target's label, or a user's target by its config name as written.
fn checklist_row(name: &str) -> String {
    target::label(name).map_or_else(
        || name.to_owned(),
        |label| display::sentence_case(label.whole),
    )
}

impl Answers {
    /// Sets each key whose answer differs from the config, and leaves every other line as it is.
    fn write_to(&self, document: &mut DocumentMut, config: &Config) {
        self.scan_folders.write_to_document(document);
        if self.idle_days != config.targets.worktrees.idle_days {
            set(
                target_table(document, config::WORKTREES),
                "idle_days",
                i64::from(self.idle_days),
            );
        }
        if self.confirm_delete != config.targets.worktrees.confirm_delete {
            set(
                target_table(document, config::WORKTREES),
                "confirm_delete",
                self.confirm_delete,
            );
        }
        let Some(unattended) = &self.unattended else {
            return;
        };
        for ((name, runs), was) in unattended.targets.iter().zip(config.targets.enabled()) {
            if *runs != was.unattended {
                set(target_table(document, name), "unattended", *runs);
            }
        }
        if unattended.fetch != config.targets.worktrees.unattended_fetch {
            set(
                target_table(document, config::WORKTREES),
                "unattended_fetch",
                unattended.fetch,
            );
        }
    }
}

/// Writes a Yes to `suggested`: appends the folder, or raises the depth of the scan folder in
/// `scan_folders` it names, keeping every other line as it is.
pub fn accept(document: &mut DocumentMut, scan_folders: &[ScanFolder], suggested: &Suggested) {
    let configured = scan_folders
        .iter()
        .zip(written_scan_folders(document))
        .map(|(scan_folder, written)| match suggested.change {
            Change::Raise { to, .. } if same_folder(&scan_folder.path, &suggested.path) => {
                Some(with_depth(written, to))
            }
            _ => Some(written),
        })
        .collect();
    let added = match suggested.change {
        Change::Add(depth) => vec![with_depth(suggested.written.as_str().into(), depth)],
        Change::Raise { .. } => Vec::new(),
    };
    ScanFolderAnswers { configured, added }.write_to_document(document);
}

impl ScanFolderAnswers {
    fn write_to_document(&self, document: &mut DocumentMut) {
        match document.get_mut("scan_folders") {
            Some(Item::Value(Value::Array(written))) => self.write_to(written),
            Some(Item::ArrayOfTables(written)) => {
                self.write_to_tables(written);
                if written.is_empty() {
                    document.insert("scan_folders", value(Array::new()));
                }
            }
            _ => {
                let mut folders = Array::new();
                self.write_to(&mut folders);
                document.insert("scan_folders", value(folders));
            }
        }
    }

    /// Removes, changes and appends entries of `written`, keeping the comments of the others.
    fn write_to(&self, written: &mut Array) {
        for (at, answer) in self.configured.iter().enumerate().rev() {
            match answer {
                None => {
                    let removed = written.remove(at);
                    let removed_prefix = prefix_of(removed.decor());
                    let (line_end, layout) = at_line_end(&removed_prefix);
                    let next = match written.get(at) {
                        Some(next) => prefix_of(next.decor()),
                        None => suffix_of(removed.decor()) + &raw(written.trailing()),
                    };
                    let (_, own) = at_line_end(&next);
                    let own = if !own.contains('\n') && (at == 0 || !line_end.trim().is_empty()) {
                        layout
                    } else {
                        own
                    };
                    let joined = format!("{line_end}{own}");
                    match written.get_mut(at) {
                        Some(next) => next.decor_mut().set_prefix(joined),
                        None => written.set_trailing(joined),
                    }
                }
                Some(answer) => {
                    let Some(entry) = written.get_mut(at) else {
                        continue;
                    };
                    let mut bare = entry.clone();
                    bare.decor_mut().clear();
                    if bare.to_string() != answer.to_string() {
                        replace_keeping_decor(entry, answer.clone());
                    }
                }
            }
        }
        for added in &self.added {
            append(written, added.clone());
        }
    }

    /// Removes, changes and appends `[[scan_folders]]` tables, keeping the comments of the others.
    fn write_to_tables(&self, written: &mut ArrayOfTables) {
        for (at, answer) in self.configured.iter().enumerate().rev() {
            match answer {
                None => {
                    written.remove(at);
                }
                Some(answer) => {
                    let Some(table) = written.get_mut(at) else {
                        continue;
                    };
                    for (key, answer) in as_table(answer).iter() {
                        match table.get_mut(key).and_then(Item::as_value_mut) {
                            Some(old) => replace_keeping_decor(old, answer.clone()),
                            None => {
                                table.insert(key, value(answer.clone()));
                            }
                        }
                    }
                }
            }
        }
        for added in &self.added {
            written.push(as_table(added).into_table());
        }
    }
}

fn as_table(scan_folder: &Value) -> InlineTable {
    match scan_folder {
        Value::InlineTable(table) => table.clone(),
        path => InlineTable::from_iter([("path", path.clone())]),
    }
}

/// Appends `added` to `written` on the last entry's line or a line of its own, as the entries
/// before it sit, keeping the comment after the last entry with that entry.
pub fn append(written: &mut Array, added: Value) {
    if written.is_empty() {
        written.push(added);
        return;
    }
    let trailing = raw(written.trailing());
    let (line_end, rest) = at_line_end(&trailing);
    let same_line = if line_end.contains('#') { "\n  " } else { " " };
    let indent = written
        .iter()
        .last()
        .and_then(|last| last.decor().prefix())
        .and_then(|prefix| prefix.as_str())
        .and_then(|prefix| prefix.rfind('\n').map(|at| &prefix[at..]))
        .unwrap_or(same_line)
        .to_owned();
    written.push_formatted(added.decorated(format!("{line_end}{indent}"), ""));
    written.set_trailing(rest);
}

/// Splits the space before an array entry into the end of the line above, which holds the
/// comment after the previous entry, and the rest, which holds the entry's own comments.
fn at_line_end(prefix: &str) -> (&str, &str) {
    prefix
        .find('\n')
        .map_or(("", prefix), |at| prefix.split_at(at))
}

fn prefix_of(decor: &toml_edit::Decor) -> String {
    decor.prefix().map(raw).unwrap_or_default()
}

fn suffix_of(decor: &toml_edit::Decor) -> String {
    decor.suffix().map(raw).unwrap_or_default()
}

fn raw(text: &toml_edit::RawString) -> String {
    text.as_str().unwrap_or_default().to_owned()
}

/// Sets `key` to `answer`, keeping the comment on its line.
fn set(table: &mut dyn toml_edit::TableLike, key: &str, answer: impl Into<Value>) {
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => replace_keeping_decor(old, answer.into()),
        None => {
            table.insert(key, value(answer.into()));
        }
    }
}

/// The `[targets.<name>]` table, added when the file lacks it.
fn target_table<'a>(document: &'a mut DocumentMut, name: &str) -> &'a mut dyn toml_edit::TableLike {
    let targets = document.entry("targets").or_insert_with(|| {
        let mut targets = Table::new();
        targets.set_implicit(true);
        Item::Table(targets)
    });
    targets
        .as_table_like_mut()
        .expect("config::read accepts only a table of targets")
        .entry(name)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .expect("config::read accepts only a table for each target")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::question::Field;

    const HOME: &str = "/Users/someone";

    /// `text` after Settings writes `answers` to it, with the targets in the order Settings asks.
    /// Each scan folder is a TOML value, such as `"~/code"`: `configured` has one per entry of
    /// `text`, `None` to remove it.
    fn written(
        text: &str,
        (configured, added): (&[Option<&str>], &[&str]),
        unattended: &[bool],
        fetch: bool,
    ) -> String {
        written_asking(text, (configured, added), None, unattended, fetch)
    }

    /// As `written`, with `confirm_delete` answered, or left as the config has it when `None`.
    fn written_asking(
        text: &str,
        (configured, added): (&[Option<&str>], &[&str]),
        confirm_delete: Option<bool>,
        unattended: &[bool],
        fetch: bool,
    ) -> String {
        let home = Path::new(HOME);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, text).unwrap();
        let config = config::read(&path, home).unwrap();
        let mut document: DocumentMut = text.parse().unwrap();
        let answers = Answers {
            scan_folders: ScanFolderAnswers {
                configured: configured
                    .iter()
                    .map(|folder| folder.map(|folder| folder.parse().unwrap()))
                    .collect(),
                added: added.iter().map(|folder| folder.parse().unwrap()).collect(),
            },
            idle_days: config.targets.worktrees.idle_days,
            confirm_delete: confirm_delete.unwrap_or(config.targets.worktrees.confirm_delete),
            schedule: Some(Schedule::Weekdays(Time::NOON)),
            unattended: Some(Unattended {
                targets: config
                    .targets
                    .enabled()
                    .into_iter()
                    .zip(unattended)
                    .map(|(target, unattended)| (target.name.to_owned(), *unattended))
                    .collect(),
                fetch,
            }),
        };
        answers.write_to(&mut document, &config);
        document.to_string()
    }

    /// Each target's default: `tmp` and `containers` don't run unattended.
    const ALL_ON: [bool; 9] = [true, true, true, true, true, false, true, true, false];

    #[test]
    fn the_checklist_shows_a_built_in_label_and_a_users_name_as_written() {
        assert_eq!(checklist_row("worktrees"), "Merged worktrees");
        assert_eq!(checklist_row("project-logs"), "project-logs");
        assert_eq!(checklist_row("Project-logs"), "Project-logs");
    }

    #[test]
    fn unchanged_answers_leave_the_file_as_it_was() {
        let text = "scan_folders = [\n  \"~/code\", # mine\n  \"/srv/work\",\n]\n\n\
                    [targets.containers]\nunattended = false # on purpose\n";

        assert_eq!(
            written(
                text,
                (&[Some(r#""~/code""#), Some(r#""/srv/work""#)], &[]),
                &ALL_ON,
                false
            ),
            text
        );
    }

    #[test]
    fn an_unchecked_scan_folder_leaves_the_list_and_a_new_one_joins_it() {
        let text = "scan_folders = [\"~/code\", \"/srv/work\"] # folders\n";

        assert_eq!(
            written(
                text,
                (&[None, Some(r#""/srv/work""#)], &[r#""~/new""#]),
                &ALL_ON,
                false
            ),
            "scan_folders = [\"/srv/work\", \"~/new\"] # folders\n"
        );
    }

    #[test]
    fn a_removed_entry_takes_its_comment_and_a_raised_one_keeps_its_own() {
        let text = "scan_folders = [\n  \"~/old\", # gone\n  \"~/wt\", # tools\n  \"~/code\",\n]\n";

        assert_eq!(
            written(
                text,
                (
                    &[
                        None,
                        Some(r#"{ path = "~/wt", depth = 2 }"#),
                        Some(r#""~/code""#)
                    ],
                    &[r#""~/new""#]
                ),
                &ALL_ON,
                false
            ),
            "scan_folders = [\n  { path = \"~/wt\", depth = 2 }, # tools\n  \"~/code\",\n  \"~/new\",\n]\n"
        );
    }

    #[test]
    fn comments_stay_with_their_scan_folders_when_entries_leave_or_join() {
        let text = "scan_folders = [\n  \"~/old\",\n  # tools\n  \"~/wt\", # last\n]\n";

        assert_eq!(
            written(
                text,
                (&[None, Some(r#""~/wt""#)], &[r#""~/new""#]),
                &ALL_ON,
                false
            ),
            "scan_folders = [\n  # tools\n  \"~/wt\", # last\n  \"~/new\",\n]\n"
        );
    }

    #[test]
    fn removing_a_folder_keeps_the_line_break_after_the_comment_before_it() {
        let last = "scan_folders = [\n  \"~/keep\", # keep inline\n  \"~/remove\"\n]\n";
        let same_line =
            "scan_folders = [\n  \"~/keep\", # keep inline\n  \"~/remove\", \"~/other\"\n]\n";

        assert_eq!(
            written(last, (&[Some(r#""~/keep""#), None], &[]), &ALL_ON, false),
            "scan_folders = [\n  \"~/keep\" # keep inline\n]\n"
        );
        assert_eq!(
            written(
                same_line,
                (&[Some(r#""~/keep""#), None, Some(r#""~/other""#)], &[]),
                &ALL_ON,
                false
            ),
            "scan_folders = [\n  \"~/keep\", # keep inline\n  \"~/other\"\n]\n"
        );
    }

    #[test]
    fn a_raised_depth_keeps_the_comments_of_scan_folders_written_as_tables() {
        let text = "# work\n[[scan_folders]]\npath = \"~/wt\" # tools\ndepth = 1 # for now\n\n\
                    # mine\n[[scan_folders]]\npath = \"~/code\"\n";

        assert_eq!(
            written(
                text,
                (
                    &[
                        Some(r#"{ path = "~/wt", depth = 2 }"#),
                        Some(r#"{ path = "~/code" }"#)
                    ],
                    &[r#""~/new""#]
                ),
                &ALL_ON,
                false
            ),
            "# work\n[[scan_folders]]\npath = \"~/wt\" # tools\ndepth = 2 # for now\n\n\
             # mine\n[[scan_folders]]\npath = \"~/code\"\n\n[[scan_folders]]\npath = \"~/new\"\n"
        );
    }

    #[test]
    fn a_raised_depth_keeps_the_comments_inside_an_inline_table() {
        let table: Value = "{ path = \"~/wt\", # tools\n  depth = 1 }".parse().unwrap();

        assert_eq!(
            with_depth(table, depth(2)).to_string(),
            "{ path = \"~/wt\", # tools\n  depth = 2 }"
        );
        let without_depth: Value = "{ path = \"~/wt\" # tools\n}".parse().unwrap();
        assert_eq!(
            with_depth(without_depth, depth(2)).to_string(),
            "{ path = \"~/wt\" # tools\n, depth = 2 }"
        );
    }

    #[test]
    fn a_new_depth_turns_a_plain_scan_folder_into_a_table_and_sets_a_tables_depth() {
        let depth = NonZeroU32::new(3).unwrap();

        assert_eq!(
            with_depth("~/wt".into(), depth).to_string(),
            r#"{ path = "~/wt", depth = 3 }"#
        );
        assert_eq!(
            with_depth(r#"{ path = "~/wt", depth = 2 }"#.parse().unwrap(), depth).to_string(),
            r#"{ path = "~/wt", depth = 3 }"#
        );
        assert_eq!(
            with_depth("~/wt".into(), NonZeroU32::MIN).to_string(),
            r#""~/wt""#
        );
    }

    #[test]
    fn a_scan_folder_with_a_depth_keeps_it_when_the_list_changes() {
        let text = "scan_folders = [{ path = \"~/worktrees\", depth = 2 }, \"/srv/work\"]\n";

        assert_eq!(
            written(
                text,
                (
                    &[
                        Some(r#"{ path = "~/worktrees", depth = 2 }"#),
                        Some(r#""/srv/work""#)
                    ],
                    &[r#""~/new""#]
                ),
                &ALL_ON,
                false
            ),
            "scan_folders = [{ path = \"~/worktrees\", depth = 2 }, \"/srv/work\", \"~/new\"]\n"
        );
    }

    #[test]
    fn scan_folders_written_as_tables_stay_when_the_list_is_unchanged() {
        let text = "[[scan_folders]]\npath = \"~/worktrees\"\ndepth = 2\n";
        let document: DocumentMut = text.parse().unwrap();
        let entries: Vec<String> = written_scan_folders(&document)
            .iter()
            .map(Value::to_string)
            .collect();

        assert_eq!(entries, [r#"{ path = "~/worktrees", depth = 2 }"#]);
        assert_eq!(
            written(
                text,
                (&[Some(r#"{ path = "~/worktrees", depth = 2 }"#)], &[]),
                &ALL_ON,
                false
            ),
            text
        );
        assert_eq!(
            written(text, (&[None], &[r#""~/new""#]), &ALL_ON, false),
            "[[scan_folders]]\npath = \"~/new\"\n"
        );
        assert_eq!(
            written(text, (&[None], &[]), &ALL_ON, false),
            "scan_folders = []\n"
        );
    }

    #[test]
    fn a_changed_answer_keeps_the_comment_on_its_line() {
        let text = "scan_folders = []\n\n[targets.containers]\nunattended = false # on purpose\n";

        assert_eq!(
            written(
                text,
                (&[], &[]),
                &[true, true, true, true, true, false, true, true, true],
                false
            ),
            "scan_folders = []\n\n[targets.containers]\nunattended = true # on purpose\n"
        );
    }

    #[test]
    fn the_delete_answer_round_trips_through_the_config_and_writes_only_a_change() {
        let text = "scan_folders = []\n\n# Worktrees\n[targets.worktrees]\nidle_days = 3 # three\n";
        let asking = |text: &str, confirm_delete| {
            written_asking(text, (&[], &[]), Some(confirm_delete), &ALL_ON, false)
        };

        let off = asking(text, false);
        assert_eq!(off, format!("{text}confirm_delete = false\n"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, &off).unwrap();
        let read = config::read(&path, Path::new(HOME)).unwrap();
        assert!(!read.targets.worktrees.confirm_delete);
        assert_eq!(asking(&off, false), off);
        assert_eq!(asking(text, true), text);
        assert_eq!(asking(&off, true), format!("{text}confirm_delete = true\n"));
    }

    #[test]
    fn an_answer_back_to_the_default_sets_the_key_the_file_has() {
        let text = "scan_folders = []\n\n[targets.containers]\nunattended = true\n";

        assert_eq!(
            written(text, (&[], &[]), &ALL_ON, false),
            "scan_folders = []\n\n[targets.containers]\nunattended = false\n"
        );
    }

    /// `text` after Settings writes `idle_days` with the schedule off and the scan folders as
    /// they are, and the `idle_days` the config then reads.
    fn with_idle_days(text: &str, idle_days: u32) -> (String, u32) {
        let home = Path::new(HOME);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, text).unwrap();
        let config = config::read(&path, home).unwrap();
        let mut document: DocumentMut = text.parse().unwrap();
        let answers = Answers {
            scan_folders: ScanFolderAnswers {
                configured: written_scan_folders(&document)
                    .into_iter()
                    .map(Some)
                    .collect(),
                added: Vec::new(),
            },
            idle_days,
            confirm_delete: config.targets.worktrees.confirm_delete,
            schedule: None,
            unattended: None,
        };
        answers.write_to(&mut document, &config);
        fs::write(&path, document.to_string()).unwrap();
        let read = config::read(&path, home)
            .unwrap()
            .targets
            .worktrees
            .idle_days;
        (document.to_string(), read)
    }

    #[test]
    fn a_changed_idle_period_keeps_the_comment_on_its_line_and_the_key_order() {
        let text = "scan_folders = []\n\n[targets.worktrees]\nidle_days = 5 # a working week\n\
                    unattended_fetch = true\n";

        assert_eq!(
            with_idle_days(text, 14),
            (
                "scan_folders = []\n\n[targets.worktrees]\nidle_days = 14 # a working week\n\
                 unattended_fetch = true\n"
                    .to_owned(),
                14
            )
        );
    }

    #[test]
    fn an_idle_period_other_than_the_default_joins_a_config_without_it() {
        let text = "scan_folders = [] # none yet\n";

        assert_eq!(
            with_idle_days(text, 1),
            (
                "scan_folders = [] # none yet\n\n[targets.worktrees]\nidle_days = 1\n".to_owned(),
                1
            )
        );
        assert_eq!(with_idle_days(text, 3), (text.to_owned(), 3));
    }

    fn depth(depth: u32) -> NonZeroU32 {
        NonZeroU32::new(depth).unwrap()
    }

    fn suggested(
        written: &str,
        change: Change,
        tools: &[&'static str],
        missed: usize,
    ) -> Suggested {
        Suggested {
            written: written.to_owned(),
            path: Path::new(HOME).join(written.trim_start_matches("~/")),
            change,
            tools: tools.to_vec(),
            missed: vec![PathBuf::from("/repo"); missed],
        }
    }

    fn configured(shown: &str, raise: Option<Suggested>, repositories: usize) -> Row {
        Row {
            path: PathBuf::from(shown),
            shown: shown.to_owned(),
            origin: Origin::Configured {
                written: shown.into(),
                depth: depth(1),
                raise,
            },
            repositories: Some(repositories),
            mark: Mark::Checked,
        }
    }

    fn suggestion(suggested: Suggested) -> Row {
        Row {
            path: suggested.path.clone(),
            shown: suggested.written.clone(),
            repositories: Some(suggested.missed.len()),
            origin: Origin::Suggested(suggested),
            mark: Mark::Unchecked,
        }
    }

    #[test]
    fn the_scan_folder_list_shows_the_four_columns_and_the_line_about_the_row() {
        let rows = [
            configured(
                "~/worktrees",
                Some(suggested(
                    "~/worktrees",
                    Change::Raise {
                        from: depth(1),
                        to: depth(2),
                    },
                    &["Conductor", "Windsurf"],
                    2,
                )),
                2,
            ),
            configured("~/code", None, 3),
            suggestion(suggested(
                "~/conductor/workspaces",
                Change::Add(depth(2)),
                &["Conductor"],
                1,
            )),
            suggestion(suggested("~/work", Change::Add(depth(1)), &[], 4)),
        ];
        for (name, decision) in [
            (
                "settings-scan-folders.txt",
                crate::test_support::UNICODE_PLAIN,
            ),
            ("settings-scan-folders.ascii.txt", Decision::PLAIN),
        ] {
            let checklist = Checklist::of(folder_rows(&rows, decision)).with_action(ANOTHER_FOLDER);

            crate::test_support::assert_snapshot(
                name,
                &(checklist.lines(FOLDERS_QUESTION, 80, decision).join("\n") + "\n"),
            );
        }
    }

    #[test]
    fn with_colour_a_row_dims_its_repository_count() {
        let rows = [configured("~/code", None, 3)];
        let muted = style::MUTED;

        assert_eq!(
            folder_rows(&rows, crate::test_support::STYLED)[0].text,
            format!("~/code  {muted}3 repos{muted:#}")
        );
    }

    #[test]
    fn the_line_about_a_row_names_its_sources_repositories_depth_and_state() {
        let raised = configured(
            "~/worktrees",
            Some(suggested(
                "~/worktrees",
                Change::Raise {
                    from: depth(1),
                    to: depth(2),
                },
                &["Conductor"],
                2,
            )),
            2,
        );
        let plain = configured("~/code", None, 3);
        let new = suggestion(suggested(
            "~/.windsurf/worktrees",
            Change::Add(depth(2)),
            &["Windsurf"],
            14,
        ));

        assert_eq!(
            [
                raised.about(Mark::Checked),
                raised.about(Mark::Kept),
                raised.about(Mark::Unchecked),
                plain.about(Mark::Checked),
                plain.about(Mark::Unchecked),
                new.about(Mark::Checked),
                new.about(Mark::Unchecked),
            ],
            [
                "~/worktrees: used by Conductor, 2 repos, looks 2 levels deep.",
                "~/worktrees: used by Conductor, 2 repos, looks 1 level deep.",
                "~/worktrees: used by Conductor, 2 repos.",
                "~/code: 3 repos, looks 1 level deep.",
                "~/code: 3 repos.",
                "~/.windsurf/worktrees: used by Windsurf, 14 repos, looks 2 levels deep.",
                "~/.windsurf/worktrees: used by Windsurf, 14 repos, looks 2 levels deep.",
            ]
        );
    }

    #[test]
    fn launchds_socket_is_one_in_a_launchd_folder_of_tmp() {
        for socket in [
            "/private/tmp/com.apple.launchd.AbC123/Listeners",
            "/tmp/com.apple.launchd.AbC123/Listeners",
        ] {
            assert!(is_launchds(Path::new(socket)), "{socket}");
        }
        for socket in [
            "/Users/someone/.1password/agent.sock",
            "/private/tmp/com.apple.launchd.AbC123/other",
            "/private/tmp/ssh-XXXX/agent.123",
            "/private/tmp/com.apple.launchd.AbC123/Listeners/more",
        ] {
            assert!(!is_launchds(Path::new(socket)), "{socket}");
        }
    }
}
