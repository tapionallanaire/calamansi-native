//! RomFS, the read only filesystem holding a game's assets

use std::collections::HashSet;

use crate::reader::Reader;
use crate::FsError;

/// offsets into the RomFS image of the four metadata tables
#[derive(Debug, Clone, Copy)]
pub struct Level3Header {
    pub dir_hash_offset: u32,
    pub dir_hash_size: u32,
    pub dir_meta_offset: u32,
    pub dir_meta_size: u32,
    pub file_hash_offset: u32,
    pub file_hash_size: u32,
    pub file_meta_offset: u32,
    pub file_meta_size: u32,
    pub file_data_offset: u32,
}

/// marker the metadata tables use for "no such entry"
pub const INVALID: u32 = 0xFFFF_FFFF;

/// the most bytes a metadata table may claim. a game's tables are a few
/// MiB at most; a header claiming more is damage, and is not copied out.
const MAX_META_BYTES: u32 = 64 << 20;
/// the deepest a directory may sit under the root. games nest a handful
/// deep; the bound keeps recursive walkers (naga's all_files) off the end
/// of their stacks.
const MAX_DEPTH: usize = 128;
/// the smallest directory and file entries, with an empty name.
const DIR_ENTRY_MIN: usize = 0x18;
const FILE_ENTRY_MIN: usize = 0x20;

#[derive(Debug, Clone)]
pub struct DirEntry {
    pub parent: u32,
    pub next_sibling: u32,
    pub first_child: u32,
    pub first_file: u32,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub parent: u32,
    pub next_sibling: u32,
    /// offset from the start of the file data region
    pub data_offset: u64,
    pub data_size: u64,
    pub name: String,
}

/// a parsed RomFS
#[derive(Debug, Clone)]
pub struct RomFs {
    /// offset of the level 3 image from the start of the backing file
    pub base: u64,
    pub header: Level3Header,
    dir_meta: Vec<u8>,
    file_meta: Vec<u8>,
}

impl RomFs {
    /// walks the IVFC header to find where the level 3 image (the actual dir tree) starts, relative to the IVFC header
    pub fn level3_offset(data: &[u8]) -> Result<u64, FsError> {
        let r = Reader::new(data);
        r.magic(0x00, b"IVFC")?;
        if r.u32(0x04)? != 0x0001_0000 {
            return Err(FsError::BadRomFs("unexpected IVFC version"));
        }
        let master_hash_size = r.u32(0x08)? as u64;
        // levels start at 0x0C w/ a 0x18 stride, +0x10 in a level is its block size as a power of two
        let lvl3_block_log2 = r.u32(0x0C + 2 * 0x18 + 0x10)?;
        if lvl3_block_log2 > 31 {
            return Err(FsError::BadRomFs("absurd level 3 block size"));
        }
        Ok(align_up(0x60 + master_hash_size, 1u64 << lvl3_block_log2))
    }

    /// data is the whole backing image, romfs_offset points at the IVFC header inside it
    pub fn parse(data: &[u8], romfs_offset: u64) -> Result<RomFs, FsError> {
        let ivfc = Reader::new(data).at(romfs_offset as usize)?;
        let level3_rel = Self::level3_offset(ivfc.bytes(0, ivfc.len().min(0x1000))?)?;
        Self::parse_level3(data, romfs_offset + level3_rel)
    }

    /// parses an image that's already the level 3 dir structure, w/ no IVFC hash tree in front of it
    pub fn parse_level3(data: &[u8], base: u64) -> Result<RomFs, FsError> {
        let r = Reader::new(data).at(base as usize)?;
        let header_len = r.u32(0x00)?;
        if header_len != 0x28 {
            return Err(FsError::BadRomFs("level 3 header is not 0x28 bytes"));
        }
        let header = Level3Header {
            dir_hash_offset: r.u32(0x04)?,
            dir_hash_size: r.u32(0x08)?,
            dir_meta_offset: r.u32(0x0C)?,
            dir_meta_size: r.u32(0x10)?,
            file_hash_offset: r.u32(0x14)?,
            file_hash_size: r.u32(0x18)?,
            file_meta_offset: r.u32(0x1C)?,
            file_meta_size: r.u32(0x20)?,
            file_data_offset: r.u32(0x24)?,
        };
        if header.dir_meta_size > MAX_META_BYTES || header.file_meta_size > MAX_META_BYTES {
            return Err(FsError::BadRomFs("a metadata table is impossibly large"));
        }

        let dir_meta = r
            .bytes(header.dir_meta_offset as usize, header.dir_meta_size as usize)?
            .to_vec();
        let file_meta = r
            .bytes(
                header.file_meta_offset as usize,
                header.file_meta_size as usize,
            )?
            .to_vec();

        let romfs = RomFs {
            base,
            header,
            dir_meta,
            file_meta,
        };
        romfs.validate()?;
        Ok(romfs)
    }

    /// checks that the tree hanging off the root is a tree: every entry it
    /// reaches lies in its table and is reached once, no deeper than
    /// MAX_DEPTH, and every file's data lies at an offset u64 can hold.
    /// subdirs, files and lookup rely on this to end, so a damaged dump is
    /// refused here, with where it is damaged, rather than walked forever.
    fn validate(&self) -> Result<(), FsError> {
        let bad = |problem: &'static str, offset: u32| FsError::BadRomFsEntry { problem, offset };
        let dir_budget = self.dir_meta.len() / DIR_ENTRY_MIN;
        let file_budget = self.file_meta.len() / FILE_ENTRY_MIN;
        let mut dirs_seen = HashSet::from([0u32]);
        let mut files_seen = HashSet::new();
        // the root's own sibling pointer is never followed, so it isn't checked
        let mut pending = vec![(0u32, 0usize)];
        while let Some((offset, depth)) = pending.pop() {
            let dir = self.dir_at(offset).map_err(|_| bad("a directory entry lies outside the directory table", offset))?;
            let mut cursor = dir.first_file;
            while cursor != INVALID {
                if !files_seen.insert(cursor) {
                    return Err(bad("a file entry is reached twice, the file chains loop", cursor));
                }
                let file = self.file_at(cursor).map_err(|_| bad("a file entry lies outside the file table", cursor))?;
                // entries that overlap each other could otherwise outnumber what the table holds
                if files_seen.len() > file_budget {
                    return Err(bad("more file entries than the file table holds", cursor));
                }
                file.data_offset
                    .checked_add(file.data_size)
                    .and_then(|end| end.checked_add(self.base + self.header.file_data_offset as u64))
                    .ok_or(bad("a file's data lies past any image", cursor))?;
                cursor = file.next_sibling;
            }
            let mut cursor = dir.first_child;
            while cursor != INVALID {
                if !dirs_seen.insert(cursor) {
                    return Err(bad("a directory entry is reached twice, the directory chains loop", cursor));
                }
                let child = self.dir_at(cursor).map_err(|_| bad("a directory entry lies outside the directory table", cursor))?;
                if dirs_seen.len() > dir_budget {
                    return Err(bad("more directory entries than the directory table holds", cursor));
                }
                if depth + 1 > MAX_DEPTH {
                    return Err(bad("directories nest impossibly deep", cursor));
                }
                pending.push((cursor, depth + 1));
                cursor = child.next_sibling;
            }
        }
        Ok(())
    }

    pub fn root(&self) -> Result<DirEntry, FsError> {
        self.dir_at(0)
    }

    pub fn dir_at(&self, offset: u32) -> Result<DirEntry, FsError> {
        let r = Reader::new(&self.dir_meta).at(offset as usize)?;
        let name_len = r.u32(0x14)? as usize;
        Ok(DirEntry {
            parent: r.u32(0x00)?,
            next_sibling: r.u32(0x04)?,
            first_child: r.u32(0x08)?,
            first_file: r.u32(0x0C)?,
            name: utf16_name(r.bytes(0x18, name_len)?),
        })
    }

    pub fn file_at(&self, offset: u32) -> Result<FileEntry, FsError> {
        let r = Reader::new(&self.file_meta).at(offset as usize)?;
        let name_len = r.u32(0x1C)? as usize;
        Ok(FileEntry {
            parent: r.u32(0x00)?,
            next_sibling: r.u32(0x04)?,
            data_offset: r.u64(0x08)?,
            data_size: r.u64(0x10)?,
            name: utf16_name(r.bytes(0x20, name_len)?),
        })
    }

    /// children of dir, as (offset, entry) pairs. parse checked every chain
    /// from the root ends inside the table, so these walks end and the
    /// breaks on a bad entry are never taken for a dir from root().
    pub fn subdirs(&self, dir: &DirEntry) -> Vec<(u32, DirEntry)> {
        let mut out = Vec::new();
        let mut cursor = dir.first_child;
        while cursor != INVALID {
            match self.dir_at(cursor) {
                Ok(e) => {
                    let next = e.next_sibling;
                    out.push((cursor, e));
                    cursor = next;
                }
                Err(_) => break,
            }
        }
        out
    }

    pub fn files(&self, dir: &DirEntry) -> Vec<(u32, FileEntry)> {
        let mut out = Vec::new();
        let mut cursor = dir.first_file;
        while cursor != INVALID {
            match self.file_at(cursor) {
                Ok(e) => {
                    let next = e.next_sibling;
                    out.push((cursor, e));
                    cursor = next;
                }
                Err(_) => break,
            }
        }
        out
    }

    /// resolves a / separated path to a file entry
    pub fn lookup(&self, path: &str) -> Result<FileEntry, FsError> {
        let mut dir = self.root()?;
        // an image's contents usually hang off a nameless dir under the root, not off the root itself,
        // and a path never spells that level out, so step thru it
        if let Some((_, nameless)) = self
            .subdirs(&dir)
            .into_iter()
            .find(|(_, d)| d.name.is_empty())
        {
            dir = nameless;
        }
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let Some(file_name) = parts.pop() else {
            return Err(FsError::PathNotFound(path.to_owned()));
        };
        for part in parts {
            let next = self
                .subdirs(&dir)
                .into_iter()
                .find(|(_, d)| d.name.eq_ignore_ascii_case(part))
                .map(|(_, d)| d);
            dir = next.ok_or_else(|| FsError::PathNotFound(path.to_owned()))?;
        }
        self.files(&dir)
            .into_iter()
            .find(|(_, f)| f.name.eq_ignore_ascii_case(file_name))
            .map(|(_, f)| f)
            .ok_or_else(|| FsError::PathNotFound(path.to_owned()))
    }

    /// absolute offset of a file's bytes in the backing image
    pub fn file_data_offset(&self, file: &FileEntry) -> u64 {
        self.base + self.header.file_data_offset as u64 + file.data_offset
    }

    /// the path of every file, as lookup and a mod's romfs folder spell them,
    /// without the nameless directory some images keep everything in.
    pub fn file_paths(&self) -> Result<Vec<String>, FsError> {
        let mut out = Vec::new();
        let mut pending = vec![(String::new(), self.root()?)];
        while let Some((prefix, dir)) = pending.pop() {
            out.extend(self.files(&dir).into_iter().map(|(_, file)| format!("{prefix}{}", file.name)));
            for (_, child) in self.subdirs(&dir) {
                let path = if child.name.is_empty() { prefix.clone() } else { format!("{prefix}{}/", child.name) };
                pending.push((path, child));
            }
        }
        Ok(out)
    }

    /// the files of this name in any folder, whatever its case.
    pub fn files_named(&self, name: &str) -> Vec<FileEntry> {
        let mut found = Vec::new();
        let mut stack = vec![0u32];
        while let Some(off) = stack.pop() {
            let Ok(dir) = self.dir_at(off) else { continue };
            found.extend(self.files(&dir).into_iter().map(|(_, file)| file).filter(|file| file.name.eq_ignore_ascii_case(name)));
            stack.extend(self.subdirs(&dir).into_iter().map(|(o, _)| o));
        }
        found
    }

    /// number of entries, for logging and sanity checks.
    pub fn count_entries(&self) -> (usize, usize) {
        let mut dirs = 0usize;
        let mut files = 0usize;
        let mut stack = vec![0u32];
        while let Some(off) = stack.pop() {
            let Ok(dir) = self.dir_at(off) else { continue };
            dirs += 1;
            files += self.files(&dir).len();
            stack.extend(self.subdirs(&dir).into_iter().map(|(o, _)| o));
        }
        (dirs, files)
    }
}

fn utf16_name(raw: &[u8]) -> String {
    let units: Vec<u16> = raw
        .as_chunks::<2>().0.iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

#[inline]
fn align_up(value: u64, align: u64) -> u64 {
    (value + align - 1) & !(align - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::romfs_build::{assemble, BuildFile};

    /// a level-3 image of a/x, a/y, b/z and top, as a game's tree.
    fn image() -> Vec<u8> {
        let files: Vec<BuildFile> = ["a/x", "a/y", "b/z", "top"].iter().map(|path| BuildFile { path: (*path).into(), data: vec![1, 2, 3] }).collect();
        assemble(&files, false)
    }

    /// the directory at path under the root, and its offset.
    fn dir(romfs: &RomFs, name: &str) -> (u32, DirEntry) {
        romfs.subdirs(&romfs.root().unwrap()).into_iter().find(|(_, d)| d.name == name).unwrap()
    }

    /// overwrites a u32 field of the entry at offset in a metadata table,
    /// whose offset is the header's field at table_field.
    fn patch(image: &mut [u8], table_field: usize, offset: u32, field: usize, value: u32) {
        let table = u32::from_le_bytes(image[table_field..table_field + 4].try_into().unwrap()) as usize;
        let at = table + offset as usize + field;
        image[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    const DIRS: usize = 0x0C;
    const FILES: usize = 0x1C;
    const SIBLING: usize = 0x04;
    const CHILD: usize = 0x08;

    fn problem(image: &[u8]) -> &'static str {
        match RomFs::parse_level3(image, 0) {
            Err(FsError::BadRomFsEntry { problem, .. }) => problem,
            Err(FsError::BadRomFs(problem)) => problem,
            other => panic!("parsed a damaged image: {other:?}"),
        }
    }

    #[test]
    fn a_sound_image_parses() {
        let romfs = RomFs::parse_level3(&image(), 0).unwrap();
        assert_eq!(romfs.count_entries(), (3, 4));
        assert_eq!(romfs.lookup("a/y").unwrap().data_size, 3);
    }

    #[test]
    fn a_directory_sibling_loop_is_refused() {
        let mut image = image();
        let romfs = RomFs::parse_level3(&image, 0).unwrap();
        let ((a, _), (b, _)) = (dir(&romfs, "a"), dir(&romfs, "b"));
        let (first, last) = if romfs.root().unwrap().first_child == a { (a, b) } else { (b, a) };
        patch(&mut image, DIRS, last, SIBLING, first);
        assert!(problem(&image).contains("loop"), "{}", problem(&image));
    }

    #[test]
    fn a_directory_child_loop_is_refused() {
        let mut image = image();
        let romfs = RomFs::parse_level3(&image, 0).unwrap();
        let (a, _) = dir(&romfs, "a");
        // a's child is the root, which holds a again
        patch(&mut image, DIRS, a, CHILD, 0);
        assert!(problem(&image).contains("loop"));
        patch(&mut image, DIRS, a, CHILD, a);
        assert!(problem(&image).contains("loop"));
    }

    #[test]
    fn a_file_sibling_loop_is_refused() {
        let mut image = image();
        let romfs = RomFs::parse_level3(&image, 0).unwrap();
        let (_, a) = dir(&romfs, "a");
        let files = romfs.files(&a);
        patch(&mut image, FILES, files[1].0, SIBLING, files[0].0);
        assert!(problem(&image).contains("loop"));
    }

    #[test]
    fn an_entry_past_its_table_is_refused() {
        let mut image = image();
        let romfs = RomFs::parse_level3(&image, 0).unwrap();
        let (a, a_entry) = dir(&romfs, "a");
        patch(&mut image, DIRS, a, CHILD, 0x00FF_FF00);
        assert!(problem(&image).contains("outside the directory table"));
        patch(&mut image, DIRS, a, CHILD, INVALID);
        patch(&mut image, FILES, a_entry.first_file, SIBLING, 0x00FF_FF00);
        assert!(problem(&image).contains("outside the file table"));
    }

    #[test]
    fn overlapping_entries_beyond_the_table_are_refused() {
        // eight files at the root, so the file table is the root's alone
        let files: Vec<BuildFile> = (0..8).map(|i| BuildFile { path: format!("f{i}"), data: vec![0] }).collect();
        let mut image = assemble(&files, false);
        let romfs = RomFs::parse_level3(&image, 0).unwrap();
        let table = romfs.header.file_meta_size;
        let start = romfs.header.file_meta_offset as usize;
        image[start..start + table as usize].fill(0);
        // the root's files chained 16 bytes apart: each entry's name length
        // is the next one's zero data offset, and its data size the next
        // one's parent and sibling, so every entry parses and none repeats,
        // yet there are more of them than the table holds
        patch(&mut image, DIRS, 0, 0x0C, 0);
        let mut at = 0;
        while at + 16 + FILE_ENTRY_MIN as u32 <= table {
            patch(&mut image, FILES, at, SIBLING, at + 16);
            at += 16;
        }
        patch(&mut image, FILES, at, SIBLING, INVALID);
        assert!(at / 16 + 1 > table / FILE_ENTRY_MIN as u32);
        let problem = problem(&image);
        assert!(problem.contains("more file entries"), "{problem}");
    }

    #[test]
    fn absurd_sizes_are_refused() {
        let mut image = image();
        image[0x10..0x14].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(problem(&image).contains("impossibly large"));

        let mut image = self::image();
        let romfs = RomFs::parse_level3(&image, 0).unwrap();
        let top = romfs.root().unwrap().first_file;
        // data_size, the u64 at 0x10 of the entry
        patch(&mut image, FILES, top, 0x10, u32::MAX);
        patch(&mut image, FILES, top, 0x14, u32::MAX);
        assert!(problem(&image).contains("past any image"));
    }

    #[test]
    fn every_file_is_listed_by_its_path() {
        let files = ["top.bin", "Course/Gsfc_RainbowRoad.szs", "a/0/1"].map(|path| BuildFile { path: path.to_owned(), data: vec![0] });
        let mut paths = RomFs::parse_level3(&assemble(&files, false), 0).unwrap().file_paths().unwrap();
        paths.sort();
        assert_eq!(paths, ["Course/Gsfc_RainbowRoad.szs", "a/0/1", "top.bin"]);
    }

    #[test]
    fn nesting_past_the_bound_is_refused() {
        let deep = vec!["d"; MAX_DEPTH + 1].join("/") + "/f";
        let image = assemble(&[BuildFile { path: deep, data: vec![0] }], false);
        assert!(problem(&image).contains("deep"));
        let fits = vec!["d"; MAX_DEPTH - 1].join("/") + "/f";
        assert!(RomFs::parse_level3(&assemble(&[BuildFile { path: fits, data: vec![0] }], false), 0).is_ok());
    }
}
