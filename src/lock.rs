use std::fs::{self, File, TryLockError};
use std::path::Path;

use anyhow::{Context, Result, bail};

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
            bail!("another balai run is in progress. Wait for it to finish, then try again.")
        }
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("can't lock {}", path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_run_stops_while_the_first_holds_the_lock() {
        let home = tempfile::tempdir().unwrap();
        let _first = acquire(home.path()).unwrap();

        let error = format!("{:#}", acquire(home.path()).unwrap_err());

        assert!(error.contains("another balai run"), "{error}");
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
