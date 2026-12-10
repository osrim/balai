use std::fs::{self, File, TryLockError};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::error::Hinted;

pub fn acquire(home: &Path) -> Result<File> {
    let dir = home.join("Library/Caches/balai");
    fs::create_dir_all(&dir).with_context(|| format!("can't create {}", dir.display()))?;
    let path = dir.join("run.lock");
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("can't open the lock file {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            bail!(Hinted::new(
                "another balai run is in progress",
                "wait for it to finish, then run balai clean again",
            ))
        }
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("can't lock {}", path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{assert_error_screen, plain_report};

    #[test]
    fn a_home_with_an_escape_sequence_is_escaped_in_the_lock_error() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home\x1b[2J");
        fs::create_dir_all(home.join("Library/Caches")).unwrap();
        fs::write(home.join("Library/Caches/balai"), "").unwrap();

        let shown = plain_report(&acquire(&home).unwrap_err());

        assert!(
            shown.starts_with(&format!(
                "error: can't create {}/home\\u{{1b}}[2J/Library/Caches/balai\n",
                dir.path().display()
            )),
            "{shown}"
        );
        assert!(!shown.contains('\x1b'), "{shown:?}");
    }

    #[test]
    fn a_second_run_stops_while_the_first_holds_the_lock() {
        let home = tempfile::tempdir().unwrap();
        let _first = acquire(home.path()).unwrap();

        let error = format!("{:#}", acquire(home.path()).unwrap_err());

        assert!(error.contains("another balai run"), "{error}");
    }

    #[test]
    fn a_held_lock_renders_as_screen_29() {
        let home = tempfile::tempdir().unwrap();
        let _first = acquire(home.path()).unwrap();

        let error = acquire(home.path()).unwrap_err();

        assert_error_screen("error-29-lock.txt", &error);
    }

    #[test]
    fn the_lock_is_free_again_once_the_first_run_ends() {
        let home = tempfile::tempdir().unwrap();
        let first = acquire(home.path()).unwrap();
        // A parallel test forking git shares this descriptor until exec, so drop alone may not release the lock.
        first.unlock().unwrap();
        drop(first);

        assert!(acquire(home.path()).is_ok());
    }

    #[test]
    fn the_lock_file_lives_in_the_caches_folder() {
        let home = tempfile::tempdir().unwrap();
        let _lock = acquire(home.path()).unwrap();

        assert!(home.path().join("Library/Caches/balai/run.lock").exists());
    }
}
