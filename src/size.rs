use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::iter::Sum;
use std::ops::Add;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub bytes: u64,
    pub is_lower_bound: bool,
}

impl Size {
    pub const ZERO: Self = Self {
        bytes: 0,
        is_lower_bound: false,
    };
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

pub fn measure(path: &Path) -> Size {
    let mut size = Size::ZERO;
    walk(path, &mut HashSet::new(), &mut size);
    size
}

fn walk(path: &Path, seen: &mut HashSet<(u64, u64)>, size: &mut Size) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        size.is_lower_bound = true;
        return;
    };
    if seen.insert((metadata.dev(), metadata.ino())) {
        size.bytes += metadata.blocks() * 512;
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

    #[test]
    fn measure_counts_nested_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("nested")).unwrap();
        fs::write(dir.path().join("nested/data"), vec![1u8; 100_000]).unwrap();

        let size = measure(dir.path());

        assert!(size.bytes >= 100_000, "{size:?}");
        assert!(!size.is_lower_bound);
    }

    #[test]
    fn measure_counts_a_hard_linked_file_once() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data"), vec![1u8; 100_000]).unwrap();
        let once = measure(dir.path()).bytes;
        fs::hard_link(dir.path().join("data"), dir.path().join("link")).unwrap();

        assert_eq!(measure(dir.path()).bytes, once);
    }

    #[test]
    fn measure_does_not_follow_symlinks() {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("data"), vec![1u8; 1_000_000]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        symlink(outside.path(), dir.path().join("link")).unwrap();

        assert!(measure(dir.path()).bytes < 1_000_000);
    }

    #[test]
    fn measure_is_a_lower_bound_when_a_folder_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("data"), "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let size = measure(dir.path());

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(size.is_lower_bound);
    }
}
