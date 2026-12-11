use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::config::ScanFolder;
use crate::{display, home_scan, worktrees};

/// A developer tool that keeps repositories or worktrees in a folder of its own.
struct KnownTool {
    name: &'static str,
    /// Its default folders, from `~/`.
    folders: &'static [&'static str],
    /// The levels from the folder down to a repository or worktree.
    depth: u32,
}

/// The tools balai suggests the folders of, in asking order.
const KNOWN_TOOLS: [KnownTool; 5] = [
    KnownTool {
        name: "Conductor",
        folders: &["conductor/workspaces"],
        depth: 2,
    },
    KnownTool {
        name: "Claude Squad",
        folders: &[".claude-squad/worktrees"],
        depth: 1,
    },
    KnownTool {
        name: "Windsurf",
        folders: &[".windsurf/worktrees"],
        depth: 2,
    },
    KnownTool {
        name: "GitHub Desktop",
        folders: &["Documents/GitHub"],
        depth: 1,
    },
    KnownTool {
        name: "JetBrains IDEs",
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
];

/// How long the scan of the home folder looks for repositories.
pub const HOME_SCAN_TIME: Duration = Duration::from_secs(10);

/// The folders the known tools and the scan of the home folder name, before filtering.
pub struct Sources {
    /// One per folder, tool folders first.
    folders: Vec<Source>,
    /// The scan of the home folder reached its deadline.
    pub home_scan_stopped_early: bool,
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
pub fn read(home: &Path) -> Sources {
    let mut sources = Sources {
        folders: Vec::new(),
        home_scan_stopped_early: false,
        deadline: Instant::now() + HOME_SCAN_TIME,
    };
    let resolved_home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    for tool in &KNOWN_TOOLS {
        let depth = NonZeroU32::new(tool.depth).expect("a known tool's depth is 1 or more");
        for folder in tool.folders {
            match fs::canonicalize(home.join(folder)) {
                Ok(path) if path != resolved_home && path.is_dir() => {
                    sources.add(
                        format!("~/{folder}"),
                        path,
                        depth,
                        Some(tool.name),
                        Vec::new(),
                    );
                }
                _ => {}
            }
        }
    }
    let scan = home_scan::scan(home, sources.deadline);
    for found in scan.found {
        let path = fs::canonicalize(&found.folder).unwrap_or(found.folder);
        let written = display::tilde(&path, &resolved_home);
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

        fn suggested(
            &self,
            scan_folders: &[(&str, u32)],
            never_suggest: &[&str],
        ) -> Vec<Suggested> {
            self.sources()
                .suggested(&self.scan_folders(scan_folders), &self.paths(never_suggest))
        }

        fn sources(&self) -> Sources {
            read(&self.path(""))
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
