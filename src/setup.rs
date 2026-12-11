use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::iter;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use console::measure_text_width;
use toml_edit::{Array, DocumentMut, Item, Table, Value, value};

use crate::config::{self, Config};
use crate::display;
use crate::home_scan;
use crate::prompt::{Interrupted, Left, Prompt};
use crate::question::{Checklist, Leaving, Lettered, List, Typed, YesNo};
use crate::schedule::{self, Days, Schedule, Time};
use crate::screen::Screen;
use crate::{STOPPED_BY_CTRL_C, SUCCEEDED, Terminal, term};

/// How long the scan of the home folder looks for repositories.
const SCAN_TIME: Duration = Duration::from_secs(10);
const FOLDERS_QUESTION: &str = "Which folders should balai look in for repositories?";
const TARGETS_QUESTION: &str = "Which targets should run unattended?";
const FETCH_QUESTION: &str = "Fetch before each unattended run?";
const FETCH_EXPLANATION: &str = "Unattended runs don't fetch, so they compare with the default \
    branch as last fetched, and a worktree that landed since waits for a later run. Turn fetching \
    on to compare with the default branch as it is now. An SSH agent that asks for approval, such \
    as 1Password or Secretive, may then prompt with nobody at the Mac.";
const SHELL_AGENT_WARNING: &str = "Your shell's SSH_AUTH_SOCK isn't launchd's, so unattended \
    fetches won't use your shell's SSH agent. To use it, set IdentityAgent in ~/.ssh/config.";
const ANOTHER_FOLDER: &str = "Type another folder...";
const FOLDER_FIELD: &str = "Folder to look in:";
const SCHEDULE_QUESTION: &str = "Run balai clean --unattended on a schedule?";
const SCHEDULE_KEYS: &str =
    "up/down or a letter to move, enter to choose, q to leave, ctrl-c to stop";
const TIME_FIELD: &str = "Time:";

/// Asks about the settings, then writes the config and the LaunchAgent, or nothing when the
/// person leaves early.
pub fn run(env: &term::Env, screen: &mut Screen) -> Result<u8> {
    crate::require_terminal(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        env,
        &crate::SETUP,
    )?;
    let home = env::home_dir().context("can't find your home folder")?;
    let path = config::path(env::var_os("XDG_CONFIG_HOME").as_deref(), &home);
    let shown = display::folder(&path, &home);
    let text = read_text(&path)?;
    let config = if path.exists() {
        config::read(&path, &home)?
    } else {
        screen.show(&format!(
            "Setup  first run\n\
             No config yet. Answers go to {shown}.\n\
             Setup removes nothing. Each run asks before it removes.\n\n"
        ))?;
        config::defaults(&home)
    };
    let mut document: DocumentMut = text.parse().context("can't edit the config")?;
    let current_schedule = schedule::read(&home)?;
    let mut terminal = Terminal {
        screen,
        env,
        unattended: false,
    };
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
        bail!(
            "{shown} changed while setup was open, so setup saved nothing: run balai setup again"
        );
    }
    answers.write_to(&mut document, &config);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).with_context(|| format!("can't create {}", folder.display()))?;
    }
    fs::write(&path, document.to_string()).with_context(|| format!("can't write {shown}"))?;
    terminal.screen.show(&format!("\nSaved {shown}\n"))?;
    match (answers.schedule, current_schedule) {
        (Some(schedule), _) => schedule::turn_on(&home, schedule)?,
        (None, Some(_)) => schedule::turn_off(&home)?,
        (None, None) => {}
    }
    let dry_run = if answers.schedule.is_some() {
        "Run balai clean --unattended --dry-run to see what an unattended run would do."
    } else {
        "Run balai clean --dry-run to see what a run would do."
    };
    terminal.screen.show(&format!("{dry_run}\n"))?;
    Ok(SUCCEEDED)
}

/// The config's text, empty when there is no config yet.
fn read_text(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        text => text.with_context(|| format!("can't read {}", path.display())),
    }
}

struct Answers {
    /// The `scan_folders` entries, as the config writes them.
    scan_folders: Vec<Value>,
    /// `None` while the schedule is off.
    schedule: Option<Schedule>,
    /// Asked only while the schedule is on; `None` leaves the keys as they are.
    unattended: Option<Unattended>,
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
            Self::Off => f.write_str("Off"),
            Self::On(schedule) => write!(f, "{schedule}"),
            Self::ChangeTime => f.write_str("Change the time..."),
        }
    }
}

/// A scan folder setup offers: one in the config, or one it found.
struct Row {
    path: PathBuf,
    written: Value,
    repositories: Option<usize>,
    checked: bool,
}

fn ask(
    terminal: &mut Terminal,
    config: &Config,
    document: &DocumentMut,
    home: &Path,
    current_schedule: Option<Schedule>,
) -> Result<Answers> {
    let rows = scan_folder_rows(terminal, config, document, home)?;
    let scan_folders = ask_scan_folders(terminal, rows, home)?;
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
            "{} isn't a time: type it as HH:MM, such as 09:30\n",
            display::escaped(typed)
        ))?;
    }
}

/// The checked scan folders, as the config writes them.
fn ask_scan_folders(
    terminal: &mut Terminal,
    mut rows: Vec<Row>,
    home: &Path,
) -> Result<Vec<Value>> {
    loop {
        if rows.is_empty() {
            match ask_folder(terminal, home)? {
                Folder::Typed(typed) => rows.push(*typed),
                Folder::Empty => break,
                Folder::Closed => return Err(Left.into()),
            }
        }
        let checklist = Checklist::new(folder_lines(&rows, home)).with_action(ANOTHER_FOLDER);
        let checked = terminal.ask(FOLDERS_QUESTION, Leaving(checklist))?;
        for (row, checked) in rows.iter_mut().zip(checked.boxes) {
            row.checked = checked;
        }
        if checked.action.is_none() {
            break;
        }
        if let Folder::Typed(typed) = ask_folder(terminal, home)? {
            match rows
                .iter_mut()
                .find(|row| same_folder(&row.path, &typed.path))
            {
                Some(row) => row.checked = true,
                None => rows.push(*typed),
            }
        }
    }
    Ok(rows
        .into_iter()
        .filter_map(|row| row.checked.then_some(row.written))
        .collect())
}

fn ask_unattended(terminal: &mut Terminal, config: &Config) -> Result<Vec<(String, bool)>> {
    let targets = unattended_targets(config);
    let lines = targets
        .iter()
        .map(|(name, unattended)| ((*name).to_owned(), *unattended))
        .collect();
    let checked = terminal.ask(TARGETS_QUESTION, Leaving(Checklist::new(lines)))?;
    Ok(targets
        .iter()
        .zip(checked.boxes)
        .map(|((name, _), checked)| ((*name).to_owned(), checked))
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
                path,
                written: typed.into(),
                repositories: None,
                checked: true,
            })));
        }
        terminal.screen.show(&format!(
            "{} isn't a scan folder: start it with / or ~/\n",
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

/// The scan folders in the config, checked, then the folders the scan of the home folder found
/// that `never_suggest` doesn't leave out.
fn scan_folder_rows(
    terminal: &mut Terminal,
    config: &Config,
    document: &DocumentMut,
    home: &Path,
) -> Result<Vec<Row>> {
    let written = written_scan_folders(document);
    let mut rows: Vec<Row> = config
        .scan_folders
        .iter()
        .zip(written)
        .map(|(scan_folder, written)| Row {
            path: scan_folder.path.clone(),
            written,
            repositories: None,
            checked: true,
        })
        .collect();
    let deadline = Instant::now() + SCAN_TIME;
    let scan = home_scan::scan(home, deadline);
    if scan.stopped_early {
        terminal.screen.show(&format!(
            "The scan of the home folder stopped after {} s, so it may have missed some \
             folders.\n",
            SCAN_TIME.as_secs()
        ))?;
    }
    let left_out = home_scan::LeftOut::new(&config.never_suggest, deadline);
    for found in scan.found {
        let same = |row: &&mut Row| same_folder(&row.path, &found.folder);
        match rows.iter_mut().find(same) {
            Some(row) => row.repositories = Some(found.repositories),
            None if left_out.contains(&found.folder) => {}
            None => rows.push(Row {
                written: tilde(&found.folder, home).into(),
                path: found.folder,
                repositories: Some(found.repositories),
                checked: false,
            }),
        }
    }
    Ok(rows)
}

fn folder_lines(rows: &[Row], home: &Path) -> Vec<(String, bool)> {
    let folders: Vec<String> = rows
        .iter()
        .map(|row| display::folder(&row.path, home))
        .collect();
    let column = folders
        .iter()
        .map(|folder| measure_text_width(folder))
        .max()
        .unwrap_or_default();
    rows.iter()
        .zip(folders)
        .map(|(row, folder)| {
            let line = match row.repositories {
                Some(repositories) => {
                    let pad = " ".repeat(column - measure_text_width(&folder));
                    format!("{folder}{pad}  {}", display::count(repositories, "repo"))
                }
                None => folder,
            };
            (line, row.checked)
        })
        .collect()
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

fn same_entries(a: &[Value], b: &[Value]) -> bool {
    let texts = |entries: &[Value]| entries.iter().map(Value::to_string).collect::<Vec<_>>();
    texts(a) == texts(b)
}

fn same_folder(a: &Path, b: &Path) -> bool {
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    a == b || resolved(a) == resolved(b)
}

/// The path from `~/` inside the home folder, as a scan folder in the config.
// shortcut: a TOML string holds only UTF-8, so a path that isn't UTF-8 is written lossily.
fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(inside) if inside.as_os_str().is_empty() => "~".to_owned(),
        Ok(inside) => format!("~/{}", inside.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Every target the config turns on, in the order a run plans them, with whether it runs
/// unattended.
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
        let folders = Value::Array(Array::from_iter(self.scan_folders.iter().cloned()));
        match document.get_mut("scan_folders") {
            Some(old) if same_entries(&written_scan_folders_in(old), &self.scan_folders) => {}
            // shortcut: a changed list loses the comments inside it.
            Some(Item::Value(old)) => {
                let decor = old.decor().clone();
                *old = folders;
                *old.decor_mut() = decor;
            }
            _ => {
                document.remove("scan_folders");
                document.insert("scan_folders", Item::Value(folders));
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

/// Sets `key` to `answer`, keeping the comment on its line.
fn set(table: &mut dyn toml_edit::TableLike, key: &str, answer: bool) {
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => {
            let decor = old.decor().clone();
            *old = answer.into();
            *old.decor_mut() = decor;
        }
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

    const HOME: &str = "/Users/someone";

    /// `text` after setup writes `answers` to it, with the targets in the order setup asks.
    /// Each scan folder is a TOML value, such as `"~/code"`.
    fn written(text: &str, scan_folders: &[&str], unattended: &[bool], fetch: bool) -> String {
        let home = Path::new(HOME);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, text).unwrap();
        let config = config::read(&path, home).unwrap();
        let mut document: DocumentMut = text.parse().unwrap();
        let answers = Answers {
            scan_folders: scan_folders
                .iter()
                .map(|folder| folder.parse().unwrap())
                .collect(),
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
    fn unchanged_answers_leave_the_file_as_it_was() {
        let text = "scan_folders = [\n  \"~/code\", # mine\n  \"/srv/work\",\n]\n\n\
                    [targets.containers]\nunattended = false # on purpose\n";

        assert_eq!(
            written(text, &[r#""~/code""#, r#""/srv/work""#], &ALL_ON, false),
            text
        );
    }

    #[test]
    fn an_unchecked_scan_folder_leaves_the_list_and_a_new_one_joins_it() {
        let text = "scan_folders = [\"~/code\", \"/srv/work\"] # folders\n";

        assert_eq!(
            written(text, &[r#""/srv/work""#, r#""~/new""#], &ALL_ON, false),
            "scan_folders = [\"/srv/work\", \"~/new\"] # folders\n"
        );
    }

    #[test]
    fn a_scan_folder_with_a_depth_keeps_it_when_the_list_changes() {
        let text = "scan_folders = [{ path = \"~/worktrees\", depth = 2 }, \"/srv/work\"]\n";

        assert_eq!(
            written(
                text,
                &[r#"{ path = "~/worktrees", depth = 2 }"#, r#""~/new""#],
                &ALL_ON,
                false
            ),
            "scan_folders = [{ path = \"~/worktrees\", depth = 2 }, \"~/new\"]\n"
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
                &[r#"{ path = "~/worktrees", depth = 2 }"#],
                &ALL_ON,
                false
            ),
            text
        );
        assert_eq!(
            written(text, &[r#""~/new""#], &ALL_ON, false),
            "scan_folders = [\"~/new\"]\n"
        );
    }

    #[test]
    fn a_changed_answer_keeps_the_comment_on_its_line() {
        let text = "scan_folders = []\n\n[targets.containers]\nunattended = false # on purpose\n";

        assert_eq!(
            written(
                text,
                &[],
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
            written(text, &[], &ALL_ON, false),
            "scan_folders = []\n\n[targets.containers]\nunattended = false\n"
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
