use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::iter;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use console::measure_text_width;
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value, value};

use crate::config::{self, Config};
use crate::detached;
use crate::discovery::{self, Change, FailedRead, Suggested};
use crate::display;
use crate::prompt::{Interrupted, Left};
use crate::question::{
    self, Checklist, Leaving, Lettered, List, Mark, THREE_STATES, TWO_STATES, Typed, YesNo,
};
use crate::run_log;
use crate::schedule::{self, Days, Schedule, Time};
use crate::screen::Screen;
use crate::style;
use crate::target;
use crate::term::Decision;
use crate::{STOPPED_BY_CTRL_C, SUCCEEDED, Terminal, term};

const WEEKLY_CHECK: &str = "Library/Application Support/balai/weekly-check.toml";
const FOLDERS_QUESTION: &str = "Where are your repositories?";
const TARGETS_QUESTION: &str = "What should the automatic run clean?";
const FETCH_QUESTION: &str = "Fetch first, to catch work merged since your last fetch?";
const FETCH_EXPLANATION: &str = "Without a fetch, the automatic run only sees merges your Mac \
    already knows about, and the rest wait for a later run. With a fetch it sees them all, but an \
    SSH agent that asks for approval, such as 1Password or Secretive, may pop up while you're \
    away.";
const SHELL_AGENT_WARNING: &str = "Automatic fetches won't use your shell's SSH agent. To use \
    it, set IdentityAgent in ~/.ssh/config.";
const HOME_SCAN: &str = "found in home folder";
const ANOTHER_FOLDER: &str = "Add a folder...";
const FOLDER_FIELD: &str = "Folder:";
const SCHEDULE_QUESTION: &str = "Clean automatically?";
const SCHEDULE_EXPLANATION: &str = "Removes merged worktrees and old files on its own. Worktrees \
    that need your decision wait for you.";
const SCHEDULE_KEYS: &str =
    "up/down or a letter to move, enter to choose, q to leave, ctrl-c to stop";
const TIME_FIELD: &str = "Time (24-hour):";

/// Asks about the settings, then writes the config and the LaunchAgent, or nothing when the
/// person leaves early.
pub fn run(env: &term::Env, screen: &mut Screen) -> Result<u8> {
    crate::require_terminal(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        env,
        &crate::SETUP,
    )?;
    detached::end_calls_on_interrupt().context("can't watch for Ctrl-C")?;
    let home = env::home_dir().context("can't find your home folder")?;
    let path = config::path(env::var_os("XDG_CONFIG_HOME").as_deref(), &home);
    let shown = display::folder(&path, &home);
    let text = read_text(&path)?;
    let config = if path.exists() {
        config::read(&path, &home)?
    } else {
        screen.show(&format!(
            "Welcome to balai\n\
             A few questions, then you're set. Nothing is removed here.\n\
             Answers are saved to {shown}\n\n"
        ))?;
        config::defaults(&home)
    };
    let mut document: DocumentMut = text.parse().context("can't edit the config")?;
    let current_schedule = schedule::read(&home)?;
    let mut terminal = Terminal { screen, env };
    let answers = match ask(&mut terminal, &config, &document, &home, current_schedule) {
        Ok(answers) => answers,
        Err(error) if error.is::<Left>() || error.is::<Interrupted>() => {
            terminal.screen.show(&"Nothing saved.\n".to_owned())?;
            return Ok(if error.is::<Left>() {
                SUCCEEDED
            } else {
                STOPPED_BY_CTRL_C
            });
        }
        Err(error) => return Err(error),
    };
    if read_text(&path)? != text {
        bail!("{shown} changed while setup was open, so nothing was saved: run balai setup again");
    }
    answers.write_to(&mut document, &config);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).with_context(|| format!("can't create {}", folder.display()))?;
    }
    fs::write(&path, document.to_string()).with_context(|| format!("can't write {shown}"))?;
    write_weekly_check(&home)?;
    terminal.screen.show(&format!("\nSaved to {shown}\n"))?;
    match (answers.schedule, current_schedule) {
        (Some(schedule), _) => schedule::turn_on(&home, schedule)?,
        (None, Some(_)) => schedule::turn_off(&home)?,
        (None, None) => {}
    }
    let dry_run = if answers.schedule.is_some() {
        "See what the automatic run would remove: balai clean --unattended --dry-run"
    } else {
        "See what Clean would remove: balai clean --dry-run"
    };
    terminal.screen.show(&format!("{dry_run}\n"))?;
    Ok(SUCCEEDED)
}

/// Writes today's date as the last weekly check's, so the next run doesn't ask again about the
/// folders setup listed.
// shortcut: the date is UTC, so near midnight it can be a day off the local date.
fn write_weekly_check(home: &Path) -> Result<()> {
    let path = home.join(WEEKLY_CHECK);
    let shown = display::folder(&path, home);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).with_context(|| format!("can't create {}", folder.display()))?;
    }
    let date = run_log::utc_date(SystemTime::now());
    fs::write(&path, format!("last_check = {date}\n"))
        .with_context(|| format!("can't write {shown}"))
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
enum ScheduleChoice {
    Off,
    On(Schedule),
    ChangeTime,
}

impl Lettered for ScheduleChoice {
    fn letter(&self) -> char {
        match self {
            Self::Off => 'o',
            Self::On(Schedule {
                days: Days::Weekdays,
                ..
            }) => 'w',
            Self::On(Schedule {
                days: Days::EveryDay,
                ..
            }) => 'e',
            Self::ChangeTime => 't',
        }
    }
}

impl std::fmt::Display for ScheduleChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str("No, only when I run it"),
            Self::On(schedule) => write!(f, "{schedule}"),
            Self::ChangeTime => f.write_str("Pick another time..."),
        }
    }
}

/// A scan folder setup offers.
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
    current_schedule: Option<Schedule>,
) -> Result<Answers> {
    let (rows, failed_reads) = scan_folder_rows(terminal, config, document, home)?;
    let scan_folders = ask_scan_folders(terminal, rows, &failed_reads, home)?;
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
        schedule,
        unattended,
    })
}

/// The schedule, starting on the current one, or `None` for off.
fn ask_schedule(terminal: &mut Terminal, current: Option<Schedule>) -> Result<Option<Schedule>> {
    let mut time = current.map_or(Time::NOON, |schedule| schedule.time);
    let mut days = current.map(|schedule| schedule.days);
    let lines = display::wrap(SCHEDULE_EXPLANATION, terminal.width()).join("\n");
    terminal.screen.show(&format!("\n{lines}\n"))?;
    loop {
        let on = |days| ScheduleChoice::On(Schedule { days, time });
        let choices = [
            ScheduleChoice::Off,
            on(Days::Weekdays),
            on(Days::EveryDay),
            ScheduleChoice::ChangeTime,
        ];
        let start = match days {
            None => 0,
            Some(Days::Weekdays) => 1,
            Some(Days::EveryDay) => 2,
        };
        let list = List::starting_on(&choices, start, SCHEDULE_KEYS);
        match terminal.ask(SCHEDULE_QUESTION, Leaving(list))? {
            ScheduleChoice::Off => return Ok(None),
            ScheduleChoice::On(schedule) => return Ok(Some(schedule)),
            ScheduleChoice::ChangeTime => {
                if let Some(typed) = ask_time(terminal)? {
                    time = typed;
                    days.get_or_insert(Days::Weekdays);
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
        terminal.screen.show(&format!(
            "{} isn't a time. Type it as HH:MM, such as 09:30\n",
            display::escaped(typed)
        ))?;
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
    let targets = unattended_targets(config);
    let lines = targets
        .iter()
        .map(|(name, unattended)| (checklist_row(name), *unattended))
        .collect();
    let checked = terminal.ask(TARGETS_QUESTION, Leaving(Checklist::new(lines)))?;
    Ok(targets
        .iter()
        .zip(checked.marks)
        .map(|((name, _), mark)| ((*name).to_owned(), mark == Mark::Checked))
        .collect())
}

fn ask_fetch(terminal: &mut Terminal, config: &Config) -> Result<bool> {
    let mut explanation = vec![FETCH_EXPLANATION];
    if env::var_os("SSH_AUTH_SOCK").is_some_and(|socket| !is_launchds(Path::new(&socket))) {
        explanation.push(SHELL_AGENT_WARNING);
    }
    let width = terminal.width();
    for paragraph in explanation {
        let lines = display::wrap(paragraph, width).join("\n");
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
    let sources = discovery::read(home, &discovery::Environment::from_process());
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
    let columns: Vec<[String; 4]> = rows
        .iter()
        .map(|row| {
            [
                row.shown.clone(),
                row.change(decision),
                row.sources(),
                row.repositories
                    .map(|repositories| display::count(repositories, "repo"))
                    .unwrap_or_default(),
            ]
        })
        .collect();
    let widths: Vec<usize> = (0..4)
        .map(|column| {
            columns
                .iter()
                .map(|cells| measure_text_width(&cells[column]))
                .max()
                .unwrap_or_default()
        })
        .collect();
    rows.iter()
        .zip(columns)
        .map(|(row, cells)| {
            let text = cells
                .iter()
                .zip(&widths)
                .filter(|(_, width)| **width > 0)
                .map(|(cell, width)| {
                    format!("{cell}{}", " ".repeat(width - measure_text_width(cell)))
                })
                .collect::<Vec<_>>()
                .join("  ");
            let marks: &'static [Mark] = match row.origin {
                Origin::Configured { raise: Some(_), .. } => &THREE_STATES,
                _ => &TWO_STATES,
            };
            question::Row {
                text: text.trim_end().to_owned(),
                mark: row.mark,
                marks,
                about: marks.iter().map(|mark| (*mark, row.about(*mark))).collect(),
            }
        })
        .collect()
}

impl Row {
    fn change(&self, decision: Decision) -> String {
        let change = match &self.origin {
            Origin::Configured {
                raise: Some(suggested),
                ..
            }
            | Origin::Suggested(suggested) => suggested.change,
            Origin::Configured { raise: None, .. } | Origin::Typed(_) => return String::new(),
        };
        match change {
            Change::Add(_) => "new".to_owned(),
            Change::Raise { from, to } => {
                format!("{from} {} {to} levels deep", decision.glyph(style::ARROW))
            }
        }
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
        match self.suggested() {
            Some(suggested) if suggested.tools.is_empty() => HOME_SCAN.to_owned(),
            Some(suggested) => suggested.tools.join(", "),
            None => String::new(),
        }
    }

    /// The line about the row while it has `mark`.
    fn about(&self, mark: Mark) -> String {
        let (depth, state) = match (&self.origin, mark) {
            (Origin::Configured { .. }, Mark::Unchecked) => (
                None,
                Some("Unchecked, balai stops looking here.".to_owned()),
            ),
            (
                Origin::Configured {
                    raise: Some(raise), ..
                },
                Mark::Checked,
            ) => (Some(raise.change.depth()), None),
            (
                Origin::Configured {
                    depth,
                    raise: Some(_),
                    ..
                },
                Mark::Kept,
            ) => (
                Some(*depth),
                Some(format!(
                    "Stays at {}, balai asks again next week.",
                    display::count(depth.get() as usize, "level")
                )),
            ),
            (Origin::Configured { depth, .. }, _) => (Some(*depth), None),
            (Origin::Suggested(suggested), Mark::Checked) => (Some(suggested.change.depth()), None),
            (Origin::Suggested(suggested), _) => (
                Some(suggested.change.depth()),
                Some("Unchecked, balai asks again next week.".to_owned()),
            ),
            (Origin::Typed(_), Mark::Checked) => (Some(NonZeroU32::MIN), None),
            (Origin::Typed(_), _) => (None, Some("Unchecked, not added.".to_owned())),
        };
        let sources = self
            .suggested()
            .map(|suggested| match suggested.tools.as_slice() {
                [] => HOME_SCAN.to_owned(),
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
        let about = if parts.is_empty() {
            format!("{}.", self.shown)
        } else {
            format!("{}: {}.", self.shown, parts.join(", "))
        };
        match state {
            Some(state) => format!("{about} {state}"),
            None => about,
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

/// Every target the config turns on, in the order a run plans them, with whether it runs
/// unattended.
/// A built-in target's label, or a user's target by its config name as written.
fn checklist_row(name: &str) -> String {
    target::label(name).map_or_else(
        || name.to_owned(),
        |label| display::sentence_case(label.whole),
    )
}

fn unattended_targets(config: &Config) -> Vec<(&str, bool)> {
    let targets = &config.targets;
    let switch =
        |name, switch: &config::Switch| switch.enabled.then_some((name, switch.unattended));
    iter::once((config::WORKTREES, targets.worktrees.unattended))
        .chain(switch(config::WORKTRUNK_TRASH, &targets.worktrunk_trash))
        .chain(switch(config::GIT_TMP, &targets.git_tmp))
        .chain(
            targets
                .paths
                .iter()
                .map(|target| (target.name.as_str(), target.unattended)),
        )
        .chain(
            targets
                .commands
                .iter()
                .map(|target| (target.name.as_str(), target.unattended)),
        )
        .chain(switch(config::CONTAINERS, &targets.containers))
        .collect()
}

impl Answers {
    /// Sets each key whose answer differs from the config, and leaves every other line as it is.
    fn write_to(&self, document: &mut DocumentMut, config: &Config) {
        match document.get_mut("scan_folders") {
            Some(Item::Value(Value::Array(written))) => self.scan_folders.write_to(written),
            Some(Item::ArrayOfTables(written)) => {
                self.scan_folders.write_to_tables(written);
                if written.is_empty() {
                    document.insert("scan_folders", value(Array::new()));
                }
            }
            _ => {
                let mut folders = Array::new();
                self.scan_folders.write_to(&mut folders);
                document.insert("scan_folders", value(folders));
            }
        }
        let Some(unattended) = &self.unattended else {
            return;
        };
        for ((name, runs), (_, was)) in unattended.targets.iter().zip(unattended_targets(config)) {
            if *runs != was {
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

impl ScanFolderAnswers {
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
            let indent = written
                .iter()
                .last()
                .and_then(|last| last.decor().prefix())
                .and_then(|prefix| prefix.as_str())
                .and_then(|prefix| prefix.rfind('\n').map(|at| &prefix[at..]))
                .unwrap_or(" ")
                .to_owned();
            if written.is_empty() {
                written.push(added.clone());
            } else {
                let trailing = raw(written.trailing());
                let (line_end, rest) = at_line_end(&trailing);
                written.push_formatted(added.clone().decorated(format!("{line_end}{indent}"), ""));
                written.set_trailing(rest);
            }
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
fn set(table: &mut dyn toml_edit::TableLike, key: &str, answer: bool) {
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => replace_keeping_decor(old, answer.into()),
        None => {
            table.insert(key, value(answer));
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

    /// `text` after setup writes `answers` to it, with the targets in the order setup asks.
    /// Each scan folder is a TOML value, such as `"~/code"`: `configured` has one per entry of
    /// `text`, `None` to remove it.
    fn written(
        text: &str,
        (configured, added): (&[Option<&str>], &[&str]),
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
            schedule: Some(Schedule {
                days: Days::Weekdays,
                time: Time::NOON,
            }),
            unattended: Some(Unattended {
                targets: unattended_targets(&config)
                    .into_iter()
                    .zip(unattended)
                    .map(|((name, _), unattended)| (name.to_owned(), *unattended))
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
    fn an_answer_back_to_the_default_sets_the_key_the_file_has() {
        let text = "scan_folders = []\n\n[targets.containers]\nunattended = true\n";

        assert_eq!(
            written(text, (&[], &[]), &ALL_ON, false),
            "scan_folders = []\n\n[targets.containers]\nunattended = false\n"
        );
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
            ("setup-scan-folders.txt", crate::test_support::UNICODE_PLAIN),
            ("setup-scan-folders.ascii.txt", Decision::PLAIN),
        ] {
            let checklist = Checklist::of(folder_rows(&rows, decision)).with_action(ANOTHER_FOLDER);

            crate::test_support::assert_snapshot(
                name,
                &(checklist.lines(FOLDERS_QUESTION, 80, decision).join("\n") + "\n"),
            );
        }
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
                "~/worktrees: used by Conductor, 2 repos, looks 1 level deep. Stays at 1 level, \
                 balai asks again next week.",
                "~/worktrees: used by Conductor, 2 repos. Unchecked, balai stops looking here.",
                "~/code: 3 repos, looks 1 level deep.",
                "~/code: 3 repos. Unchecked, balai stops looking here.",
                "~/.windsurf/worktrees: used by Windsurf, 14 repos, looks 2 levels deep.",
                "~/.windsurf/worktrees: used by Windsurf, 14 repos, looks 2 levels deep. \
                 Unchecked, balai asks again next week.",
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
