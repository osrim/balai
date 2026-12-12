use std::cell::RefCell;
use std::ffi::{CStr, OsStr};
use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::{Listing, Seen};

const ATTR_CMN_ERROR: libc::attrgroup_t = 0x2000_0000;
const VREG: u32 = 1;
const VDIR: u32 = 2;

thread_local! {
    static BUFFER: RefCell<Vec<u8>> = RefCell::new(vec![0; 32 * 1024]);
}

/// `None` when the folder's file system cannot list in bulk.
pub(super) fn read_folder(folder: &Path, seen: &Seen) -> Option<Listing> {
    let mut listing = Listing::default();
    let Ok(handle) = File::open(folder) else {
        listing.size.is_lower_bound = true;
        return Some(listing);
    };
    // shortcut: a mount point reports the folder it covers, where lstat reports the mounted root.
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS
            | libc::ATTR_CMN_NAME
            | libc::ATTR_CMN_DEVID
            | libc::ATTR_CMN_OBJTYPE
            | libc::ATTR_CMN_FILEID
            | ATTR_CMN_ERROR,
        volattr: 0,
        dirattr: libc::ATTR_DIR_ALLOCSIZE,
        fileattr: libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE,
        forkattr: 0,
    };
    BUFFER.with_borrow_mut(|buffer| {
        let mut is_first_call = true;
        loop {
            // SAFETY: `handle` stays open for the call, and the kernel writes at most `buffer.len()` bytes.
            let count = unsafe {
                libc::getattrlistbulk(
                    handle.as_raw_fd(),
                    (&raw mut request).cast(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    0,
                )
            };
            let Ok(count) = usize::try_from(count) else {
                if is_first_call {
                    return None;
                }
                listing.size.is_lower_bound = true;
                break;
            };
            if count == 0 {
                break;
            }
            is_first_call = false;
            let mut rest = buffer.as_slice();
            for _ in 0..count {
                let Some((entry, after)) = split_entry(rest) else {
                    listing.size.is_lower_bound = true;
                    break;
                };
                rest = after;
                listing.add(folder, seen, parse(entry));
            }
        }
        Some(listing)
    })
}

/// Each entry leads with its length, which counts the length field itself.
fn split_entry(entries: &[u8]) -> Option<(&[u8], &[u8])> {
    let length = u32::from_ne_bytes(entries.get(..4)?.try_into().ok()?);
    entries.split_at_checked(usize::try_from(length).ok()?)
}

impl Listing {
    fn add(&mut self, folder: &Path, seen: &Seen, entry: Option<Entry>) {
        match entry {
            Some(Entry::File {
                key,
                links,
                allocated,
            }) => {
                if links <= 1 || seen.insert(key) {
                    self.size.bytes += allocated;
                }
            }
            Some(Entry::Folder {
                name,
                key,
                allocated,
            }) => {
                if seen.insert(key) {
                    self.size.bytes += allocated;
                    self.subfolders.push(name.to_owned());
                }
            }
            Some(Entry::Other { name }) => match fs::symlink_metadata(folder.join(name)) {
                Ok(metadata) => self.count(seen, name, &metadata),
                Err(_) => self.size.is_lower_bound = true,
            },
            None => self.size.is_lower_bound = true,
        }
    }
}

#[derive(Debug, PartialEq)]
enum Entry<'a> {
    File {
        key: (u64, u64),
        links: u32,
        allocated: u64,
    },
    Folder {
        name: &'a OsStr,
        key: (u64, u64),
        allocated: u64,
    },
    Other {
        name: &'a OsStr,
    },
}

/// `None` when the entry failed or is malformed, which makes the total a lower bound.
fn parse(entry: &[u8]) -> Option<Entry<'_>> {
    let mut fields = Fields { entry, at: 4 };
    let common = u32::from_ne_bytes(fields.take(true)?);
    let _volume = fields.take::<4>(true)?;
    let folder = u32::from_ne_bytes(fields.take(true)?);
    let file = u32::from_ne_bytes(fields.take(true)?);
    let _fork = fields.take::<4>(true)?;
    if common & ATTR_CMN_ERROR != 0 && u32::from_ne_bytes(fields.take(true)?) != 0 {
        return None;
    }
    if common & libc::ATTR_CMN_NAME == 0 {
        return None;
    }
    let name = fields.name()?;
    // Sign-extends like `MetadataExt::dev`, so keys match the root's lstat.
    let device = fields
        .take(common & libc::ATTR_CMN_DEVID != 0)
        .map(|bytes| i32::from_ne_bytes(bytes) as u64);
    let kind = fields
        .take(common & libc::ATTR_CMN_OBJTYPE != 0)
        .map(u32::from_ne_bytes);
    let inode = fields
        .take(common & libc::ATTR_CMN_FILEID != 0)
        .map(u64::from_ne_bytes);
    let folder_allocated = fields.size(folder & libc::ATTR_DIR_ALLOCSIZE != 0);
    let links = fields
        .take(file & libc::ATTR_FILE_LINKCOUNT != 0)
        .map(u32::from_ne_bytes);
    let file_allocated = fields.size(file & libc::ATTR_FILE_ALLOCSIZE != 0);
    let known = match (kind, device.zip(inode)) {
        (Some(VREG), Some(key)) => {
            links
                .zip(file_allocated)
                .map(|(links, allocated)| Entry::File {
                    key,
                    links,
                    allocated,
                })
        }
        (Some(VDIR), Some(key)) => folder_allocated.map(|allocated| Entry::Folder {
            name,
            key,
            allocated,
        }),
        _ => None,
    };
    Some(known.unwrap_or(Entry::Other { name }))
}

/// Reads the attributes getattrlist(2) packs in bit order, skipping those not returned.
struct Fields<'a> {
    entry: &'a [u8],
    at: usize,
}

impl<'a> Fields<'a> {
    fn take<const N: usize>(&mut self, returned: bool) -> Option<[u8; N]> {
        if !returned {
            return None;
        }
        let bytes = self.entry.get(self.at..self.at.checked_add(N)?)?;
        self.at += N;
        bytes.try_into().ok()
    }

    fn size(&mut self, returned: bool) -> Option<u64> {
        u64::try_from(i64::from_ne_bytes(self.take(returned)?)).ok()
    }

    /// An attrreference: an offset from itself and a length, to a NUL-terminated name.
    fn name(&mut self) -> Option<&'a OsStr> {
        let reference = self.at;
        let offset = usize::try_from(i32::from_ne_bytes(self.take(true)?)).ok()?;
        let length = usize::try_from(u32::from_ne_bytes(self.take(true)?)).ok()?;
        let start = reference.checked_add(offset)?;
        let data = self.entry.get(start..start.checked_add(length)?)?;
        let name = CStr::from_bytes_until_nul(data).ok()?.to_bytes();
        (!name.is_empty()).then(|| OsStr::from_bytes(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lays out one entry as getattrlistbulk(2) and its example struct describe it.
    fn entry(returned: [u32; 5], error: Option<u32>, name: &[u8], fields: &[&[u8]]) -> Vec<u8> {
        let mut bytes = vec![0; 4];
        for group in returned {
            bytes.extend(group.to_ne_bytes());
        }
        if let Some(error) = error {
            bytes.extend(error.to_ne_bytes());
        }
        let reference = bytes.len();
        bytes.extend([0; 8]);
        for field in fields {
            bytes.extend(*field);
        }
        let data = bytes.len();
        bytes.extend(name);
        bytes.push(0);
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        let offset = i32::try_from(data - reference).unwrap();
        let length = u32::try_from(name.len() + 1).unwrap();
        bytes[reference..reference + 4].copy_from_slice(&offset.to_ne_bytes());
        bytes[reference + 4..reference + 8].copy_from_slice(&length.to_ne_bytes());
        let total = u32::try_from(bytes.len()).unwrap();
        bytes[..4].copy_from_slice(&total.to_ne_bytes());
        bytes
    }

    const COMMON: u32 = libc::ATTR_CMN_RETURNED_ATTRS
        | libc::ATTR_CMN_NAME
        | libc::ATTR_CMN_DEVID
        | libc::ATTR_CMN_OBJTYPE
        | libc::ATTR_CMN_FILEID;
    const FILE: u32 = libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE;

    fn file_entry(error: Option<u32>) -> Vec<u8> {
        let common = COMMON | error.map_or(0, |_| ATTR_CMN_ERROR);
        let fields: [&[u8]; 5] = [
            &7i32.to_ne_bytes(),
            &VREG.to_ne_bytes(),
            &42u64.to_ne_bytes(),
            &2u32.to_ne_bytes(),
            &4096i64.to_ne_bytes(),
        ];
        entry([common, 0, 0, FILE, 0], error, b"a.js", &fields)
    }

    #[test]
    fn reads_a_file() {
        assert_eq!(
            parse(&file_entry(None)),
            Some(Entry::File {
                key: (7, 42),
                links: 2,
                allocated: 4096
            })
        );
    }

    #[test]
    fn reads_the_error_right_after_the_returned_attributes() {
        assert_eq!(parse(&file_entry(Some(0))), parse(&file_entry(None)));
        assert_eq!(parse(&file_entry(Some(libc::EACCES as u32))), None);
    }

    #[test]
    fn reads_a_folder_with_its_name_and_own_size() {
        let fields: [&[u8]; 4] = [
            &(-3i32).to_ne_bytes(),
            &VDIR.to_ne_bytes(),
            &9u64.to_ne_bytes(),
            &8192i64.to_ne_bytes(),
        ];
        let bytes = entry(
            [COMMON, 0, libc::ATTR_DIR_ALLOCSIZE, 0, 0],
            None,
            "名前\nx".as_bytes(),
            &fields,
        );

        assert_eq!(
            parse(&bytes),
            Some(Entry::Folder {
                name: OsStr::new("名前\nx"),
                key: (-3i32 as u64, 9),
                allocated: 8192
            })
        );
    }

    #[test]
    fn leaves_an_entry_without_an_attribute_to_lstat() {
        let fields: [&[u8]; 2] = [&7i32.to_ne_bytes(), &VREG.to_ne_bytes()];
        let bytes = entry(
            [COMMON & !libc::ATTR_CMN_FILEID, 0, 0, 0, 0],
            None,
            b"fifo",
            &fields,
        );

        assert_eq!(
            parse(&bytes),
            Some(Entry::Other {
                name: OsStr::new("fifo")
            })
        );
    }

    #[test]
    fn rejects_a_truncated_entry() {
        let bytes = file_entry(None);
        let name_end = bytes.windows(5).position(|w| w == b"a.js\0").unwrap() + 5;

        for length in 0..name_end {
            assert_eq!(parse(&bytes[..length]), None, "{length}");
        }
    }
}
