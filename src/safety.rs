use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub const OUTSIDE_HOME: &str = "outside your home folder";

pub fn removable(path: &Path, home: &Path) -> Result<PathBuf> {
    let resolved = path
        .canonicalize()
        .with_context(|| format!("can't resolve {}", path.display()))?;
    inside_home(resolved, home)
}

/// Resolves only the folder that holds `path`, so removing a symlink removes the link itself.
pub fn removable_entry(path: &Path, home: &Path) -> Result<PathBuf> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        bail!("can't resolve {}", path.display());
    };
    let folder = folder
        .canonicalize()
        .with_context(|| format!("can't resolve {}", path.display()))?;
    inside_home(folder.join(name), home)
}

fn inside_home(resolved: PathBuf, home: &Path) -> Result<PathBuf> {
    let home = home
        .canonicalize()
        .with_context(|| format!("can't resolve your home folder {}", home.display()))?;
    if resolved == home {
        bail!("refused to remove your home folder itself");
    }
    if !resolved.starts_with(&home) {
        bail!("refused to remove a path {OUTSIDE_HOME}");
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    struct Dirs {
        _dir: tempfile::TempDir,
        home: PathBuf,
        outside: PathBuf,
    }

    fn dirs() -> Dirs {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let outside = root.join("outside");
        fs::create_dir_all(home.join("work/feature")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        Dirs {
            _dir: dir,
            home,
            outside,
        }
    }

    fn refusal(path: &Path, home: &Path) -> String {
        format!("{:#}", removable(path, home).unwrap_err())
    }

    #[test]
    fn allows_a_folder_inside_home() {
        let dirs = dirs();
        let path = dirs.home.join("work/feature");

        assert_eq!(removable(&path, &dirs.home).unwrap(), path);
    }

    #[test]
    fn refuses_a_folder_outside_home() {
        let dirs = dirs();

        let error = refusal(&dirs.outside, &dirs.home);

        assert!(error.contains("outside your home folder"), "{error}");
    }

    #[test]
    fn refuses_home_itself() {
        let dirs = dirs();

        let error = refusal(&dirs.home.join("work/.."), &dirs.home);

        assert!(error.contains("home folder itself"), "{error}");
    }

    #[test]
    fn refuses_a_symlink_in_home_that_resolves_outside() {
        let dirs = dirs();
        let link = dirs.home.join("link");
        symlink(&dirs.outside, &link).unwrap();

        let error = refusal(&link, &dirs.home);

        assert!(error.contains("outside your home folder"), "{error}");
    }

    #[test]
    fn an_entry_that_is_a_symlink_resolves_to_the_link_not_its_target() {
        let dirs = dirs();
        let link = dirs.home.join("work/link");
        symlink(dirs.home.join("work/feature"), &link).unwrap();

        assert_eq!(removable_entry(&link, &dirs.home).unwrap(), link);
    }

    #[test]
    fn an_entry_whose_folder_resolves_outside_home_is_refused() {
        let dirs = dirs();
        fs::create_dir(dirs.outside.join("entry")).unwrap();
        symlink(&dirs.outside, dirs.home.join("elsewhere")).unwrap();

        let error = format!(
            "{:#}",
            removable_entry(&dirs.home.join("elsewhere/entry"), &dirs.home).unwrap_err()
        );

        assert!(error.contains("outside your home folder"), "{error}");
    }

    #[test]
    fn an_entry_that_names_home_is_refused() {
        let dirs = dirs();

        let error = format!(
            "{:#}",
            removable_entry(&dirs.home.join("work/.."), &dirs.home).unwrap_err()
        );

        assert!(error.contains("can't resolve"), "{error}");
    }

    #[test]
    fn allows_a_folder_when_home_is_reached_through_a_symlink() {
        let dirs = dirs();
        let home_link = dirs.outside.join("home-link");
        symlink(&dirs.home, &home_link).unwrap();
        let path = dirs.home.join("work/feature");

        assert_eq!(removable(&path, &home_link).unwrap(), path);
    }
}
