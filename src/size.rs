use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, Metadata};
use std::iter::Sum;
use std::ops::Add;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, mpsc};
use std::thread;

use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
mod bulk;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Size {
    pub bytes: u64,
    pub is_lower_bound: bool,
}

impl Size {
    pub const ZERO: Self = Self {
        bytes: 0,
        is_lower_bound: false,
    };
    /// What a target lists or frees without a size, such as a command target.
    pub const UNKNOWN: Self = Self {
        bytes: 0,
        is_lower_bound: true,
    };

    /// The bytes it measured, as an outcome prints them with no "at least"; `None` when it
    /// measured none of an unknown amount.
    pub fn measured(self) -> Option<Self> {
        (self != Self::UNKNOWN).then_some(Self {
            is_lower_bound: false,
            ..self
        })
    }
}

impl Add for Size {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            bytes: self.bytes + other.bytes,
            is_lower_bound: self.is_lower_bound || other.is_lower_bound,
        }
    }
}

impl Sum for Size {
    fn sum<I: Iterator<Item = Self>>(sizes: I) -> Self {
        sizes.fold(Self::ZERO, Add::add)
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const UNITS: [&str; 5] = ["kB", "MB", "GB", "TB", "PB"];
        if self.is_lower_bound {
            f.write_str("at least ")?;
        }
        if self.bytes < 1000 {
            return write!(f, "{} B", self.bytes);
        }
        let mut value = self.bytes as f64 / 1000.0;
        let mut unit = 0;
        while value >= 999.95 && unit < UNITS.len() - 1 {
            value /= 1000.0;
            unit += 1;
        }
        write!(f, "{value:.1} {}", UNITS[unit])
    }
}

const WORKERS: usize = 4;

/// Calls `finished` with a worktree's index as soon as its walk completes.
pub fn measure_each(worktrees: &[&Path], mut finished: impl FnMut(usize)) -> Vec<Size> {
    let seen: Vec<Seen> = worktrees.iter().map(|_| Seen::default()).collect();
    let mut queue = Queue {
        batches: Vec::new(),
        sizes: vec![Size::ZERO; worktrees.len()],
        pending: vec![0; worktrees.len()],
        busy: 0,
    };
    // Workers take the last batch first, so the first worktree is read first.
    for (index, worktree) in worktrees.iter().enumerate().rev() {
        let root = read_root(worktree, &seen[index]);
        queue.sizes[index] = root.size;
        queue.push(index, worktree, root.subfolders);
    }
    for (index, pending) in queue.pending.iter().enumerate() {
        if *pending == 0 {
            finished(index);
        }
    }
    let pool = Pool {
        queue: Mutex::new(queue),
        ready: Condvar::new(),
    };
    let (done, finishing) = mpsc::channel();
    thread::scope(|scope| {
        let spawned = (0..WORKERS)
            .filter(|_| {
                let (pool, seen, done) = (&pool, &seen, done.clone());
                thread::Builder::new()
                    .spawn_scoped(scope, move || pool.work(seen, &done))
                    .is_ok()
            })
            .count();
        if spawned == 0 {
            pool.work(&seen, &done);
        }
        drop(done);
        finishing.iter().for_each(&mut finished);
    });
    pool.queue.into_inner().unwrap().sizes
}

struct Queue {
    batches: Vec<Batch>,
    sizes: Vec<Size>,
    pending: Vec<usize>,
    busy: usize,
}

struct Batch {
    worktree: usize,
    parent: PathBuf,
    names: Vec<OsString>,
}

impl Queue {
    fn push(&mut self, worktree: usize, parent: &Path, names: Vec<OsString>) {
        if names.is_empty() {
            return;
        }
        self.pending[worktree] += names.len();
        self.batches.push(Batch {
            worktree,
            parent: parent.to_owned(),
            names,
        });
    }

    fn pop(&mut self) -> Option<(usize, PathBuf)> {
        let batch = self.batches.last_mut()?;
        let name = batch.names.pop()?;
        let folder = (batch.worktree, batch.parent.join(name));
        if batch.names.is_empty() {
            self.batches.pop();
        }
        Some(folder)
    }
}

struct Pool {
    queue: Mutex<Queue>,
    ready: Condvar,
}

impl Pool {
    fn work(&self, seen: &[Seen], done: &mpsc::Sender<usize>) {
        while let Some((index, folder)) = self.next() {
            let listing = read_folder(&folder, &seen[index]);
            let mut queue = self.queue.lock().unwrap();
            queue.sizes[index] = queue.sizes[index] + listing.size;
            queue.push(index, &folder, listing.subfolders);
            queue.pending[index] -= 1;
            if queue.pending[index] == 0 {
                seen[index].forget();
                let _ = done.send(index);
            }
            queue.busy -= 1;
            self.ready.notify_all();
        }
    }

    fn next(&self) -> Option<(usize, PathBuf)> {
        let mut queue = self.queue.lock().unwrap();
        loop {
            if let Some(folder) = queue.pop() {
                queue.busy += 1;
                return Some(folder);
            }
            if queue.busy == 0 {
                return None;
            }
            queue = self.ready.wait(queue).unwrap();
        }
    }
}

#[derive(Default)]
struct Listing {
    size: Size,
    subfolders: Vec<OsString>,
}

fn read_root(worktree: &Path, seen: &Seen) -> Listing {
    let Ok(metadata) = fs::symlink_metadata(worktree) else {
        return Listing {
            size: Size {
                bytes: 0,
                is_lower_bound: true,
            },
            subfolders: Vec::new(),
        };
    };
    seen.first_sight(&metadata);
    let mut listing = if metadata.is_dir() {
        read_folder(worktree, seen)
    } else {
        Listing::default()
    };
    listing.size.bytes += allocated(&metadata);
    listing
}

fn read_folder(folder: &Path, seen: &Seen) -> Listing {
    #[cfg(target_os = "macos")]
    if let Some(listing) = bulk::read_folder(folder, seen) {
        return listing;
    }
    read_folder_by_entry(folder, seen)
}

fn read_folder_by_entry(folder: &Path, seen: &Seen) -> Listing {
    let mut listing = Listing::default();
    let Ok(entries) = fs::read_dir(folder) else {
        listing.size.is_lower_bound = true;
        return listing;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            listing.size.is_lower_bound = true;
            continue;
        };
        let Ok(metadata) = entry.metadata() else {
            listing.size.is_lower_bound = true;
            continue;
        };
        listing.count(seen, &entry.file_name(), &metadata);
    }
    listing
}

impl Listing {
    fn count(&mut self, seen: &Seen, name: &OsStr, metadata: &Metadata) {
        if !seen.first_sight(metadata) {
            return;
        }
        self.size.bytes += allocated(metadata);
        if metadata.is_dir() {
            self.subfolders.push(name.to_owned());
        }
    }
}

pub fn allocated(metadata: &Metadata) -> u64 {
    metadata.blocks() * 512
}

/// A folder can repeat through an alias such as a firmlink.
#[derive(Default)]
pub struct Seen(Mutex<HashSet<(u64, u64)>>);

impl Seen {
    pub fn first_sight(&self, metadata: &Metadata) -> bool {
        let may_repeat = metadata.is_dir() || metadata.nlink() > 1;
        !may_repeat || self.insert((metadata.dev(), metadata.ino()))
    }

    fn insert(&self, key: (u64, u64)) -> bool {
        self.0.lock().unwrap().insert(key)
    }

    fn forget(&self) {
        *self.0.lock().unwrap() = HashSet::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn exact(bytes: u64) -> Size {
        Size {
            bytes,
            is_lower_bound: false,
        }
    }

    #[test]
    fn shows_bytes_below_a_kilobyte() {
        assert_eq!(exact(999).to_string(), "999 B");
    }

    #[test]
    fn shows_decimal_units_with_one_decimal() {
        assert_eq!(exact(1_000).to_string(), "1.0 kB");
        assert_eq!(exact(12_345_678).to_string(), "12.3 MB");
        assert_eq!(exact(999_960).to_string(), "1.0 MB");
        assert_eq!(exact(2_500_000_000).to_string(), "2.5 GB");
    }

    #[test]
    fn marks_a_lower_bound() {
        let size = Size {
            bytes: 4_096,
            is_lower_bound: true,
        };

        assert_eq!(size.to_string(), "at least 4.1 kB");
    }

    #[test]
    fn a_sum_is_a_lower_bound_when_any_part_is() {
        let total: Size = [
            exact(1),
            Size {
                bytes: 2,
                is_lower_bound: true,
            },
        ]
        .into_iter()
        .sum();

        assert_eq!(
            total,
            Size {
                bytes: 3,
                is_lower_bound: true
            }
        );
    }

    fn measure(path: &Path) -> Size {
        measure_each(&[path], drop)[0]
    }

    fn serial(path: &Path) -> Size {
        fn walk(path: &Path, seen: &mut HashSet<(u64, u64)>, size: &mut Size) {
            let Ok(metadata) = fs::symlink_metadata(path) else {
                size.is_lower_bound = true;
                return;
            };
            if seen.insert((metadata.dev(), metadata.ino())) {
                size.bytes += allocated(&metadata);
            }
            if !metadata.is_dir() {
                return;
            }
            let Ok(entries) = fs::read_dir(path) else {
                size.is_lower_bound = true;
                return;
            };
            for entry in entries {
                match entry {
                    Ok(entry) => walk(&entry.path(), seen, size),
                    Err(_) => size.is_lower_bound = true,
                }
            }
        }
        let mut size = Size::ZERO;
        walk(path, &mut HashSet::new(), &mut size);
        size
    }

    fn wide_tree(root: &Path) {
        for folder in 0..20 {
            let folder = root.join(format!("package-{folder}/lib"));
            fs::create_dir_all(&folder).unwrap();
            for file in 0..20 {
                fs::write(folder.join(format!("{file}.js")), vec![1u8; 3_000]).unwrap();
            }
        }
    }

    #[test]
    fn counts_nested_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("nested")).unwrap();
        fs::write(dir.path().join("nested/data"), vec![1u8; 100_000]).unwrap();

        let size = measure(dir.path());

        assert!(size.bytes >= 100_000, "{size:?}");
        assert!(!size.is_lower_bound);
    }

    #[test]
    fn matches_the_serial_walk_on_an_ordinary_tree() {
        let dir = tempfile::tempdir().unwrap();
        wide_tree(dir.path());

        assert_eq!(measure(dir.path()), serial(dir.path()));
    }

    #[test]
    fn counts_a_file_hard_linked_across_folders_once() {
        let dir = tempfile::tempdir().unwrap();
        wide_tree(dir.path());
        fs::write(dir.path().join("package-0/data"), vec![1u8; 100_000]).unwrap();
        let once = measure(dir.path()).bytes;
        for folder in 1..20 {
            fs::hard_link(
                dir.path().join("package-0/data"),
                dir.path().join(format!("package-{folder}/lib/data")),
            )
            .unwrap();
        }

        assert_eq!(measure(dir.path()).bytes, once);
        assert_eq!(measure(dir.path()), serial(dir.path()));
    }

    #[test]
    fn counts_the_allocated_blocks_of_a_sparse_file() {
        let dir = tempfile::tempdir().unwrap();
        let sparse = fs::File::create(dir.path().join("sparse")).unwrap();
        sparse.set_len(16 * 1024 * 1024).unwrap();

        let size = measure(dir.path());

        assert!(size.bytes < 1024 * 1024, "{size:?}");
        assert_eq!(size, serial(dir.path()));
    }

    #[test]
    fn does_not_follow_symlinks() {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("data"), vec![1u8; 1_000_000]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        symlink(outside.path(), dir.path().join("link")).unwrap();
        symlink(dir.path(), dir.path().join("loop")).unwrap();

        let size = measure(dir.path());

        assert!(size.bytes < 1_000_000, "{size:?}");
        assert_eq!(size, serial(dir.path()));
    }

    #[test]
    fn is_a_lower_bound_when_a_folder_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        wide_tree(dir.path());
        let locked = dir.path().join("package-3");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let size = measure(dir.path());
        let expected = serial(dir.path());

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(size.is_lower_bound);
        assert_eq!(size, expected);
    }

    #[cfg(target_os = "macos")]
    mod bulk_reads {
        use super::*;

        fn run(command: &str, args: &[&OsStr]) {
            let status = std::process::Command::new(command)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "{command}");
        }

        /// The shapes a bulk read reports differently from lstat, or not at all.
        fn special_tree(root: &Path) {
            wide_tree(root);
            let data = root.join("package-0/data");
            fs::write(&data, vec![1u8; 100_000]).unwrap();
            fs::hard_link(&data, root.join("package-1/lib/data")).unwrap();
            fs::hard_link(&data, root.join("data")).unwrap();
            symlink(&data, root.join("file-link")).unwrap();
            symlink(root.join("package-2"), root.join("folder-link")).unwrap();
            symlink("missing", root.join("dangling")).unwrap();
            symlink(root, root.join("loop")).unwrap();
            run("mkfifo", &[root.join("fifo").as_os_str()]);
            fs::write(root.join("new\nline"), vec![1u8; 5_000]).unwrap();
            fs::write(root.join("x".repeat(255)), vec![1u8; 7_000]).unwrap();
            fs::write(root.join("caf\u{e9}"), "composed").unwrap();
            fs::write(root.join("cafe\u{301}"), "decomposed").unwrap();
            fs::create_dir_all(root.join("名前/empty")).unwrap();
            fs::write(root.join("名前/ünïcödé"), vec![1u8; 9_000]).unwrap();
            compressed_file(&root.join("compressed.txt"));
            run(
                "cp",
                &[
                    "-c".as_ref(),
                    data.as_os_str(),
                    root.join("clone").as_os_str(),
                ],
            );
            let fork = "r".repeat(20_000);
            run(
                "xattr",
                &[
                    "-w".as_ref(),
                    "com.apple.ResourceFork".as_ref(),
                    fork.as_ref(),
                    data.as_os_str(),
                ],
            );
        }

        /// Writes the decmpfs attribute by hand, because `ditto --hfsCompression` no longer compresses.
        fn compressed_file(path: &Path) {
            let content = "compress me ".repeat(300);
            let mut decmpfs = b"fpmc".to_vec();
            decmpfs.extend(3u32.to_le_bytes()); // the content sits in the attribute
            decmpfs.extend((content.len() as u64).to_le_bytes());
            decmpfs.push(0xff); // the content that follows is stored as is
            decmpfs.extend(content.as_bytes());
            let hex: String = decmpfs.iter().map(|byte| format!("{byte:02x}")).collect();
            fs::File::create(path).unwrap();
            run(
                "xattr",
                &[
                    "-wx".as_ref(),
                    "com.apple.decmpfs".as_ref(),
                    hex.as_ref(),
                    path.as_os_str(),
                ],
            );
            run("chflags", &["compressed".as_ref(), path.as_os_str()]);

            let metadata = fs::symlink_metadata(path).unwrap();
            assert_ne!(
                std::os::macos::fs::MetadataExt::st_flags(&metadata) & libc::UF_COMPRESSED,
                0
            );
            assert_eq!(fs::read_to_string(path).unwrap(), content);
        }

        fn walk(root: &Path, read: impl Fn(&Path, &Seen) -> Listing) -> Size {
            let seen = Seen::default();
            let mut size = Size::ZERO;
            let mut folders = vec![root.to_owned()];
            while let Some(folder) = folders.pop() {
                let listing = read(&folder, &seen);
                size = size + listing.size;
                folders.extend(listing.subfolders.iter().map(|name| folder.join(name)));
            }
            size
        }

        #[test]
        fn reads_folders_in_bulk_as_read_dir_does() {
            let dir = tempfile::tempdir().unwrap();
            special_tree(dir.path());
            let locked = dir.path().join("package-3");
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

            let in_bulk = walk(dir.path(), |folder, seen| {
                bulk::read_folder(folder, seen).unwrap()
            });
            let by_entry = walk(dir.path(), read_folder_by_entry);
            let measured = measure(dir.path());
            let expected = serial(dir.path());

            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(by_entry.is_lower_bound);
            assert_eq!(in_bulk, by_entry);
            assert_eq!(measured, expected);
        }
    }

    #[test]
    fn is_a_lower_bound_when_the_worktree_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");

        assert_eq!(
            measure(&gone),
            Size {
                bytes: 0,
                is_lower_bound: true
            }
        );
        assert_eq!(measure(&gone), serial(&gone));
    }

    #[test]
    fn is_a_lower_bound_when_a_queued_folder_disappears() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("nested")).unwrap();
        let seen = Seen::default();
        let root = read_folder(dir.path(), &seen);
        let nested = dir.path().join(&root.subfolders[0]);
        fs::remove_dir(&nested).unwrap();

        let nested = read_folder(&nested, &seen);

        assert!(nested.size.is_lower_bound);
        assert!(nested.subfolders.is_empty());
    }

    #[test]
    fn reads_a_folder_seen_twice_once() {
        let dir = tempfile::tempdir().unwrap();
        let folder = fs::symlink_metadata(dir.path()).unwrap();
        let seen = Seen::default();

        assert!(seen.first_sight(&folder));
        assert!(!seen.first_sight(&folder));
    }

    #[test]
    fn counts_a_file_with_one_name_every_time() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data"), "x").unwrap();
        let file = fs::symlink_metadata(dir.path().join("data")).unwrap();
        let seen = Seen::default();

        assert!(seen.first_sight(&file));
        assert!(seen.first_sight(&file));
    }

    #[test]
    fn measures_each_worktree_separately_in_order() {
        let small = tempfile::tempdir().unwrap();
        let large = tempfile::tempdir().unwrap();
        wide_tree(large.path());
        fs::hard_link(
            large.path().join("package-0/lib/0.js"),
            small.path().join("0.js"),
        )
        .unwrap();
        let worktrees = [large.path(), small.path(), large.path()];

        let sizes = measure_each(&worktrees, drop);

        let expected: Vec<Size> = worktrees.iter().map(|path| serial(path)).collect();
        assert_eq!(sizes, expected);
    }

    #[test]
    fn reports_each_finished_worktree_once() {
        let large = tempfile::tempdir().unwrap();
        wide_tree(large.path());
        let file = large.path().join("package-0/lib/0.js");
        let gone = large.path().join("gone");
        let worktrees = [large.path(), file.as_path(), gone.as_path(), large.path()];
        let mut finished = Vec::new();

        measure_each(&worktrees, |index| finished.push(index));

        finished.sort_unstable();
        assert_eq!(finished, [0, 1, 2, 3]);
    }

    #[test]
    fn forgets_the_folders_of_a_finished_worktree() {
        let dir = tempfile::tempdir().unwrap();
        wide_tree(dir.path());
        let seen = [Seen::default()];
        let root = read_root(dir.path(), &seen[0]);
        let mut queue = Queue {
            batches: Vec::new(),
            sizes: vec![root.size],
            pending: vec![0],
            busy: 0,
        };
        queue.push(0, dir.path(), root.subfolders);
        let pool = Pool {
            queue: Mutex::new(queue),
            ready: Condvar::new(),
        };
        let (done, _finishing) = mpsc::channel();

        pool.work(&seen, &done);

        assert_eq!(seen[0].0.lock().unwrap().capacity(), 0);
    }
}
