use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::iter;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, bail};
use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};

use crate::display;
use crate::error::Hinted;
use crate::safety;

const CREATE_HINT: &str = "run balai settings to choose where your repositories are";

#[derive(Debug, PartialEq)]
pub struct Config {
    pub scan_folders: Vec<ScanFolder>,
    /// Patterns of the folders Settings never suggests, absolute, with `~` expanded.
    pub never_suggest: Vec<PathBuf>,
    pub discovery: Discovery,
    pub targets: Targets,
}

/// The `[discovery]` table: which sources the weekly check reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Discovery {
    /// Read the known tools' configs.
    pub tools: bool,
    /// Scan the home folder.
    pub home: bool,
}

impl Default for Discovery {
    fn default() -> Self {
        Self {
            tools: true,
            home: true,
        }
    }
}

/// A folder balai looks in for repositories, up to `depth` levels below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanFolder {
    /// Absolute, with `~` expanded.
    pub path: PathBuf,
    pub depth: NonZeroU32,
}

/// The file as written, where a missing `scan_folders` is an error balai words itself.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    scan_folders: Option<Vec<toml::Value>>,
    #[serde(default)]
    never_suggest: Vec<PathBuf>,
    #[serde(default)]
    discovery: Discovery,
    #[serde(default)]
    targets: TargetTables,
}

/// The `[targets]` tables, where `worktrees` takes its own keys.
#[derive(Default)]
struct TargetTables {
    worktrees: Worktrees,
    others: BTreeMap<String, Table>,
}

impl<'de> Deserialize<'de> for TargetTables {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TargetTablesVisitor;

        impl<'de> Visitor<'de> for TargetTablesVisitor {
            type Value = TargetTables;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a table of target tables")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<TargetTables, A::Error> {
                let mut tables = TargetTables::default();
                while let Some(name) = map.next_key::<String>()? {
                    if name == WORKTREES {
                        tables.worktrees = map.next_value()?;
                    } else {
                        tables.others.insert(name, map.next_value()?);
                    }
                }
                Ok(tables)
            }
        }

        deserializer.deserialize_map(TargetTablesVisitor)
    }
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Worktrees {
    pub idle_days: u32,
    /// Asks "Delete this worktree?" even when the card showed every loss.
    pub confirm_delete: bool,
    pub unattended: bool,
    pub unattended_fetch: bool,
}

impl Default for Worktrees {
    fn default() -> Self {
        Self {
            idle_days: 3,
            confirm_delete: true,
            unattended: true,
            unattended_fetch: false,
        }
    }
}

/// The targets the config turns on.
#[derive(Debug, PartialEq)]
pub struct Targets {
    pub worktrees: Worktrees,
    pub worktrunk_trash: Switch,
    pub git_tmp: Switch,
    pub containers: Switch,
    /// In the order of their names.
    pub paths: Vec<PathTarget>,
    /// In the order of their names.
    pub commands: Vec<CommandTarget>,
}

/// A target the config turns on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Enabled<'a> {
    pub name: &'a str,
    pub unattended: bool,
    pub which: Which<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Which<'a> {
    Worktrees,
    WorktrunkTrash,
    GitTmp,
    Paths(&'a PathTarget),
    Command(&'a CommandTarget),
    Containers,
}

impl Targets {
    /// In the order a run plans them.
    pub fn enabled(&self) -> Vec<Enabled<'_>> {
        let switch = |name, switch: &Switch, which| {
            switch.enabled.then_some(Enabled {
                name,
                unattended: switch.unattended,
                which,
            })
        };
        let worktrees = Enabled {
            name: WORKTREES,
            unattended: self.worktrees.unattended,
            which: Which::Worktrees,
        };
        let paths = self.paths.iter().map(|target| Enabled {
            name: &target.name,
            unattended: target.unattended,
            which: Which::Paths(target),
        });
        let commands = self.commands.iter().map(|target| Enabled {
            name: &target.name,
            unattended: target.unattended,
            which: Which::Command(target),
        });
        iter::once(worktrees)
            .chain(switch(
                WORKTRUNK_TRASH,
                &self.worktrunk_trash,
                Which::WorktrunkTrash,
            ))
            .chain(switch(GIT_TMP, &self.git_tmp, Which::GitTmp))
            .chain(paths)
            .chain(commands)
            .chain(switch(CONTAINERS, &self.containers, Which::Containers))
            .collect()
    }
}

/// A built-in target whose table takes only `enabled` and `unattended`.
#[derive(Debug, PartialEq)]
pub struct Switch {
    pub enabled: bool,
    pub unattended: bool,
}

/// A target that removes the paths matching its patterns once they are older than an age.
#[derive(Debug, PartialEq)]
pub struct PathTarget {
    pub name: String,
    pub unattended: bool,
    /// Absolute, with `~` expanded.
    pub patterns: Vec<PathBuf>,
    pub older_than: Duration,
    /// Set by `type = "file"`: a match of another type, such as a folder or a symlink, stays.
    pub files_only: bool,
}

/// A target that runs a tool's own cleanup command when the tool is installed.
#[derive(Debug, PartialEq)]
pub struct CommandTarget {
    pub name: String,
    pub unattended: bool,
    /// The program and its arguments, never empty.
    pub command: Vec<String>,
    /// The program that must be on `PATH`.
    pub requires: String,
    /// What the plan runs to show what the command would do, never empty.
    pub dry_run: Option<Vec<String>>,
}

/// The targets balai ships, in the format users write. A user's table overrides the keys it sets.
const BUILT_IN_TARGETS: &str = r#"
[worktrunk-trash]
enabled = true
unattended = true

[git-tmp]
enabled = true
unattended = true

[containers]
enabled = true
unattended = false

[brew-autoremove]
command = ["brew", "autoremove"]
requires = "brew"
dry_run = ["brew", "autoremove", "--dry-run"]
unattended = true

[codex-tmp]
paths = ["~/.codex/.tmp/git-*"]
older_than = "14d"
unattended = true

[t3-logs]
paths = ["~/.t3/userdata/logs/*", "~/.t3/userdata/logs/*/*"]
older_than = "14d"
type = "file"
unattended = true

[tmp]
paths = ["/private/tmp/*", "/private/tmp/claude-*/*/*"]
older_than = "1d"
unattended = false

[mise-prune]
command = ["mise", "prune", "--yes"]
requires = "mise"
dry_run = ["mise", "ls", "--prunable"]
unattended = true
"#;

pub const WORKTREES: &str = "worktrees";
pub const WORKTRUNK_TRASH: &str = "worktrunk-trash";
pub const GIT_TMP: &str = "git-tmp";
pub const CONTAINERS: &str = "containers";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// One `[targets.<name>]` table, with every key any kind of target takes. `path_target` and
/// `command_target` check the types of their keys, so their errors name the target.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    enabled: Option<bool>,
    unattended: Option<bool>,
    paths: Option<toml::Value>,
    older_than: Option<toml::Value>,
    #[serde(rename = "type")]
    entry_type: Option<toml::Value>,
    command: Option<toml::Value>,
    requires: Option<toml::Value>,
    dry_run: Option<toml::Value>,
}

impl Table {
    fn overridden_by(self, user: Self) -> Self {
        Self {
            enabled: user.enabled.or(self.enabled),
            unattended: user.unattended.or(self.unattended),
            paths: user.paths.or(self.paths),
            older_than: user.older_than.or(self.older_than),
            entry_type: user.entry_type.or(self.entry_type),
            command: user.command.or(self.command),
            requires: user.requires.or(self.requires),
            dry_run: user.dry_run.or(self.dry_run),
        }
    }

    fn path_keys(&self) -> Vec<&'static str> {
        [
            ("paths", self.paths.is_some()),
            ("older_than", self.older_than.is_some()),
            ("type", self.entry_type.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, set)| set.then_some(key))
        .collect()
    }

    fn command_keys(&self) -> Vec<&'static str> {
        [
            ("command", self.command.is_some()),
            ("requires", self.requires.is_some()),
            ("dry_run", self.dry_run.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, set)| set.then_some(key))
        .collect()
    }
}

pub fn path(xdg_config_home: Option<&OsStr>, home: &Path) -> PathBuf {
    let config_home = xdg_config_home
        .map(Path::new)
        .filter(|dir| dir.is_absolute())
        .map_or_else(|| home.join(".config"), Path::to_path_buf);
    config_home.join("balai").join("config.toml")
}

pub fn read(path: &Path, home: &Path) -> Result<Config> {
    let shown = display::folder(path, home);
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            bail!(Hinted::new(
                format!("balai isn't set up yet: no config at {shown}"),
                CREATE_HINT
            ));
        }
        Err(error) => {
            bail!(Hinted::new(
                format!("can't read the config at {shown}\n{error}"),
                "check that it is a UTF-8 text file you can read",
            ));
        }
    };
    let file: File = toml::from_str(&text).map_err(|error| {
        Hinted::new(
            format!("the config at {shown} has a mistake\n{error}"),
            "fix the line shown",
        )
    })?;
    let Some(scan_folders) = file.scan_folders else {
        bail!(Hinted::new(
            format!("the config at {shown} doesn't say where to look (scan_folders)"),
            r#"add the folders that hold your repositories: scan_folders = ["~/projects"]"#,
        ));
    };
    let scan_folders = scan_folders
        .into_iter()
        .map(|entry| read_scan_folder(entry, &shown, home))
        .collect::<Result<_>>()?;
    let never_suggest = file
        .never_suggest
        .into_iter()
        .map(|written| {
            let expanded = expand_tilde(&written, home);
            if !expanded.is_absolute() {
                bail!(Hinted::new(
                    format!(
                        "a never_suggest entry in {shown} needs a full path:\n{}",
                        written.display()
                    ),
                    "start it with / or ~/",
                ));
            }
            Ok(expanded)
        })
        .collect::<Result<_>>()?;
    let targets = targets(file.targets, home).map_err(|(problem, hint)| {
        Hinted::new(format!("invalid config at {shown}\n{problem}"), hint)
    })?;
    Ok(Config {
        scan_folders,
        never_suggest,
        discovery: file.discovery,
        targets,
    })
}

/// One `scan_folders` entry: a path, or a `{ path, depth }` table. `shown` is the config file.
fn read_scan_folder(entry: toml::Value, shown: &str, home: &Path) -> Result<ScanFolder> {
    let not_a_path = |value: &toml::Value| {
        Hinted::new(
            format!("a scan folder in {shown} is not a path: {value}"),
            r#"write it in quotes, such as "~/projects""#,
        )
    };
    let (written, depth) = match entry {
        toml::Value::String(written) => (written, None),
        toml::Value::Table(mut table) => {
            let Some(written) = table.remove("path") else {
                bail!(Hinted::new(
                    format!("a scan folder in {shown} has no path"),
                    r#"add one, such as { path = "~/worktrees", depth = 2 }"#,
                ));
            };
            let toml::Value::String(written) = written else {
                bail!(not_a_path(&written));
            };
            let depth = table.remove("depth");
            if let Some(key) = table.keys().next() {
                bail!(Hinted::new(
                    format!("scan folder {written} in {shown} has an unknown key: {key}"),
                    "keep only path and depth",
                ));
            }
            (written, depth)
        }
        other => bail!(not_a_path(&other)),
    };
    let Some(path) = scan_folder(Path::new(&written), home) else {
        bail!(Hinted::new(
            format!("the folder {written} in {shown} needs a full path"),
            "start it with / or ~/",
        ));
    };
    let depth = match depth {
        None => NonZeroU32::MIN,
        Some(value) => value
            .as_integer()
            .and_then(|depth| u32::try_from(depth).ok())
            .and_then(NonZeroU32::new)
            .ok_or_else(|| {
                Hinted::new(
                    format!("scan folder {written} in {shown} has depth {value}"),
                    "set depth to 1 or more",
                )
            })?,
    };
    Ok(ScanFolder { path, depth })
}

/// The scan folder as written in the config, with `~` expanded, or `None` when it doesn't start
/// with `/` or `~/` and isn't `~` alone.
pub fn scan_folder(written: &Path, home: &Path) -> Option<PathBuf> {
    Some(expand_tilde(written, home)).filter(|expanded| expanded.is_absolute())
}

/// The config of a file that sets nothing: no scan folders, and every target as built in.
pub fn defaults(home: &Path) -> Config {
    Config {
        scan_folders: Vec::new(),
        never_suggest: Vec::new(),
        discovery: Discovery::default(),
        targets: targets(TargetTables::default(), home).expect("the built-in targets are valid"),
    }
}

/// The built-in targets with the user's tables over them, or the problem and its hint.
fn targets(user: TargetTables, home: &Path) -> Result<Targets, (String, &'static str)> {
    let mut tables: BTreeMap<String, Table> =
        toml::from_str(BUILT_IN_TARGETS).expect("the built-in targets parse");
    for (name, table) in user.others {
        let built_in = tables.remove(&name).unwrap_or_default();
        tables.insert(name, built_in.overridden_by(table));
    }
    let on = || Switch {
        enabled: true,
        unattended: true,
    };
    let mut targets = Targets {
        worktrees: user.worktrees,
        worktrunk_trash: on(),
        git_tmp: on(),
        containers: on(),
        paths: Vec::new(),
        commands: Vec::new(),
    };
    for (name, table) in tables {
        let enabled = table.enabled.unwrap_or(true);
        let unattended = table.unattended.unwrap_or(false);
        let switch = match name.as_str() {
            WORKTRUNK_TRASH => Some(&mut targets.worktrunk_trash),
            GIT_TMP => Some(&mut targets.git_tmp),
            CONTAINERS => Some(&mut targets.containers),
            _ => None,
        };
        if let Some(switch) = switch {
            if let Some(key) = table
                .path_keys()
                .into_iter()
                .chain(table.command_keys())
                .next()
            {
                return Err((
                    format!("[targets.{name}] has {key}, which it doesn't take"),
                    "the keys it takes are enabled and unattended",
                ));
            }
            *switch = Switch {
                enabled,
                unattended,
            };
            continue;
        }
        let (path_keys, command_keys) = (table.path_keys(), table.command_keys());
        if command_keys.is_empty() {
            let target = path_target(name, unattended, table, home)?;
            if enabled {
                targets.paths.push(target);
            }
        } else if path_keys.is_empty() {
            let target = command_target(name, unattended, table)?;
            if enabled {
                targets.commands.push(target);
            }
        } else {
            return Err((
                format!(
                    "[targets.{name}] mixes path keys ({}) with command keys ({})",
                    path_keys.join(", "),
                    command_keys.join(", ")
                ),
                "a path target takes paths, older_than and type; a command target takes \
                 command, requires and dry_run",
            ));
        }
    }
    Ok(targets)
}

fn path_target(
    name: String,
    unattended: bool,
    table: Table,
    home: &Path,
) -> Result<PathTarget, (String, &'static str)> {
    let Some(paths) = table.paths else {
        return Err((
            format!("[targets.{name}] has no paths"),
            r#"list what it removes, such as paths = ["~/.cache/tool/*"]"#,
        ));
    };
    let Some(older_than) = table.older_than else {
        return Err((
            format!("[targets.{name}] has no older_than"),
            r#"give an age in days, such as older_than = "14d""#,
        ));
    };
    let paths: Vec<PathBuf> = paths.try_into().map_err(|error| {
        (
            format!("[targets.{name}] has an invalid paths: {error}"),
            r#"list what it removes, such as paths = ["~/.cache/tool/*"]"#,
        )
    })?;
    let older_than = match older_than.try_into::<String>() {
        Ok(text) => days(&text).ok_or_else(|| format!("{text:?}")),
        Err(error) => Err(error.to_string()),
    }
    .map_err(|shown| {
        (
            format!("[targets.{name}] has an invalid older_than: {shown}"),
            r#"give an age in days, such as older_than = "14d""#,
        )
    })?;
    let files_only = match table.entry_type.map(toml::Value::try_into::<String>) {
        None => Ok(false),
        Some(Ok(text)) if text == "file" => Ok(true),
        Some(Ok(text)) => Err(format!("{text:?}")),
        Some(Err(error)) => Err(error.to_string()),
    }
    .map_err(|shown| {
        (
            format!("[targets.{name}] has an invalid type: {shown}"),
            r#"set type = "file" to match files only, or leave type out to match any path"#,
        )
    })?;
    let patterns = paths
        .into_iter()
        .map(|path| {
            let expanded = in_tmp_root(expand_tilde(&path, home));
            if expanded.is_absolute() {
                Ok(expanded)
            } else {
                Err((
                    format!(
                        "[targets.{name}] has a paths entry that is not absolute: {}",
                        path.display()
                    ),
                    "start it with / or ~/",
                ))
            }
        })
        .collect::<Result<_, _>>()?;
    Ok(PathTarget {
        name,
        unattended,
        patterns,
        older_than,
        files_only,
    })
}

const COMMAND_HINT: &str =
    r#"give the program and its arguments, such as command = ["tool", "clean"]"#;
const ARGUMENTS_HINT: &str = r#"give the program and its arguments, such as ["tool", "clean"]"#;
const REQUIRES_HINT: &str = r#"name the program that must be on PATH, such as requires = "tool""#;

fn command_target(
    name: String,
    unattended: bool,
    table: Table,
) -> Result<CommandTarget, (String, &'static str)> {
    let Some(command) = table.command else {
        return Err((format!("[targets.{name}] has no command"), COMMAND_HINT));
    };
    let Some(requires) = table.requires else {
        return Err((format!("[targets.{name}] has no requires"), REQUIRES_HINT));
    };
    let command = arguments(&name, "command", command)?;
    let requires = match requires.try_into::<String>() {
        Ok(program) if program.is_empty() => Err("\"\"".to_owned()),
        Ok(program) => Ok(program),
        Err(error) => Err(error.to_string()),
    }
    .map_err(|shown| {
        (
            format!("[targets.{name}] has an invalid requires: {shown}"),
            REQUIRES_HINT,
        )
    })?;
    let dry_run = table
        .dry_run
        .map(|dry_run| arguments(&name, "dry_run", dry_run))
        .transpose()?;
    Ok(CommandTarget {
        name,
        unattended,
        command,
        requires,
        dry_run,
    })
}

/// A non-empty list of strings, a program and its arguments.
fn arguments(
    name: &str,
    key: &str,
    value: toml::Value,
) -> Result<Vec<String>, (String, &'static str)> {
    let shown = match value.try_into::<Vec<String>>() {
        Ok(arguments) if arguments.first().is_some_and(|program| !program.is_empty()) => {
            return Ok(arguments);
        }
        Ok(arguments) => format!("{arguments:?}"),
        Err(error) => error.to_string(),
    };
    Err((
        format!("[targets.{name}] has an invalid {key}: {shown}"),
        ARGUMENTS_HINT,
    ))
}

/// An age written as a number of days, such as `14d`.
fn days(age: &str) -> Option<Duration> {
    let days: u32 = age.strip_suffix('d')?.parse().ok()?;
    Some(DAY * days)
}

fn in_tmp_root(path: PathBuf) -> PathBuf {
    match path.strip_prefix(safety::TMP) {
        Ok(inside) => safety::tmp_root().join(inside),
        Err(_) => path,
    }
}

fn expand_tilde(path: &Path, home: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => home.join(rest),
        Err(_) => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{assert_error_screen, plain_report};
    use std::fs;

    const HOME: &str = "/Users/someone";

    fn write_config(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    fn error_text(error: &anyhow::Error) -> String {
        format!("{error:#}")
    }

    #[test]
    fn path_defaults_to_dot_config_in_home() {
        assert_eq!(
            path(None, Path::new(HOME)),
            Path::new("/Users/someone/.config/balai/config.toml")
        );
    }

    #[test]
    fn path_uses_xdg_config_home_when_set() {
        assert_eq!(
            path(Some(OsStr::new("/elsewhere")), Path::new(HOME)),
            Path::new("/elsewhere/balai/config.toml")
        );
    }

    #[test]
    fn path_ignores_an_empty_xdg_config_home() {
        assert_eq!(
            path(Some(OsStr::new("")), Path::new(HOME)),
            Path::new("/Users/someone/.config/balai/config.toml")
        );
    }

    #[test]
    fn path_ignores_a_relative_xdg_config_home() {
        assert_eq!(
            path(Some(OsStr::new("relative")), Path::new(HOME)),
            Path::new("/Users/someone/.config/balai/config.toml")
        );
    }

    #[test]
    fn read_expands_tilde_in_scan_folders() {
        let (_dir, path) = write_config(r#"scan_folders = ["~", "~/projects", "/srv/code"]"#);

        let config = read(&path, Path::new(HOME)).unwrap();

        let paths: Vec<&Path> = config
            .scan_folders
            .iter()
            .map(|scan_folder| scan_folder.path.as_path())
            .collect();
        assert_eq!(
            paths,
            [
                Path::new("/Users/someone"),
                Path::new("/Users/someone/projects"),
                Path::new("/srv/code"),
            ]
        );
    }

    #[test]
    fn read_takes_scan_folders_with_and_without_a_depth() {
        let (_dir, path) = write_config(
            r#"scan_folders = ["~/projects", { path = "~/worktrees", depth = 2 }, { path = "/srv" }]"#,
        );

        let config = read(&path, Path::new(HOME)).unwrap();

        let scan_folder = |path: &str, depth| ScanFolder {
            path: PathBuf::from(path),
            depth: NonZeroU32::new(depth).unwrap(),
        };
        assert_eq!(
            config.scan_folders,
            [
                scan_folder("/Users/someone/projects", 1),
                scan_folder("/Users/someone/worktrees", 2),
                scan_folder("/srv", 1),
            ]
        );
    }

    #[test]
    fn a_scan_folder_with_depth_0_renders_as_screen_28() {
        let (home, path) = config_in_home(Some(
            "scan_folders = [{ path = \"~/worktrees\", depth = 0 }]\n",
        ));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-28-scan-folder-depth.txt", &error);
    }

    #[test]
    fn a_depth_that_isnt_a_whole_number_of_1_or_more_names_it() {
        for depth in ["1.5", "-1", "\"2\"", "true"] {
            let (home, path) = config_in_home(Some(&format!(
                "scan_folders = [{{ path = \"~/worktrees\", depth = {depth} }}]\n"
            )));

            assert_eq!(
                plain_report(&read(&path, home.path()).unwrap_err()),
                format!(
                    "error: scan folder ~/worktrees in ~/.config/balai/config.toml has depth {depth}\n\
                     hint: set depth to 1 or more\n"
                )
            );
        }
    }

    #[test]
    fn a_scan_folder_without_a_path_renders_as_screen_28() {
        let (home, path) = config_in_home(Some("scan_folders = [{ depth = 2 }]\n"));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-28-scan-folder-no-path.txt", &error);
    }

    #[test]
    fn a_scan_folder_with_an_unknown_key_names_the_key() {
        let (home, path) = config_in_home(Some(
            "scan_folders = [{ path = \"~/worktrees\", deep = 2 }]\n",
        ));

        assert_eq!(
            plain_report(&read(&path, home.path()).unwrap_err()),
            "error: scan folder ~/worktrees in ~/.config/balai/config.toml has an unknown key: deep\n\
             hint: keep only path and depth\n"
        );
    }

    #[test]
    fn a_scan_folder_that_isnt_text_or_a_table_says_how_to_write_one() {
        for entry in ["3", "{ path = 3 }"] {
            let (home, path) = config_in_home(Some(&format!("scan_folders = [{entry}]\n")));

            assert_eq!(
                plain_report(&read(&path, home.path()).unwrap_err()),
                "error: a scan folder in ~/.config/balai/config.toml is not a path: 3\n\
                 hint: write it in quotes, such as \"~/projects\"\n"
            );
        }
    }

    #[test]
    fn a_relative_path_in_a_scan_folder_table_is_not_absolute() {
        let (home, path) = config_in_home(Some(
            "scan_folders = [{ path = \"worktrees\", depth = 2 }]\n",
        ));

        assert_eq!(
            plain_report(&read(&path, home.path()).unwrap_err()),
            "error: the folder worktrees in ~/.config/balai/config.toml needs a full path\n\
             hint: start it with / or ~/\n"
        );
    }

    #[test]
    fn read_rejects_a_relative_scan_folder() {
        for scan_folder in ["projects", "~other/x", ""] {
            let (_dir, path) = write_config(&format!(
                "scan_folders = [\"/srv/code\", \"{scan_folder}\"]"
            ));

            let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

            assert_eq!(
                error,
                format!(
                    "the folder {scan_folder} in {} needs a full path",
                    path.display()
                )
            );
        }
    }

    #[test]
    fn read_takes_never_suggest_patterns_with_tilde_expanded() {
        let (_dir, path) = write_config(
            "scan_folders = []\nnever_suggest = [\"~/scratch/*\", \"/srv/archive\"]\n",
        );

        let config = read(&path, Path::new(HOME)).unwrap();

        assert_eq!(
            config.never_suggest,
            [
                PathBuf::from("/Users/someone/scratch/*"),
                PathBuf::from("/srv/archive"),
            ]
        );
    }

    #[test]
    fn discovery_reads_tools_and_home_and_defaults_both_to_true() {
        let cases = [
            (
                "",
                Discovery {
                    tools: true,
                    home: true,
                },
            ),
            (
                "[discovery]\n",
                Discovery {
                    tools: true,
                    home: true,
                },
            ),
            (
                "[discovery]\ntools = false\n",
                Discovery {
                    tools: false,
                    home: true,
                },
            ),
            (
                "[discovery]\nhome = false\n",
                Discovery {
                    tools: true,
                    home: false,
                },
            ),
            (
                "[discovery]\ntools = false\nhome = false\n",
                Discovery {
                    tools: false,
                    home: false,
                },
            ),
        ];
        for (table, discovery) in cases {
            let (_dir, path) = write_config(&format!("scan_folders = []\n{table}"));

            assert_eq!(
                read(&path, Path::new(HOME)).unwrap().discovery,
                discovery,
                "{table}"
            );
        }
    }

    #[test]
    fn discovery_with_an_unknown_key_is_a_mistake_that_names_the_key() {
        let (home, path) = config_in_home(Some("scan_folders = []\n[discovery]\nrepos = false\n"));

        let report = plain_report(&read(&path, home.path()).unwrap_err());

        assert!(
            report.starts_with("error: the config at ~/.config/balai/config.toml has a mistake\n"),
            "{report}"
        );
        assert!(
            report.contains("unknown field `repos`, expected `tools` or `home`"),
            "{report}"
        );
    }

    #[test]
    fn never_suggest_defaults_to_empty() {
        let (_dir, path) = write_config("scan_folders = []\n");

        assert!(
            read(&path, Path::new(HOME))
                .unwrap()
                .never_suggest
                .is_empty()
        );
    }

    #[test]
    fn a_relative_never_suggest_entry_renders_as_screen_28() {
        let (home, path) = config_in_home(Some(
            "scan_folders = []\nnever_suggest = [\"~/archive\", \"scratch/*\"]\n",
        ));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-28-relative-never-suggest.txt", &error);
    }

    #[test]
    fn a_never_suggest_that_is_not_a_list_of_strings_names_the_key() {
        let (_dir, path) = write_config("scan_folders = []\nnever_suggest = \"~/scratch\"\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("line 2"), "{error}");
        assert!(error.contains("never_suggest"), "{error}");
    }

    /// A home folder holding `text` as its config, and the config's path.
    fn config_in_home(text: Option<&str>) -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let path = path(None, home.path());
        if let Some(text) = text {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
        }
        (home, path)
    }

    #[test]
    fn a_missing_config_renders_as_screen_26() {
        let (home, path) = config_in_home(None);

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-26-no-config.txt", &error);
    }

    #[test]
    fn an_invalid_config_renders_as_screen_27() {
        let (home, path) = config_in_home(Some(
            "scan_folders = [\"~/projects\"]\n\n[targets.worktrees]\nidle_day = 3\n",
        ));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-27-config-invalid.txt", &error);
    }

    #[test]
    fn a_syntax_error_renders_as_screen_27() {
        let (home, path) = config_in_home(Some(
            "scan_folders = [\"~/projects\"\n\n[targets.worktrees]\nidle_days = 3\n",
        ));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-27-config-syntax.txt", &error);
    }

    #[test]
    fn an_unreadable_config_shows_the_reason_under_the_error_then_a_hint() {
        let (home, path) = config_in_home(None);
        fs::create_dir_all(&path).unwrap();

        let error = read(&path, home.path()).unwrap_err();

        assert_eq!(
            plain_report(&error),
            "error: can't read the config at ~/.config/balai/config.toml\n  \
             Is a directory (os error 21)\n\
             hint: check that it is a UTF-8 text file you can read\n"
        );
    }

    #[test]
    fn a_config_without_scan_folders_renders_as_screen_28() {
        let (home, path) = config_in_home(Some("[targets.worktrees]\nidle_days = 3\n"));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-28-no-scan-folders.txt", &error);
    }

    #[test]
    fn a_relative_scan_folder_renders_as_screen_28() {
        let (home, path) = config_in_home(Some("scan_folders = [\"projects\"]\n"));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-28-relative-scan-folder.txt", &error);
    }

    #[test]
    fn a_relative_scan_folder_with_an_escape_sequence_is_escaped_in_the_error() {
        let (home, path) = config_in_home(Some("scan_folders = [\"projects\\u001b[2J\"]\n"));

        let error = read(&path, home.path()).unwrap_err();

        assert_eq!(
            plain_report(&error),
            "error: the folder projects\\u{1b}[2J in ~/.config/balai/config.toml needs a full \
             path\nhint: start it with / or ~/\n"
        );
    }

    #[test]
    fn a_syntax_error_on_a_line_with_an_escape_sequence_shows_it_escaped() {
        let (home, path) = config_in_home(Some("scan_folders = [\"~/projects\x1b[2J\"\n"));

        let shown = plain_report(&read(&path, home.path()).unwrap_err());

        assert!(shown.contains("~/projects\\u{1b}[2J"), "{shown}");
        assert!(!shown.contains('\x1b'), "{shown:?}");
    }

    #[test]
    fn read_defaults_idle_days_to_three() {
        assert_eq!(targets_of("").worktrees.idle_days, 3);
    }

    #[test]
    fn read_defaults_idle_days_in_an_empty_worktrees_table() {
        assert_eq!(targets_of("[targets.worktrees]\n").worktrees.idle_days, 3);
    }

    #[test]
    fn read_takes_idle_days_from_the_worktrees_table() {
        let idle_days = targets_of("[targets.worktrees]\nidle_days = 7\n")
            .worktrees
            .idle_days;

        assert_eq!(idle_days, 7);
    }

    #[test]
    fn read_asks_again_before_deleting_unless_the_worktrees_table_turns_it_off() {
        assert!(targets_of("").worktrees.confirm_delete);
        assert!(targets_of("[targets.worktrees]\n").worktrees.confirm_delete);
        let worktrees = targets_of("[targets.worktrees]\nconfirm_delete = false\n").worktrees;

        assert!(!worktrees.confirm_delete);
    }

    #[test]
    fn read_points_at_a_confirm_delete_that_isnt_a_boolean() {
        let (_dir, path) =
            write_config("scan_folders = []\n\n[targets.worktrees]\nconfirm_delete = \"no\"\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("line 4"), "{error}");
        assert!(error.contains("confirm_delete = \"no\""), "{error}");
    }

    #[test]
    fn unattended_runs_fetch_only_when_the_worktrees_table_turns_it_on() {
        assert!(!targets_of("").worktrees.unattended_fetch);
        let worktrees = targets_of("[targets.worktrees]\nunattended_fetch = true\n").worktrees;

        assert!(worktrees.unattended_fetch);
    }

    #[test]
    fn read_rejects_a_top_level_worktrees_table() {
        let (_dir, path) = write_config("scan_folders = []\n\n[worktrees]\nidle_days = 7\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("line 3"), "{error}");
        assert!(error.contains("unknown field `worktrees`"), "{error}");
    }

    #[test]
    fn an_unknown_key_in_the_worktrees_table_is_an_error_that_names_it() {
        let (_dir, path) =
            write_config("scan_folders = []\n\n[targets.worktrees]\nenabled = false\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("line 4"), "{error}");
        assert!(
            error.contains("unknown field `enabled`, expected one of `idle_days`, `confirm_delete`, `unattended`, `unattended_fetch`"),
            "{error}"
        );
    }

    fn targets_of(text: &str) -> Targets {
        let (_dir, path) = write_config(&format!("scan_folders = []\n\n{text}"));
        read(&path, Path::new(HOME)).unwrap().targets
    }

    fn invalid_target(text: &str) -> String {
        let (home, path) = config_in_home(Some(&format!("scan_folders = []\n\n{text}")));
        plain_report(&read(&path, home.path()).unwrap_err())
    }

    fn path_target(name: &str, patterns: &[&str], days: u32) -> PathTarget {
        PathTarget {
            name: name.to_owned(),
            unattended: false,
            patterns: patterns.iter().map(PathBuf::from).collect(),
            older_than: DAY * days,
            files_only: false,
        }
    }

    fn command_target(name: &str, command: &[&str], requires: &str) -> CommandTarget {
        CommandTarget {
            name: name.to_owned(),
            unattended: false,
            command: command.iter().map(|&word| word.to_owned()).collect(),
            requires: requires.to_owned(),
            dry_run: None,
        }
    }

    fn built_in_path_target(name: &str, patterns: &[&str], days: u32) -> PathTarget {
        PathTarget {
            unattended: true,
            ..path_target(name, patterns, days)
        }
    }

    fn with_dry_run(target: CommandTarget, dry_run: &[&str]) -> CommandTarget {
        CommandTarget {
            dry_run: Some(dry_run.iter().map(|&word| word.to_owned()).collect()),
            ..target
        }
    }

    fn brew_autoremove() -> CommandTarget {
        CommandTarget {
            unattended: true,
            ..with_dry_run(
                command_target("brew-autoremove", &["brew", "autoremove"], "brew"),
                &["brew", "autoremove", "--dry-run"],
            )
        }
    }

    fn mise_prune() -> CommandTarget {
        CommandTarget {
            unattended: true,
            ..with_dry_run(
                command_target("mise-prune", &["mise", "prune", "--yes"], "mise"),
                &["mise", "ls", "--prunable"],
            )
        }
    }

    #[test]
    fn the_built_in_targets_are_on_by_default() {
        assert_eq!(
            targets_of(""),
            Targets {
                worktrees: Worktrees {
                    idle_days: 3,
                    confirm_delete: true,
                    unattended: true,
                    unattended_fetch: false,
                },
                worktrunk_trash: Switch {
                    enabled: true,
                    unattended: true,
                },
                git_tmp: Switch {
                    enabled: true,
                    unattended: true,
                },
                containers: Switch {
                    enabled: true,
                    unattended: false,
                },
                paths: vec![
                    built_in_path_target("codex-tmp", &["/Users/someone/.codex/.tmp/git-*"], 14),
                    PathTarget {
                        files_only: true,
                        ..built_in_path_target(
                            "t3-logs",
                            &[
                                "/Users/someone/.t3/userdata/logs/*",
                                "/Users/someone/.t3/userdata/logs/*/*",
                            ],
                            14,
                        )
                    },
                    path_target("tmp", &["/private/tmp/*", "/private/tmp/claude-*/*/*"], 1),
                ],
                commands: vec![brew_autoremove(), mise_prune()],
            }
        );
    }

    fn enabled_names(targets: &Targets) -> Vec<&str> {
        targets.enabled().iter().map(|target| target.name).collect()
    }

    #[test]
    fn the_enabled_targets_come_in_the_order_a_run_plans_them() {
        let targets = targets_of("");

        assert_eq!(
            enabled_names(&targets),
            [
                "worktrees",
                "worktrunk-trash",
                "git-tmp",
                "codex-tmp",
                "t3-logs",
                "tmp",
                "brew-autoremove",
                "mise-prune",
                "containers",
            ]
        );
        let enabled = targets.enabled();
        assert_eq!(
            enabled[5],
            Enabled {
                name: "tmp",
                unattended: false,
                which: Which::Paths(&targets.paths[2]),
            }
        );
        assert_eq!(enabled[6].which, Which::Command(&targets.commands[0]));
        assert_eq!(
            enabled[8],
            Enabled {
                name: "containers",
                unattended: false,
                which: Which::Containers,
            }
        );
    }

    #[test]
    fn a_target_turned_off_is_not_enabled() {
        let targets = targets_of(
            "[targets.worktrunk-trash]\nenabled = false\n\n[targets.git-tmp]\nenabled = false\n\n\
             [targets.containers]\nenabled = false\n\n[targets.tmp]\nenabled = false\n",
        );

        assert_eq!(
            enabled_names(&targets),
            [
                "worktrees",
                "codex-tmp",
                "t3-logs",
                "brew-autoremove",
                "mise-prune"
            ]
        );
    }

    #[test]
    fn enabled_false_turns_the_worktrunk_trash_target_off() {
        let targets = targets_of("[targets.worktrunk-trash]\nenabled = false\n");

        assert!(!targets.worktrunk_trash.enabled);
    }

    #[test]
    fn enabled_false_turns_the_git_tmp_target_off() {
        assert!(
            !targets_of("[targets.git-tmp]\nenabled = false\n")
                .git_tmp
                .enabled
        );
    }

    #[test]
    fn enabled_false_turns_the_container_target_off() {
        assert!(
            !targets_of("[targets.containers]\nenabled = false\n")
                .containers
                .enabled
        );
    }

    #[test]
    fn every_target_table_takes_unattended() {
        let targets = targets_of(
            "[targets.worktrees]\nunattended = false\n\n\
             [targets.worktrunk-trash]\nunattended = false\n\n\
             [targets.containers]\nunattended = true\n\n\
             [targets.codex-tmp]\nunattended = false\n\n\
             [targets.mise-prune]\nunattended = false\n\n\
             [targets.old-cache]\npaths = [\"~/.cache/tool/*\"]\nolder_than = \"7d\"\n\
             unattended = true\n",
        );

        assert!(!targets.worktrees.unattended);
        assert!(!targets.worktrunk_trash.unattended);
        assert!(targets.containers.unattended);
        let paths: Vec<(&str, bool)> = targets
            .paths
            .iter()
            .map(|target| (&*target.name, target.unattended))
            .collect();
        assert_eq!(
            paths,
            [
                ("codex-tmp", false),
                ("old-cache", true),
                ("t3-logs", true),
                ("tmp", false)
            ]
        );
        let commands: Vec<(&str, bool)> = targets
            .commands
            .iter()
            .map(|target| (&*target.name, target.unattended))
            .collect();
        assert_eq!(commands, [("brew-autoremove", true), ("mise-prune", false)]);
    }

    #[test]
    fn the_container_target_takes_no_command_keys() {
        let shown = invalid_target("[targets.containers]\ncommand = [\"docker\"]\n");

        assert!(
            shown.contains("[targets.containers] has command, which it doesn't take"),
            "{shown}"
        );
    }

    #[test]
    fn a_table_overrides_the_keys_it_sets_on_a_built_in_target() {
        let targets = targets_of("[targets.codex-tmp]\nolder_than = \"30d\"\n");

        assert_eq!(
            targets.paths[0],
            built_in_path_target("codex-tmp", &["/Users/someone/.codex/.tmp/git-*"], 30)
        );
    }

    #[test]
    fn enabled_false_turns_a_built_in_path_target_off() {
        let targets = targets_of("[targets.t3-logs]\nenabled = false\n");

        let names: Vec<&str> = targets.paths.iter().map(|target| &*target.name).collect();
        assert_eq!(names, ["codex-tmp", "tmp"]);
    }

    #[test]
    fn a_new_table_adds_a_path_target_in_name_order() {
        let targets = targets_of(
            "[targets.old-cache]\npaths = [\"~/.cache/tool/*\", \"/srv/tmp/*.log\"]\n\
             older_than = \"7d\"\n",
        );

        let names: Vec<&str> = targets.paths.iter().map(|target| &*target.name).collect();
        assert_eq!(names, ["codex-tmp", "old-cache", "t3-logs", "tmp"]);
        assert_eq!(
            targets.paths[1],
            path_target(
                "old-cache",
                &["/Users/someone/.cache/tool/*", "/srv/tmp/*.log"],
                7
            )
        );
    }

    #[test]
    fn type_file_limits_a_path_target_to_files() {
        let targets = targets_of(
            "[targets.old-cache]\npaths = [\"~/.cache/tool/*\"]\nolder_than = \"7d\"\n\
             type = \"file\"\n",
        );

        assert!(targets.paths[1].files_only, "{:?}", targets.paths[1]);
    }

    #[test]
    fn a_type_other_than_file_is_an_error_that_names_the_target_and_the_key() {
        assert_eq!(
            invalid_target("[targets.t3-logs]\ntype = \"dir\"\n"),
            "error: invalid config at ~/.config/balai/config.toml\n  \
             [targets.t3-logs] has an invalid type: \"dir\"\n\
             hint: set type = \"file\" to match files only, or leave type out to match any \
             path\n"
        );
    }

    #[test]
    fn a_type_that_is_not_a_string_is_an_error_that_names_the_target_and_the_key() {
        let shown = invalid_target("[targets.t3-logs]\ntype = 1\n");

        assert!(
            shown.contains("[targets.t3-logs] has an invalid type: "),
            "{shown}"
        );
    }

    #[test]
    fn a_path_target_without_paths_is_an_error_that_names_it_and_the_key() {
        assert_eq!(
            invalid_target("[targets.old-cache]\nolder_than = \"7d\"\n"),
            "error: invalid config at ~/.config/balai/config.toml\n  \
             [targets.old-cache] has no paths\n\
             hint: list what it removes, such as paths = [\"~/.cache/tool/*\"]\n"
        );
    }

    #[test]
    fn a_table_for_no_built_in_target_needs_paths() {
        let shown = invalid_target("[targets.trash]\nenabled = false\n");

        assert!(shown.contains("[targets.trash] has no paths"), "{shown}");
    }

    #[test]
    fn a_path_target_without_older_than_is_an_error_that_names_it_and_the_key() {
        assert_eq!(
            invalid_target("[targets.old-cache]\npaths = [\"~/.cache/tool/*\"]\n"),
            "error: invalid config at ~/.config/balai/config.toml\n  \
             [targets.old-cache] has no older_than\n\
             hint: give an age in days, such as older_than = \"14d\"\n"
        );
    }

    #[test]
    fn an_older_than_that_is_not_a_number_of_days_is_an_error_that_names_it() {
        for age in ["2w", "14", "d", "-1d", "14 d", ""] {
            let shown = invalid_target(&format!("[targets.codex-tmp]\nolder_than = \"{age}\"\n"));

            assert!(
                shown.contains(&format!(
                    "[targets.codex-tmp] has an invalid older_than: \"{age}\""
                )),
                "{shown}"
            );
        }
    }

    #[test]
    fn a_relative_path_is_an_error_that_names_the_target_and_the_key() {
        let shown =
            invalid_target("[targets.old-cache]\npaths = [\"cache/*\"]\nolder_than = \"7d\"\n");

        assert_eq!(
            shown,
            "error: invalid config at ~/.config/balai/config.toml\n  \
             [targets.old-cache] has a paths entry that is not absolute: cache/*\n\
             hint: start it with / or ~/\n"
        );
    }

    #[test]
    fn paths_that_are_not_a_list_of_strings_is_an_error_that_names_the_target_and_the_key() {
        for paths in ["\"~/.cache/tool/*\"", "[1]"] {
            let shown = invalid_target(&format!(
                "[targets.example]\npaths = {paths}\nolder_than = \"7d\"\n"
            ));

            assert!(
                shown.contains("[targets.example] has an invalid paths: "),
                "{shown}"
            );
        }
    }

    #[test]
    fn an_older_than_that_is_not_a_string_is_an_error_that_names_the_target_and_the_key() {
        let shown = invalid_target("[targets.example]\npaths = [\"~/x\"]\nolder_than = 14\n");

        assert!(
            shown.contains("[targets.example] has an invalid older_than: "),
            "{shown}"
        );
    }

    #[test]
    fn a_table_that_mixes_path_and_command_keys_is_an_error_that_names_them() {
        let shown = invalid_target(
            "[targets.mise]\npaths = [\"~/x\"]\nolder_than = \"7d\"\n\
             command = [\"mise\", \"prune\"]\n",
        );

        assert!(
            shown.contains(
                "[targets.mise] mixes path keys (paths, older_than) with command keys (command)"
            ),
            "{shown}"
        );
    }

    #[test]
    fn a_command_key_on_a_built_in_path_target_mixes_keys() {
        let shown = invalid_target("[targets.codex-tmp]\nrequires = \"codex\"\n");

        assert!(
            shown.contains(
                "[targets.codex-tmp] mixes path keys (paths, older_than) with command keys \
                 (requires)"
            ),
            "{shown}"
        );
    }

    #[test]
    fn a_new_table_adds_a_command_target_in_name_order() {
        let targets = targets_of(
            "[targets.docker-builder]\ncommand = [\"docker\", \"builder\", \"prune\", \"--force\"]\n\
             requires = \"docker\"\n",
        );

        assert_eq!(
            targets.commands,
            [
                brew_autoremove(),
                command_target(
                    "docker-builder",
                    &["docker", "builder", "prune", "--force"],
                    "docker"
                ),
                mise_prune(),
            ]
        );
    }

    #[test]
    fn a_table_overrides_the_keys_it_sets_on_a_built_in_command_target() {
        let targets = targets_of("[targets.mise-prune]\ncommand = [\"mise\", \"prune\", \"-y\"]\n");

        assert_eq!(
            targets.commands[1],
            CommandTarget {
                command: vec!["mise".to_owned(), "prune".to_owned(), "-y".to_owned()],
                ..mise_prune()
            }
        );
    }

    #[test]
    fn enabled_false_turns_a_built_in_command_target_off() {
        let targets = targets_of("[targets.brew-autoremove]\nenabled = false\n");

        assert_eq!(targets.commands, [mise_prune()]);
    }

    #[test]
    fn a_command_target_without_command_is_an_error_that_names_it_and_the_key() {
        assert_eq!(
            invalid_target("[targets.cleanup]\nrequires = \"tool\"\n"),
            "error: invalid config at ~/.config/balai/config.toml\n  \
             [targets.cleanup] has no command\n\
             hint: give the program and its arguments, such as command = [\"tool\", \"clean\"]\n"
        );
    }

    #[test]
    fn a_command_target_without_requires_is_an_error_that_names_it_and_the_key() {
        assert_eq!(
            invalid_target("[targets.cleanup]\ncommand = [\"tool\", \"clean\"]\n"),
            "error: invalid config at ~/.config/balai/config.toml\n  \
             [targets.cleanup] has no requires\n\
             hint: name the program that must be on PATH, such as requires = \"tool\"\n"
        );
    }

    #[test]
    fn a_command_or_dry_run_that_is_not_a_program_and_its_arguments_is_an_error_that_names_it() {
        for key in ["command", "dry_run"] {
            for value in ["[]", "[\"\"]", "\"tool clean\"", "[1]"] {
                let mut table = "[targets.cleanup]\nrequires = \"tool\"\n".to_owned();
                if key == "dry_run" {
                    table.push_str("command = [\"tool\"]\n");
                }
                table.push_str(&format!("{key} = {value}\n"));

                let shown = invalid_target(&table);

                assert!(
                    shown.contains(&format!("[targets.cleanup] has an invalid {key}: ")),
                    "{shown}"
                );
            }
        }
    }

    #[test]
    fn a_requires_that_is_not_a_program_name_is_an_error_that_names_it() {
        for value in ["\"\"", "[\"tool\"]"] {
            let shown = invalid_target(&format!(
                "[targets.cleanup]\ncommand = [\"tool\"]\nrequires = {value}\n"
            ));

            assert!(
                shown.contains("[targets.cleanup] has an invalid requires: "),
                "{shown}"
            );
        }
    }

    #[test]
    fn a_path_key_on_a_built_in_command_target_mixes_keys() {
        let shown = invalid_target("[targets.mise-prune]\nolder_than = \"7d\"\n");

        assert!(
            shown.contains(
                "[targets.mise-prune] mixes path keys (older_than) with command keys (command, \
                 requires, dry_run)"
            ),
            "{shown}"
        );
    }

    #[test]
    fn the_git_tmp_target_takes_no_path_keys() {
        let shown = invalid_target("[targets.git-tmp]\nolder_than = \"7d\"\n");

        assert!(
            shown.contains("[targets.git-tmp] has older_than, which it doesn't take"),
            "{shown}"
        );
    }

    #[test]
    fn the_worktrunk_trash_target_takes_no_path_keys() {
        for key in ["older_than = \"7d\"", "type = \"file\""] {
            let shown = invalid_target(&format!("[targets.worktrunk-trash]\n{key}\n"));
            let name = key.split(' ').next().unwrap();

            assert!(
                shown.contains(&format!(
                    "[targets.worktrunk-trash] has {name}, which it doesn't take"
                )),
                "{shown}"
            );
        }
    }

    #[test]
    fn an_unknown_key_in_a_target_table_is_an_error_that_names_it() {
        let (_dir, path) =
            write_config("scan_folders = []\n\n[targets.worktrunk-trash]\nenable = false\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("line 4"), "{error}");
        assert!(error.contains("unknown field `enable`"), "{error}");
    }

    #[test]
    fn read_points_at_a_syntax_error() {
        let (_dir, path) = write_config("scan_folders = [\"~/projects\"\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains("line 1"), "{error}");
    }

    #[test]
    fn read_points_at_a_wrong_type() {
        let (_dir, path) =
            write_config("scan_folders = []\n\n[targets.worktrees]\nidle_days = \"three\"\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("line 4"), "{error}");
        assert!(error.contains("idle_days"), "{error}");
    }

    #[test]
    fn read_rejects_an_unknown_key() {
        let (_dir, path) = write_config("scan_folders = []\nidle_days = 3\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("idle_days"), "{error}");
    }

    #[test]
    fn read_requires_scan_folders() {
        let (_dir, path) = write_config("[targets.worktrees]\nidle_days = 3\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(
            error.ends_with("doesn't say where to look (scan_folders)"),
            "{error}"
        );
        assert!(!error.contains("TOML parse error"), "{error}");
    }
}
