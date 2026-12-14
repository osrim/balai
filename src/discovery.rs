use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::{Discovery, ScanFolder};
use crate::progress::{Phase, Progress};
use crate::term::Decision;
use crate::{detached, display, home_scan, style, worktrees};

/// The sources of a folder only the scan of the home folder names.
pub const HOME_SCAN: &str = "found in home folder";

/// A developer tool that keeps repositories or worktrees in a folder of its own.
struct KnownTool {
    name: &'static str,
    finds: Finds,
}

/// How balai finds a known tool's folders.
enum Finds {
    /// Default folders from `~/`, each with the levels down to a repository or worktree.
    Defaults {
        folders: &'static [&'static str],
        depth: u32,
    },
    /// The worktrees folder, previous worktrees folders and "add project" base folder in T3
    /// Code's settings.
    T3Code,
    /// The worktrees folders in Orca's profile state, then its default projects folder.
    Orca,
    /// Every root `ghq` clones into.
    Ghq,
    /// RepoBar's local projects folder, from its CLI or its user defaults.
    RepoBar,
    /// `gwq`'s worktrees folder, from its CLI or its config.
    Gwq,
    /// The worktrees folder in the config in Codex's home.
    Codex,
    /// The worktrees folder in Herdr's config.
    Herdr,
    /// `git.defaultCloneDirectory` in the VS Code settings file at this path from `~/`.
    CloneDirectory(&'static str),
}

/// The tools balai suggests the folders of, in asking order.
const KNOWN_TOOLS: [KnownTool; 14] = [
    KnownTool {
        name: "T3 Code",
        finds: Finds::T3Code,
    },
    KnownTool {
        name: "Orca",
        finds: Finds::Orca,
    },
    KnownTool {
        name: "ghq",
        finds: Finds::Ghq,
    },
    KnownTool {
        name: "gwq",
        finds: Finds::Gwq,
    },
    KnownTool {
        name: "VS Code",
        finds: Finds::CloneDirectory("Library/Application Support/Code/User/settings.json"),
    },
    KnownTool {
        name: "Kiro",
        finds: Finds::CloneDirectory("Library/Application Support/Kiro/User/settings.json"),
    },
    KnownTool {
        name: "Conductor",
        finds: Finds::Defaults {
            folders: &["conductor/workspaces"],
            depth: 2,
        },
    },
    KnownTool {
        name: "Codex",
        finds: Finds::Codex,
    },
    KnownTool {
        name: "Claude Squad",
        finds: Finds::Defaults {
            folders: &[".claude-squad/worktrees"],
            depth: 1,
        },
    },
    KnownTool {
        name: "Windsurf",
        finds: Finds::Defaults {
            folders: &[".windsurf/worktrees"],
            depth: 2,
        },
    },
    KnownTool {
        name: "Herdr",
        finds: Finds::Herdr,
    },
    KnownTool {
        name: "RepoBar",
        finds: Finds::RepoBar,
    },
    KnownTool {
        name: "GitHub Desktop",
        finds: Finds::Defaults {
            folders: &["Documents/GitHub"],
            depth: 1,
        },
    },
    KnownTool {
        name: "JetBrains IDEs",
        finds: Finds::Defaults {
            folders: &[
                "IdeaProjects",
                "PycharmProjects",
                "WebstormProjects",
                "GolandProjects",
                "PhpstormProjects",
                "RubymineProjects",
                "CLionProjects",
                "RiderProjects",
                "RustroverProjects",
                "RustProjects",
                "DataspellProjects",
                "DataGripProjects",
                "AndroidStudioProjects",
            ],
            depth: 1,
        },
    },
];

const WORKTREES_DEPTH: u32 = 2;

const REPOBAR_DEFAULTS: &str = "Library/Preferences/com.steipete.repobar.plist";
const REPOBAR_SETTINGS_KEY: &str = "com.steipete.repobar.settings";
/// RepoBar's default `localProjects.maxDepth`.
const REPOBAR_DEPTH: u32 = 4;

const ORCA_PROFILE_STATE: &str =
    "Library/Application Support/orca/profiles/local-default/profile-state.db";

/// How long balai waits for a known tool's CLI before it reads the tool's config.
const CLI_TIME: Duration = Duration::from_secs(2);
/// How long balai waits for `git` or `sqlite3` to read a known tool's config.
const CONFIG_READ_TIME: Duration = Duration::from_secs(10);

/// The `PATH` the tools' CLIs run with, and the environment variables that move a known tool's
/// folders, passed as a value so tests never change the process environment.
#[derive(Default)]
pub struct Environment {
    pub path: Option<OsString>,
    pub t3code_home: Option<PathBuf>,
    pub ghq_root: Option<OsString>,
    pub codex_home: Option<PathBuf>,
    pub herdr_config_path: Option<PathBuf>,
}

impl Environment {
    pub fn from_process() -> Self {
        Self {
            path: env::var_os("PATH"),
            t3code_home: absolute_path("T3CODE_HOME"),
            ghq_root: env::var_os("GHQ_ROOT").filter(|roots| !roots.is_empty()),
            codex_home: absolute_path("CODEX_HOME"),
            herdr_config_path: absolute_path("HERDR_CONFIG_PATH"),
        }
    }
}

fn absolute_path(variable: &str) -> Option<PathBuf> {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// A known tool's config balai couldn't read, so it used the tool's default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedRead {
    pub tool: &'static str,
    /// The file and what's wrong with it.
    pub problem: String,
    pub default_used: Option<String>,
}

impl FailedRead {
    /// The lines in the form of a skipped check.
    pub fn lines(&self) -> Vec<String> {
        [
            Some(format!("tool config unreadable: {}", self.tool)),
            Some(format!("  {}", self.problem)),
            self.default_used
                .as_ref()
                .map(|default| format!("  default used: {default}")),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// How long the scan of the home folder looks for repositories.
pub const HOME_SCAN_TIME: Duration = Duration::from_secs(10);

/// The folders the known tools and the scan of the home folder name, before filtering.
pub struct Sources {
    /// One per folder, tool folders first.
    folders: Vec<Source>,
    /// The scan of the home folder reached its deadline.
    pub home_scan_stopped_early: bool,
    pub failed_reads: Vec<FailedRead>,
    /// The home scan's deadline, which the expansion of `never_suggest` patterns shares.
    deadline: Instant,
}

/// A folder some sources name.
struct Source {
    written: String,
    path: PathBuf,
    depth: NonZeroU32,
    tools: Vec<&'static str>,
    /// The git common folders of the repositories under the folder, read once: at a tool's depth,
    /// or as the scan of the home folder found them before its deadline.
    repositories: Vec<PathBuf>,
}

/// A folder to add as a scan folder, or a scan folder to look deeper in.
#[derive(Debug, PartialEq)]
pub struct Suggested {
    /// As the config writes it, from `~/` inside the home folder.
    pub written: String,
    /// With symlinks resolved.
    pub path: PathBuf,
    pub change: Change,
    /// The known tools that name the folder, in list order; none for the scan of the home folder.
    pub tools: Vec<&'static str>,
    /// The git common folders of the repositories under the folder that the scan folders don't find.
    pub missed: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Change {
    Add(NonZeroU32),
    Raise { from: NonZeroU32, to: NonZeroU32 },
}

impl Suggested {
    /// The known tools that name the folder, or `found in home folder`.
    pub fn sources(&self) -> String {
        if self.tools.is_empty() {
            HOME_SCAN.to_owned()
        } else {
            self.tools.join(", ")
        }
    }

    /// The missed repositories by their main checkout's folder name: `infra and payments`.
    pub fn missed_names(&self) -> String {
        let names: Vec<String> = self
            .missed
            .iter()
            .map(|common_dir| display::folder_name(&worktrees::main_worktree(common_dir)))
            .collect();
        display::two_and_more(&names)
    }
}

impl Change {
    /// `new`, or `1 → 2 levels deep`.
    pub fn label(self, decision: Decision) -> String {
        match self {
            Self::Add(_) => "new".to_owned(),
            Self::Raise { from, to } => {
                format!("{from} {} {to} levels deep", decision.glyph(style::ARROW))
            }
        }
    }

    /// The depth the scan folder gets.
    pub fn depth(self) -> NonZeroU32 {
        match self {
            Self::Add(depth) | Self::Raise { to: depth, .. } => depth,
        }
    }
}

/// The live line's phase while [`read`] reads the known tools' configs.
pub fn reading_tools() -> Phase {
    Phase::ToolConfigs {
        tools: KNOWN_TOOLS
            .iter()
            .map(|tool| tool.name.to_owned())
            .collect(),
    }
}

/// Reads the known tools' folders, then scans the home folder for [`HOME_SCAN_TIME`], each when
/// `discovery` turns it on, telling `progress` the tool or folder it's at.
pub fn read(
    home: &Path,
    environment: &Environment,
    discovery: Discovery,
    progress: &dyn Progress,
) -> Sources {
    let mut reader = Reader {
        home,
        environment,
        resolved_home: fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf()),
        sources: Sources {
            folders: Vec::new(),
            home_scan_stopped_early: false,
            failed_reads: Vec::new(),
            deadline: Instant::now(),
        },
    };
    if discovery.tools {
        progress.phase(reading_tools());
        for (at, tool) in KNOWN_TOOLS.iter().enumerate() {
            progress.started(at);
            match tool.finds {
                Finds::Defaults { folders, depth } => {
                    for folder in folders {
                        reader.add(tool.name, &home.join(folder), depth);
                    }
                }
                Finds::T3Code => reader.read_t3_code(tool.name),
                Finds::Orca => {
                    reader.read_orca(tool.name);
                    reader.add(tool.name, &home.join("orca/projects"), 1);
                }
                Finds::Ghq => reader.read_ghq(tool.name),
                Finds::RepoBar => reader.read_repobar(tool.name),
                Finds::Gwq => reader.read_gwq(tool.name),
                Finds::Codex => {
                    let codex_home = environment
                        .codex_home
                        .clone()
                        .unwrap_or_else(|| home.join(".codex"));
                    let config = codex_home.join("config.toml");
                    let default = codex_home.join("worktrees");
                    let key = ["desktop", "git-worktree-root"];
                    reader.read_toml(tool.name, &config, key, Some(default), WORKTREES_DEPTH);
                }
                Finds::Herdr => {
                    let config = environment
                        .herdr_config_path
                        .clone()
                        .unwrap_or_else(|| home.join(".config/herdr/config.toml"));
                    let default = home.join(".herdr/worktrees");
                    let key = ["worktrees", "directory"];
                    reader.read_toml(tool.name, &config, key, Some(default), WORKTREES_DEPTH);
                }
                Finds::CloneDirectory(settings) => {
                    reader.read_clone_directory(tool.name, &home.join(settings));
                }
            }
            progress.finished(at);
        }
    }
    let mut sources = reader.sources;
    sources.deadline = Instant::now() + HOME_SCAN_TIME;
    if discovery.home {
        let scan = home_scan::scan(home, sources.deadline, &mut |folder| {
            progress.phase(Phase::HomeScan {
                folder: display::folder(folder, home),
            });
        });
        for found in scan.found {
            let path = fs::canonicalize(&found.folder).unwrap_or(found.folder);
            let written = display::tilde(&path, &reader.resolved_home);
            let repositories = found
                .repositories
                .iter()
                .filter_map(|repository| common_dir(repository))
                .collect();
            sources.add(written, path, NonZeroU32::MIN, None, repositories);
        }
        sources.home_scan_stopped_early = scan.stopped_early;
    }
    for source in sources
        .folders
        .iter_mut()
        .filter(|source| !source.tools.is_empty())
    {
        source.repositories = repositories(&[ScanFolder {
            path: source.path.clone(),
            depth: source.depth,
        }]);
    }
    sources
}

/// Collects the known tools' folders and failed reads.
struct Reader<'a> {
    home: &'a Path,
    environment: &'a Environment,
    resolved_home: PathBuf,
    sources: Sources,
}

impl Reader<'_> {
    /// Names `folder` from `tool` when it exists and isn't the home folder.
    fn add(&mut self, tool: &'static str, folder: &Path, depth: u32) {
        let depth = NonZeroU32::new(depth).expect("a known tool's depth is 1 or more");
        match fs::canonicalize(folder) {
            Ok(path) if path != self.resolved_home && path.is_dir() => {
                let written = display::tilde(folder, self.home);
                self.sources
                    .add(written, path, depth, Some(tool), Vec::new());
            }
            _ => {}
        }
    }

    fn fail(&mut self, tool: &'static str, file: &Path, problem: &str, default: Option<String>) {
        self.sources.failed_reads.push(FailedRead {
            tool,
            problem: format!("{}: {problem}", display::folder(file, self.home)),
            default_used: default,
        });
    }

    fn shown(&self, folder: &Path) -> String {
        display::folder(folder, self.home)
    }

    fn read_t3_code(&mut self, tool: &'static str) {
        let t3_home = self
            .environment
            .t3code_home
            .clone()
            .unwrap_or_else(|| self.home.join(".t3"));
        let settings = t3_home.join("userdata/settings.json");
        let default = t3_home.join("worktrees");
        let json = match Json::open(&settings) {
            Ok(json) => json,
            Err(problem) => {
                let default = Some(default);
                return self.fail_with_default(tool, &settings, &problem, default, WORKTREES_DEPTH);
            }
        };
        let json = json.as_ref();
        if let Some(folder) = self.read_folder(
            tool,
            &settings,
            json,
            "worktreesDirectory",
            Some(default),
            Placement::AbsoluteOrPerRepository,
        ) {
            self.add(tool, &folder, WORKTREES_DEPTH);
        }
        let key = "previousWorktreesDirectories";
        self.read_previous(tool, &settings, json, key, None, WORKTREES_DEPTH);
        let Some(base) = self.read_folder(
            tool,
            &settings,
            json,
            "addProjectBaseDirectory",
            None,
            Placement::Absolute,
        ) else {
            return;
        };
        let depth = match json.map_or(Ok(None), |json| json.bool("ghqCloneLayout")) {
            Ok(Some(true)) => 3,
            Ok(_) => 1,
            Err(WrongType) => {
                let default = format!("depth 1 for {}", self.shown(&base));
                self.fail(
                    tool,
                    &settings,
                    "ghqCloneLayout isn't true or false",
                    Some(default),
                );
                1
            }
        };
        self.add(tool, &base, depth);
    }

    /// Names the previous worktrees folders in the list at `key`, or at `field` in each of its
    /// objects, that still exist.
    fn read_previous(
        &mut self,
        tool: &'static str,
        file: &Path,
        json: Option<&Json>,
        key: &str,
        field: Option<&str>,
        depth: u32,
    ) {
        let placement = Placement::AbsoluteOrPerRepository;
        match json.map_or(Ok(None), |json| json.strings(key, field)) {
            Ok(values) => {
                let values = values.unwrap_or_default();
                self.add_each(tool, file, key, &values, depth, None, placement);
            }
            Err(WrongType) => {
                self.fail(tool, file, &format!("{key} isn't a list of paths"), None);
            }
        }
    }

    fn read_orca(&mut self, tool: &'static str) {
        let profile_state = self.home.join(ORCA_PROFILE_STATE);
        let default = self.home.join("orca/workspaces");
        let json = match self.orca_settings(&profile_state) {
            Ok(json) => json,
            Err(problem) => {
                return self.fail_with_default(tool, &profile_state, problem, Some(default), 1);
            }
        };
        let json = json.as_ref();
        let folder = self.read_folder(
            tool,
            &profile_state,
            json,
            "workspaceDir",
            Some(default),
            Placement::AbsoluteOrPerRepository,
        );
        let depth = match json.map_or(Ok(None), |json| json.bool("nestWorkspaces")) {
            Ok(Some(true)) => 2,
            Ok(_) => 1,
            Err(WrongType) => {
                let default = match &folder {
                    Some(folder) => format!("depth 1 for {}", self.shown(folder)),
                    None => "depth 1".to_owned(),
                };
                let problem = "nestWorkspaces isn't true or false";
                self.fail(tool, &profile_state, problem, Some(default));
                1
            }
        };
        if let Some(folder) = folder {
            self.add(tool, &folder, depth);
        }
        let history = "workspaceDirHistory";
        self.read_previous(tool, &profile_state, json, history, Some("path"), depth);
    }

    /// Orca's settings document, none when Orca keeps no profile state, or what's wrong.
    fn orca_settings(&self, profile_state: &Path) -> Result<Option<Json<'static>>, &'static str> {
        match fs::metadata(profile_state) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("can't be read"),
            Ok(_) => {}
        }
        // shortcut: a path that isn't UTF-8 is passed to SQLite lossily.
        let uri = format!(
            "file:{}?immutable=1",
            profile_state
                .to_string_lossy()
                .replace('%', "%25")
                .replace('?', "%3f")
                .replace('#', "%23")
        );
        let query = "SELECT payload FROM profile_state_documents WHERE domain = 'settings'";
        let settings = self
            .run("sqlite3", &["-readonly", &uri, query], CONFIG_READ_TIME)
            .filter(|output| output.status.success())
            .ok_or("isn't valid SQLite")?;
        if settings.stdout.is_empty() {
            return Ok(None);
        }
        Json::parse(String::from_utf8_lossy(&settings.stdout).into_owned())
            .map(Some)
            .ok_or("settings isn't valid JSON")
    }

    fn read_repobar(&mut self, tool: &'static str) {
        let root = ["localProjects", "rootPath"];
        let max_depth = ["localProjects", "maxDepth"];
        let from_cli = self
            .cli("repobar", &["settings", "show", "--json"])
            .and_then(Json::parse)
            .and_then(|json| {
                let folder = json
                    .string(&root)
                    .ok()?
                    .map_or(Ok(None), |value| {
                        folder_value(&value, self.home, Placement::Absolute)
                    })
                    .ok()?;
                Some((folder, repobar_depth(&json, &max_depth).ok()?))
            });
        if let Some((folder, depth)) = from_cli {
            if let Some(folder) = folder {
                self.add(tool, &folder, depth);
            }
            return;
        }
        let defaults = self.home.join(REPOBAR_DEFAULTS);
        let json = match repobar_settings(&defaults) {
            Ok(json) => json,
            Err(problem) => return self.fail(tool, &defaults, problem, None),
        };
        let json = json.as_ref();
        let value = json.map_or(Ok(None), |json| {
            json.string(&["settings", root[0], root[1]])
        });
        let key = "settings.localProjects.rootPath";
        let folder = self.folder_from(tool, &defaults, key, value, None, Placement::Absolute);
        let max_depth = ["settings", max_depth[0], max_depth[1]];
        let depth = match json.map_or(Ok(REPOBAR_DEPTH), |json| repobar_depth(json, &max_depth)) {
            Ok(depth) => depth,
            Err(WrongType) => {
                let default = match &folder {
                    Some(folder) => format!("depth {REPOBAR_DEPTH} for {}", self.shown(folder)),
                    None => format!("depth {REPOBAR_DEPTH}"),
                };
                let problem = "settings.localProjects.maxDepth isn't a whole number from 1 to 6";
                self.fail(tool, &defaults, problem, Some(default));
                REPOBAR_DEPTH
            }
        };
        if let Some(folder) = folder {
            self.add(tool, &folder, depth);
        }
    }

    fn read_ghq(&mut self, tool: &'static str) {
        const DEPTH: u32 = 3;
        if let Some(roots) = self.cli("ghq", &["root", "--all"]) {
            for root in roots.lines().filter(|root| root.starts_with('/')) {
                self.add(tool, Path::new(root), DEPTH);
            }
            return;
        }
        if let Some(roots) = &self.environment.ghq_root {
            for root in env::split_paths(roots).filter(|root| root.is_absolute()) {
                self.add(tool, &root, DEPTH);
            }
            return;
        }
        let git_config = self.home.join(".gitconfig");
        let default = self.home.join("ghq");
        let args = ["config", "--path", "--get-all", "ghq.root"];
        let roots = match self.run("git", &args, CONFIG_READ_TIME) {
            Some(output) if output.status.success() => {
                String::from_utf8_lossy(&output.stdout).into_owned()
            }
            Some(output) if output.status.code() == Some(1) => String::new(),
            _ => {
                let shown = self.shown(&default);
                self.fail(tool, &git_config, "isn't valid git config", Some(shown));
                String::new()
            }
        };
        let roots: Vec<String> = roots.lines().map(str::to_owned).collect();
        let usable = roots
            .iter()
            .any(|root| folder_value(root, self.home, Placement::Absolute).is_ok());
        let default_used = (!usable).then(|| self.shown(&default));
        if !usable {
            self.add(tool, &default, DEPTH);
        }
        self.add_each(
            tool,
            &git_config,
            "ghq.root",
            &roots,
            DEPTH,
            default_used,
            Placement::Absolute,
        );
    }

    /// What the tool's CLI `program` prints with `args`, or none when it's missing, fails, or
    /// runs past [`CLI_TIME`].
    fn cli(&self, program: &str, args: &[&str]) -> Option<String> {
        self.run(program, args, CLI_TIME)
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// `program` run with `args` from the home folder, or none when it's missing or it and the
    /// processes holding its output run past `time`.
    fn run(&self, program: &str, args: &[&str], time: Duration) -> Option<std::process::Output> {
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(self.home)
            .env("HOME", self.home);
        if let Some(path) = &self.environment.path {
            command.env("PATH", path);
        }
        match &self.environment.ghq_root {
            Some(roots) => command.env("GHQ_ROOT", roots),
            None => command.env_remove("GHQ_ROOT"),
        };
        detached::run(&mut command, time, || false).ok()?
    }

    /// Names each folder in `values`, the setting `key` in `file`, with `depth`, and reports
    /// `default_used` beside each value that isn't a folder.
    #[expect(clippy::too_many_arguments)]
    fn add_each(
        &mut self,
        tool: &'static str,
        file: &Path,
        key: &str,
        values: &[String],
        depth: u32,
        default_used: Option<String>,
        placement: Placement,
    ) {
        for value in values {
            match folder_value(value, self.home, placement) {
                Ok(Some(folder)) => self.add(tool, &folder, depth),
                Ok(None) => {}
                Err(NotAbsolute) => {
                    let problem = format!("{key} holds {value}, which doesn't start with / or ~/");
                    self.fail(tool, file, &problem, default_used.clone());
                }
            }
        }
    }

    fn read_gwq(&mut self, tool: &'static str) {
        const DEPTH: u32 = 4;
        let from_cli = self
            .cli("gwq", &["config", "get", "worktree.basedir"])
            .and_then(|value| {
                folder_value(
                    value.trim_end(),
                    self.home,
                    Placement::AbsoluteOrPerRepository,
                )
                .ok()
            });
        match from_cli {
            Some(folder) => {
                if let Some(folder) = folder {
                    self.add(tool, &folder, DEPTH);
                }
            }
            None => {
                let config = self.home.join(".config/gwq/config.toml");
                let default = self.home.join("worktrees");
                self.read_toml(tool, &config, ["worktree", "basedir"], Some(default), DEPTH);
            }
        }
    }

    /// Names the folder the string at `[table] key` in the TOML file `config` names, or
    /// `default`.
    fn read_toml(
        &mut self,
        tool: &'static str,
        config: &Path,
        [table, key]: [&str; 2],
        default: Option<PathBuf>,
        depth: u32,
    ) {
        let value = match fs::read_to_string(config) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => return self.fail_with_default(tool, config, "can't be read", default, depth),
            Ok(text) => match text.parse::<toml::Table>() {
                Err(_) => {
                    return self.fail_with_default(
                        tool,
                        config,
                        "isn't valid TOML",
                        default,
                        depth,
                    );
                }
                Ok(document) => match document.get(table) {
                    None => Ok(None),
                    Some(toml::Value::Table(table)) => match table.get(key) {
                        None => Ok(None),
                        Some(toml::Value::String(value)) => {
                            Ok(Some(value.clone()).filter(|value| !value.is_empty()))
                        }
                        Some(_) => Err(WrongType),
                    },
                    Some(_) => Err(WrongType),
                },
            },
        };
        let key = format!("{table}.{key}");
        if let Some(folder) = self.folder_from(
            tool,
            config,
            &key,
            value,
            default,
            Placement::AbsoluteOrPerRepository,
        ) {
            self.add(tool, &folder, depth);
        }
    }

    /// Records that `file` has `problem`, and names `default` in its place.
    fn fail_with_default(
        &mut self,
        tool: &'static str,
        file: &Path,
        problem: &str,
        default: Option<PathBuf>,
        depth: u32,
    ) {
        let shown = default.as_deref().map(|default| self.shown(default));
        self.fail(tool, file, problem, shown);
        if let Some(default) = default {
            self.add(tool, &default, depth);
        }
    }

    fn read_clone_directory(&mut self, tool: &'static str, settings: &Path) {
        let json = match Json::open(settings) {
            Ok(json) => json,
            Err(problem) => return self.fail(tool, settings, &problem, None),
        };
        if let Some(folder) = self.read_folder(
            tool,
            settings,
            json.as_ref(),
            "git.defaultCloneDirectory",
            None,
            Placement::Absolute,
        ) {
            self.add(tool, &folder, 1);
        }
    }

    /// The folder the setting `key` names, `default` when it's missing or unreadable, or none
    /// for a folder relative to each repository where `placement` allows one.
    fn read_folder(
        &mut self,
        tool: &'static str,
        settings: &Path,
        json: Option<&Json>,
        key: &str,
        default: Option<PathBuf>,
        placement: Placement,
    ) -> Option<PathBuf> {
        let value = json.map_or(Ok(None), |json| json.string(&[key]));
        self.folder_from(tool, settings, key, value, default, placement)
    }

    /// The folder `value`, the setting `key` in `file`, names: `default` when it's missing or
    /// unusable, or none for a folder relative to each repository where `placement` allows one.
    fn folder_from(
        &mut self,
        tool: &'static str,
        settings: &Path,
        key: &str,
        value: Result<Option<String>, WrongType>,
        default: Option<PathBuf>,
        placement: Placement,
    ) -> Option<PathBuf> {
        let problem = match value {
            Ok(None) => return default,
            Ok(Some(value)) => match folder_value(&value, self.home, placement) {
                Ok(folder) => return folder,
                Err(NotAbsolute) => format!("{key} doesn't start with / or ~/"),
            },
            Err(WrongType) => format!("{key} isn't a path"),
        };
        let shown = default.as_deref().map(|default| self.shown(default));
        self.fail(tool, settings, &problem, shown);
        default
    }
}

/// RepoBar's settings in its user defaults, none when it keeps none, or what's wrong.
fn repobar_settings(defaults: &Path) -> Result<Option<Json<'static>>, &'static str> {
    match fs::metadata(defaults) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("can't be read"),
        Ok(_) => {}
    }
    let dictionary = Command::new("plutil")
        .arg("-p")
        .arg(defaults)
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|output| output.status.success() && output.stdout.starts_with(b"{"));
    if !dictionary {
        return Err("isn't a valid property list");
    }
    let mut extract = Command::new("plutil")
        .args(["-extract", &escaped(REPOBAR_SETTINGS_KEY), "raw", "-o", "-"])
        .arg(defaults)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "can't be read")?;
    let encoded = extract.stdout.take().ok_or("can't be read")?;
    let decoded = Command::new("base64")
        .arg("-D")
        .stdin(encoded)
        .stderr(Stdio::null())
        .output();
    if !extract.wait().is_ok_and(|status| status.success()) {
        return Ok(None);
    }
    decoded
        .ok()
        .filter(|decoded| decoded.status.success())
        .and_then(|decoded| Json::parse(String::from_utf8_lossy(&decoded.stdout).into_owned()))
        .map(Some)
        .ok_or("com.steipete.repobar.settings isn't valid JSON")
}

/// RepoBar's scan depth at the key path `max_depth`: its default when missing, or wrong when it
/// isn't a depth RepoBar's settings offer.
fn repobar_depth(json: &Json, max_depth: &[&str]) -> Result<u32, WrongType> {
    json.integer(max_depth)?.map_or(Ok(REPOBAR_DEPTH), |depth| {
        u32::try_from(depth)
            .ok()
            .filter(|depth| (1..=6).contains(depth))
            .ok_or(WrongType)
    })
}

struct NotAbsolute;

/// Where a setting may place its folder.
#[derive(Clone, Copy, PartialEq)]
enum Placement {
    Absolute,
    /// Also relative to each repository, such as `.worktrees`.
    AbsoluteOrPerRepository,
}

/// The folder a setting's value names, or none for a folder relative to each repository.
fn folder_value(
    value: &str,
    home: &Path,
    placement: Placement,
) -> Result<Option<PathBuf>, NotAbsolute> {
    if value == "~" {
        Ok(Some(home.to_path_buf()))
    } else if let Some(inside) = value.strip_prefix("~/") {
        Ok(Some(home.join(inside)))
    } else if value.starts_with('/') {
        Ok(Some(PathBuf::from(value)))
    } else if placement == Placement::AbsoluteOrPerRepository && value.starts_with('.') {
        Ok(None)
    } else {
        Err(NotAbsolute)
    }
}

struct WrongType;

/// A JSON config, read with `plutil`, which accepts comments and trailing commas.
struct Json<'a> {
    input: JsonInput<'a>,
}

enum JsonInput<'a> {
    File(&'a Path),
    Text(String),
}

impl Json<'static> {
    /// `text` when it holds a JSON object.
    fn parse(text: String) -> Option<Self> {
        let json = Self {
            input: JsonInput::Text(text),
        };
        json.is_object().then_some(json)
    }
}

impl<'a> Json<'a> {
    /// The config at `path`, none when the file is missing, or what's wrong with it.
    fn open(path: &'a Path) -> Result<Option<Self>, String> {
        match fs::read(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("can't be read".to_owned()),
            Ok(_) => {}
        }
        let json = Self {
            input: JsonInput::File(path),
        };
        if json.is_object() {
            Ok(Some(json))
        } else {
            Err("isn't valid JSON".to_owned())
        }
    }

    fn is_object(&self) -> bool {
        self.plutil(&["-convert", "json", "-o", "-"])
            .is_some_and(|text| text.starts_with('{'))
    }

    /// The value at the key path `keys`, from the top level, or none when it's missing or an
    /// empty string.
    fn string(&self, keys: &[&str]) -> Result<Option<String>, WrongType> {
        Ok(self
            .value(&key_path(keys), "string")?
            .filter(|value| !value.is_empty()))
    }

    /// The whole number at the key path `keys`, from the top level.
    fn integer(&self, keys: &[&str]) -> Result<Option<i64>, WrongType> {
        self.value(&key_path(keys), "integer")?
            .map(|value| value.parse().map_err(|_| WrongType))
            .transpose()
    }

    fn bool(&self, key: &str) -> Result<Option<bool>, WrongType> {
        Ok(self
            .value(&escaped(key), "bool")?
            .map(|value| value == "true"))
    }

    /// The strings in the list at `key`, or at `field` in each of its objects.
    fn strings(&self, key: &str, field: Option<&str>) -> Result<Option<Vec<String>>, WrongType> {
        let key = escaped(key);
        let Some(count) = self.value(&key, "array")? else {
            return Ok(None);
        };
        let count: usize = count.parse().map_err(|_| WrongType)?;
        let field = field.map_or(String::new(), |field| format!(".{}", escaped(field)));
        (0..count)
            .map(|at| {
                self.value(&format!("{key}.{at}{field}"), "string")?
                    .ok_or(WrongType)
            })
            .collect::<Result<_, _>>()
            .map(Some)
    }

    /// The value at the key path `key` when it has `kind`, as `plutil` prints it raw: an
    /// array's length for an array.
    fn value(&self, key: &str, kind: &str) -> Result<Option<String>, WrongType> {
        match self.plutil(&["-type", key]) {
            None => Ok(None),
            Some(found) if found.trim_end() == kind => {
                let raw = self
                    .plutil(&["-extract", key, "raw", "-o", "-"])
                    .ok_or(WrongType)?;
                Ok(Some(raw.strip_suffix('\n').unwrap_or(&raw).to_owned()))
            }
            Some(_) => Err(WrongType),
        }
    }

    /// What `plutil` prints with `args` on the input, or none when it fails.
    fn plutil(&self, args: &[&str]) -> Option<String> {
        let mut command = Command::new("plutil");
        command
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let output = match &self.input {
            JsonInput::File(path) => command.arg(path).stdin(Stdio::null()).output().ok()?,
            JsonInput::Text(text) => {
                let mut child = command.arg("-").stdin(Stdio::piped()).spawn().ok()?;
                let mut stdin = child.stdin.take()?;
                let written = io::Write::write_all(&mut stdin, text.as_bytes());
                drop(stdin);
                let output = child.wait_with_output().ok()?;
                written.ok()?;
                output
            }
        };
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// `key` as one part of a `plutil` key path, whose parts dots separate.
fn escaped(key: &str) -> String {
    key.replace('.', "\\.")
}

/// `keys` as one `plutil` key path.
fn key_path(keys: &[&str]) -> String {
    keys.iter()
        .map(|key| escaped(key))
        .collect::<Vec<_>>()
        .join(".")
}

impl Sources {
    /// Names `path` from `tool`, or from the scan of the home folder for `None`, merged into the
    /// entry of the same folder, whose tool depth `read` walks later.
    fn add(
        &mut self,
        written: String,
        path: PathBuf,
        depth: NonZeroU32,
        tool: Option<&'static str>,
        repositories: Vec<PathBuf>,
    ) {
        match self.folders.iter_mut().find(|source| source.path == path) {
            Some(source) => {
                source.depth = source.depth.max(depth);
                source
                    .tools
                    .extend(tool.filter(|tool| !source.tools.contains(tool)));
            }
            None => self.folders.push(Source {
                written,
                path,
                depth,
                tools: tool.into_iter().collect(),
                repositories,
            }),
        }
    }

    /// The folders to suggest in asking order: tool folders first, then the home scan's. Cheap
    /// to call again with other scan folders, since it reads no tool and walks only the scan
    /// folders.
    pub fn suggested(
        &self,
        scan_folders: &[ScanFolder],
        never_suggest: &[PathBuf],
    ) -> Vec<Suggested> {
        let left_out = home_scan::LeftOut::new(never_suggest, self.deadline);
        let found = repositories(scan_folders);
        self.folders
            .iter()
            .filter(|source| !left_out.contains(&source.path))
            .filter_map(|source| {
                let missed: Vec<PathBuf> = source
                    .repositories
                    .iter()
                    .filter(|repository| !found.contains(repository))
                    .cloned()
                    .collect();
                if missed.is_empty() {
                    return None;
                }
                let configured = scan_folders.iter().find(|scan_folder| {
                    fs::canonicalize(&scan_folder.path).is_ok_and(|path| path == source.path)
                });
                let change = match configured {
                    Some(scan_folder) => Change::Raise {
                        from: scan_folder.depth,
                        to: source.depth,
                    },
                    None => Change::Add(source.depth),
                };
                Some(Suggested {
                    written: source.written.clone(),
                    path: source.path.clone(),
                    change,
                    tools: source.tools.clone(),
                    missed,
                })
            })
            .collect()
    }
}

/// The repositories the walk finds under `scan_folders`, once each, as their git common folders
/// with symlinks resolved, so a linked worktree counts as its repository.
pub fn repositories(scan_folders: &[ScanFolder]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for folder in scan_folders
        .iter()
        .flat_map(|scan_folder| worktrees::repository_folders(scan_folder).unwrap_or_default())
    {
        if let Some(common_dir) = common_dir(&folder).filter(|dir| !found.contains(dir)) {
            found.push(common_dir);
        }
    }
    found
}

/// Reads the git common folder from the files git writes, without running git, since Settings
/// looks at many folders.
fn common_dir(folder: &Path) -> Option<PathBuf> {
    let git_dir = match worktrees::gitfile_path(folder) {
        Some(git_dir) => git_dir,
        None if folder.join(".git").is_dir() => folder.join(".git"),
        None => folder.to_path_buf(),
    };
    let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
        Ok(relative) => git_dir.join(relative.trim_end_matches(['\n', '\r'])),
        Err(_) => git_dir,
    };
    fs::canonicalize(common_dir).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::Silent;

    struct Home(tempfile::TempDir);

    impl Home {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.0.path().canonicalize().unwrap().join(relative)
        }

        fn repo(&self, relative: &str) {
            fs::create_dir_all(self.path(relative).join(".git")).unwrap();
        }

        fn file(&self, relative: &str, text: &str) {
            let path = self.path(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn suggested(
            &self,
            scan_folders: &[(&str, u32)],
            never_suggest: &[&str],
        ) -> Vec<Suggested> {
            self.sources()
                .suggested(&self.scan_folders(scan_folders), &self.paths(never_suggest))
        }

        fn sources(&self) -> Sources {
            read(
                &self.path(""),
                &self.environment(),
                Discovery::default(),
                &Silent,
            )
        }

        /// The suggestions with no scan folders, and the failed reads' lines.
        fn read(&self, environment: &Environment) -> (Vec<Suggested>, Vec<Vec<String>>) {
            let sources = read(&self.path(""), environment, Discovery::default(), &Silent);
            let failed = sources.failed_reads.iter().map(FailedRead::lines).collect();
            (sources.suggested(&[], &[]), failed)
        }

        fn scan_folders(&self, scan_folders: &[(&str, u32)]) -> Vec<ScanFolder> {
            scan_folders
                .iter()
                .map(|(path, depth)| ScanFolder {
                    path: self.path(path),
                    depth: depth_of(*depth),
                })
                .collect()
        }

        fn paths(&self, relative: &[&str]) -> Vec<PathBuf> {
            relative.iter().map(|path| self.path(path)).collect()
        }

        /// Puts a script named `name` on the `PATH` of [`Home::environment`].
        fn stub(&self, name: &str, body: &str) {
            use std::os::unix::fs::PermissionsExt;
            let path = self.path(".bin").join(name);
            self.file(&format!(".bin/{name}"), &format!("#!/bin/sh\n{body}\n"));
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// No tool variables, and a `PATH` with the stubs before the system's programs.
        fn environment(&self) -> Environment {
            let mut path = self.path(".bin").into_os_string();
            path.push(":/usr/bin:/bin");
            Environment {
                path: Some(path),
                ..Environment::default()
            }
        }

        fn written(&self, environment: &Environment) -> Vec<String> {
            written(&self.read(environment).0)
        }
    }

    fn depth_of(depth: u32) -> NonZeroU32 {
        NonZeroU32::new(depth).unwrap()
    }

    fn add(depth: u32) -> Change {
        Change::Add(depth_of(depth))
    }

    /// Each suggestion as (written, change, tools, repositories missed).
    fn shown(suggested: &[Suggested]) -> Vec<(&str, Change, Vec<&str>, usize)> {
        suggested
            .iter()
            .map(|s| {
                (
                    s.written.as_str(),
                    s.change,
                    s.tools.clone(),
                    s.missed.len(),
                )
            })
            .collect()
    }

    #[test]
    fn a_tools_default_folder_that_holds_worktrees_is_suggested_with_the_tools_depth() {
        let home = Home::new();
        home.repo("conductor/workspaces/app/feature");
        home.repo("conductor/workspaces/app/fix");

        assert_eq!(
            shown(&home.suggested(&[], &[])),
            [("~/conductor/workspaces", add(2), vec!["Conductor"], 2)]
        );
    }

    fn symlink(home: &Home, link: &str, target: &str) {
        let link = home.path(link);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(home.path(target), link).unwrap();
    }

    #[test]
    fn a_tool_with_no_folder_and_a_home_folder_given_as_a_tools_folder_suggest_nothing() {
        let home = Home::new();
        home.repo("app");
        symlink(&home, "conductor/workspaces", "");

        assert_eq!(shown(&home.suggested(&[], &[])), [("~", add(1), vec![], 1)]);
    }

    #[test]
    fn tools_that_name_one_folder_through_a_symlink_share_one_entry_with_the_largest_depth() {
        let home = Home::new();
        home.repo(".claude-squad/worktrees/app");
        home.repo(".claude-squad/worktrees/lib/feature");
        symlink(&home, ".windsurf/worktrees", ".claude-squad/worktrees");

        assert_eq!(
            shown(&home.suggested(&[], &[])),
            [(
                "~/.claude-squad/worktrees",
                add(2),
                vec!["Claude Squad", "Windsurf"],
                2
            )]
        );
    }

    #[test]
    fn tool_folders_come_in_list_order_then_home_scan_folders_in_scan_order() {
        let home = Home::new();
        for repo in [
            "PycharmProjects/a",
            "IdeaProjects/b",
            "Documents/GitHub/c",
            ".windsurf/worktrees/d/feature",
            ".claude-squad/worktrees/e",
            "conductor/workspaces/f/feature",
            "work/g",
            "code/h",
        ] {
            home.repo(repo);
        }

        assert_eq!(
            shown(&home.suggested(&[], &[])),
            [
                ("~/conductor/workspaces", add(2), vec!["Conductor"], 1),
                ("~/.claude-squad/worktrees", add(1), vec!["Claude Squad"], 1),
                ("~/.windsurf/worktrees", add(2), vec!["Windsurf"], 1),
                ("~/Documents/GitHub", add(1), vec!["GitHub Desktop"], 1),
                ("~/IdeaProjects", add(1), vec!["JetBrains IDEs"], 1),
                ("~/PycharmProjects", add(1), vec!["JetBrains IDEs"], 1),
                ("~/code", add(1), vec![], 1),
                ("~/work", add(1), vec![], 1),
            ]
        );
    }

    #[test]
    fn jetbrains_ide_default_project_folders_are_suggested_as_the_ides_name_them() {
        let home = Home::new();
        for repo in [
            "RustProjects/a",
            "DataspellProjects/b",
            "DataGripProjects/c",
            "AndroidStudioProjects/d",
        ] {
            home.repo(repo);
        }

        assert_eq!(
            shown(&home.suggested(&[], &[])),
            [
                ("~/RustProjects", add(1), vec!["JetBrains IDEs"], 1),
                ("~/DataspellProjects", add(1), vec!["JetBrains IDEs"], 1),
                ("~/DataGripProjects", add(1), vec!["JetBrains IDEs"], 1),
                ("~/AndroidStudioProjects", add(1), vec!["JetBrains IDEs"], 1),
            ]
        );
    }

    #[test]
    fn a_folder_whose_repositories_the_scan_folders_already_find_is_not_suggested() {
        let home = Home::new();
        home.repo("conductor/workspaces/app/feature");
        home.repo("code/app");

        assert_eq!(
            shown(&home.suggested(&[("conductor", 3), ("code", 1)], &[])),
            []
        );
    }

    #[test]
    fn a_scan_folder_too_shallow_for_a_tools_folder_is_raised_and_never_lowered() {
        let home = Home::new();
        home.repo("conductor/workspaces/app/feature");
        home.repo("conductor/workspaces/lib");
        let raise = Change::Raise {
            from: depth_of(1),
            to: depth_of(2),
        };

        assert_eq!(
            shown(&home.suggested(&[("conductor/workspaces", 1)], &[])),
            [("~/conductor/workspaces", raise, vec!["Conductor"], 1)]
        );
        assert_eq!(
            shown(&home.suggested(&[("conductor/workspaces", 3)], &[])),
            []
        );
    }

    #[test]
    fn never_suggest_leaves_out_matching_folders_and_the_folders_inside_them() {
        let home = Home::new();
        home.repo("scratch/app");
        home.repo("scratch/tmp/app");
        home.repo("archive/old/app");
        home.repo("Documents/GitHub/app");

        assert_eq!(
            shown(&home.suggested(&[], &["scratch/*", "archive", "Documents"])),
            [("~/scratch", add(1), vec![], 1)]
        );
    }

    #[test]
    fn refiltering_with_new_scan_folders_drops_what_they_now_find_without_reading_again() {
        let home = Home::new();
        home.repo("conductor/workspaces/app/feature");
        home.repo("code/app");
        let sources = home.sources();
        home.repo("code/added-after-the-read");

        let suggested = sources.suggested(&home.scan_folders(&[("conductor/workspaces", 2)]), &[]);

        assert_eq!(shown(&suggested), [("~/code", add(1), vec![], 1)]);
    }

    const T3_SETTINGS: &str = ".t3/userdata/settings.json";

    #[test]
    fn t3_codes_worktrees_folder_comes_from_its_settings_with_depth_2() {
        let home = Home::new();
        home.file(
            T3_SETTINGS,
            "{\n  // where worktrees go\n  \"worktreesDirectory\": \"~/.wt\",\n}\n",
        );
        home.repo(".wt/app/feature");
        home.repo(".t3/worktrees/app/old");

        assert_eq!(
            shown(&home.suggested(&[], &[])),
            [("~/.wt", add(2), vec!["T3 Code"], 1)]
        );
    }

    const VS_CODE_SETTINGS: &str = "Library/Application Support/Code/User/settings.json";
    const KIRO_SETTINGS: &str = "Library/Application Support/Kiro/User/settings.json";
    /// The tools that read a folder from JSON settings: the tool, its settings file, the key,
    /// the folder's depth, and its default from `~/`.
    const SETTINGS: [(&str, &str, &str, u32, Option<&str>); 3] = [
        (
            "T3 Code",
            T3_SETTINGS,
            "worktreesDirectory",
            2,
            Some(".t3/worktrees"),
        ),
        (
            "VS Code",
            VS_CODE_SETTINGS,
            "git.defaultCloneDirectory",
            1,
            None,
        ),
        ("Kiro", KIRO_SETTINGS, "git.defaultCloneDirectory", 1, None),
    ];

    /// For each tool, its suggestions and failed reads with `settings` (none for no file) and
    /// repositories at its default and at `~/.chosen`.
    fn each_tool(
        settings: impl Fn(&str) -> Option<String>,
        check: impl Fn(&str, Option<&str>, Vec<Suggested>, Vec<Vec<String>>),
    ) {
        for (tool, file, key, depth, default) in SETTINGS {
            let home = Home::new();
            let nested = if depth == 2 { "/app/feature" } else { "/app" };
            if let Some(default) = default {
                home.repo(&format!("{default}{nested}"));
            }
            home.repo(&format!(".chosen{nested}"));
            if let Some(text) = settings(key) {
                home.file(file, &text);
            }
            let (suggested, failed) = home.read(&home.environment());
            check(tool, default, suggested, failed);
        }
    }

    fn tilde(default: Option<&str>) -> Option<String> {
        default.map(|default| format!("~/{default}"))
    }

    fn written(suggested: &[Suggested]) -> Vec<String> {
        suggested.iter().map(|s| s.written.clone()).collect()
    }

    #[test]
    fn each_tools_setting_names_its_folder_with_the_tools_depth() {
        for (tool, file, key, depth, _) in SETTINGS {
            let home = Home::new();
            home.repo(if depth == 2 {
                ".chosen/app/feature"
            } else {
                ".chosen/app"
            });
            home.file(file, &format!("{{\"{key}\": \"~/.chosen\"}}"));

            assert_eq!(
                shown(&home.suggested(&[], &[])),
                [("~/.chosen", add(depth), vec![tool], 1)],
                "{tool}"
            );
        }
    }

    #[test]
    fn a_missing_settings_file_or_key_or_an_empty_value_gives_the_default_quietly() {
        for settings in [
            None,
            Some("{}".to_owned()),
            Some("{\"other\": 1}".to_owned()),
        ] {
            each_tool(
                |key| settings.clone().map(|text| text.replace("KEY", key)),
                |tool, default, suggested, failed| {
                    assert_eq!(
                        written(&suggested),
                        Vec::from_iter(tilde(default)),
                        "{tool}"
                    );
                    assert!(failed.is_empty(), "{tool}: {failed:?}");
                },
            );
        }
        each_tool(
            |key| Some(format!("{{\"{key}\": \"\"}}")),
            |tool, default, suggested, failed| {
                assert_eq!(
                    written(&suggested),
                    Vec::from_iter(tilde(default)),
                    "{tool}"
                );
                assert!(failed.is_empty(), "{tool}: {failed:?}");
            },
        );
    }

    #[test]
    fn a_settings_file_that_cant_be_parsed_gives_the_default_and_a_failed_read() {
        for text in ["{\"a\": }", "garbage", "[1, 2]", ""] {
            each_tool(
                |_| Some(text.to_owned()),
                |tool, default, suggested, failed| {
                    let file = SETTINGS.iter().find(|s| s.0 == tool).unwrap().1;
                    assert_eq!(
                        written(&suggested),
                        Vec::from_iter(tilde(default)),
                        "{tool}"
                    );
                    let lines: Vec<String> = [
                        Some(format!("tool config unreadable: {tool}")),
                        Some(format!("  ~/{file}: isn't valid JSON")),
                        tilde(default).map(|default| format!("  default used: {default}")),
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    assert_eq!(failed, [lines], "{tool} with {text:?}");
                },
            );
        }
    }

    #[test]
    fn a_settings_file_that_cant_be_read_gives_the_default_and_a_failed_read() {
        let home = Home::new();
        home.repo(".t3/worktrees/app/feature");
        fs::create_dir_all(home.path(T3_SETTINGS)).unwrap();

        let (suggested, failed) = home.read(&home.environment());

        assert_eq!(written(&suggested), ["~/.t3/worktrees"]);
        assert_eq!(
            failed,
            [[
                "tool config unreadable: T3 Code",
                "  ~/.t3/userdata/settings.json: can't be read",
                "  default used: ~/.t3/worktrees",
            ]]
        );
    }

    #[test]
    fn a_value_of_the_wrong_type_gives_the_default_and_a_failed_read() {
        each_tool(
            |key| Some(format!("{{\"{key}\": 3}}")),
            |tool, default, suggested, failed| {
                let (_, file, key, _, _) = *SETTINGS.iter().find(|s| s.0 == tool).unwrap();
                assert_eq!(
                    written(&suggested),
                    Vec::from_iter(tilde(default)),
                    "{tool}"
                );
                let lines: Vec<String> = [
                    Some(format!("tool config unreadable: {tool}")),
                    Some(format!("  ~/{file}: {key} isn't a path")),
                    tilde(default).map(|default| format!("  default used: {default}")),
                ]
                .into_iter()
                .flatten()
                .collect();
                assert_eq!(failed, [lines], "{tool}");
            },
        );
    }

    #[test]
    fn a_worktrees_folder_relative_to_each_repository_suggests_nothing_and_says_nothing() {
        let home = Home::new();
        home.repo(".t3/worktrees/app/feature");
        home.file(T3_SETTINGS, "{\"worktreesDirectory\": \".worktrees\"}");

        let (suggested, failed) = home.read(&Environment::default());

        assert_eq!(written(&suggested), Vec::<String>::new());
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn a_dot_prefixed_global_folder_is_a_failed_read() {
        let mut settings: Vec<(&str, &str)> = SETTINGS[1..].iter().map(|s| (s.1, s.2)).collect();
        settings.push((T3_SETTINGS, "addProjectBaseDirectory"));
        for (file, key) in settings {
            let home = Home::new();
            home.file(file, &format!("{{\"{key}\": \"./projects\"}}"));

            let (_, failed) = home.read(&Environment::default());

            let problem = format!("  ~/{file}: {key} doesn't start with / or ~/");
            assert!(
                failed.iter().any(|lines| lines[1] == problem),
                "{key}: {failed:?}"
            );
        }
    }

    #[test]
    fn any_other_value_not_starting_with_a_slash_or_tilde_is_a_failed_read() {
        for value in ["projects", "~other/projects"] {
            each_tool(
                |key| Some(format!("{{\"{key}\": \"{value}\"}}")),
                |tool, default, suggested, failed| {
                    let (_, file, key, _, _) = *SETTINGS.iter().find(|s| s.0 == tool).unwrap();
                    assert_eq!(
                        written(&suggested),
                        Vec::from_iter(tilde(default)),
                        "{tool}"
                    );
                    assert_eq!(
                        failed[0][1],
                        format!("  ~/{file}: {key} doesn't start with / or ~/"),
                        "{tool}"
                    );
                },
            );
        }
    }

    #[test]
    fn a_missing_folder_or_the_home_folder_as_the_value_suggests_nothing_and_says_nothing() {
        for value in ["~/.gone", "~"] {
            each_tool(
                |key| Some(format!("{{\"{key}\": \"{value}\"}}")),
                |tool, _, suggested, failed| {
                    let from_tools = suggested.iter().filter(|s| !s.tools.is_empty()).count();
                    assert_eq!(from_tools, 0, "{tool} with {value}");
                    assert!(failed.is_empty(), "{tool}: {failed:?}");
                },
            );
        }
        let home = Home::new();
        home.repo("app");
        let home_path = home.path("");
        home.file(
            VS_CODE_SETTINGS,
            &format!("{{\"git.defaultCloneDirectory\": {:?}}}", home_path),
        );
        assert_eq!(shown(&home.suggested(&[], &[])), [("~", add(1), vec![], 1)]);
    }

    #[test]
    fn the_orca_projects_folder_and_t3_codes_default_are_suggested_with_no_config() {
        let home = Home::new();
        home.repo("orca/projects/app");
        home.repo(".t3/worktrees/app/feature");

        assert_eq!(
            shown(&home.suggested(&[], &[])),
            [
                ("~/.t3/worktrees", add(2), vec!["T3 Code"], 1),
                ("~/orca/projects", add(1), vec!["Orca"], 1),
            ]
        );
    }

    #[test]
    fn t3code_home_replaces_t3_codes_default_home() {
        let home = Home::new();
        home.repo(".t3/worktrees/old/feature");
        home.repo(".t3-moved/worktrees/app/feature");
        home.repo(".chosen/app/feature");
        let environment = Environment {
            t3code_home: Some(home.path(".t3-moved")),
            ..home.environment()
        };

        let (suggested, _) = home.read(&environment);
        assert_eq!(written(&suggested), ["~/.t3-moved/worktrees"]);

        home.file(
            ".t3-moved/userdata/settings.json",
            "{\"worktreesDirectory\": \"~/.chosen\"}",
        );
        let (suggested, _) = home.read(&environment);
        assert_eq!(written(&suggested), ["~/.chosen"]);
    }

    #[test]
    fn t3_codes_previous_worktrees_folders_that_still_exist_are_suggested_with_depth_2() {
        let home = Home::new();
        home.repo(".wt/app/feature");
        home.repo(".old/app/feature");
        home.file(
            T3_SETTINGS,
            r#"{"worktreesDirectory": "~/.wt",
                "previousWorktreesDirectories": ["~/.old", "~/.gone", ".repo-relative", "~/.wt"]}"#,
        );

        assert_eq!(
            shown(&home.suggested(&[], &[])),
            [
                ("~/.wt", add(2), vec!["T3 Code"], 1),
                ("~/.old", add(2), vec!["T3 Code"], 1),
            ]
        );
    }

    #[test]
    fn previous_worktrees_folders_that_arent_a_list_of_paths_are_a_failed_read() {
        for (previous, problem) in [
            ("3", "previousWorktreesDirectories isn't a list of paths"),
            (
                "[\"~/.old\", 3]",
                "previousWorktreesDirectories isn't a list of paths",
            ),
            (
                "[\"old\"]",
                "previousWorktreesDirectories holds old, which doesn't start with / or ~/",
            ),
        ] {
            let home = Home::new();
            home.repo(".t3/worktrees/app/feature");
            home.file(
                T3_SETTINGS,
                &format!("{{\"previousWorktreesDirectories\": {previous}}}"),
            );

            let (suggested, failed) = home.read(&home.environment());

            assert_eq!(written(&suggested), ["~/.t3/worktrees"]);
            assert_eq!(
                failed,
                [vec![
                    "tool config unreadable: T3 Code".to_owned(),
                    format!("  ~/.t3/userdata/settings.json: {problem}"),
                ]]
            );
        }
    }

    #[test]
    fn t3_codes_add_project_folder_has_depth_1_or_3_in_the_ghq_layout() {
        for (layout, depth, failed_reads) in [
            ("", 1, 0),
            (", \"ghqCloneLayout\": false", 1, 0),
            (", \"ghqCloneLayout\": true", 3, 0),
            (", \"ghqCloneLayout\": \"yes\"", 1, 1),
        ] {
            let home = Home::new();
            home.repo(".projects/github.com/acme/app");
            home.file(
                T3_SETTINGS,
                &format!("{{\"addProjectBaseDirectory\": \"~/.projects\"{layout}}}"),
            );

            let (suggested, failed) = home.read(&home.environment());

            assert_eq!(
                shown(&suggested),
                [("~/.projects", add(depth), vec!["T3 Code"], 1)][..usize::from(depth == 3)],
                "{layout}"
            );
            assert_eq!(failed.len(), failed_reads, "{layout}");
        }
    }

    /// The ways a tool's CLI can fail: missing, exiting with an error, or running past 2 seconds.
    const BROKEN_CLIS: [Option<&str>; 3] = [None, Some("exit 1"), Some("sleep 3")];

    #[test]
    fn every_ghq_root_comes_from_its_cli_with_depth_3() {
        let home = Home::new();
        home.repo(".a/github.com/acme/app");
        home.repo(".b/github.com/acme/lib");
        home.repo("ghq/github.com/acme/old");
        home.stub(
            "ghq",
            &format!(
                "[ \"$*\" = 'root --all' ] && printf '%s\\n' {:?} {:?}",
                home.path(".a"),
                home.path(".b")
            ),
        );

        let (suggested, failed) = home.read(&home.environment());

        assert_eq!(
            shown(&suggested),
            [
                ("~/.a", add(3), vec!["ghq"], 1),
                ("~/.b", add(3), vec!["ghq"], 1)
            ]
        );
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn a_ghq_cli_that_is_missing_fails_or_runs_past_2_seconds_falls_back_to_git_config() {
        for cli in BROKEN_CLIS {
            let home = Home::new();
            home.repo(".a/github.com/acme/app");
            home.repo(".b/github.com/acme/lib");
            home.repo("ghq/github.com/acme/old");
            home.file(".gitconfig", "[ghq]\n\troot = ~/.a\n\troot = ~/.b\n");
            if let Some(body) = cli {
                home.stub("ghq", &format!("{body}\necho /elsewhere"));
            }

            assert_eq!(
                home.written(&home.environment()),
                ["~/.a", "~/.b"],
                "{cli:?}"
            );
        }
    }

    #[test]
    fn ghq_without_a_root_in_git_config_uses_ghq_root_or_else_the_default() {
        let home = Home::new();
        home.repo("ghq/github.com/acme/app");
        home.repo(".moved/github.com/acme/app");

        assert_eq!(home.written(&home.environment()), ["~/ghq"]);
        let environment = Environment {
            ghq_root: Some(home.path(".moved").into_os_string()),
            ..home.environment()
        };
        assert_eq!(home.written(&environment), ["~/.moved"]);
    }

    #[test]
    fn the_home_scan_gets_its_whole_time_after_slow_tool_clis() {
        let home = Home::new();
        home.stub("ghq", "sleep 3");

        let sources = home.sources();

        let left = sources.deadline.saturating_duration_since(Instant::now());
        assert!(left > HOME_SCAN_TIME - Duration::from_secs(1), "{left:?}");
    }

    #[test]
    fn a_cli_that_exits_while_a_helper_holds_its_output_falls_back_to_git_config() {
        let home = Home::new();
        home.repo(".configured/github.com/acme/app");
        home.repo(".cli/github.com/acme/lib");
        home.file(".gitconfig", "[ghq]\n\troot = ~/.configured\n");
        home.stub(
            "ghq",
            &format!("sleep 4 &\nprintf '%s\\n' {:?}", home.path(".cli")),
        );

        assert_eq!(home.written(&home.environment()), ["~/.configured"]);
    }

    /// Puts a `program` on the `PATH` that answers only after a tool's CLI time.
    fn slower_than_a_cli(home: &Home, program: &str) {
        let wait = CLI_TIME.as_secs() + 1;
        home.stub(
            program,
            &format!("sleep {wait}\nexec /usr/bin/{program} \"$@\""),
        );
    }

    #[test]
    fn a_git_config_read_slower_than_a_tool_cli_still_gives_ghqs_roots() {
        let home = Home::new();
        home.repo(".a/github.com/acme/app");
        home.file(".gitconfig", "[ghq]\n\troot = ~/.a\n");
        slower_than_a_cli(&home, "git");

        let (suggested, failed) = home.read(&home.environment());

        assert_eq!(written(&suggested), ["~/.a"]);
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn ghq_roots_in_git_config_that_are_all_relative_give_the_default_and_a_failed_read() {
        let home = Home::new();
        home.repo("ghq/github.com/acme/app");
        home.file(".gitconfig", "[ghq]\n\troot = relative\n");

        let (suggested, failed) = home.read(&home.environment());

        assert_eq!(written(&suggested), ["~/ghq"]);
        assert_eq!(
            failed,
            [[
                "tool config unreadable: ghq",
                "  ~/.gitconfig: ghq.root holds relative, which doesn't start with / or ~/",
                "  default used: ~/ghq",
            ]]
        );
    }

    #[test]
    fn a_git_config_that_cant_be_parsed_gives_ghqs_default_and_a_failed_read() {
        let home = Home::new();
        home.repo("ghq/github.com/acme/app");
        home.file(".gitconfig", "[ghq\n");

        let (suggested, failed) = home.read(&home.environment());

        assert_eq!(written(&suggested), ["~/ghq"]);
        assert_eq!(
            failed,
            [[
                "tool config unreadable: ghq",
                "  ~/.gitconfig: isn't valid git config",
                "  default used: ~/ghq",
            ]]
        );
    }

    /// The tools that read a folder from a TOML config: the tool, its config from `~/`, the
    /// table, the key, the folder's depth, and its default from `~/`.
    const TOML_CONFIGS: [(&str, &str, &str, &str, u32, &str); 3] = [
        (
            "gwq",
            ".config/gwq/config.toml",
            "worktree",
            "basedir",
            4,
            "worktrees",
        ),
        (
            "Codex",
            ".codex/config.toml",
            "desktop",
            "git-worktree-root",
            2,
            ".codex/worktrees",
        ),
        (
            "Herdr",
            ".config/herdr/config.toml",
            "worktrees",
            "directory",
            2,
            ".herdr/worktrees",
        ),
    ];

    /// A repository `depth` levels below `folder`.
    fn nested(folder: &str, depth: u32) -> String {
        format!("{folder}{}/app", "/x".repeat(depth as usize - 1))
    }

    /// For each TOML tool, its folders and failed reads with `config` (none for no file), given
    /// the table and key, and repositories at its default and at `~/.chosen`.
    fn each_toml_tool(
        config: impl Fn(&str, &str) -> Option<String>,
        check: impl Fn(&str, &str, Vec<String>, Vec<Vec<String>>),
    ) {
        for (tool, file, table, key, depth, default) in TOML_CONFIGS {
            let home = Home::new();
            home.repo(&nested(default, depth));
            home.repo(&nested(".chosen", depth));
            if let Some(text) = config(table, key) {
                home.file(file, &text);
            }
            let (suggested, failed) = home.read(&home.environment());
            check(tool, default, written(&suggested), failed);
        }
    }

    #[test]
    fn each_toml_tools_setting_names_its_folder_with_the_tools_depth() {
        for (tool, file, table, key, depth, _) in TOML_CONFIGS {
            let home = Home::new();
            home.repo(&nested(".chosen", depth));
            home.file(file, &format!("[{table}]\n{key} = \"~/.chosen\"\n"));

            assert_eq!(
                shown(&home.read(&home.environment()).0),
                [("~/.chosen", add(depth), vec![tool], 1)],
                "{tool}"
            );
        }
    }

    #[test]
    fn a_missing_toml_config_table_or_key_gives_the_default_quietly() {
        for config in [None, Some(""), Some("[other]\na = 1\n"), Some("[TABLE]\n")] {
            each_toml_tool(
                |table, _| config.map(|text| text.replace("TABLE", table)),
                |tool, default, written, failed| {
                    assert_eq!(written, [format!("~/{default}")], "{tool} with {config:?}");
                    assert!(failed.is_empty(), "{tool}: {failed:?}");
                },
            );
        }
    }

    #[test]
    fn a_toml_config_that_cant_be_parsed_or_has_a_value_of_the_wrong_type_is_a_failed_read() {
        for (config, problem) in [
            ("[TABLE\n", "isn't valid TOML"),
            ("TABLE = 3\n", "TABLE.KEY isn't a path"),
            ("[TABLE]\nKEY = 3\n", "TABLE.KEY isn't a path"),
            (
                "[TABLE]\nKEY = \"projects\"\n",
                "TABLE.KEY doesn't start with / or ~/",
            ),
        ] {
            each_toml_tool(
                |table, key| Some(config.replace("TABLE", table).replace("KEY", key)),
                |tool, default, written, failed| {
                    let (_, file, table, key, _, _) =
                        *TOML_CONFIGS.iter().find(|c| c.0 == tool).unwrap();
                    let problem = problem.replace("TABLE", table).replace("KEY", key);
                    assert_eq!(written, [format!("~/{default}")], "{tool}");
                    assert_eq!(
                        failed,
                        [[
                            format!("tool config unreadable: {tool}"),
                            format!("  ~/{file}: {problem}"),
                            format!("  default used: ~/{default}"),
                        ]],
                        "{tool} with {config:?}"
                    );
                },
            );
        }
    }

    #[test]
    fn a_toml_value_relative_to_each_repository_or_a_missing_folder_suggests_nothing() {
        for value in [".worktrees", "~/.gone"] {
            each_toml_tool(
                |table, key| Some(format!("[{table}]\n{key} = \"{value}\"\n")),
                |tool, _, written, failed| {
                    assert_eq!(written, Vec::<String>::new(), "{tool} with {value}");
                    assert!(failed.is_empty(), "{tool}: {failed:?}");
                },
            );
        }
    }

    #[test]
    fn gwqs_folder_comes_from_its_cli_before_its_config() {
        let home = Home::new();
        home.repo(&nested(".cli", 4));
        home.repo(&nested(".chosen", 4));
        home.file(
            ".config/gwq/config.toml",
            "[worktree]\nbasedir = \"~/.chosen\"\n",
        );
        home.stub(
            "gwq",
            "[ \"$*\" = 'config get worktree.basedir' ] && echo '~/.cli'",
        );

        assert_eq!(home.written(&home.environment()), ["~/.cli"]);
    }

    #[test]
    fn a_gwq_cli_that_is_missing_fails_or_runs_past_2_seconds_falls_back_to_its_config() {
        for cli in BROKEN_CLIS {
            let home = Home::new();
            home.repo(&nested(".chosen", 4));
            home.file(
                ".config/gwq/config.toml",
                "[worktree]\nbasedir = \"~/.chosen\"\n",
            );
            if let Some(body) = cli {
                home.stub("gwq", &format!("{body}\necho '~/.cli'"));
            }

            assert_eq!(home.written(&home.environment()), ["~/.chosen"], "{cli:?}");
        }
    }

    #[test]
    fn codex_home_replaces_codexs_default_home() {
        let home = Home::new();
        home.repo(&nested(".codex/worktrees", 2));
        home.repo(&nested(".codex-moved/worktrees", 2));
        home.repo(&nested(".chosen", 2));
        let environment = Environment {
            codex_home: Some(home.path(".codex-moved")),
            ..home.environment()
        };

        assert_eq!(home.written(&environment), ["~/.codex-moved/worktrees"]);

        home.file(
            ".codex-moved/config.toml",
            "[desktop]\ngit-worktree-root = \"~/.chosen\"\n",
        );
        assert_eq!(home.written(&environment), ["~/.chosen"]);
    }

    #[test]
    fn herdr_config_path_names_herdrs_config() {
        let home = Home::new();
        home.repo(&nested(".chosen", 2));
        home.repo(&nested(".ignored", 2));
        home.file(
            ".config/herdr/config.toml",
            "[worktrees]\ndirectory = \"~/.ignored\"\n",
        );
        home.file(".herdr.toml", "[worktrees]\ndirectory = \"~/.chosen\"\n");
        let environment = Environment {
            herdr_config_path: Some(home.path(".herdr.toml")),
            ..home.environment()
        };

        assert_eq!(home.written(&environment), ["~/.chosen"]);
    }

    const ORCA_DB: &str =
        "Library/Application Support/orca/profiles/local-default/profile-state.db";

    /// Writes Orca's profile state with `settings` as its settings document, or none.
    fn orca(home: &Home, settings: Option<&str>) {
        let db = home.path(ORCA_DB);
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        let mut sql = "CREATE TABLE profile_state_documents (domain TEXT PRIMARY KEY NOT NULL, \
                       payload TEXT NOT NULL);"
            .to_owned();
        if let Some(settings) = settings {
            sql += &format!(
                "INSERT INTO profile_state_documents VALUES ('settings', '{}');",
                settings.replace('\'', "''")
            );
        }
        let status = Command::new("sqlite3").arg(&db).arg(sql).status().unwrap();
        assert!(status.success());
    }

    #[test]
    fn orcas_worktrees_folder_comes_from_its_profile_state_with_the_depth_nesting_gives() {
        for (nest, depth) in [
            ("", 1),
            (", \"nestWorkspaces\": false", 1),
            (", \"nestWorkspaces\": true", 2),
        ] {
            let home = Home::new();
            home.repo(&nested(".chosen", depth));
            orca(
                &home,
                Some(&format!(
                    "{{\"workspaceDir\": {:?}{nest}}}",
                    home.path(".chosen")
                )),
            );

            let (suggested, failed) = home.read(&home.environment());

            assert_eq!(
                shown(&suggested),
                [("~/.chosen", add(depth), vec!["Orca"], 1)],
                "{nest}"
            );
            assert!(failed.is_empty(), "{failed:?}");
        }
    }

    #[test]
    fn a_profile_state_read_slower_than_a_tool_cli_still_gives_orcas_worktrees_folder() {
        let home = Home::new();
        home.repo(".chosen/app");
        orca(
            &home,
            Some(&format!("{{\"workspaceDir\": {:?}}}", home.path(".chosen"))),
        );
        slower_than_a_cli(&home, "sqlite3");

        let (suggested, failed) = home.read(&home.environment());

        assert_eq!(written(&suggested), ["~/.chosen"]);
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn orcas_previous_worktrees_folders_that_still_exist_get_the_same_depth() {
        let home = Home::new();
        home.repo(&nested(".chosen", 2));
        home.repo(&nested(".old", 2));
        orca(
            &home,
            Some(
                r#"{"workspaceDir": "~/.chosen", "nestWorkspaces": true,
                    "workspaceDirHistory": [
                        {"path": "~/.old", "nestWorkspaces": false},
                        {"path": "~/.gone", "nestWorkspaces": true},
                        {"path": "~/.chosen", "nestWorkspaces": false}]}"#,
            ),
        );

        let (suggested, failed) = home.read(&home.environment());

        assert_eq!(
            shown(&suggested),
            [
                ("~/.chosen", add(2), vec!["Orca"], 1),
                ("~/.old", add(2), vec!["Orca"], 1)
            ]
        );
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn orcas_previous_worktrees_folders_count_when_its_worktrees_folder_is_repository_relative() {
        let home = Home::new();
        home.repo(&nested(".old", 2));
        orca(
            &home,
            Some(
                r#"{"workspaceDir": ".orca/worktrees", "nestWorkspaces": true,
                    "workspaceDirHistory": [{"path": "~/.old", "nestWorkspaces": true}]}"#,
            ),
        );

        assert_eq!(
            shown(&home.read(&home.environment()).0),
            [("~/.old", add(2), vec!["Orca"], 1)]
        );
    }

    #[test]
    fn orca_without_profile_state_or_settings_uses_its_default_worktrees_folder() {
        for settings in [None, Some(None), Some(Some("{}"))] {
            let home = Home::new();
            home.repo("orca/workspaces/app");
            if let Some(settings) = settings {
                orca(&home, settings);
            }

            let (suggested, failed) = home.read(&home.environment());

            assert_eq!(
                shown(&suggested),
                [("~/orca/workspaces", add(1), vec!["Orca"], 1)],
                "{settings:?}"
            );
            assert!(failed.is_empty(), "{failed:?}");
        }
    }

    #[test]
    fn a_repository_relative_orca_worktrees_folder_suggests_nothing() {
        let home = Home::new();
        home.repo("orca/workspaces/app");
        orca(&home, Some(r#"{"workspaceDir": ".orca/worktrees"}"#));

        let (suggested, failed) = home.read(&home.environment());

        assert_eq!(
            shown(&suggested),
            [("~/orca/workspaces", add(1), vec![], 1)]
        );
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn orca_profile_state_that_cant_be_read_is_a_failed_read_with_the_default() {
        for (state, problem) in [
            (None, "isn't valid SQLite"),
            (Some("not json"), "settings isn't valid JSON"),
            (Some(r#"{"workspaceDir": 3}"#), "workspaceDir isn't a path"),
        ] {
            let home = Home::new();
            home.repo("orca/workspaces/app");
            match state {
                Some(settings) => orca(&home, Some(settings)),
                None => home.file(ORCA_DB, "garbage"),
            }

            let (suggested, failed) = home.read(&home.environment());

            assert_eq!(written(&suggested), ["~/orca/workspaces"], "{state:?}");
            assert_eq!(
                failed,
                [[
                    "tool config unreadable: Orca".to_owned(),
                    format!("  ~/{ORCA_DB}: {problem}"),
                    "  default used: ~/orca/workspaces".to_owned(),
                ]],
                "{state:?}"
            );
        }
    }

    #[test]
    fn an_orca_nesting_setting_that_isnt_true_or_false_is_a_failed_read_with_depth_1() {
        let home = Home::new();
        home.repo("orca/workspaces/app");
        orca(&home, Some(r#"{"nestWorkspaces": "yes"}"#));

        let (suggested, failed) = home.read(&home.environment());

        assert_eq!(
            shown(&suggested),
            [("~/orca/workspaces", add(1), vec!["Orca"], 1)]
        );
        assert_eq!(
            failed,
            [[
                "tool config unreadable: Orca".to_owned(),
                format!("  ~/{ORCA_DB}: nestWorkspaces isn't true or false"),
                "  default used: depth 1 for ~/orca/workspaces".to_owned(),
            ]]
        );
    }

    const REPOBAR_DEFAULTS: &str = "Library/Preferences/com.steipete.repobar.plist";

    /// Writes RepoBar's user defaults with `settings` as the data of its settings key.
    fn repobar_defaults(home: &Home, settings: &str) {
        let plist = home.path(REPOBAR_DEFAULTS);
        fs::create_dir_all(plist.parent().unwrap()).unwrap();
        let settings_file = home.path(".settings.json");
        fs::write(&settings_file, settings).unwrap();
        let encoded = Command::new("base64")
            .arg("-i")
            .arg(&settings_file)
            .output()
            .unwrap()
            .stdout;
        let encoded = String::from_utf8(encoded).unwrap();
        for args in [
            vec!["-create", "binary1"],
            vec![
                "-insert",
                "com\\.steipete\\.repobar\\.settings",
                "-data",
                encoded.trim_end(),
            ],
        ] {
            let status = Command::new("plutil")
                .args(args)
                .arg(&plist)
                .status()
                .unwrap();
            assert!(status.success());
        }
    }

    #[test]
    fn repobars_projects_folder_and_depth_come_from_its_cli() {
        let home = Home::new();
        home.repo(".cli/app");
        home.repo(".chosen/app");
        repobar_defaults(
            &home,
            r#"{"version": 3, "settings": {"localProjects": {"rootPath": "~/.chosen", "maxDepth": 5}}}"#,
        );
        home.stub(
            "repobar",
            "[ \"$*\" = 'settings show --json' ] && echo '{\"localProjects\": {\"rootPath\": \"~/.cli\", \"maxDepth\": 2}}'",
        );

        assert_eq!(
            shown(&home.read(&home.environment()).0),
            [("~/.cli", add(2), vec!["RepoBar"], 1)]
        );
    }

    #[test]
    fn repobars_projects_folder_and_depth_come_from_its_defaults() {
        let home = Home::new();
        home.repo(".chosen/app");
        repobar_defaults(
            &home,
            r#"{"version": 3, "settings": {"localProjects": {"rootPath": "~/.chosen", "maxDepth": 3}}}"#,
        );

        assert_eq!(
            shown(&home.read(&home.environment()).0),
            [("~/.chosen", add(3), vec!["RepoBar"], 1)]
        );
    }

    #[test]
    fn repobar_without_a_depth_scans_4_levels() {
        let home = Home::new();
        home.repo(".chosen/app");
        repobar_defaults(
            &home,
            r#"{"version": 3, "settings": {"localProjects": {"rootPath": "~/.chosen"}}}"#,
        );
        assert_eq!(
            shown(&home.read(&home.environment()).0),
            [("~/.chosen", add(4), vec!["RepoBar"], 1)]
        );

        home.stub(
            "repobar",
            "echo '{\"localProjects\": {\"rootPath\": \"~/.chosen\"}}'",
        );
        assert_eq!(
            shown(&home.read(&home.environment()).0),
            [("~/.chosen", add(4), vec!["RepoBar"], 1)]
        );
    }

    #[test]
    fn a_repobar_cli_depth_outside_1_to_6_falls_back_to_its_defaults() {
        for depth in ["0", "7", "2.5", "\\\"3\\\""] {
            let home = Home::new();
            home.repo(".cli/app");
            home.repo(".chosen/app");
            repobar_defaults(
                &home,
                r#"{"version": 3, "settings": {"localProjects": {"rootPath": "~/.chosen", "maxDepth": 5}}}"#,
            );
            home.stub(
                "repobar",
                &format!(
                    "echo '{{\"localProjects\": {{\"rootPath\": \"~/.cli\", \"maxDepth\": {depth}}}}}'"
                ),
            );

            assert_eq!(
                shown(&home.read(&home.environment()).0),
                [("~/.chosen", add(5), vec!["RepoBar"], 1)],
                "{depth}"
            );
        }
    }

    #[test]
    fn a_repobar_defaults_depth_outside_1_to_6_is_a_failed_read_that_uses_depth_4() {
        for depth in ["0", "7", "2.5", r#""3""#] {
            let home = Home::new();
            home.repo(".chosen/app");
            repobar_defaults(
                &home,
                &format!(
                    r#"{{"version": 3, "settings": {{"localProjects": {{"rootPath": "~/.chosen", "maxDepth": {depth}}}}}}}"#
                ),
            );

            let (suggested, failed) = home.read(&home.environment());

            assert_eq!(
                shown(&suggested),
                [("~/.chosen", add(4), vec!["RepoBar"], 1)],
                "{depth}"
            );
            assert_eq!(
                failed,
                [[
                    "tool config unreadable: RepoBar".to_owned(),
                    format!(
                        "  ~/{REPOBAR_DEFAULTS}: settings.localProjects.maxDepth isn't a whole number from 1 to 6"
                    ),
                    "  default used: depth 4 for ~/.chosen".to_owned(),
                ]],
                "{depth}"
            );
        }
    }

    #[test]
    fn a_repobar_cli_that_is_missing_fails_or_runs_past_2_seconds_falls_back_to_its_defaults() {
        for cli in BROKEN_CLIS {
            let home = Home::new();
            home.repo(".chosen/app");
            repobar_defaults(
                &home,
                r#"{"version": 3, "settings": {"localProjects": {"rootPath": "~/.chosen"}}}"#,
            );
            if let Some(body) = cli {
                home.stub("repobar", &format!("{body}\necho '{{}}'"));
            }

            assert_eq!(home.written(&home.environment()), ["~/.chosen"], "{cli:?}");
        }
    }

    #[test]
    fn repobar_without_a_projects_folder_suggests_nothing() {
        let home = Home::new();
        home.repo(".chosen/app");
        assert_eq!(home.read(&home.environment()), (vec![], vec![]));

        repobar_defaults(&home, r#"{"version": 3, "settings": {}}"#);
        assert_eq!(home.read(&home.environment()), (vec![], vec![]));
    }

    #[test]
    fn repobar_defaults_that_cant_be_read_are_a_failed_read() {
        for (defaults, problem) in [
            (None, "isn't a valid property list"),
            (
                Some("not json"),
                "com.steipete.repobar.settings isn't valid JSON",
            ),
            (
                Some(r#"{"settings": {"localProjects": {"rootPath": 3}}}"#),
                "settings.localProjects.rootPath isn't a path",
            ),
        ] {
            let home = Home::new();
            match defaults {
                Some(settings) => repobar_defaults(&home, settings),
                None => home.file(REPOBAR_DEFAULTS, "garbage"),
            }

            let (_, failed) = home.read(&home.environment());

            assert_eq!(
                failed,
                [[
                    "tool config unreadable: RepoBar".to_owned(),
                    format!("  ~/{REPOBAR_DEFAULTS}: {problem}"),
                ]],
                "{defaults:?}"
            );
        }
    }

    #[test]
    fn a_linked_worktree_counts_as_the_repository_of_its_main_checkout() {
        let home = Home::new();
        home.repo("code/app");
        for name in ["feature", "fix"] {
            let git_dir = home.path(&format!("code/app/.git/worktrees/{name}"));
            fs::create_dir_all(&git_dir).unwrap();
            fs::write(git_dir.join("commondir"), "../..\n").unwrap();
            let worktree = home.path(&format!("conductor/workspaces/app/{name}"));
            fs::create_dir_all(&worktree).unwrap();
            fs::write(
                worktree.join(".git"),
                format!("gitdir: {}\n", git_dir.display()),
            )
            .unwrap();
        }

        assert_eq!(shown(&home.suggested(&[("code", 1)], &[])), []);
        assert_eq!(
            shown(&home.suggested(&[], &[])),
            [
                ("~/conductor/workspaces", add(2), vec!["Conductor"], 1),
                ("~/code", add(1), vec![], 1),
            ]
        );
    }
}
