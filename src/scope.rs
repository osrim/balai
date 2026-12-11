use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::config::ScanFolder;
use crate::display::{self, join_and};
use crate::error::Hinted;

/// The repositories `--repo` named, out of every repository discovery found.
#[derive(Debug)]
pub struct Scope {
    /// In discovery order.
    pub selected: Vec<PathBuf>,
    pub found: usize,
}

/// The `--repo` values that name no repository found under the scan folders.
#[derive(Debug)]
pub struct NoMatch {
    misses: Vec<OsString>,
    found: Vec<PathBuf>,
}

/// Every repository at least one value names, unless a value names none.
pub fn select(found: &[PathBuf], values: &[OsString]) -> Result<Scope, NoMatch> {
    let values: Vec<(&OsStr, Option<PathBuf>)> = values
        .iter()
        .map(|value| (value.as_os_str(), Path::new(value).canonicalize().ok()))
        .collect();
    let names = |(value, resolved): &(&OsStr, Option<PathBuf>), repo: &Path| {
        repo.file_name() == Some(*value) || resolved.as_deref() == Some(repo)
    };
    let misses: Vec<OsString> = values
        .iter()
        .filter(|value| !found.iter().any(|repo| names(value, repo)))
        .map(|(value, _)| value.to_os_string())
        .collect();
    if !misses.is_empty() {
        return Err(NoMatch {
            misses,
            found: found.to_vec(),
        });
    }
    Ok(Scope {
        selected: found
            .iter()
            .filter(|repo| values.iter().any(|value| names(value, repo)))
            .cloned()
            .collect(),
        found: found.len(),
    })
}

impl NoMatch {
    /// The error that names the misses, with a hint that lists the names that would match.
    pub fn error(&self, scan_folders: &[ScanFolder], home: &Path, width: usize) -> anyhow::Error {
        let misses: Vec<String> = self
            .misses
            .iter()
            .map(|miss| display::shell_word(&display::escaped(&miss.to_string_lossy())))
            .collect();
        let message = format!("no repository matches {}", join_and(&misses));
        if self.found.is_empty() {
            return Hinted::new(
                message,
                "balai looks below each scan folder, up to its depth",
            )
            .into();
        }
        let scan_folders: Vec<String> = scan_folders
            .iter()
            .map(|scan_folder| display::folder(&scan_folder.path, home))
            .collect();
        let mut names: Vec<String> = self
            .found
            .iter()
            .map(|repo| display::folder_name(repo))
            .collect();
        names.sort();
        names.dedup();
        let lead = format!("hint: balai found these under {}:", join_and(&scan_folders));
        let names = display::comma_separated(&names);
        let lines = display::wrap_units(
            lead.split(' ').chain(names.iter().map(String::as_str)),
            width,
            2,
        );
        let hint = lines.join("\n");
        Hinted::new(message, hint.strip_prefix("hint: ").unwrap_or(&hint)).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Report;
    use crate::screen::Styled;
    use crate::term::Decision;
    use crate::test_support::scan_folder;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn values(texts: &[&str]) -> Vec<OsString> {
        texts.iter().map(OsString::from).collect()
    }

    /// Real folders `<temp>/projects/<name>`, as discovery returns them.
    fn found(names: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        let repos = names
            .iter()
            .map(|name| {
                let repo = dir
                    .path()
                    .canonicalize()
                    .unwrap()
                    .join("projects")
                    .join(name);
                fs::create_dir_all(&repo).unwrap();
                repo
            })
            .collect();
        (dir, repos)
    }

    #[test]
    fn a_name_selects_the_main_checkout_with_that_folder_name_exactly() {
        let (_dir, found) = found(&["infra", "webapp"]);

        let scope = select(&found, &values(&["webapp"])).unwrap();

        assert_eq!(scope.selected, [found[1].clone()]);
        assert_eq!(scope.found, 2);
        assert!(select(&found, &values(&["Webapp"])).is_err());
        assert!(select(&found, &values(&["web*"])).is_err());
    }

    #[test]
    fn a_path_selects_the_main_checkout_it_resolves_to() {
        let (dir, found) = found(&["infra", "webapp"]);
        let link = dir.path().join("link");
        symlink(&found[1], &link).unwrap();

        let scope = select(&found, &[link.into_os_string()]).unwrap();

        assert_eq!(scope.selected, [found[1].clone()]);
    }

    #[test]
    fn two_values_select_both_in_discovery_order() {
        let (_dir, found) = found(&["alpha", "infra", "webapp"]);

        let scope = select(&found, &values(&["webapp", "infra", "webapp"])).unwrap();

        assert_eq!(scope.selected, found[1..]);
    }

    #[test]
    fn a_name_two_scan_folders_share_selects_both() {
        let (_one, mut found) = found(&["app"]);
        let (_two, other) = self::found(&["app"]);
        found.extend(other);

        let scope = select(&found, &values(&["app"])).unwrap();

        assert_eq!(scope.selected, found);
    }

    #[test]
    fn one_value_that_names_nothing_fails_the_whole_selection() {
        let (_dir, found) = found(&["infra", "webapp"]);

        let error = select(&found, &values(&["webapp", "webap", "infar"])).unwrap_err();

        assert_eq!(error.misses, values(&["webap", "infar"]));
    }

    #[test]
    fn the_error_names_each_miss_and_lists_every_name_found_once_sorted() {
        let (_dir, found) = found(&["webapp", "alpha", "webapp"]);
        let error = select(&found, &values(&["webap"])).unwrap_err();

        let error = error.error(
            &[scan_folder("/Users/dev/projects")],
            Path::new("/Users/dev"),
            80,
        );

        assert_eq!(
            Styled::new(&Report(&error), Decision::PLAIN).to_string(),
            "error: no repository matches webap\n\
             hint: balai found these under ~/projects: alpha, webapp\n"
        );
    }

    #[test]
    fn the_error_writes_each_miss_as_the_shell_word_typed() {
        let (_dir, found) = found(&["alpha"]);
        let error = select(&found, &values(&["gamma", "my app", "a\nb"])).unwrap_err();

        let error = error.error(&[], Path::new("/Users/dev"), 80);

        assert_eq!(
            error.to_string(),
            r"no repository matches gamma, 'my app' and 'a\nb'"
        );
    }
}
