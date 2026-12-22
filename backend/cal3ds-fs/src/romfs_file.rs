// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `kernel-mii-romfs`: Mii data structures and in-memory RomFS lookup.
//!
//! One file of a RomFS in memory (`core/hle/romfs.cpp`), for services that read shared resources.

/// "No such entry" in the metadata tables.
const NONE: u32 = u32::MAX;

/// Sizes of the entries, which their names follow.
const DIR_ENTRY: usize = 0x18;
const FILE_ENTRY: usize = 0x20;

/// The file at `path`, given by component from the root. `romfs` is a level 3 image: it starts with the header of the
/// tables, without an IVFC hash tree before it.
///
/// Names must match exactly, case included. `None` if there is no such file, or if the image is damaged, where the C++
/// reads outside of it. An empty file is `Some(&[])`.
pub fn find<'a>(romfs: &'a [u8], path: &[&str]) -> Option<&'a [u8]> {
    let (file_name, dir_names) = path.split_last()?;
    let dir_table = romfs.get(read_u32(romfs, 0x0C)? as usize..)?;
    let file_table = romfs.get(read_u32(romfs, 0x1C)? as usize..)?;
    let data = romfs.get(read_u32(romfs, 0x24)? as usize..)?;

    let mut dir = dir_table;
    for name in dir_names {
        dir = find_sibling::<DIR_ENTRY>(dir_table, read_u32(dir, 0x08)?, name)?;
    }
    let file = find_sibling::<FILE_ENTRY>(file_table, read_u32(dir, 0x0C)?, file_name)?;
    let start = usize::try_from(read_u64(file, 0x08)?).ok()?;
    let length = usize::try_from(read_u64(file, 0x10)?).ok()?;
    data.get(start..start.checked_add(length)?)
}

/// Follows a chain of siblings from `offset` to the entry with this name. Directories and files both keep the next
/// sibling at 4 and the length of the name, in bytes, at the end of the entry.
fn find_sibling<'a, const ENTRY: usize>(table: &'a [u8], mut offset: u32, name: &str) -> Option<&'a [u8]> {
    // No chain is longer than the entries that fit, so a loop in a damaged image ends.
    for _ in 0..table.len() / ENTRY {
        if offset == NONE {
            return None;
        }
        let entry = table.get(offset as usize..)?;
        let name_length = read_u32(entry, ENTRY - 4)? as usize;
        let units = entry.get(ENTRY..)?.get(..name_length)?.as_chunks::<2>().0;
        if units.iter().map(|&unit| u16::from_le_bytes(unit)).eq(name.encode_utf16()) {
            return Some(entry);
        }
        offset = read_u32(entry, 0x04)?;
    }
    None
}

fn read_u32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*data.get(at..)?.first_chunk()?))
}
fn read_u64(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(*data.get(at..)?.first_chunk()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIRS: usize = 0x28;

    /// `next`, `child` and `file` are the links of the entry.
    fn dir(table: &mut Vec<u8>, next: u32, child: u32, file: u32, name: &str) -> u32 {
        let offset = table.len() as u32;
        push_words(table, &[0, next, child, file, NONE]);
        push_name(table, name);
        offset
    }
    fn file(table: &mut Vec<u8>, next: u32, start: u64, length: u64, name: &str) -> u32 {
        let offset = table.len() as u32;
        push_words(table, &[0, next]);
        table.extend(start.to_le_bytes());
        table.extend(length.to_le_bytes());
        push_words(table, &[NONE]);
        push_name(table, name);
        offset
    }
    fn push_words(table: &mut Vec<u8>, words: &[u32]) {
        table.extend(words.iter().flat_map(|word| word.to_le_bytes()));
    }
    fn push_name(table: &mut Vec<u8>, name: &str) {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        push_words(table, &[name.len() as u32]);
        table.extend(name);
        table.resize(table.len().next_multiple_of(4), 0);
    }
    fn image(dirs: &[u8], files: &[u8], data: &[u8]) -> Vec<u8> {
        let files_at = DIRS + dirs.len();
        let data_at = files_at + files.len();
        let mut image = Vec::new();
        // The hash tables are not read.
        push_words(&mut image, &[0x28, NONE, 0, DIRS as u32, dirs.len() as u32]);
        push_words(&mut image, &[NONE, 0, files_at as u32, files.len() as u32, data_at as u32]);
        [&image, dirs, files, data].concat()
    }

    /// `/first`, `/second`, `/a/same`, `/b/inner/same`, `/b/inner/empty` and `/b/日本😀`.
    fn sample() -> Vec<u8> {
        let mut files = Vec::new();
        let second = file(&mut files, NONE, 3, 4, "second");
        let first = file(&mut files, second, 0, 3, "first");
        let in_a = file(&mut files, NONE, 7, 2, "same");
        let empty = file(&mut files, NONE, 12, 0, "empty");
        let in_inner = file(&mut files, empty, 9, 3, "same");
        let unicode = file(&mut files, NONE, 1, 1, "日本😀");
        // The root is always at 0, so its links are known only from the sizes: 0x18, then 0x1A up to 0x1C.
        let mut dirs = Vec::new();
        dir(&mut dirs, NONE, 0x18, first, "");
        assert_eq!(dir(&mut dirs, 0x34, NONE, in_a, "a"), 0x18);
        assert_eq!(dir(&mut dirs, NONE, 0x50, unicode, "b"), 0x34);
        assert_eq!(dir(&mut dirs, NONE, NONE, in_inner, "inner"), 0x50);
        image(&dirs, &files, b"onetwo!aabbb")
    }

    #[test]
    fn finds_files_at_every_level() {
        let romfs = sample();
        assert_eq!(find(&romfs, &["first"]), Some(&b"one"[..]));
        assert_eq!(find(&romfs, &["second"]), Some(&b"two!"[..]));
        assert_eq!(find(&romfs, &["a", "same"]), Some(&b"aa"[..]));
        assert_eq!(find(&romfs, &["b", "inner", "same"]), Some(&b"bbb"[..]));
        assert_eq!(find(&romfs, &["b", "日本😀"]), Some(&b"n"[..]));
        assert_eq!(find(&romfs, &["b", "inner", "empty"]), Some(&[][..]));
    }

    #[test]
    fn a_missing_file_is_none() {
        let romfs = sample();
        let missing: [&[&str]; 11] = [
            &[],
            &["third"],
            &["firs"],
            &["first2"],
            &["First"], // exact case
            &["a"],     // a directory
            &["first", "same"],
            &["same"],
            &["a", "first"],
            &["inner", "same"], // not a child of the root
            &["", "first"],     // no step through a nameless directory
        ];
        for path in missing {
            assert_eq!(find(&romfs, path), None, "{path:?}");
        }
    }

    #[test]
    fn a_damaged_image_ends() {
        let romfs = sample();
        // The last bytes belong to /b/inner/same.
        for length in 0..romfs.len() {
            assert_eq!(find(&romfs[..length], &["b", "inner", "same"]), None, "{length}");
        }

        let mut dirs = Vec::new();
        dir(&mut dirs, NONE, 0x18, 0, "");
        dir(&mut dirs, 0x18, NONE, NONE, "a");
        let mut files = Vec::new();
        file(&mut files, 0, 0, u64::MAX, "loop");
        let romfs = image(&dirs, &files, b"x");
        assert_eq!(find(&romfs, &["other"]), None);
        assert_eq!(find(&romfs, &["other", "loop"]), None);
        assert_eq!(find(&romfs, &["loop"]), None, "longer than the image");
    }
}
