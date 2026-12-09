use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub const OUTSIDE_HOME: &str = "outside your home folder";

pub fn removable(path: &Path, home: &Path) -> Result<PathBuf> {
    let home = home
        .canonicalize()
        .with_context(|| format!("can't resolve your home folder {}", home.display()))?;
    let resolved = path
        .canonicalize()
        .with_context(|| format!("can't resolve {}", path.display()))?;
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
    fn allows_a_folder_when_home_is_reached_through_a_symlink() {
        let dirs = dirs();
        let home_link = dirs.outside.join("home-link");
        symlink(&dirs.home, &home_link).unwrap();
        let path = dirs.home.join("work/feature");

        assert_eq!(removable(&path, &home_link).unwrap(), path);
    }
}
