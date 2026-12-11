use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

/// The paths that match an absolute pattern, sorted, and the folders balai couldn't read.
#[derive(Debug, Default)]
pub struct Expansion {
    pub matches: Vec<PathBuf>,
    pub unreadable: Vec<(PathBuf, io::Error)>,
}

/// Matches `*` (any part of a name) and `?` (one character) within each component of
/// `pattern`. Neither matches a leading `.`, as in a shell. Past `deadline`, it reads no more folders.
pub fn expand(pattern: &Path, deadline: Option<Instant>) -> Expansion {
    let mut expansion = Expansion::default();
    let mut paths = vec![PathBuf::new()];
    for component in pattern.components() {
        let wildcard = match component {
            Component::Normal(name) => name.to_str().filter(|name| name.contains(['*', '?'])),
            _ => None,
        };
        let Some(wildcard) = wildcard else {
            for path in &mut paths {
                path.push(component);
            }
            continue;
        };
        paths = paths
            .iter()
            .take_while(|_| deadline.is_none_or(|deadline| Instant::now() < deadline))
            .flat_map(|folder| matching_children(folder, wildcard, &mut expansion.unreadable))
            .collect();
    }
    paths.retain(|path| fs::symlink_metadata(path).is_ok());
    paths.sort();
    expansion.matches = paths;
    expansion
}

/// Whether `pattern` matches `path` or a folder that `path` sits inside, without reading the disk.
pub fn matches_or_contains(pattern: &Path, path: &Path) -> bool {
    let mut path = path.components();
    pattern.components().all(|wanted| {
        path.next()
            .is_some_and(|component| match (wanted, component) {
                (Component::Normal(wanted), Component::Normal(name)) => {
                    matches(&wanted.to_string_lossy(), &name.to_string_lossy())
                }
                _ => wanted == component,
            })
    })
}

/// `pattern` with symlinks resolved in its part before the first wildcard, when that part exists.
pub fn resolve_fixed_part(pattern: &Path) -> PathBuf {
    let is_wildcard =
        |component: &Component| component.as_os_str().to_string_lossy().contains(['*', '?']);
    let fixed: PathBuf = pattern
        .components()
        .take_while(|c| !is_wildcard(c))
        .collect();
    let rest: PathBuf = pattern
        .components()
        .skip_while(|c| !is_wildcard(c))
        .collect();
    fs::canonicalize(&fixed).map_or_else(|_| pattern.to_path_buf(), |fixed| fixed.join(rest))
}

fn matching_children(
    folder: &Path,
    wildcard: &str,
    unreadable: &mut Vec<(PathBuf, io::Error)>,
) -> Vec<PathBuf> {
    let read = || -> io::Result<Vec<PathBuf>> {
        let listed = match fs::read_dir(folder) {
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Ok(Vec::new());
            }
            listed => listed?,
        };
        let mut children = Vec::new();
        for entry in listed {
            let name = entry?.file_name();
            if matches(wildcard, &name.to_string_lossy()) {
                children.push(folder.join(name));
            }
        }
        Ok(children)
    };
    read().unwrap_or_else(|error| {
        unreadable.push((folder.to_owned(), error));
        Vec::new()
    })
}

fn matches(wildcard: &str, name: &str) -> bool {
    if name.starts_with('.') && !wildcard.starts_with('.') {
        return false;
    }
    let (wildcard, name): (Vec<char>, Vec<char>) =
        (wildcard.chars().collect(), name.chars().collect());
    let (mut w, mut n) = (0, 0);
    // The last `*` and the name position it matched up to, to widen when a later part fails.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match wildcard.get(w) {
            Some('*') => {
                star = Some((w, n));
                w += 1;
            }
            Some(&c) if c == '?' || c == name[n] => {
                w += 1;
                n += 1;
            }
            _ => {
                let Some((star_w, star_n)) = star else {
                    return false;
                };
                star = Some((star_w, star_n + 1));
                w = star_w + 1;
                n = star_n + 1;
            }
        }
    }
    wildcard[w..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_star_matches_any_part_of_a_name() {
        for (wildcard, name) in [
            ("git-*", "git-abc"),
            ("git-*", "git-"),
            ("*", "file"),
            ("*.log", "events.1.log"),
            ("a*b*c", "axxbyyc"),
            ("*.log*", "server.log.3"),
        ] {
            assert!(matches(wildcard, name), "{wildcard} {name}");
        }
        for (wildcard, name) in [
            ("git-*", "gitx"),
            ("*.log", "events.log.1"),
            ("a*b*c", "axxbyy"),
        ] {
            assert!(!matches(wildcard, name), "{wildcard} {name}");
        }
    }

    #[test]
    fn a_question_mark_matches_one_character() {
        assert!(matches("log.?", "log.1"));
        assert!(!matches("log.?", "log.10"));
        assert!(!matches("log.?", "log."));
    }

    #[test]
    fn a_wildcard_matches_a_leading_dot_only_when_it_starts_with_one() {
        assert!(!matches("*", ".DS_Store"));
        assert!(!matches("?DS_Store", ".DS_Store"));
        assert!(matches(".*", ".DS_Store"));
    }

    #[test]
    fn other_characters_match_themselves() {
        assert!(matches("[a]", "[a]"));
        assert!(!matches("[a]", "a"));
    }

    struct Tree {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    fn tree(files: &[&str]) -> Tree {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        Tree { _dir: dir, root }
    }

    fn expanded(tree: &Tree, pattern: &str) -> Vec<String> {
        let expansion = expand(&tree.root.join(pattern), None);
        assert!(
            expansion.unreadable.is_empty(),
            "{:?}",
            expansion.unreadable
        );
        expansion
            .matches
            .iter()
            .map(|path| path.strip_prefix(&tree.root).unwrap().display().to_string())
            .collect()
    }

    #[test]
    fn expands_each_component_and_sorts_the_matches() {
        let tree = tree(&["tmp/git-b/f", "tmp/git-a/f", "tmp/other/f", "logs/x/1.log"]);

        assert_eq!(expanded(&tree, "tmp/git-*"), ["tmp/git-a", "tmp/git-b"]);
        assert_eq!(expanded(&tree, "*/git-a/f"), ["tmp/git-a/f"]);
        assert_eq!(expanded(&tree, "logs/*/*"), ["logs/x/1.log"]);
    }

    #[test]
    fn a_pattern_without_wildcards_matches_the_path_when_it_exists() {
        let tree = tree(&["logs/a.log"]);

        assert_eq!(expanded(&tree, "logs/a.log"), ["logs/a.log"]);
        assert!(expanded(&tree, "logs/b.log").is_empty());
    }

    #[test]
    fn a_missing_folder_or_a_file_in_the_way_matches_nothing() {
        let tree = tree(&["file"]);

        assert!(expanded(&tree, "missing/*").is_empty());
        assert!(expanded(&tree, "file/*").is_empty());
    }

    #[test]
    fn a_symlink_matches_as_itself() {
        let tree = tree(&[]);
        std::os::unix::fs::symlink(tree.root.join("gone"), tree.root.join("link")).unwrap();

        assert_eq!(expanded(&tree, "li*"), ["link"]);
    }

    #[test]
    fn a_folder_balai_cannot_read_is_reported() {
        let tree = tree(&["locked/file"]);
        let locked = tree.root.join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let expansion = expand(&locked.join("*"), None);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(expansion.matches.is_empty());
        assert_eq!(expansion.unreadable.len(), 1);
        assert_eq!(expansion.unreadable[0].0, locked);
    }
}
