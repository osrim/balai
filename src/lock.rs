use std::fs::{self, File, TryLockError};
use std::path::Path;

use anyhow::{Context, Result};

use crate::error::Hinted;

pub const HELD: &str = "another balai run is in progress";

/// Takes the run lock; `None` when another run holds it.
pub fn acquire(home: &Path) -> Result<Option<File>> {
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
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("can't lock {}", path.display()))
        }
    }
}

/// Why a run that asks stops while another run holds the lock.
pub fn held() -> Hinted {
    Hinted::new(HELD, "wait for it to finish, then run balai clean again")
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

        assert!(acquire(home.path()).unwrap().is_none());
    }

    #[test]
    fn a_held_lock_renders_as_screen_29() {
        assert_error_screen("error-29-lock.txt", &held().into());
    }

    #[test]
    fn the_lock_is_free_again_once_the_first_run_ends() {
        let home = tempfile::tempdir().unwrap();
        let first = acquire(home.path()).unwrap().unwrap();
        // A parallel test forking git shares this descriptor until exec, so drop alone may not release the lock.
        first.unlock().unwrap();
        drop(first);

        assert!(acquire(home.path()).unwrap().is_some());
    }

    #[test]
    fn the_lock_file_lives_in_the_caches_folder() {
        let home = tempfile::tempdir().unwrap();
        let _lock = acquire(home.path()).unwrap();

        assert!(home.path().join("Library/Caches/balai/run.lock").exists());
    }
}
