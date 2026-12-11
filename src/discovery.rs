use std::env;
use std::fs;
use std::io;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::ScanFolder;
use crate::{display, home_scan, worktrees};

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
    /// `git.defaultCloneDirectory` in the VS Code settings file at this path from `~/`.
    CloneDirectory(&'static str),
}

/// The tools balai suggests the folders of, in asking order.
const KNOWN_TOOLS: [KnownTool; 9] = [
    KnownTool {
        name: "T3 Code",
        finds: Finds::T3Code,
    },
    KnownTool {
        name: "Orca",
        finds: Finds::Defaults {
            folders: &["orca/projects"],
            depth: 1,
        },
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

/// The environment variables that move a known tool's folders, passed as a value so tests never
/// change the process environment.
#[derive(Default)]
pub struct Environment {
    pub t3code_home: Option<PathBuf>,
}

impl Environment {
    pub fn from_process() -> Self {
        Self {
            t3code_home: env::var_os("T3CODE_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()),
        }
    }
}

/// A known tool's config balai couldn't read, so it used the tool's default.
#[derive(Debug, PartialEq, Eq)]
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

impl Change {
    /// The depth the scan folder gets.
    pub fn depth(self) -> NonZeroU32 {
        match self {
            Self::Add(depth) | Self::Raise { to: depth, .. } => depth,
        }
    }
}

/// Reads the known tools' folders, then scans the home folder for [`HOME_SCAN_TIME`].
pub fn read(home: &Path, environment: &Environment) -> Sources {
    let mut reader = Reader {
        home,
        resolved_home: fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf()),
        sources: Sources {
            folders: Vec::new(),
            home_scan_stopped_early: false,
            failed_reads: Vec::new(),
            deadline: Instant::now() + HOME_SCAN_TIME,
        },
    };
    for tool in &KNOWN_TOOLS {
        match tool.finds {
            Finds::Defaults { folders, depth } => {
                for folder in folders {
                    reader.add(tool.name, &home.join(folder), depth);
                }
            }
            Finds::T3Code => reader.read_t3_code(tool.name, environment),
            Finds::CloneDirectory(settings) => {
                reader.read_clone_directory(tool.name, &home.join(settings));
            }
        }
    }
    let mut sources = reader.sources;
    let scan = home_scan::scan(home, sources.deadline);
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

    fn read_t3_code(&mut self, tool: &'static str, environment: &Environment) {
        let t3_home = environment
            .t3code_home
            .clone()
            .unwrap_or_else(|| self.home.join(".t3"));
        let settings = t3_home.join("userdata/settings.json");
        let default = t3_home.join("worktrees");
        let json = match Json::open(&settings) {
            Ok(json) => json,
            Err(problem) => {
                self.fail(tool, &settings, &problem, Some(self.shown(&default)));
                self.add(tool, &default, WORKTREES_DEPTH);
                return;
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
        match json.map_or(Ok(None), |json| json.strings(key)) {
            Ok(values) => {
                for value in values.unwrap_or_default() {
                    match folder_value(&value, self.home, Placement::AbsoluteOrPerRepository) {
                        Ok(Some(folder)) => self.add(tool, &folder, WORKTREES_DEPTH),
                        Ok(None) => {}
                        Err(NotAbsolute) => {
                            let problem =
                                format!("{key} holds {value}, which doesn't start with / or ~/");
                            self.fail(tool, &settings, &problem, None);
                        }
                    }
                }
            }
            Err(WrongType) => self.fail(
                tool,
                &settings,
                &format!("{key} isn't a list of paths"),
                None,
            ),
        }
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
        let problem = match json.map_or(Ok(None), |json| json.string(key)) {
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
    path: &'a Path,
}

impl<'a> Json<'a> {
    /// The config at `path`, none when the file is missing, or what's wrong with it.
    fn open(path: &'a Path) -> Result<Option<Self>, String> {
        match fs::read(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("can't be read".to_owned()),
            Ok(_) => {}
        }
        let json = Self { path };
        match json.plutil(&["-convert", "json", "-o", "-"]) {
            Some(text) if text.starts_with('{') => Ok(Some(json)),
            _ => Err("isn't valid JSON".to_owned()),
        }
    }

    /// The value at `key`, a top-level key, or none when it's missing or an empty string.
    fn string(&self, key: &str) -> Result<Option<String>, WrongType> {
        let key = escaped(key);
        Ok(self
            .value(&key, "string")?
            .filter(|value| !value.is_empty()))
    }

    fn bool(&self, key: &str) -> Result<Option<bool>, WrongType> {
        Ok(self
            .value(&escaped(key), "bool")?
            .map(|value| value == "true"))
    }

    fn strings(&self, key: &str) -> Result<Option<Vec<String>>, WrongType> {
        let key = escaped(key);
        let Some(count) = self.value(&key, "array")? else {
            return Ok(None);
        };
        let count: usize = count.parse().map_err(|_| WrongType)?;
        (0..count)
            .map(|at| {
                self.value(&format!("{key}.{at}"), "string")?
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

    /// What `plutil` prints with `args` on the file, or none when it fails.
    fn plutil(&self, args: &[&str]) -> Option<String> {
        let output = Command::new("plutil")
            .args(args)
            .arg(self.path)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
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

/// Reads the git common folder from the files git writes, without running git, since setup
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
            read(&self.path(""), &Environment::default())
        }

        /// The suggestions with no scan folders, and the failed reads' lines.
        fn read(&self, environment: &Environment) -> (Vec<Suggested>, Vec<Vec<String>>) {
            let sources = read(&self.path(""), environment);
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
            let (suggested, failed) = home.read(&Environment::default());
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

        let (suggested, failed) = home.read(&Environment::default());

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

            let (suggested, failed) = home.read(&Environment::default());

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

            let (suggested, failed) = home.read(&Environment::default());

            assert_eq!(
                shown(&suggested),
                [("~/.projects", add(depth), vec!["T3 Code"], 1)][..usize::from(depth == 3)],
                "{layout}"
            );
            assert_eq!(failed.len(), failed_reads, "{layout}");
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
