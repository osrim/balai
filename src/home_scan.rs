use std::collections::VecDeque;
use std::fs::{self, DirEntry};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::{glob, worktrees};

/// How many levels below the home folder the scan looks for repositories.
const LEVELS: usize = 3;
/// The home folder's subfolders that hold no projects and can take long to read.
const LEFT_OUT: [&str; 4] = ["Library", "Pictures", "Music", "Movies"];

/// A folder that directly holds main checkouts or bare repositories.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub folder: PathBuf,
    /// The ones the scan read before its deadline.
    pub repositories: Vec<PathBuf>,
}

#[derive(Debug, PartialEq)]
pub struct Scan {
    /// In the order of their paths.
    pub found: Vec<Found>,
    /// The deadline passed before the scan read every folder.
    pub stopped_early: bool,
}

/// Finds the folders under `home` that hold repositories, until `deadline`, telling `visiting`
/// each folder it reads.
// shortcut: the deadline is checked between reads, so one read that never answers, such as on a
// hung network mount, holds the scan past it.
pub fn scan(home: &Path, deadline: Instant, visiting: &mut dyn FnMut(&Path)) -> Scan {
    let mut found = Vec::new();
    let mut folders = VecDeque::from([(home.to_path_buf(), 0)]);
    let mut stopped_early = false;
    while let Some((folder, level)) = folders.pop_front() {
        visiting(&folder);
        let mut repositories = Vec::new();
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
            if Instant::now() >= deadline {
                stopped_early = true;
                break;
            }
            let Some(subfolder) = subfolder(&entry, level == 0) else {
                continue;
            };
            match Kind::of(&subfolder) {
                Kind::Repository => repositories.push(subfolder),
                Kind::LinkedWorktree => {}
                Kind::Folder if level + 1 < LEVELS => folders.push_back((subfolder, level + 1)),
                Kind::Folder => {}
            }
        }
        if !repositories.is_empty() {
            found.push(Found {
                folder,
                repositories,
            });
        }
        if stopped_early {
            break;
        }
    }
    found.sort_by(|a, b| a.folder.cmp(&b.folder));
    Scan {
        found,
        stopped_early,
    }
}

/// The `never_suggest` patterns, each also with symlinks resolved in its part before any wildcard,
/// and the folders their matches resolve to.
pub struct LeftOut {
    patterns: Vec<PathBuf>,
    resolved: Vec<PathBuf>,
}

impl LeftOut {
    // shortcut: past `deadline`, a symlink in a folder the expansion didn't read leaves its target in.
    pub fn new(patterns: &[PathBuf], deadline: Instant) -> Self {
        let resolved = patterns
            .iter()
            .flat_map(|pattern| glob::expand(pattern, Some(deadline)).matches)
            .filter_map(|matched| fs::canonicalize(matched).ok())
            .collect();
        let patterns = patterns
            .iter()
            .flat_map(|pattern| [pattern.clone(), glob::resolve_fixed_part(pattern)])
            .collect();
        Self { patterns, resolved }
    }

    /// Whether a pattern matches `folder` or a folder it sits inside, as in a `.gitignore`.
    pub fn contains(&self, folder: &Path) -> bool {
        let resolved = fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        self.resolved
            .iter()
            .any(|matched| resolved.starts_with(matched))
            || [folder, resolved.as_path()].iter().any(|folder| {
                self.patterns
                    .iter()
                    .any(|pattern| glob::matches_or_contains(pattern, folder))
            })
    }
}

enum Kind {
    /// A main checkout or a bare repository.
    Repository,
    /// A linked worktree, or a folder whose `.git` file names no git folder.
    LinkedWorktree,
    Folder,
}

impl Kind {
    fn of(folder: &Path) -> Self {
        match fs::symlink_metadata(folder.join(".git")) {
            Ok(git) if git.is_dir() => Self::Repository,
            Ok(_) => match worktrees::gitfile_path(folder) {
                Some(git_dir) if is_main_git_dir(&git_dir) => Self::Repository,
                _ => Self::LinkedWorktree,
            },
            Err(_) if is_bare_repository(folder) => Self::Repository,
            Err(_) => Self::Folder,
        }
    }
}

/// A git folder of its own, as `git init --separate-git-dir` makes; a linked worktree's has `commondir`.
fn is_main_git_dir(git_dir: &Path) -> bool {
    is_bare_repository(git_dir) && !git_dir.join("commondir").exists()
}

/// What git itself checks for a git folder: `HEAD`, `objects` and `refs`.
fn is_bare_repository(folder: &Path) -> bool {
    folder.join("HEAD").is_file() && folder.join("objects").is_dir() && folder.join("refs").is_dir()
}

/// The entry's path when it is a folder the scan reads: not hidden, not a symlink.
fn subfolder(entry: &DirEntry, in_home: bool) -> Option<PathBuf> {
    let name = entry.file_name();
    let name = name.to_string_lossy();
    let read = entry.file_type().is_ok_and(|kind| kind.is_dir())
        && !name.starts_with('.')
        && !(in_home && LEFT_OUT.contains(&name.as_ref()));
    read.then(|| entry.path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{commit, git};
    use std::time::Duration;

    struct Home(tempfile::TempDir);

    impl Home {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn path(&self, relative: &str) -> PathBuf {
            let path = self.0.path().canonicalize().unwrap();
            if relative.is_empty() {
                path
            } else {
                path.join(relative)
            }
        }

        fn repo(&self, relative: &str) -> PathBuf {
            let repo = self.path(relative);
            fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            repo
        }

        fn bare_repo(&self, relative: &str) {
            let repo = self.path(relative);
            fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-q", "--bare"]);
        }

        fn scan(&self) -> Scan {
            scan(
                &self.path(""),
                Instant::now() + Duration::from_secs(10),
                &mut |_| {},
            )
        }

        fn found(&self, folders: &[(&str, usize)]) -> Vec<(PathBuf, usize)> {
            folders
                .iter()
                .map(|(folder, repositories)| (self.path(folder), *repositories))
                .collect()
        }
    }

    fn counts(found: &[Found]) -> Vec<(PathBuf, usize)> {
        found
            .iter()
            .map(|found| (found.folder.clone(), found.repositories.len()))
            .collect()
    }

    #[test]
    fn a_folder_that_holds_main_checkouts_or_bare_repositories_is_found_with_their_count() {
        let home = Home::new();
        let app = home.repo("code/app");
        commit(&app, "app.txt", "app");
        home.repo("code/lib");
        home.bare_repo("code/api.git");
        git(
            &app,
            &[
                "worktree",
                "add",
                "-q",
                home.path("wt/feature").to_str().unwrap(),
            ],
        );

        let scan = home.scan();

        assert_eq!(counts(&scan.found), home.found(&[("code", 3)]));
        assert!(!scan.stopped_early);
    }

    #[test]
    fn a_main_checkout_with_a_separate_git_folder_counts_and_its_linked_worktree_does_not() {
        let home = Home::new();
        let app = home.path("code/app");
        fs::create_dir_all(home.path("code")).unwrap();
        fs::create_dir_all(home.path(".git-dirs")).unwrap();
        git(
            &home.path("code"),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                home.path(".git-dirs/app.git").to_str().unwrap(),
                app.to_str().unwrap(),
            ],
        );
        commit(&app, "app.txt", "app");
        git(
            &app,
            &[
                "worktree",
                "add",
                "-q",
                home.path("wt/feature").to_str().unwrap(),
            ],
        );

        let scan = home.scan();

        assert_eq!(counts(&scan.found), home.found(&[("code", 1)]));
    }

    #[test]
    fn the_scan_finds_repositories_up_to_three_levels_below_the_home_folder() {
        let home = Home::new();
        home.repo("top");
        home.repo("a/b/three");
        home.repo("a/b/c/four");

        let scan = home.scan();

        assert_eq!(counts(&scan.found), home.found(&[("", 1), ("a/b", 1)]));
    }

    #[test]
    fn the_scan_skips_hidden_and_media_folders_and_never_looks_inside_a_repository() {
        let home = Home::new();
        for hidden in [
            ".hidden/app",
            "Library/app",
            "Pictures/app",
            "Music/app",
            "Movies/app",
        ] {
            home.repo(hidden);
        }
        home.repo("code/app");
        home.repo("code/app/vendor/lib");

        let scan = home.scan();

        assert_eq!(counts(&scan.found), home.found(&[("code", 1)]));
    }

    fn left_out(home: &Home, patterns: &[&str]) -> LeftOut {
        let patterns: Vec<PathBuf> = patterns.iter().map(|pattern| home.path(pattern)).collect();
        LeftOut::new(&patterns, Instant::now() + Duration::from_secs(10))
    }

    #[test]
    fn never_suggest_leaves_out_the_folders_it_matches_and_every_folder_inside_one() {
        let home = Home::new();
        for folder in ["archive/old/app", "archived", "code"] {
            fs::create_dir_all(home.path(folder)).unwrap();
        }

        let left_out = left_out(&home, &["archive"]);

        assert!(left_out.contains(&home.path("archive")));
        assert!(left_out.contains(&home.path("archive/old/app")));
        assert!(!left_out.contains(&home.path("archived")));
        assert!(!left_out.contains(&home.path("code")));
    }

    #[test]
    fn a_star_leaves_out_the_folders_below_but_not_the_folder_itself() {
        let home = Home::new();
        for folder in ["scratch/a/deep", "scratch/b"] {
            fs::create_dir_all(home.path(folder)).unwrap();
        }

        let left_out = left_out(&home, &["scratch/*"]);

        assert!(!left_out.contains(&home.path("scratch")));
        assert!(left_out.contains(&home.path("scratch/a")));
        assert!(left_out.contains(&home.path("scratch/a/deep")));
        assert!(left_out.contains(&home.path("scratch/b")));
    }

    #[test]
    fn symlinks_are_resolved_before_comparing() {
        let home = Home::new();
        fs::create_dir_all(home.path("real/archive/app")).unwrap();
        std::os::unix::fs::symlink(home.path("real"), home.path("link")).unwrap();

        assert!(left_out(&home, &["real/archive"]).contains(&home.path("link/archive/app")));
        assert!(left_out(&home, &["link/archive"]).contains(&home.path("real/archive/app")));
    }

    #[test]
    fn a_symlink_a_wildcard_matches_leaves_out_its_target() {
        let home = Home::new();
        fs::create_dir_all(home.path("archive/app")).unwrap();
        fs::create_dir_all(home.path("scratch")).unwrap();
        std::os::unix::fs::symlink(home.path("archive"), home.path("scratch/alias")).unwrap();

        let left_out = left_out(&home, &["scratch/*"]);

        assert!(left_out.contains(&home.path("archive")));
        assert!(left_out.contains(&home.path("archive/app")));
    }

    #[test]
    fn never_suggest_matches_without_reading_the_folders_a_pattern_names() {
        use std::os::unix::fs::PermissionsExt;
        let home = Home::new();
        fs::create_dir_all(home.path("locked/app")).unwrap();
        let locked = home.path("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let contains = left_out(&home, &["locked/*"]).contains(&home.path("locked/app"));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(contains);
    }

    #[test]
    fn a_passed_deadline_stops_the_scan_early() {
        let home = Home::new();
        home.repo("code/app");

        let scan = scan(&home.path(""), Instant::now(), &mut |_| {});

        assert_eq!(scan.found, []);
        assert!(scan.stopped_early);
    }

    #[test]
    fn a_passed_deadline_stops_the_scan_in_a_folder_of_files() {
        let home = Home::new();
        fs::write(home.path("notes.txt"), "notes").unwrap();

        let scan = scan(&home.path(""), Instant::now(), &mut |_| {});

        assert!(scan.stopped_early);
    }
}
