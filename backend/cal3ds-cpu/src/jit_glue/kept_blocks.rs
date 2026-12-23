// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: the blocks of `jit_ops` on disk, for a title.
//!
//! What the direct translator makes is not kept, but made anew before it is needed ([`ahead`](super::ahead)). This is what
//! is left: `{program id}-rest.bin`, "AZJC", the version, the program id and a key of the recompiler, then records of a
//! location (8 bytes), a size, a check and the bytes of [`stored`](crate::jit_runtime::stored), each at a multiple of 8.

use super::write_beside;
use crate::jit_asm::Location;
use cal3ds_common::files::{self, HostFile, OpenMode};
use cal3ds_common::host::ThreadWorker;
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::{hash_combine, hash64};
use cal3ds_common::settings::build::RECOMPILER_CACHE_VERSION;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

const MAGIC: [u8; 4] = *b"AZJC";
/// Changes with the layout of the file.
const VERSION: u32 = 2;
const HEADER: usize = 24;
const RECORD: usize = 16;
const ALIGNMENT: usize = 8;
/// Blocks go to the file when this much has gathered, or after this long.
const FLUSH_SIZE: usize = 256 * 1024;
const FLUSH_INTERVAL: Duration = Duration::from_secs(3);
/// A write that takes longer is worth a line in the log.
const SLOW_WRITE: Duration = Duration::from_millis(100);
const LOG_INTERVAL: Duration = Duration::from_secs(5);
/// Nothing more is kept beyond this size.
const MAX_SIZE: usize = 256 << 20;
/// Blocks kept per location: code of other programs or modules at the same address.
const MAX_BLOCKS_PER_LOCATION: usize = 4;
/// What will not be looked at any more is taken out of the file when it is more than this part of it, in percent.
const MOST_UNUSED: usize = 25;

struct Entry {
    /// In the data.
    block: Range<usize>,
    check: u32,
    /// Found to be what was stored.
    checked: bool,
}

/// What is in the file is run as it is: a block that was not written whole, as when the power goes, has to be told from
/// one that was. (The size of a file can have been written where what is in it has not: a stretch of zeros between blocks
/// that are good.)
fn check_of(location: Location, block: &[u8]) -> u32 {
    hash_combine(hash64(block), location.0) as u32
}

/// Identifies the recompiler: a block relies on details of it and of the state it works on. The build hashes the sources
/// of both, so what is kept outlives the builds that leave them alone. The game's own code is checked block by block where
/// they are taken up again. `None` in a build that does not know its own version.
fn build_key(has_view: bool) -> Option<u64> {
    RECOMPILER_CACHE_VERSION.map(|version| match has_view {
        true => hash64(format!("{version}|host MMU access").as_bytes()),
        false => hash64(version.as_bytes()),
    })
}

/// `JitCodeCache` of the C++.
pub struct KeptBlocks {
    program_id: u64,
    /// The records of all blocks, as they are in the file after its header.
    data: Vec<u8>,
    /// The newest is the last one.
    entries: HashMap<Location, Vec<Entry>>,
    /// How much of the data was handed to the writer,
    flushed: usize,
    /// and whether the file has to be written from scratch.
    rewrite: bool,
    full: bool,
    last_flush: Instant,
    activity: Activity,
    /// `None`: nothing goes to disk.
    writer: Option<(Arc<Writer>, ThreadWorker)>,
}

/// What happened since the last line in the log.
struct Activity {
    since: Instant,
    last_found: Option<Location>,
    found: u32,
    replaced: u32,
    stored: u32,
}

impl Default for Activity {
    fn default() -> Self {
        Self { since: Instant::now(), last_found: None, found: 0, replaced: 0, stored: 0 }
    }
}

/// The writer's side.
struct Writer {
    path: PathBuf,
    header: [u8; HEADER],
    file: Mutex<Output>,
    /// Adding to the file failed, it has to be written from scratch.
    append_failed: AtomicBool,
    /// Writing the file from scratch failed, nothing more is kept.
    gave_up: AtomicBool,
}

#[derive(Default)]
struct Output {
    /// Open for adding to it from the moment it was read or written anew: opening it can take long on some storage.
    file: Option<HostFile>,
    /// Requests to add more are passed over until one writes the file from scratch.
    needs_whole: bool,
}

impl KeptBlocks {
    pub fn open(folder: &Path, program_id: u64, has_view: bool) -> Self {
        Self::with_key(folder, program_id, build_key(has_view))
    }
    fn with_key(folder: &Path, program_id: u64, key: Option<u64>) -> Self {
        let mut kept = Self {
            program_id,
            data: Vec::new(),
            entries: HashMap::new(),
            flushed: 0,
            rewrite: true,
            full: false,
            last_flush: Instant::now(),
            activity: Activity::default(),
            writer: None,
        };
        let Some(key) = key else { return kept };
        let mut header = [0; HEADER];
        header[..4].copy_from_slice(&MAGIC);
        header[4..8].copy_from_slice(&VERSION.to_le_bytes());
        header[8..16].copy_from_slice(&program_id.to_le_bytes());
        header[16..].copy_from_slice(&key.to_le_bytes());
        let path = folder.join(format!("{program_id:016X}-rest.bin"));
        let file = kept.load(&path, &header);
        let writer = Writer {
            path,
            header,
            file: Mutex::new(Output { file, needs_whole: false }),
            append_failed: AtomicBool::new(false),
            gave_up: AtomicBool::new(false),
        };
        kept.writer = Some((Arc::new(writer), ThreadWorker::new(1, "JitCodeWriter")));
        if kept.rewrite && !kept.data.is_empty() {
            // A file whose end was cut off is written from scratch now, while the game is starting: all of it is copied for
            // the writer, which is not for the middle of a game.
            kept.flush();
        }
        kept
    }

    /// Returns the file for adding to it, if it is good as it is.
    fn load(&mut self, path: &Path, header: &[u8; HEADER]) -> Option<HostFile> {
        let id = self.program_id;
        let Ok(size) = files::size(path) else {
            log::info!("No recompiled code kept for title {id:016X} yet");
            return None;
        };
        let read = if size <= (HEADER + MAX_SIZE) as u64 { files::read(path) } else { Ok(Vec::new()) };
        let mut data = match read {
            Ok(data) => data,
            Err(error) => {
                log::error!("Could not read the recompiled code of title {id:016X}: {error}");
                return None;
            }
        };
        if !data.starts_with(header) {
            log::info!("The recompiled code kept for title {id:016X} is from another recompiler, starting over");
            return None;
        }
        data.drain(..HEADER);
        self.data = data;
        // A file that ends in the middle of a record was being written when the emulator was stopped. What came before is
        // good; the file is written anew without the rest.
        let complete = self.parse();
        self.rewrite = !complete;
        self.remove_what_is_not_used();
        self.flushed = self.data.len();
        log::info!(
            "Kept recompiled code of title {id:016X}: {} locations, {} KB{}",
            self.entries.len(),
            self.data.len() / 1024,
            if complete { "" } else { " (the end was cut off)" }
        );
        // Opened now, while the game is still starting: on the storage of a phone this can take a tenth of a second.
        if self.rewrite { None } else { HostFile::open(path, OpenMode::Append).ok() }
    }

    /// `false` if the end was cut off.
    fn parse(&mut self) -> bool {
        let in_file = self.data.len();
        let mut at = 0;
        while let Some((record, rest)) = self.data[at..].split_first_chunk::<RECORD>() {
            let [location @ .., _, _, _, _, _, _, _, _] = record;
            let size = u32::from_le_bytes([record[8], record[9], record[10], record[11]]) as usize;
            let check = u32::from_le_bytes([record[12], record[13], record[14], record[15]]);
            if size == 0 || rest.len() < size {
                break;
            }
            let block = at + RECORD..at + RECORD + size;
            at = block.end.next_multiple_of(ALIGNMENT);
            self.add(Location(u64::from_le_bytes(*location)), Entry { block, check, checked: false });
            if at > self.data.len() {
                // The padding of the last record is missing, which is all that is. The file is written anew all the same:
                // what is added to it would not be at a multiple of 8. (The C++ adds it, and loses it in the next session.)
                self.data.resize(at, 0);
            }
        }
        let complete = at == in_file;
        self.data.truncate(at);
        complete
    }
    fn add(&mut self, location: Location, entry: Entry) {
        let blocks = self.entries.entry(location).or_default();
        if blocks.len() == MAX_BLOCKS_PER_LOCATION {
            blocks.remove(0);
        }
        blocks.push(entry);
    }

    fn remove_what_is_not_used(&mut self) {
        let record = |entry: &Entry| entry.block.start - RECORD..entry.block.end.next_multiple_of(ALIGNMENT);
        let used: usize = self.entries.values().flatten().map(|entry| record(entry).len()).sum();
        if self.data.len() - used <= self.data.len() / 100 * MOST_UNUSED {
            return;
        }
        let mut kept = Vec::with_capacity(used);
        for entry in self.entries.values_mut().flatten() {
            let start = kept.len() + RECORD;
            kept.extend_from_slice(&self.data[record(entry)]);
            entry.block = start..start + entry.block.len();
        }
        log::info!(
            "Recompiled code of title {:016X}: {} KB of {} KB are of use",
            self.program_id,
            kept.len() / 1024,
            self.data.len() / 1024
        );
        self.data = kept;
        self.rewrite = true;
    }

    /// A block kept for the location, the newest for index 0.
    pub fn lookup(&mut self, location: Location, index: usize) -> Option<&[u8]> {
        let blocks = self.entries.get_mut(&location)?;
        // What is asked for is looked at once. One that is not what was stored is gone, and what comes after it takes its
        // place.
        let block = loop {
            let at = blocks.len().checked_sub(index + 1)?;
            let entry = &mut blocks[at];
            if entry.checked || check_of(location, &self.data[entry.block.clone()]) == entry.check {
                entry.checked = true;
                break entry.block.clone();
            }
            log::warn!("A block of the recompiled code of title {:016X} was damaged", self.program_id);
            blocks.remove(at);
        };
        if index == 0 {
            self.activity.log(self.data.len());
            self.activity.found += 1;
            self.activity.last_found = Some(location);
        }
        Some(&self.data[block])
    }

    /// Keeps a block for the location.
    pub fn store(&mut self, location: Location, block: &[u8]) {
        self.activity.stored += 1;
        // What was kept for the location did not fit the guest code that is there now?
        self.activity.replaced += u32::from(self.activity.last_found.take() == Some(location));
        self.activity.log(self.data.len());
        if self.full || block.is_empty() {
            return;
        }
        // With all that goes with it: a larger file is not read again.
        if self.data.len() + (RECORD + block.len()).next_multiple_of(ALIGNMENT) > MAX_SIZE {
            log::warn!(
                "The recompiled code kept for title {:016X} reached {} MB, not keeping more",
                self.program_id,
                MAX_SIZE >> 20
            );
            self.full = true;
            return;
        }
        let check = check_of(location, block);
        self.data.extend_from_slice(&location.0.to_le_bytes());
        self.data.extend_from_slice(&(block.len() as u32).to_le_bytes());
        self.data.extend_from_slice(&check.to_le_bytes());
        let start = self.data.len();
        self.data.extend_from_slice(block);
        self.data.resize(self.data.len().next_multiple_of(ALIGNMENT), 0);
        self.add(location, Entry { block: start..start + block.len(), check, checked: true });
        if self.data.len() - self.flushed >= FLUSH_SIZE || self.last_flush.elapsed() >= FLUSH_INTERVAL {
            self.flush();
        }
    }

    /// Hands the blocks that are not in the file yet to the thread that writes it. Does not wait for the storage.
    pub fn flush(&mut self) {
        self.last_flush = Instant::now();
        let Some((writer, thread)) = &self.writer else { return };
        if writer.gave_up.load(Relaxed) {
            self.full = true;
            return;
        }
        // What the file holds after that is unknown: from scratch.
        self.rewrite |= writer.append_failed.swap(false, Relaxed);
        if self.flushed == self.data.len() && !self.rewrite {
            return;
        }
        // A copy for the writer, as the data moves when it grows: a quarter of a megabyte as a rule, all of it only where
        // the file is written from scratch.
        let whole = std::mem::take(&mut self.rewrite);
        let records = self.data[if whole { 0 } else { self.flushed }..].to_vec();
        self.flushed = self.data.len();
        let writer = writer.clone();
        thread.queue(move || writer.write(&records, whole));
    }
    fn wait(&self) {
        if let Some((_, thread)) = &self.writer {
            thread.wait_idle();
        }
    }
}

impl Drop for KeptBlocks {
    /// Waits until everything is in the file.
    fn drop(&mut self) {
        self.flush();
        self.wait();
        if self.writer.as_ref().is_some_and(|(writer, _)| writer.append_failed.load(Relaxed)) {
            // The last addition failed: from scratch, then.
            self.flush();
            self.wait();
        }
    }
}

impl Writer {
    fn write(&self, records: &[u8], whole: bool) {
        let output = &mut *self.file.lock();
        if self.gave_up.load(Relaxed) || (!whole && output.needs_whole) {
            // Nothing more is written, or the request that writes the file from scratch follows.
            return;
        }
        let start = Instant::now();
        if Experiment::SlowCodeStorage.on() {
            std::thread::sleep(Duration::from_secs(5));
        }
        if whole {
            output.file = None;
            if let Err(error) = write_beside(&self.path, [&self.header, records]) {
                log::error!("Could not write {}: {error}", self.path.display());
                self.gave_up.store(true, Relaxed);
                return;
            }
            // It stays open: what comes later is added through the same handle.
            *output = Output { file: HostFile::open(&self.path, OpenMode::Append).ok(), needs_whole: false };
        } else if let Err(error) = self.append(&mut output.file, records) {
            log::error!("Could not add to {}: {error}", self.path.display());
            *output = Output { file: None, needs_whole: true };
            self.append_failed.store(true, Relaxed);
            return;
        }
        let took = start.elapsed();
        if took >= SLOW_WRITE {
            log::warn!(
                "The storage took {} ms to write {} KB of recompiled code (the game did not wait for it)",
                took.as_millis(),
                records.len() / 1024
            );
        }
    }
    fn append(&self, file: &mut Option<HostFile>, records: &[u8]) -> io::Result<()> {
        if file.is_none() {
            *file = Some(HostFile::open(&self.path, OpenMode::Append)?);
        }
        file.as_mut().expect("it was opened").write_all(records)
    }
}

impl Activity {
    fn log(&mut self, kept: usize) {
        if self.since.elapsed() < LOG_INTERVAL {
            return;
        }
        let Self { found, replaced, stored, last_found, .. } = *self;
        if found != 0 || stored != 0 {
            // "Reused" counts the locations something was kept for, less those where it did not fit.
            log::info!(
                "Recompiler in the last 5 s: {} blocks reused, {stored} translated ({replaced} of them in place of kept code \
                 that did not fit), {} KB kept",
                found.saturating_sub(replaced),
                kept / 1024
            );
        }
        *self = Self { last_found, ..Self::default() };
    }
}

#[cfg(test)]
mod tests;
