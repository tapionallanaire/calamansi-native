// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys/layered_fs.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-romfs-layered-patch`: RomFS reader with page cache, IVFC archive, LayeredFS, IPS and BPS patches.
//!
//! LayeredFS: a RomFS with files replaced, added, patched or removed from folders.
//!
//! The tables are built anew and come first. The data of each file follows, taken from the original RomFS, from a file of
//! the mod, or from memory if it was patched.
//!
//! Where this differs from the C++:
//!
//! - A name of the mod that the RomFS has in another case only means that file, unless one matches exactly. The host may
//!   ignore case (shared storage of Android, Windows), and native play (`engine/fs`) takes mods in the same way. The C++
//!   adds a second file, which the game never opens.
//! - `romfs_ext` works in subfolders as well. The C++ scans them but then looks only at the files directly in it.
//! - A file that is both replaced and patched is patched from the original, with its own size. The C++ takes the original
//!   with the size of the replacement.
//! - Folders are read in the order of the names, so the layout is the same each time. A game keeps offsets into it, which a
//!   state brings back.
//! - A patch may remove the first file of a directory, which ends the C++ program.

use crate::patch;
use crate::romfs::RomFs;
use cal3ds_common::files::{self, HostFile, OpenMode, RandomRead};
use cal3ds_common::math::utf16_to_string;
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// The folders of one mod. One that does not exist is skipped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RomFsMod {
    /// `romfs`: files that replace those of the title, or come with them.
    pub files: PathBuf,
    /// `romfs_ext`, with `.ips`, `.bps` and `.stub`.
    pub patches: PathBuf,
}

/// Later mods win. As in the C++, each mod is a layer over those before it: its patches apply to what they left. A RomFS
/// that cannot be parsed stays as it is.
pub fn layered(base: Arc<dyn RomFs>, mods: &[RomFsMod]) -> Arc<dyn RomFs> {
    let mut romfs = base;
    for RomFsMod { files: folder, patches } in mods {
        let folder = Some(folder).filter(|folder| files::exists(folder));
        let patches = Some(patches).filter(|folder| files::exists(folder));
        if folder.is_none() && patches.is_none() {
            continue;
        }
        let Some(mut tree) = Tree::load(&*romfs) else {
            log::error!("LayeredFS: the RomFS is damaged, so mods for it are not in use");
            return romfs;
        };
        if let Some(folder) = folder {
            tree.replace_from(ROOT, folder);
        }
        if let Some(folder) = patches {
            tree.patch_from(&*romfs, Some(ROOT), folder);
        }
        let Some(layer) = tree.build(romfs.clone()) else {
            log::error!("LayeredFS: the files are too large, so mods for this RomFS are not in use");
            return romfs;
        };
        romfs = Arc::new(layer);
    }
    romfs
}

/// `DumpRomFS`. Stops at the first error; what was written stays.
pub(crate) fn dump(romfs: &dyn RomFs, to: &Path) -> io::Result<()> {
    let invalid = |what: String| io::Error::new(io::ErrorKind::InvalidData, what);
    let tree = Tree::load(romfs).ok_or_else(|| invalid("the RomFS is damaged".into()))?;
    let mut buffer = vec![0; 0x10000];
    let mut pending = vec![(ROOT, to.to_owned())];
    while let Some((dir, path)) = pending.pop() {
        files::create_dir_all(&path)?;
        // A name from the image must not lead out of the folder.
        let child = |name: &[u16]| {
            let name = utf16_to_string(name);
            let mut parts = Path::new(&name).components();
            match (parts.next(), parts.next()) {
                (Some(Component::Normal(part)), None) if part == name.as_str() => Ok(path.join(name)),
                _ => Err(invalid(format!("the RomFS has a file named {name:?}"))),
            }
        };
        for &file in &tree.dirs[dir].files {
            let File { name, size, original, .. } = &tree.files[file];
            let path = child(name)?;
            log::info!("extracting {}", path.display());
            let mut out = HostFile::open(&path, OpenMode::Write)?;
            let mut done = 0;
            while done < *size {
                let part = (size - done).min(buffer.len() as u64) as usize;
                if romfs.read(original.map_or(0, |(offset, _)| offset) + done, &mut buffer[..part]) != part {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("no data in the RomFS for {}", path.display()),
                    ));
                }
                out.write_all(&buffer[..part])?;
                done += part as u64;
            }
        }
        for &dir in &tree.dirs[dir].dirs {
            pending.push((dir, child(&tree.dirs[dir].name)?));
        }
    }
    Ok(())
}

/// "No such entry" in the tables.
const NONE: u32 = u32::MAX;
const HEADER_SIZE: usize = 0x28;
/// Sizes of the entries, which their names follow.
const DIR_ENTRY: usize = 0x18;
const FILE_ENTRY: usize = 0x20;
const ROOT: usize = 0;

struct Dir {
    name: Vec<u16>,
    parent: usize,
    /// In the order of the tables.
    dirs: Vec<usize>,
    files: Vec<usize>,
}
struct File {
    name: Vec<u16>,
    source: Source,
    size: u64,
    /// Offset and size in the RomFS below. `None` for a file that the mod adds.
    original: Option<(u64, u64)>,
}
#[derive(Clone)]
enum Source {
    /// Absolute offset in the RomFS below.
    Base(u64),
    Host(PathBuf),
    Memory(Arc<[u8]>),
}

/// By directory and name in lower case. Mostly one entry each.
type Names = HashMap<(usize, Vec<u16>), Vec<usize>>;

struct Tree {
    /// The first is the root. Removed files stay in `files`, but no directory has them.
    dirs: Vec<Dir>,
    files: Vec<File>,
    dir_names: Names,
    file_names: Names,
}

fn lower(name: &[u16]) -> Vec<u16> {
    name.iter().map(|&unit| if (0x41..=0x5A).contains(&unit) { unit + 0x20 } else { unit }).collect()
}
fn utf16(name: &str) -> Vec<u16> {
    name.encode_utf16().collect()
}
fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*data.get(at..)?.first_chunk()?))
}
fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(*data.get(at..)?.first_chunk()?))
}
/// The name of an entry of `size` bytes, whose length in bytes is its last field.
fn entry_name(entry: &[u8], size: usize) -> Option<Vec<u16>> {
    let name = entry.get(size..)?.get(..u32_at(entry, size - 4)? as usize)?;
    Some(name.as_chunks().0.iter().map(|&unit| u16::from_le_bytes(unit)).collect())
}

impl Tree {
    /// `None` if the tables are damaged. The root is taken to be the first directory.
    fn load(romfs: &dyn RomFs) -> Option<Self> {
        let read = |offset: u64, len: u64| {
            // Before the buffer is made: the length may be nonsense.
            if offset + len > romfs.size() {
                return None;
            }
            let mut data = vec![0; usize::try_from(len).ok()?];
            (romfs.read(offset, &mut data) == data.len()).then_some(data)
        };
        let header = read(0, HEADER_SIZE as u64)?;
        let word = |index: usize| u32_at(&header, index * 4);
        if word(0)? as usize != HEADER_SIZE {
            return None;
        }
        let dir_table = read(word(3)?.into(), word(4)?.into())?;
        let file_table = read(word(7)?.into(), word(8)?.into())?;
        let data = u64::from(word(9)?);

        let mut tree = Self { dirs: Vec::new(), files: Vec::new(), dir_names: Names::new(), file_names: Names::new() };
        tree.dirs.push(Dir {
            name: entry_name(&dir_table, DIR_ENTRY)?,
            parent: ROOT,
            dirs: Vec::new(),
            files: Vec::new(),
        });
        // Directory, its first child, its first file.
        let mut pending = vec![(ROOT, u32_at(&dir_table, 0x08)?, u32_at(&dir_table, 0x0C)?)];
        while let Some((dir, mut child, mut file)) = pending.pop() {
            while file != NONE {
                let entry = file_table.get(file as usize..)?;
                let offset = data.checked_add(u64_at(entry, 0x08)?)?;
                let size = u64_at(entry, 0x10)?;
                offset.checked_add(size)?;
                tree.add_file(
                    dir,
                    File {
                        name: entry_name(entry, FILE_ENTRY)?,
                        source: Source::Base(offset),
                        size,
                        original: Some((offset, size)),
                    },
                );
                // There are no more entries than fit, so a loop ends.
                if tree.files.len() > file_table.len() / FILE_ENTRY {
                    return None;
                }
                file = u32_at(entry, 0x04)?;
            }
            while child != NONE {
                let entry = dir_table.get(child as usize..)?;
                let id = tree.add_dir(dir, entry_name(entry, DIR_ENTRY)?);
                if tree.dirs.len() > dir_table.len() / DIR_ENTRY {
                    return None;
                }
                pending.push((id, u32_at(entry, 0x08)?, u32_at(entry, 0x0C)?));
                child = u32_at(entry, 0x04)?;
            }
        }
        Some(tree)
    }

    fn add_dir(&mut self, parent: usize, name: Vec<u16>) -> usize {
        let id = self.dirs.len();
        self.dir_names.entry((parent, lower(&name))).or_default().push(id);
        self.dirs[parent].dirs.push(id);
        self.dirs.push(Dir { name, parent, dirs: Vec::new(), files: Vec::new() });
        id
    }
    fn add_file(&mut self, dir: usize, file: File) -> usize {
        let id = self.files.len();
        self.file_names.entry((dir, lower(&file.name))).or_default().push(id);
        self.dirs[dir].files.push(id);
        self.files.push(file);
        id
    }
    /// The one with exactly this name, or else one that differs in case.
    fn find_dir(&self, parent: usize, name: &[u16]) -> Option<usize> {
        let found = self.dir_names.get(&(parent, lower(name)))?;
        found.iter().find(|&&id| self.dirs[id].name == name).or(found.first()).copied()
    }
    fn find_file(&self, dir: usize, name: &[u16]) -> Option<usize> {
        let found = self.file_names.get(&(dir, lower(name)))?;
        found.iter().find(|&&id| self.files[id].name == name).or(found.first()).copied()
    }
    fn remove_file(&mut self, dir: usize, id: usize) {
        self.dirs[dir].files.retain(|&file| file != id);
        if let Some(found) = self.file_names.get_mut(&(dir, lower(&self.files[id].name))) {
            found.retain(|&file| file != id);
        }
    }

    /// `LoadRelocations`: files that replace or add.
    fn replace_from(&mut self, dir: usize, folder: &Path) {
        let names = sorted(folder);
        // Where the host tells "A" and "a" apart and the mod has both, neither stands for the other.
        let is_own =
            |found: &[u16], name: &[u16]| found == name || names.binary_search(&utf16_to_string(found)).is_err();
        for name in &names {
            let path = folder.join(name);
            let units = utf16(name);
            if files::is_dir(&path) {
                let found = self.find_dir(dir, &units).filter(|&id| is_own(&self.dirs[id].name, &units));
                let child = found.unwrap_or_else(|| {
                    log::info!("LayeredFS: new directory {}", path.display());
                    self.add_dir(dir, units)
                });
                self.replace_from(child, &path);
                continue;
            }
            let size = match files::size(&path) {
                Ok(size) => size,
                Err(error) => {
                    log::error!("LayeredFS: {} left out: {error}", path.display());
                    continue;
                }
            };
            let found = self.find_file(dir, &units).filter(|&id| is_own(&self.files[id].name, &units));
            let what = if found.is_some() { "replaced by" } else { "added from" };
            log::info!("LayeredFS: file {what} {}", path.display());
            let source = Source::Host(path);
            match found {
                Some(id) => (self.files[id].source, self.files[id].size) = (source, size),
                None => _ = self.add_file(dir, File { name: units, source, size, original: None }),
            }
        }
    }

    /// `LoadExtRelocations`: patches, and files that remove. `dir` is `None` in a folder that the RomFS does not have.
    fn patch_from(&mut self, base: &dyn RomFs, dir: Option<usize>, folder: &Path) {
        for name in sorted(folder) {
            let path = folder.join(&name);
            if files::is_dir(&path) {
                self.patch_from(base, dir.and_then(|dir| self.find_dir(dir, &utf16(&name))), &path);
                continue;
            }
            let Some((target, kind)) = name.rsplit_once('.').map(|(name, kind)| (name, kind.to_ascii_lowercase()))
            else {
                log::warn!("LayeredFS: {} is of no known kind", path.display());
                continue;
            };
            if !matches!(kind.as_str(), "ips" | "bps" | "stub") {
                log::warn!("LayeredFS: {} is of no known kind", path.display());
                continue;
            }
            let Some((dir, id)) = dir.and_then(|dir| Some((dir, self.find_file(dir, &utf16(target))?))) else {
                log::warn!("LayeredFS: no file for {}", path.display());
                continue;
            };
            if kind == "stub" {
                self.remove_file(dir, id);
                log::info!("LayeredFS: file removed by {}", path.display());
                continue;
            }
            let patched = files::read(&path).and_then(|patch| {
                let mut data = self.files[id].original_data(base)?;
                let done = match kind.as_str() {
                    "ips" => patch::apply_ips(&patch, &mut data).is_some(),
                    _ => patch::apply_bps(&patch, &mut data),
                };
                done.then_some(data).ok_or_else(|| io::Error::other("the patch does not fit"))
            });
            match patched {
                Ok(data) => {
                    log::info!("LayeredFS: file patched by {}", path.display());
                    self.files[id].size = data.len() as u64;
                    self.files[id].source = Source::Memory(data.into());
                }
                Err(error) => log::error!("LayeredFS: {} not applied: {error}", path.display()),
            }
        }
    }

    /// `RebuildMetadata`. `None` if the data does not fit in 64 bits.
    fn build(&self, base: Arc<dyn RomFs>) -> Option<LayeredRomFs> {
        // The entries in their order: for each directory its files, then its directories, then what is in those.
        let (mut dir_order, mut file_order) = (vec![ROOT], Vec::new());
        let (mut dir_at, mut file_at) = (vec![NONE; self.dirs.len()], vec![NONE; self.files.len()]);
        dir_at[ROOT] = 0;
        let mut dir_end = entry_size(DIR_ENTRY, &self.dirs[ROOT].name);
        let mut file_end = 0;
        let mut pending = vec![ROOT];
        while let Some(at) = pending.pop() {
            let dir = &self.dirs[at];
            for &id in &dir.files {
                file_at[id] = file_end as u32;
                file_end += entry_size(FILE_ENTRY, &self.files[id].name);
                file_order.push((id, dir_at[at]));
            }
            for &id in &dir.dirs {
                dir_at[id] = dir_end as u32;
                dir_end += entry_size(DIR_ENTRY, &self.dirs[id].name);
                dir_order.push(id);
            }
            pending.extend(dir.dirs.iter().rev());
        }
        // The entry behind each one in its directory.
        let (mut next_dir, mut next_file) = (vec![NONE; self.dirs.len()], vec![NONE; self.files.len()]);
        for dir in &self.dirs {
            dir.dirs.windows(2).for_each(|pair| next_dir[pair[0]] = dir_at[pair[1]]);
            dir.files.windows(2).for_each(|pair| next_file[pair[0]] = file_at[pair[1]]);
        }
        let first = |ids: &[usize], at: &[u32]| ids.first().map_or(NONE, |&id| at[id]);

        let mut dir_table = Vec::with_capacity(dir_end);
        let mut dir_hashes = vec![NONE; hash_table_size(dir_order.len())];
        for &id in &dir_order {
            let dir = &self.dirs[id];
            let parent = dir_at[dir.parent];
            push_words(&mut dir_table, &[parent, next_dir[id], first(&dir.dirs, &dir_at), first(&dir.files, &file_at)]);
            push_words(&mut dir_table, &[insert(&mut dir_hashes, &dir.name, parent, dir_at[id])]);
            push_name(&mut dir_table, &dir.name);
        }

        let mut file_table = Vec::with_capacity(file_end);
        let mut file_hashes = vec![NONE; hash_table_size(file_order.len())];
        let mut data = Vec::with_capacity(file_order.len());
        let mut data_len = 0u64;
        for &(id, parent) in &file_order {
            let file = &self.files[id];
            push_words(&mut file_table, &[parent, next_file[id]]);
            file_table.extend(data_len.to_le_bytes());
            file_table.extend(file.size.to_le_bytes());
            push_words(&mut file_table, &[insert(&mut file_hashes, &file.name, parent, file_at[id])]);
            push_name(&mut file_table, &file.name);
            if file.size != 0 {
                data.push(Piece { offset: data_len, size: file.size, source: file.source.clone() });
            }
            data_len = data_len.checked_add(file.size.checked_next_multiple_of(16)?)?;
        }

        let mut metadata = Vec::new();
        push_words(&mut metadata, &[HEADER_SIZE as u32]);
        let mut at = HEADER_SIZE;
        for len in [dir_hashes.len() * 4, dir_table.len(), file_hashes.len() * 4, file_table.len()] {
            push_words(&mut metadata, &[at as u32, len as u32]);
            at += len;
        }
        let data_start = at.next_multiple_of(16);
        push_words(&mut metadata, &[data_start as u32]);
        push_words(&mut metadata, &dir_hashes);
        metadata.extend(dir_table);
        push_words(&mut metadata, &file_hashes);
        metadata.extend(file_table);
        metadata.resize(data_start, 0);
        data_len.checked_add(data_start as u64)?;
        Some(LayeredRomFs { base, metadata, data, data_len })
    }
}

impl File {
    /// What a patch applies to.
    fn original_data(&self, base: &dyn RomFs) -> io::Result<Vec<u8>> {
        let Some((offset, size)) = self.original else {
            return match &self.source {
                Source::Host(path) => files::read(path),
                Source::Memory(data) => Ok(data.to_vec()),
                Source::Base(_) => Err(io::ErrorKind::NotFound.into()),
            };
        };
        if offset + size > base.size() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut data = vec![0; usize::try_from(size).map_err(|_| io::ErrorKind::FileTooLarge)?];
        if base.read(offset, &mut data) != data.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(data)
    }
}

/// The names in a folder of the host.
fn sorted(folder: &Path) -> Vec<String> {
    let mut names = files::list(folder)
        .inspect_err(|error| log::error!("LayeredFS: cannot read {}: {error}", folder.display()))
        .unwrap_or_default();
    names.sort_unstable();
    names
}

fn entry_size(entry: usize, name: &[u16]) -> usize {
    entry + (name.len() * 2).next_multiple_of(4)
}
fn push_words(out: &mut Vec<u8>, words: &[u32]) {
    out.extend(words.iter().flat_map(|word| word.to_le_bytes()));
}
/// Length in bytes, then the text, padded with zeros.
fn push_name(out: &mut Vec<u8>, name: &[u16]) {
    push_words(out, &[name.len() as u32 * 2]);
    out.extend(name.iter().flat_map(|unit| unit.to_le_bytes()));
    if !name.len().is_multiple_of(2) {
        out.extend([0; 2]);
    }
}

/// <https://www.3dbrew.org/wiki/RomFS>, as the next one.
fn hash_table_size(entries: usize) -> usize {
    match entries {
        0..3 => 3,
        3..19 => entries | 1,
        _ => (entries..)
            .find(|count| [2, 3, 5, 7, 11, 13, 17].iter().all(|prime| count % prime != 0))
            .expect("there is always a larger one"),
    }
}
fn hash(name: &[u16], parent: u32) -> u32 {
    name.iter().fold(parent ^ 123_456_789, |hash, &unit| hash.rotate_right(5) ^ u32::from(unit))
}
/// Puts an entry first in its bucket and returns the one that was.
fn insert(table: &mut [u32], name: &[u16], parent: u32, at: u32) -> u32 {
    let bucket = hash(name, parent) as usize % table.len();
    std::mem::replace(&mut table[bucket], at)
}

/// The data of one file, which is not empty.
struct Piece {
    /// From the start of the data, a multiple of 16.
    offset: u64,
    size: u64,
    source: Source,
}

/// Reads at once and has no cache, as in the C++: only the pages of the RomFS below are kept.
struct LayeredRomFs {
    base: Arc<dyn RomFs>,
    /// Header, hash tables and entries.
    metadata: Vec<u8>,
    /// Without gaps, but for the padding.
    data: Vec<Piece>,
    data_len: u64,
}

impl RomFs for LayeredRomFs {
    fn size(&self) -> u64 {
        self.metadata.len() as u64 + self.data_len
    }

    /// Bytes that cannot be read are 0, and so is the padding.
    fn read(&self, offset: u64, out: &mut [u8]) -> usize {
        // The C++ ends the program at a read past the end.
        let len = self.size().saturating_sub(offset).min(out.len() as u64) as usize;
        let out = &mut out[..len];
        let mut done = self.metadata.as_slice().get(offset as usize..).map_or(0, |metadata| {
            let len = metadata.len().min(len);
            out[..len].copy_from_slice(&metadata[..len]);
            len
        });
        let mut index = None;
        while done < len {
            let at = offset + done as u64 - self.metadata.len() as u64;
            // The first by a search, then one after the other.
            let current = index.unwrap_or_else(|| self.data.partition_point(|piece| piece.offset <= at) - 1);
            index = Some(current + 1);
            let piece = &self.data[current];
            let within = at - piece.offset;
            let part = (piece.size.next_multiple_of(16) - within).min((len - done) as u64) as usize;
            let (data, padding) =
                out[done..done + part].split_at_mut(piece.size.saturating_sub(within).min(part as u64) as usize);
            let read = if data.is_empty() { 0 } else { piece.source.read(&*self.base, within, data) };
            data[read..].fill(0);
            padding.fill(0);
            done += part;
        }
        len
    }
}

impl Source {
    fn read(&self, base: &dyn RomFs, within: u64, out: &mut [u8]) -> usize {
        match self {
            Self::Base(offset) => base.read(offset + within, out),
            Self::Memory(data) => {
                out.copy_from_slice(&data[within as usize..][..out.len()]);
                out.len()
            }
            // Opened for each read: a mod can have more files than a process may have open.
            Self::Host(path) => HostFile::open(path, OpenMode::Read)
                .and_then(|file| file.read_at(within, out))
                .inspect_err(|error| log::error!("LayeredFS: cannot read {}: {error}", path.display()))
                .unwrap_or(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch::tests::{literal, make_bps};
    use crate::romfs::{self, from_file};
    use crate::romfs_file;

    enum Node {
        File(&'static str, Vec<u8>),
        Dir(&'static str, Vec<Node>),
    }
    use Node::{Dir as D, File as F};

    /// An image in another order than the one of [`Tree::build`], without hash tables and with data that is not aligned.
    #[derive(Default)]
    struct Image {
        dirs: Vec<u8>,
        files: Vec<u8>,
        data: Vec<u8>,
    }
    impl Image {
        fn new(nodes: &[Node]) -> Vec<u8> {
            let mut image = Self::default();
            image.put_dir("", 0, nodes);
            let dirs = HEADER_SIZE as u32;
            let files = dirs + image.dirs.len() as u32;
            let data = files + image.files.len() as u32 + 4;
            let mut out = Vec::new();
            let lens = (image.dirs.len() as u32, image.files.len() as u32);
            push_words(&mut out, &[dirs, dirs, 0, dirs, lens.0, files, 0, files, lens.1, data]);
            [out, image.dirs, image.files, vec![0xEE; 4], image.data].concat()
        }
        fn put_dir(&mut self, name: &str, parent: u32, nodes: &[Node]) -> u32 {
            let at = self.dirs.len();
            push_words(&mut self.dirs, &[parent, NONE, NONE, NONE, NONE]);
            push_name(&mut self.dirs, &utf16(name));
            // Where the offset of the next one goes.
            let (mut dir_link, mut file_link) = (at + 0x08, None);
            for node in nodes {
                match node {
                    D(name, nodes) => {
                        let child = self.put_dir(name, at as u32, nodes);
                        self.dirs[dir_link..][..4].copy_from_slice(&child.to_le_bytes());
                        dir_link = child as usize + 0x04;
                    }
                    F(name, data) => {
                        let file = self.files.len();
                        push_words(&mut self.files, &[at as u32, NONE]);
                        self.files.extend((self.data.len() as u64).to_le_bytes());
                        self.files.extend((data.len() as u64).to_le_bytes());
                        push_words(&mut self.files, &[NONE]);
                        push_name(&mut self.files, &utf16(name));
                        self.data.extend(data);
                        self.data.extend([0xEE; 3]);
                        let link = match file_link.replace(file + 0x04) {
                            Some(link) => &mut self.files[link..],
                            None => &mut self.dirs[at + 0x0C..],
                        };
                        link[..4].copy_from_slice(&(file as u32).to_le_bytes());
                    }
                }
            }
            at as u32
        }
    }

    fn bytes(seed: usize, len: usize) -> Vec<u8> {
        (0..len).map(|i| (seed * 41 + i * 7 + i / 251) as u8).collect()
    }
    fn base() -> Vec<u8> {
        const MANY: [&str; 20] = [
            "00", "01", "02", "03", "04", "05", "06", "07", "08", "09", "10", "11", "12", "13", "14", "15", "16", "17",
            "18", "19",
        ];
        Image::new(&[
            F("first.bin", bytes(1, 33)),
            D("Sound", vec![F("bgm.bcstm", bytes(2, 9000)), D("se", vec![F("a", bytes(3, 1))]), D("empty", vec![])]),
            F("gone.bin", bytes(4, 64)),
            F("zero.bin", vec![]),
            F("ips.bin", bytes(5, 100)),
            F("bps.bin", bytes(6, 50)),
            D("many", MANY.iter().enumerate().map(|(i, name)| F(name, bytes(i, i * 5))).collect()),
            F("たまごっち🥚.txt", bytes(7, 16)),
            F("last", bytes(8, 17)),
        ])
    }

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("cal3ds-layered-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            Self(path)
        }
        fn put(&self, path: &str, data: &[u8]) {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
        fn over(&self, base: Vec<u8>, mods: &[&str]) -> Arc<dyn RomFs> {
            let folders = |name: &&str| {
                let folder = self.0.join(name);
                RomFsMod { files: folder.join("romfs"), patches: folder.join("romfs_ext") }
            };
            layered(from_file(Arc::new(base)), &mods.iter().map(folders).collect::<Vec<_>>())
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn whole(romfs: &dyn RomFs) -> Vec<u8> {
        let mut out = vec![0xAA; romfs.size() as usize];
        assert_eq!(romfs.read(0, &mut out), out.len());
        out
    }

    /// Finds a file as a game does, with the hash tables.
    fn look_up<'a>(image: &'a [u8], path: &str) -> Option<&'a [u8]> {
        let word = |at: usize| u32_at(image, at).unwrap();
        // `table` is where its place is in the header.
        let search = |table: usize, entry: usize, parent: u32, name: &str| {
            let (hashes, buckets, entries) = (word(table) as usize, word(table + 4) / 4, word(table + 8) as usize);
            let name = utf16(name);
            let mut at = word(hashes + (hash(&name, parent) % buckets) as usize * 4);
            while at != NONE {
                let found = entries + at as usize;
                if word(found) == parent && entry_name(&image[found..], entry).unwrap() == name {
                    return Some((at, found));
                }
                at = word(found + entry - 8);
            }
            None
        };
        let mut parts = path.split('/').collect::<Vec<_>>();
        let name = parts.pop()?;
        let mut dir = 0;
        for part in parts {
            dir = search(0x04, DIR_ENTRY, dir, part)?.0;
        }
        let (_, entry) = search(0x14, FILE_ENTRY, dir, name)?;
        let start = word(0x24) as usize + u64_at(image, entry + 0x08)? as usize;
        Some(&image[start..start + u64_at(image, entry + 0x10)? as usize])
    }
    #[track_caller]
    fn check(image: &[u8], path: &str, expected: Option<&[u8]>) {
        assert_eq!(look_up(image, path), expected, "{path}");
        assert_eq!(romfs_file::find(image, &path.split('/').collect::<Vec<_>>()), expected, "{path}");
    }

    fn two_mods(name: &str) -> Folder {
        let folder = Folder::new(name);
        folder.put("1/romfs/Sound/bgm.bcstm", &bytes(20, 12345));
        folder.put("1/romfs/last", &[]);
        folder.put("1/romfs/new/deep/x", &bytes(21, 40));
        folder.put("1/romfs/new/ä.bin", &bytes(22, 3));
        folder.put("1/romfs/zero.bin", &bytes(23, 5));
        folder.put("1/romfs_ext/gone.bin.stub", &[]);
        folder.put("1/romfs_ext/ips.bin.ips", b"PATCH\0\0\x01\0\x02\xFE\xFD\0\0\x20\0\0\0\x10\x99EOF");
        folder.put("1/romfs_ext/bps.bin.bps", &make_bps(&bytes(6, 50), &bytes(30, 77), &literal(&bytes(30, 77))));
        folder.put("1/romfs_ext/first.bin.ips", b"PATCH\0\0\x21\0\x01\0EOF");
        folder.put("1/romfs_ext/none.bin.ips", b"PATCHEOF");
        folder.put("1/romfs_ext/readme.txt", b"hello");
        folder.put("2/romfs/many/07", &bytes(40, 1000));
        folder.put("2/romfs_ext/zero.bin.ips", b"PATCH\0\0\0\0\x01\x77EOF");
        folder
    }

    #[test]
    fn two_mods_over_a_romfs() {
        let folder = two_mods("two");
        // The one that is not there keeps nothing from the ones behind it.
        let romfs = folder.over(base(), &["1", "0", "2"]);
        assert!(!romfs.allows_cached_reads() && !romfs.is_cached(0, 1));
        let image = whole(&*romfs);
        // Replaced, emptied, added.
        check(&image, "Sound/bgm.bcstm", Some(&bytes(20, 12345)));
        check(&image, "last", Some(&[]));
        check(&image, "new/deep/x", Some(&bytes(21, 40)));
        check(&image, "new/ä.bin", Some(&bytes(22, 3)));
        check(&image, "many/07", Some(&bytes(40, 1000)));
        // Patched, and removed.
        check(&image, "gone.bin", None);
        let mut patched = bytes(5, 100);
        patched[1..3].copy_from_slice(&[0xFE, 0xFD]);
        patched[0x20..0x30].fill(0x99);
        check(&image, "ips.bin", Some(&patched));
        check(&image, "bps.bin", Some(&bytes(30, 77)));
        // What the first mod left is what the second one patches.
        let mut patched = bytes(23, 5);
        patched[0] = 0x77;
        check(&image, "zero.bin", Some(&patched));
        // A patch that does not fit changes nothing, and the rest is as it was.
        check(&image, "first.bin", Some(&bytes(1, 33)));
        check(&image, "Sound/se/a", Some(&bytes(3, 1)));
        check(&image, "たまごっち🥚.txt", Some(&bytes(7, 16)));
        for i in (0..20).filter(|&i| i != 7) {
            check(&image, &format!("many/{i:02}"), Some(&bytes(i, i * 5)));
        }
        check(&image, "none.bin", None);
        check(&image, "sound/bgm.bcstm", None);
    }

    #[test]
    fn reads_of_all_kinds_are_parts_of_the_whole() {
        let folder = two_mods("parts");
        let romfs = folder.over(base(), &["1", "2"]);
        let image = whole(&*romfs);
        let mut random = 1u32;
        let mut next = |limit: usize| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (random >> 8) as usize % limit
        };
        for i in 0..3000 {
            let start = next(image.len() + 20);
            let len = next(if i % 4 == 0 { image.len() } else { 60 });
            let mut out = vec![0x55; len];
            let expected = image.get(start..).unwrap_or_default();
            let expected = &expected[..expected.len().min(len)];
            assert_eq!(romfs.read(start as u64, &mut out), expected.len());
            assert!(&out[..expected.len()] == expected, "{start:#x} {len:#x}");
        }
        assert_eq!(romfs.read(u64::MAX, &mut [0; 4]), 0);
    }

    #[test]
    fn names_in_another_case_and_subfolders_of_patches() {
        let folder = Folder::new("case");
        folder.put("1/romfs/sound/BGM.bcstm", &bytes(20, 10));
        folder.put("1/romfs_ext/SOUND/SE/A.IPS", b"PATCH\0\0\0\0\x01\x77EOF");
        folder.put("1/romfs_ext/nowhere/a.ips", b"PATCHEOF");
        // The first file of its directory, and all files of one.
        folder.put("1/romfs_ext/first.bin.stub", &[]);
        let image = whole(&*folder.over(base(), &["1"]));
        check(&image, "Sound/bgm.bcstm", Some(&bytes(20, 10)));
        check(&image, "sound/BGM.bcstm", None);
        check(&image, "Sound/se/a", Some(&[0x77]));
        check(&image, "first.bin", None);
        check(&image, "ips.bin", Some(&bytes(5, 100)));
        // An exact name goes first.
        let base = Image::new(&[F("A", vec![1]), F("a", vec![2])]);
        folder.put("2/romfs/a", &[3]);
        let image = whole(&*folder.over(base, &["2"]));
        check(&image, "A", Some(&[1]));
        check(&image, "a", Some(&[3]));
        let one = Image::new(&[D("d", vec![F("only", vec![1])])]);
        folder.put("3/romfs_ext/d/only.stub", &[]);
        let image = whole(&*folder.over(one, &["3"]));
        check(&image, "d/only", None);
    }

    /// Not on Windows, whose folders cannot have both.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_mod_with_names_that_differ_only_in_case() {
        let folder = Folder::new("both-cases");
        folder.put("1/romfs/LAST", &[1]);
        folder.put("1/romfs/last", &[2]);
        folder.put("1/romfs/NEW/x", &[3]);
        folder.put("1/romfs/new/x", &[4]);
        let image = whole(&*folder.over(base(), &["1"]));
        for (path, value) in [("LAST", 1), ("last", 2), ("NEW/x", 3), ("new/x", 4)] {
            check(&image, path, Some(&[value]));
        }
        let base = Image::new(&[F("Foo", vec![0])]);
        folder.put("2/romfs/Foo", &[5]);
        folder.put("2/romfs/foo", &[6]);
        let image = whole(&*folder.over(base, &["2"]));
        check(&image, "Foo", Some(&[5]));
        check(&image, "foo", Some(&[6]));
    }

    #[test]
    fn replaced_and_patched_by_one_mod() {
        let folder = Folder::new("both");
        folder.put("1/romfs/ips.bin", &bytes(50, 7));
        folder.put("1/romfs/new", &[1, 2, 3]);
        folder.put("1/romfs_ext/ips.bin.ips", b"PATCH\0\0\x63\0\x01\x77EOF");
        folder.put("1/romfs_ext/new.ips", b"PATCH\0\0\x02\0\x01\x77EOF");
        let image = whole(&*folder.over(base(), &["1"]));
        let mut patched = bytes(5, 100);
        patched[99] = 0x77;
        check(&image, "ips.bin", Some(&patched));
        check(&image, "new", Some(&[1, 2, 0x77]));
    }

    #[test]
    fn a_replacement_that_is_gone_reads_as_zeros() {
        let folder = two_mods("gone");
        let romfs = folder.over(base(), &["1"]);
        folder.put("1/romfs/Sound/bgm.bcstm", &bytes(20, 100));
        std::fs::remove_file(folder.0.join("1/romfs/new/deep/x")).unwrap();
        let image = whole(&*romfs);
        check(&image, "Sound/bgm.bcstm", Some(&[bytes(20, 100), vec![0; 12245]].concat()));
        check(&image, "new/deep/x", Some(&[0; 40]));
    }

    #[test]
    fn damaged_images_stay_as_they_are() {
        let folder = two_mods("damaged");
        let good = base();
        let same = |image: Vec<u8>| assert!(whole(&*folder.over(image.clone(), &["1"])) == image);
        same(vec![]);
        same(vec![0; 0x100]);
        same(good[..0x40].to_vec());
        let dirs = HEADER_SIZE;
        let files = u32_at(&good, 0x1C).unwrap() as usize;
        for (at, value) in [
            (0x00, 0x2C),
            (0x10, u32::MAX),
            (0x20, u32::MAX),
            // Loops: the root is its own child, a file and a directory follow themselves.
            (dirs + 0x08, 0),
            (files + 0x04, 0),
            (dirs + DIR_ENTRY + 0x04, DIR_ENTRY as u32),
            // Out of the tables.
            (dirs + 0x0C, 0x7FFF_FFF0),
            (dirs + 0x14, 0x7FFF_FFF0),
            // Sizes that do not fit in 64 bits.
            (files + 0x14, u32::MAX),
            (files + 0x0C, u32::MAX),
        ] {
            let mut image = good.clone();
            image[at..][..4].copy_from_slice(&value.to_le_bytes());
            if at == files + 0x14 {
                image[files + 0x10..][..4].fill(0xFF);
            }
            if at == files + 0x0C {
                image[files + 0x08..][..4].fill(0xFF);
            }
            same(image);
        }
        // Without a mod nothing is parsed or built.
        assert!(whole(&*folder.over(good.clone(), &["0"])) == good);
    }

    #[test]
    fn unpacks_to_a_folder() {
        let folder = two_mods("dump");
        let to = folder.0.join("out");
        romfs::dump(from_file(Arc::new(base())), &to).unwrap();
        let read = |path: &str| std::fs::read(to.join(path)).unwrap();
        assert_eq!(read("Sound/bgm.bcstm"), bytes(2, 9000));
        assert_eq!(read("Sound/se/a"), bytes(3, 1));
        assert!(read("zero.bin").is_empty());
        assert_eq!(read("たまごっち🥚.txt"), bytes(7, 16));
        assert!(to.join("Sound/empty").is_dir());
        assert_eq!(files::count_entries(&files::scan_tree(&to, 9, None).unwrap()), 33);
        // What comes out goes in again.
        romfs::dump(folder.over(base(), &["1", "2"]), &folder.0.join("3/romfs")).unwrap();
        let image = whole(&*folder.over(Image::new(&[]), &["3"]));
        check(&image, "new/deep/x", Some(&bytes(21, 40)));
        check(&image, "bps.bin", Some(&bytes(30, 77)));
        check(&image, "gone.bin", None);

        for name in ["..", "a/b", "/etc", ""] {
            let bad = Image::new(&[D(name, vec![F("x", vec![1])])]);
            assert!(romfs::dump(from_file(Arc::new(bad)), &to.join("sub")).is_err(), "{name}");
        }
        assert!(!to.join("x").exists());
        let mut short = Image::new(&[F("x", bytes(1, 100))]);
        short.truncate(short.len() - 50);
        assert!(romfs::dump(from_file(Arc::new(short)), &to).is_err());
    }

    #[test]
    fn sizes_of_hash_tables() {
        for (entries, size) in [(0, 3), (2, 3), (3, 3), (4, 5), (18, 19), (19, 19), (20, 23), (24, 29), (290, 293)] {
            assert_eq!(hash_table_size(entries), size, "{entries}");
        }
    }

    /// The C++ (`layered_fs.cpp` and `patch.cpp`, compiled alone, with folders read in the order of the names) makes the
    /// same image from the same files, byte for byte. This is the SHA-256 of what it wrote.
    #[test]
    fn same_image_as_the_cpp() {
        use sha2::{Digest, Sha256};
        let image = whole(&*two_mods("cpp").over(base(), &["1", "2"]));
        assert_eq!(image.len(), 16352);
        assert_eq!(
            format!("{:x}", Sha256::digest(&image)),
            "b5618237f6bdc707f669b9876222448cc3352a5278606524a6a88a24fbf573f2"
        );
    }
}
