// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: the file of a title that says where the code begins that it has run.
//!
//! It lists locations and no code: what a title ran in hours is some ten thousand of them in a hundred and fifty
//! kilobytes, where the code itself was tens of megabytes, all of them read and kept in memory, and thrown away with every
//! change of the recompiler.
//!
//! `{program id}.list`: "AZJL", the version and the program id, then records of a location (8 bytes), the word there and a
//! check. Each record stands for itself: one that was not written whole, or has changed since, is passed over and costs
//! nothing but itself.

use super::{beside, write_beside};
use crate::jit_asm::Location;
use cal3ds_common::files::{self, HostFile, OpenMode, RandomRead};
use cal3ds_common::math::hash64;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAGIC: u32 = u32::from_le_bytes(*b"AZJL");
const VERSION: u32 = 1;
const RECORD: usize = 16;
/// More than any title has.
const MOST_ENTRIES: usize = 128 * 1024;
/// Words kept per location: of other programs or modules at the same address.
const MOST_WORDS_PER_LOCATION: usize = 4;

/// Where code begins, with the word there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub location: Location,
    pub first_word: u32,
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(*bytes[at..].first_chunk().expect("the length was looked at"))
}
fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(*bytes[at..].first_chunk().expect("the length was looked at"))
}

/// [`Entry`]s in the order they came, and which of them the file has.
pub struct CodeList {
    /// `None`: nothing is read or written.
    path: Option<PathBuf>,
    program_id: u64,
    entries: Vec<Entry>,
    known: HashMap<Location, Vec<u32>>,
    /// How many of the entries are in the file.
    written: usize,
    rewrite: bool,
}

impl CodeList {
    pub fn load(folder: Option<&Path>, program_id: u64) -> Self {
        let path = folder.map(|folder| folder.join(format!("{program_id:016X}.list")));
        let mut list =
            Self { path, program_id, entries: Vec::new(), known: HashMap::new(), written: 0, rewrite: false };
        // One that was written beside the other when the emulator was stopped is as good.
        if let Some(path) = list.path.clone()
            && !list.load_from(&path)
        {
            list.rewrite |= list.load_from(&beside(&path));
        }
        list
    }
    /// Whether anything was in it.
    fn load_from(&mut self, path: &Path) -> bool {
        let Ok(data) = files::read(path) else { return false };
        let Some(records) = data.strip_prefix(&self.header()[..]) else {
            log::warn!("{} is no list of this title's code", path.display());
            self.rewrite = true;
            return false;
        };
        let (mut count, mut bad) = (0, 0);
        for record in records.as_chunks::<RECORD>().0.iter().take(2 * MOST_ENTRIES) {
            count += 1;
            let entry = Entry { location: Location(u64_at(record, 0)), first_word: u32_at(record, 8) };
            if *record == self.record(entry) {
                self.add(entry);
            } else {
                bad += 1;
            }
        }
        self.written = self.entries.len();
        // A record that is no good, or cut off, or there twice: written from scratch.
        self.rewrite = !records.len().is_multiple_of(RECORD) || self.written != count;
        log::info!(
            "Code of title {:016X} that ran before: {} places ({bad} records were no good)",
            self.program_id,
            self.written
        );
        !self.entries.is_empty()
    }

    fn header(&self) -> [u8; 16] {
        let mut header = [0; 16];
        header[..4].copy_from_slice(&MAGIC.to_le_bytes());
        header[4..8].copy_from_slice(&VERSION.to_le_bytes());
        header[8..].copy_from_slice(&self.program_id.to_le_bytes());
        header
    }
    fn record(&self, entry: Entry) -> [u8; RECORD] {
        let mut checked = [0; 24];
        checked[..8].copy_from_slice(&self.program_id.to_le_bytes());
        checked[8..16].copy_from_slice(&entry.location.0.to_le_bytes());
        checked[16..20].copy_from_slice(&entry.first_word.to_le_bytes());
        checked[20..].copy_from_slice(&VERSION.to_le_bytes());
        let mut record = [0; RECORD];
        record[..12].copy_from_slice(&checked[8..20]);
        record[12..].copy_from_slice(&(hash64(&checked) as u32).to_le_bytes());
        record
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub fn add(&mut self, entry: Entry) {
        if self.entries.len() >= MOST_ENTRIES {
            return;
        }
        let words = self.known.entry(entry.location).or_default();
        if !words.contains(&entry.first_word) && words.len() < MOST_WORDS_PER_LOCATION {
            words.push(entry.first_word);
            self.entries.push(entry);
        }
    }

    pub fn has_news(&self) -> bool {
        self.path.is_some() && !self.entries.is_empty() && (self.written != self.entries.len() || self.rewrite)
    }
    /// Adds what is new to the file, or writes it from scratch where that is needed.
    pub fn write(&mut self) {
        let Some(path) = &self.path else { return };
        let whole = self.rewrite || self.written == 0;
        let first = if whole { 0 } else { self.written };
        let records: Vec<u8> = self.entries[first..].iter().flat_map(|entry| self.record(*entry)).collect();
        if whole {
            if let Err(error) = write_beside(path, [&self.header(), &records]) {
                log::error!("Could not write {}: {error}", path.display());
                return;
            }
        } else if let Err(error) = HostFile::open(path, OpenMode::Append).and_then(|mut file| file.write_all(&records))
        {
            log::error!("Could not add to {}: {error}", path.display());
            // What the file holds now is unknown.
            self.rewrite = true;
            return;
        }
        self.rewrite = false;
        self.written = self.entries.len();
    }
}

/// Where code begins by `{program id}.bin`: what the recompiler of the C++ stored before there was the list, whichever
/// recompiler that was. The locations and the program's code are in it, and what the file looks like has not changed.
pub fn read_stored_code(folder: &Path, program_id: u64) -> Vec<Entry> {
    /// Magic, version, program id, build.
    const HEADER: u64 = 24;
    /// Location, size, reserved.
    const RECORD: usize = 16;
    /// Magic, first address, the one after the last, number of words, six more, number of constants.
    const BLOCK: usize = 44;
    let Ok(file) = HostFile::open(&folder.join(format!("{program_id:016X}.bin")), OpenMode::Read) else {
        return Vec::new();
    };
    let size = file.len();
    let mut header = [0; HEADER as usize];
    if file.read_exact_at(0, &mut header).is_err()
        || header[..4] != *b"AZJC"
        || header[8..16] != program_id.to_le_bytes()
    {
        return Vec::new();
    }
    let (mut guesses, mut seen) = (Vec::new(), HashSet::new());
    // Record by record, so that not the whole file is in memory.
    let mut at = HEADER;
    while at + RECORD as u64 <= size && guesses.len() < MOST_ENTRIES {
        let mut record = [0; RECORD];
        if file.read_exact_at(at, &mut record).is_err() {
            break;
        }
        let (location, len) = (Location(u64_at(&record, 0)), u32_at(&record, 8));
        let block_at = at + RECORD as u64;
        if len == 0 || block_at + u64::from(len) > size {
            break;
        }
        let mut start = [0; 512];
        let start = &mut start[..(len as usize).min(512)];
        if file.read_exact_at(block_at, start).is_err() {
            break;
        }
        at = (block_at + u64::from(len)).next_multiple_of(8);
        if start.len() < BLOCK {
            continue;
        }
        let (start_pc, words, constants) = (u32_at(start, 4), u32_at(start, 12), u32_at(start, 40));
        let word_at = BLOCK as u64 + u64::from(constants) * 4;
        if words != 0
            && word_at + 4 <= start.len() as u64
            && !location.thumb()
            && start_pc == location.pc().0
            && start_pc & 3 == 0
            && seen.insert(location)
        {
            guesses.push(Entry { location, first_word: u32_at(start, word_at as usize) });
        }
    }
    log::info!("Title {program_id:016X}: {} places in the recompiled code that was stored before", guesses.len());
    guesses
}

#[cfg(test)]
mod tests;
