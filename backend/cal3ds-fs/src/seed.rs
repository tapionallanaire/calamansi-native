// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-title-formats`: CIA container, ticket, TMD, certificates, OTP and seed database.
//!
//! `seeddb.bin`: the seeds that titles of the shop need besides their key. A number of entries, zeros up to 0x10, then
//! for each entry the title id, the seed and eight bytes without a meaning, little endian.

use cal3ds_common::files::{self, UserDirs, UserPath};
use parking_lot::Mutex;
use std::path::PathBuf;

const HEADER_SIZE: usize = 0x10;
const ENTRY_SIZE: usize = 0x20;
type Entry = [u8; ENTRY_SIZE];

/// Each call reads the file, and some write it.
static FILE: Mutex<()> = Mutex::new(());

/// A second seed for a title is kept but never found, as in the C++.
pub fn add(dirs: &UserDirs, title_id: u64, seed: [u8; 16]) -> bool {
    let _file = FILE.lock();
    let Some(mut entries) = load(dirs) else { return false };
    let mut entry = [0; ENTRY_SIZE];
    entry[..8].copy_from_slice(&title_id.to_le_bytes());
    entry[8..24].copy_from_slice(&seed);
    entries.push(entry);
    save(dirs, &entries)
}
pub fn get(dirs: &UserDirs, title_id: u64) -> Option<[u8; 16]> {
    let _file = FILE.lock();
    let entries = load(dirs)?;
    entries[find(&entries, title_id)?][8..].first_chunk().copied()
}
/// Whether there was one. The first, if there are several.
pub fn delete(dirs: &UserDirs, title_id: u64) -> bool {
    let _file = FILE.lock();
    let Some(mut entries) = load(dirs) else { return false };
    let Some(index) = find(&entries, title_id) else { return false };
    entries.remove(index);
    save(dirs, &entries);
    true
}
pub fn count(dirs: &UserDirs) -> u32 {
    let _file = FILE.lock();
    load(dirs).map_or(0, |entries| entries.len() as u32)
}

fn path(dirs: &UserDirs) -> PathBuf {
    dirs.get(UserPath::SysData).join("seeddb.bin")
}
fn find(entries: &[Entry], title_id: u64) -> Option<usize> {
    entries.iter().position(|entry| entry.starts_with(&title_id.to_le_bytes()))
}
/// Makes an empty database if there is none. `None` if it cannot be read or ends too early.
fn load(dirs: &UserDirs) -> Option<Vec<Entry>> {
    let path = path(dirs);
    if !files::exists(&path) {
        return save(dirs, &[]).then(Vec::new);
    }
    let data = files::read(&path).inspect_err(|error| log::error!("Failed to read seed database: {error}")).ok()?;
    let entries = parse(&data);
    if entries.is_none() {
        log::error!("The seed database is cut off");
    }
    entries
}
fn parse(data: &[u8]) -> Option<Vec<Entry>> {
    let count = u32::from_le_bytes(*data.first_chunk()?) as usize;
    let (entries, rest) = data.get(HEADER_SIZE..).unwrap_or_default().as_chunks();
    let mut entries = entries.to_vec();
    // The C++ minds only if a field of the last entry is missing altogether.
    if rest.len() > ENTRY_SIZE - 8 {
        let mut last = [0; ENTRY_SIZE];
        last[..rest.len()].copy_from_slice(rest);
        entries.push(last);
    }
    (count <= entries.len()).then(|| {
        entries.truncate(count);
        entries
    })
}
fn save(dirs: &UserDirs, entries: &[Entry]) -> bool {
    let mut data = vec![0; HEADER_SIZE];
    data[..4].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    data.extend_from_slice(entries.as_flattened());
    files::write_atomic(&path(dirs), &data)
        .inspect_err(|error| log::error!("Failed to save seed database: {error}"))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> (Self, UserDirs) {
            let folder = std::env::temp_dir().join(format!("cal3ds-seed-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            (Self(folder.clone()), UserDirs::new(folder))
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn seeds_are_kept() {
        const TITLE: u64 = 0x0004_0000_0123_4567;
        let (_folder, dirs) = Folder::new("kept");
        // Looking makes the file.
        assert_eq!(get(&dirs, TITLE), None);
        assert_eq!(std::fs::read(path(&dirs)).unwrap(), [0; 0x10]);

        assert!(add(&dirs, TITLE, [1; 16]) && add(&dirs, 2, [2; 16]) && add(&dirs, TITLE, [3; 16]));
        let data = std::fs::read(path(&dirs)).unwrap();
        assert_eq!(data.len(), 0x10 + 3 * 0x20);
        assert_eq!(data[..0x10], [3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(data[0x10..0x18], [0x67, 0x45, 0x23, 0x01, 0, 0, 4, 0]);
        assert_eq!((&data[0x18..0x28], &data[0x28..0x30]), (&[1; 16][..], &[0; 8][..]));

        assert_eq!((count(&dirs), get(&dirs, TITLE), get(&dirs, 2)), (3, Some([1; 16]), Some([2; 16])));
        assert!(delete(&dirs, TITLE));
        assert_eq!(get(&dirs, TITLE), Some([3; 16]));
        assert!(delete(&dirs, TITLE) && !delete(&dirs, TITLE));
        assert_eq!((count(&dirs), get(&dirs, TITLE), get(&dirs, 2)), (1, None, Some([2; 16])));
    }

    #[test]
    fn damaged_files_are_left_alone() {
        let (_folder, dirs) = Folder::new("damaged");
        assert!(add(&dirs, 1, [1; 16]) && add(&dirs, 2, [2; 16]));
        let whole = std::fs::read(path(&dirs)).unwrap();
        for len in 0..whole.len() - 7 {
            std::fs::write(path(&dirs), &whole[..len]).unwrap();
            assert!(!add(&dirs, 3, [3; 16]) && !delete(&dirs, 1), "{len}");
            assert_eq!((get(&dirs, 1), count(&dirs)), (None, 0));
            assert_eq!(std::fs::read(path(&dirs)).unwrap(), whole[..len]);
        }
        // Cut off in the bytes without a meaning.
        std::fs::write(path(&dirs), &whole[..whole.len() - 7]).unwrap();
        assert_eq!((get(&dirs, 2), count(&dirs)), (Some([2; 16]), 2));
        // A count that does not fit, and more entries than the count says.
        std::fs::write(path(&dirs), [0xFF; 0x50]).unwrap();
        assert_eq!(count(&dirs), 0);
        let mut one = whole.clone();
        one[0] = 1;
        std::fs::write(path(&dirs), one).unwrap();
        assert_eq!((get(&dirs, 1), get(&dirs, 2), count(&dirs)), (Some([1; 16]), None, 1));
    }
}
