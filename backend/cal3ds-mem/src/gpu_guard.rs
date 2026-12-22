// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory/gpu_guard.{h,cpp} and the write guard of src/core/memory.cpp.
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-gpu-guard`: GPU/CPU shared-page guard, write counts, late writes and cell marks.
//!
//! With a decoder thread, queued GPU work reads guest memory later than the console would. This keeps the
//! game from changing that memory too early. The decoder notes the pages it reads and writes. At each
//! hand-over the emulation thread arms the pages that were read, so that the next write to one waits for
//! the decoder, and shuts the pages that are written, so that reads wait too. A page the game keeps writing
//! is volatile: it is not armed but copied at hand-over, and the decoder reads the copy.
//!
//! Lock order: the GPU core, the emulation side or the decoder side of this, page marks, then the write
//! guard. Never wait for the GPU with a lock of this held.
//!
//! `cfg(feature = "checked")` compares armed pages with a checksum, to find writes that nobody announced.
#![allow(unexpected_cfgs)] // Until Cargo.toml has the feature `checked`.

mod cell_marks;
#[cfg(any(test, feature = "checked"))]
mod checked;
mod guard_policy;
mod late_writes;
mod page_cells;
mod snapshot;
#[cfg(test)]
mod tests;
mod write_tally;

pub use cell_marks::{EDGE_GIVEN_UP, EDGE_PROBES, EDGE_SLOTS, EdgeSlot};
pub use snapshot::GpuSnapshot;

use crate::{GuestMemory, GuestSlice, PageMark};
use cal3ds_api::PAddr;
use cal3ds_api::gpu::GpuWait;
use cal3ds_api::regions::{PAGE_MASK, PAGE_SIZE};
use cell_marks::CellMarks;
use guard_policy::*;
use late_writes::LateWrites;
use page_cells::*;
use parking_lot::Mutex;
use snapshot::{Buffer, BufferPool};
use std::collections::HashMap;
use std::mem;
use std::ptr::NonNull;
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicU64,
    Ordering::{Relaxed, SeqCst},
};
use std::sync::{Arc, OnceLock, Weak};
use write_tally::WriteTally;

/// What the decoder read a range as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GpuUse {
    Other = 0,
    VertexData,
    IndexData,
    Texture,
    CalledList,
}

impl GpuUse {
    pub const COUNT: usize = Self::CalledList as usize + 1;

    fn from_u8(value: u8) -> Self {
        [Self::Other, Self::VertexData, Self::IndexData, Self::Texture, Self::CalledList][usize::from(value)]
    }
    /// A list's draws tell which vertex and index data it reads.
    fn is_draw_data(self) -> bool {
        matches!(self, Self::VertexData | Self::IndexData)
    }
}

/// Writes to a range since the start. A changed count means the content may have changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteCounts {
    /// Writes of the game to what a surface covers.
    pub cpu: u32,
    pub gpu: u32,
}

/// Which references of queued work to arm.
#[derive(Clone, Copy, Debug)]
pub struct ArmRequest<'a> {
    /// The list or transfer that is handed over, by its number in the queue.
    pub serial: u64,
    /// What is handed over: a list, a transfer or copy, or (neither) a fill, which reads nothing.
    pub for_list: bool,
    pub for_transfer: bool,
    /// Work up to this serial was queued before, and up to `done` is finished.
    pub queued_before: u64,
    pub done: u64,
    /// What a transfer reads. Held from this hand-over on, before the decoder has read it: a game that puts
    /// data into VRAM by a copy uses the source again as soon as it is told that the copy is done.
    pub source: Option<(PAddr, u32)>,
    /// What the work will write. Shut from this hand-over on: a game that clears VRAM and then puts data
    /// there would find the data cleared if the clearing came later.
    pub written: &'a [(PAddr, u32)],
    /// The list's draws were followed (`begin_wanted_copies`, `want_copy`): a volatile page of vertex or
    /// index data that none of them reads gets no copy.
    pub narrow: bool,
}

/// What arming did.
#[derive(Clone, Debug, Default)]
pub struct ArmedReads {
    pub snapshot_pages: u32,
    pub snapshot_bytes: u64,
    /// Copies of volatile pages that the decoder is to read instead of memory.
    pub snapshot: Option<Arc<GpuSnapshot>>,
}

/// Counters for the figures in the log. Taking them sets them back.
#[derive(Clone, Copy, Debug, Default)]
pub struct GuardFigures {
    /// Volatile pages left uncopied because no draw of their list read them.
    pub narrow_passes: u32,
    /// Pages the decoder read for the first time. Nothing held them for queued work until then, so a count
    /// that stays above zero in steady play is a place where a game can show torn data.
    pub first_reads: u32,
    /// Copied pages the decoder read.
    pub snapshot_reads: u32,
    /// Reads of a volatile page that had no copy.
    pub snapshot_misses: u32,
    /// Writes of the game that waited because queued work writes the page.
    pub gpu_written_waits: u32,
    pub late_writes: u32,
    /// Volatile pages by the checks (one in 16 VBlanks) since their last change; the last entry is 7 and more.
    pub volatile_ages: [u32; 8],

    /// `first_reads` by [`GpuUse`].
    pub first_reads_as: [u32; GpuUse::COUNT],
    /// Volatile pages now.
    pub volatile_pages: u32,
    /// Bytes copied for hand-overs.
    pub copied_bytes: u64,
    /// Copied pages of finished work, of which `snapshot_reads` were read.
    pub snapshot_given: u32,
    pub volatile: VolatileFigures,
    pub gpu_written: GpuWrittenFigures,
}

/// Of the volatile pages now.
#[derive(Clone, Copy, Debug, Default)]
pub struct VolatileFigures {
    /// How many had a copy read within the last 256 pieces of work that came with copies, within the last
    /// 2048, longer ago, and never.
    pub read: [u32; 4],
    /// How many the decoder last read as each [`GpuUse`], and those with a copy read within 256.
    pub read_as: [u32; GpuUse::COUNT],
    pub read_as_lately: [u32; GpuUse::COUNT],
    pub first: PAddr,
    pub last: PAddr,
    /// Runs of pages next to each other.
    pub runs: u32,
    /// Pages forgotten because nobody read them, since this was last asked.
    pub forgotten: u32,
    /// Pages armed again since the game left them alone, and those of them written again.
    pub armed_again: u32,
    pub written_again: u32,
}

/// Writes of the game to shut pages that waited for the decoder.
#[derive(Clone, Copy, Debug, Default)]
pub struct GpuWrittenFigures {
    /// By how long ago the GPU was last known to write there: 2 VBlanks, 4 seconds, longer.
    pub waited: [u32; 3],
    pub beside_surfaces: u32,
    /// Pages taken to be the game's again.
    pub given_back: u32,
    /// The pages most of them went to; `times` is 0 where there are fewer.
    pub most: [GpuWrittenPage; 6],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GpuWrittenPage {
    pub addr: PAddr,
    pub times: u32,
    /// VBlanks since the GPU was last known to write there.
    pub age: u64,
}

/// Bits of `EmulationSide::state`, `DecoderSide::noted` and, for the first three, of what is noted.
const LIST_READS: u8 = 1;
const ARMED: u8 = 2;
/// The same bit in `noted`, where nothing is armed.
const NOTED_WRITTEN: u8 = 2;
const GPU_WRITES: u8 = 4;
const SHUT: u8 = 8;
const TRANSFER_READS: u8 = 16;
const VOLATILE: u8 = 32;

/// Values of `GpuGuard::volatile_flag`.
const NOT_VOLATILE: u8 = 0;
const IS_VOLATILE: u8 = 1;
/// The decoder read it without a copy, and that is on its way to the emulation thread.
const READ_UNCOPIED: u8 = 2;

const NEVER: u64 = !0;

/// Pages whose marks the guard words depend on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GuardedMarks {
    pub watched: bool,
    pub armed: bool,
    pub shut: bool,
}

/// Words of the table for the runner of native code: two for each page of FCRAM (New 3DS size), then of
/// VRAM. The first has a bit for each 64-byte cell to which a store has to be handed to the emulator, the
/// second for each cell from which a load has to. A cell in only part of which that is so has an [`EdgeSlot`].
pub const GUARD_WORDS: usize = 2 * GPU_CELL_PAGES;

/// `MemorySystem` as the guard needs it.
trait PageHost {
    fn mark(&self, addr: PAddr, len: u32, mark: PageMark, on: bool);
    /// A page of FCRAM or VRAM, readable as a whole.
    fn page(&self, addr: PAddr) -> Option<NonNull<u8>>;
}

impl PageHost for GuestMemory {
    fn mark(&self, addr: PAddr, len: u32, mark: PageMark, on: bool) {
        GuestMemory::mark(self, addr, len, mark, on);
    }
    fn page(&self, addr: PAddr) -> Option<NonNull<u8>> {
        NonNull::new(self.phys(addr, PAGE_SIZE)?.as_ptr().cast_mut())
    }
}

/// # Safety
/// Both ranges are valid. Another thread may write `from` meanwhile, as in every read of guest memory.
unsafe fn copy_guest(from: NonNull<u8>, to: NonNull<u8>, len: usize) {
    // SAFETY: promised by the caller; the two are never the same memory.
    unsafe { from.copy_to_nonoverlapping(to, len) }
}

#[cfg(not(test))]
use cal3ds_common::math::hash64;
#[cfg(test)]
fn hash64(bytes: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

fn hash_page(host: &dyn PageHost, page: usize) -> Option<u64> {
    let from = host.page(cell_page_address(page))?;
    let mut bytes = [0; PAGE_SIZE as usize];
    // SAFETY: `PageHost::page` gives a whole page.
    unsafe { copy_guest(from, NonNull::from(&mut bytes).cast(), bytes.len()) };
    Some(hash64(&bytes))
}

fn zeroed<T: Default>(count: usize) -> Box<[T]> {
    std::iter::repeat_with(T::default).take(count).collect()
}

/// A page the game keeps writing while queued work reads it.
struct VolatilePage {
    page: u32,
    /// Checks in a row that found it unchanged, and how many of them arm it again.
    same: u32,
    looks_needed: u32,
    next_look: u64,
    checksum: u64,
    /// Such a page may still be armed for work that was handed over before it became volatile: until then.
    disarm_after: u64,
    /// When its copy was last read: turn of the snapshot, and the VBlank at which that was seen.
    read_turn: u32,
    read_vblank: u64,
    /// The list about to be handed over reads it.
    wanted: bool,
    /// The decoder read it without a copy: it is copied for every list until then.
    always_until: u64,
}

/// Only the emulation thread takes it.
#[derive(Default)]
struct EmulationSide {
    /// By page: what is known of it and how it is marked.
    state: Box<[u8]>,
    /// Pages that are known to be read or written, and not armed or shut now.
    to_arm: Vec<u32>,
    to_arm_transfer: Vec<u32>,
    to_shut: Vec<u32>,
    /// By page: the VBlank at which the GPU was last known to write it.
    gpu_wrote: Box<[u64]>,
    next_note_written: u64,
    /// In rising order of the page.
    volatile: Vec<VolatilePage>,
    /// By page: `looks_needed` when it was last volatile, and the VBlank at which it was armed again, or 0.
    looks_taken: Box<[u8]>,
    armed_again_at: Box<[u64]>,
    policy: FollowPolicy,

    gpu_written: GpuWrittenFigures,
    gpu_written_pages: HashMap<u32, u32>,
    armed_again: u32,
    written_again: u32,
    forgotten: u32,
    narrowed_out: u32,
    copied_bytes: u64,
    late_writes: u32,
    #[cfg(any(test, feature = "checked"))]
    checked: checked::ArmedChecksums,
}

impl EmulationSide {
    fn new() -> Self {
        Self {
            state: zeroed(GPU_CELL_PAGES),
            gpu_wrote: zeroed(GPU_CELL_PAGES),
            looks_taken: zeroed(GPU_CELL_PAGES),
            armed_again_at: zeroed(GPU_CELL_PAGES),
            ..Self::default()
        }
    }

    fn is(&self, page: usize, bits: u8) -> bool {
        self.state[page] & bits != 0
    }

    /// To be armed at the next hand-over of the kind that reads it.
    fn queue_arming(&mut self, page: u32) {
        if self.is(page as usize, LIST_READS) {
            self.to_arm.push(page);
        }
        if self.is(page as usize, TRANSFER_READS) {
            self.to_arm_transfer.push(page);
        }
    }

    /// The volatile pages of a stretch, as a range of `volatile`. All of them if the stretch is not
    /// memory of one kind.
    fn volatile_in(&self, addr: PAddr, len: u32) -> std::ops::Range<usize> {
        if len == 0 || self.volatile.is_empty() {
            return 0..0;
        }
        let Some(pages) = page_span(addr, len) else {
            return 0..self.volatile.len();
        };
        let below = |page: usize| self.volatile.partition_point(|entry| (entry.page as usize) < page);
        below(*pages.start())..below(*pages.end() + 1)
    }
}

/// The last stretches the decoder noted, to say each only once.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct NotedStretch {
    stretch: u64,
    what: u32,
}
const NOTED_STRETCHES: usize = 4096;

/// Only the decoder thread takes it, or the emulation thread while the decoder is idle.
struct DecoderSide {
    /// By page: `LIST_READS`, `NOTED_WRITTEN` and `TRANSFER_READS`, once that was handed to the other side.
    noted: Box<[u8]>,
    /// The bit of what the decoder is on: `LIST_READS` or `TRANSFER_READS`.
    reader: u8,
    written_cells: Box<[u64]>,
    /// By number of the cell, for those written in part.
    written_bytes: HashMap<u32, u64>,
    stretches: Box<[NotedStretch]>,
    snapshot: Option<Arc<GpuSnapshot>>,
    /// By page: place in the snapshot plus one, or 0.
    slots: Box<[u16]>,
    /// By place in the snapshot: whether it was read.
    read: Vec<bool>,
    /// Reads that lie partly in a copy and partly in memory, put together.
    stitched: Vec<Buffer>,
}

impl DecoderSide {
    fn new() -> Self {
        Self {
            noted: zeroed(GPU_CELL_PAGES),
            reader: LIST_READS,
            written_cells: zeroed(GPU_CELL_PAGES),
            written_bytes: HashMap::new(),
            stretches: zeroed(NOTED_STRETCHES),
            snapshot: None,
            slots: zeroed(GPU_CELL_PAGES),
            read: Vec::new(),
            stitched: Vec::new(),
        }
    }

    /// Notes what the GPU writes of a page; whether some of it is new.
    fn note_written(&mut self, part: PagePart) -> bool {
        let PagePart { page, first, last } = part;
        let mut whole = part.cells();
        let mut fresh = false;
        for cell in [first >> 6, last >> 6] {
            let bit = 1 << cell;
            let bytes = byte_mask(first.max(cell * 64) - cell * 64, last.min(cell * 64 + 63) - cell * 64);
            if bytes == !0 || whole & bit == 0 {
                continue;
            }
            whole &= !bit;
            if self.written_cells[page] & bit != 0 {
                continue;
            }
            let known = self.written_bytes.entry(page as u32 * 64 + cell).or_default();
            fresh |= *known & bytes != bytes;
            *known |= bytes;
        }
        fresh |= self.written_cells[page] & whole != whole;
        self.written_cells[page] |= whole;
        fresh
    }
}

/// On its way from one side to the other.
#[derive(Default)]
struct Noted {
    list_reads: Vec<u32>,
    transfer_reads: Vec<u32>,
    written: Vec<u32>,
    written_parts: Vec<PagePart>,
    /// Volatile pages that were read without a copy.
    uncopied: Vec<u32>,
    /// To the decoder: pages that are to be noted again when it reads them.
    forgotten: Vec<u32>,
}

/// Table of [`GUARD_WORDS`] in memory shared with the runner.
struct GuardWords(NonNull<[AtomicU64; GUARD_WORDS]>);

// SAFETY: points to atomics that `GpuGuard::attach_guard_words` was promised to stay valid.
unsafe impl Send for GuardWords {}
// SAFETY: as above.
unsafe impl Sync for GuardWords {}

impl GuardWords {
    fn words(&self) -> &[AtomicU64; GUARD_WORDS] {
        // SAFETY: promised to `attach_guard_words`.
        unsafe { self.0.as_ref() }
    }
}

pub struct GpuGuard {
    memory: OnceLock<Weak<GuestMemory>>,
    tracks: AtomicBool,
    emulation: Mutex<EmulationSide>,
    decoder: Mutex<DecoderSide>,
    /// Lists between the two. Held for a moment.
    noted: Mutex<Noted>,

    cells: CellMarks,
    cpu_writes: WriteTally,
    gpu_writes: WriteTally,
    late: LateWrites,
    guard_words: OnceLock<GuardWords>,
    /// By page: [`GuardedMarks`] as bits.
    marks: Box<[AtomicU8]>,
    /// By page: whether the rasterizer looked at it and found a surface newer than memory.
    holds_newer: Box<[AtomicBool]>,
    plugin_framebuffer: AtomicBool,

    /// By page, written by the decoder and only a guess for the emulation thread: what it was last read as,
    /// and all cells ever read.
    read_as: Box<[AtomicU8]>,
    read_cells: Box<[AtomicU64]>,
    /// Pages the GPU writes are to be noted anew, for `gpu_wrote` to be true.
    note_written_anew: AtomicBool,
    has_forgotten: AtomicBool,
    volatile_flag: Box<[AtomicU8]>,
    volatile_count: AtomicU32,
    has_uncopied: AtomicBool,
    uncopied_reads: AtomicU32,
    first_reads: [AtomicU32; GpuUse::COUNT],
    uses_snapshot: AtomicBool,
    /// Counts snapshots; by page the turn of the last one it was read from, 0 for never.
    snapshot_turn: AtomicU32,
    snapshot_last_read: Box<[AtomicU32]>,
    snapshot_given: AtomicU32,
    snapshot_read: AtomicU32,
    buffers: Arc<BufferPool>,
    #[cfg(any(test, feature = "checked"))]
    checks: checked::Checks,
}

impl GpuGuard {
    pub(crate) fn new() -> Self {
        Self {
            memory: OnceLock::new(),
            tracks: AtomicBool::new(false),
            emulation: Mutex::new(EmulationSide::new()),
            decoder: Mutex::new(DecoderSide::new()),
            noted: Mutex::default(),
            cells: CellMarks::new(),
            cpu_writes: WriteTally::new(),
            gpu_writes: WriteTally::new(),
            late: LateWrites::default(),
            guard_words: OnceLock::new(),
            marks: zeroed(GPU_CELL_PAGES),
            holds_newer: zeroed(GPU_CELL_PAGES),
            plugin_framebuffer: AtomicBool::new(false),
            read_as: zeroed(GPU_CELL_PAGES),
            read_cells: zeroed(GPU_CELL_PAGES),
            note_written_anew: AtomicBool::new(false),
            has_forgotten: AtomicBool::new(false),
            volatile_flag: zeroed(GPU_CELL_PAGES),
            volatile_count: AtomicU32::new(0),
            has_uncopied: AtomicBool::new(false),
            uncopied_reads: AtomicU32::new(0),
            first_reads: Default::default(),
            uses_snapshot: AtomicBool::new(false),
            snapshot_turn: AtomicU32::new(1),
            snapshot_last_read: zeroed(GPU_CELL_PAGES),
            snapshot_given: AtomicU32::new(0),
            snapshot_read: AtomicU32::new(0),
            buffers: Arc::default(),
            #[cfg(any(test, feature = "checked"))]
            checks: checked::Checks::new(),
        }
    }

    /// Says whose pages these are. `GuestMemory::new` calls it once.
    pub(crate) fn bind(&self, memory: &Arc<GuestMemory>) {
        assert!(self.memory.set(Arc::downgrade(memory)).is_ok(), "the guard is bound already");
    }

    fn host(&self) -> Arc<GuestMemory> {
        self.memory.get().and_then(Weak::upgrade).expect("GuestMemory::new binds the guard")
    }

    /// Keeps the table for the runner of native code. Without it none is kept: it costs a lock and a look
    /// at the marks for every page of every surface and target.
    ///
    /// # Safety
    /// `words` stays valid for as long as `self`, and only atomic accesses are made to it.
    pub(crate) unsafe fn attach_guard_words(&self, words: NonNull<[AtomicU64; GUARD_WORDS]>) {
        assert!(self.guard_words.set(GuardWords(words)).is_ok(), "the guard has a table already");
        self.fill_guard_words();
    }

    /// Keeps the slots of partly covered cells in memory shared with the runner, before any is used.
    ///
    /// # Safety
    /// As for [`Self::attach_guard_words`].
    pub(crate) unsafe fn attach_edges(&self, slots: NonNull<[EdgeSlot; EDGE_SLOTS]>) {
        // SAFETY: promised by the caller.
        unsafe { self.cells.attach_edges(slots) }
    }

    /// Everything has to come to the emulator until something is known of a page.
    fn fill_guard_words(&self) {
        let _lock = self.late.lock();
        if let Some(table) = self.guard_words.get() {
            table.words().iter().for_each(|word| word.store(!0, Relaxed));
        }
    }

    // Marks and cells of pages.

    /// `GuestMemory::mark` says so for each page whose marks it changed, after it did.
    pub(crate) fn set_page_marks(&self, addr: PAddr, marks: GuardedMarks) {
        if let Some(page) = cell_page(addr) {
            let bits = u8::from(marks.watched) | u8::from(marks.armed) << 1 | u8::from(marks.shut) << 2;
            self.marks[page].store(bits, Relaxed);
            self.refresh_guard_words(page);
        }
    }

    fn page_marks(&self, page: usize) -> GuardedMarks {
        let bits = self.marks[page].load(Relaxed);
        GuardedMarks { watched: bits & 1 != 0, armed: bits & 2 != 0, shut: bits & 4 != 0 }
    }

    /// A plugin's framebuffer shows main memory at a third address, so all of it counts as watched.
    pub(crate) fn set_plugin_framebuffer(&self, shown: bool) {
        self.plugin_framebuffer.store(shown, Relaxed);
    }

    /// Computes the two words of a page, and the bytes of its partly covered cells.
    ///
    /// Watched: every cell. Shut and not armed: what a surface covers and what the GPU is known to write.
    /// Shut and armed: every cell. Otherwise a store has to come where a surface covers the cell, and
    /// anywhere on an armed page; a load anywhere until the rasterizer found something newer on the page,
    /// and then where a surface covers it. No load has to come from a range that the game is given late.
    ///
    /// Whoever changes marks or cells calls this afterwards: the last to do so has seen every change.
    fn refresh_guard_words(&self, page: usize) {
        let Some(table) = self.guard_words.get() else {
            return;
        };
        let ranges = self.late.lock();
        let vblank = self.late.vblank();
        let mut marks = self.page_marks(page);
        marks.watched |= page < FCRAM_PAGES && self.plugin_framebuffer.load(Relaxed);
        let newer = self.holds_newer[page].load(Relaxed);
        let needs = |covered: u64, written: u64| match marks {
            GuardedMarks { watched: true, .. } | GuardedMarks { shut: true, armed: true, .. } => (!0, !0),
            GuardedMarks { shut: true, .. } => (covered | written, covered | written),
            _ => (if marks.armed { !0 } else { covered }, if newer { covered } else { !0 }),
        };
        let (mut for_write, mut for_read) = needs(self.cells.surface_cells(page), self.cells.written_cells(page));
        let start = u64::from(cell_page_address(page).0);
        for range in ranges.iter().filter(|range| range.is_live(vblank)) {
            if let Some((from, to)) = range.overlap(start, u64::from(PAGE_SIZE)) {
                // The cells that lie wholly in it.
                let (from, to) = (from.div_ceil(64), to / 64);
                if to > from {
                    for_read &= !byte_mask(from as u32, to as u32 - 1);
                }
            }
        }
        // The same for the bytes of a cell that is covered or written in part. The bytes before the bits:
        // the runner looks at a cell's bytes only where its bit is set.
        let mut partial = self.cells.partial_cells(page);
        while partial != 0 {
            let cell = partial.trailing_zeros();
            let bit = 1 << cell;
            partial ^= bit;
            let Some(slot) = self.cells.find_edge(page, cell) else {
                continue;
            };
            let (write_bytes, mut read_bytes) = needs(slot.covered.load(Relaxed), slot.written.load(Relaxed));
            for range in ranges.iter().filter(|range| range.is_live(vblank)) {
                if let Some((from, to)) = range.overlap(start + u64::from(cell) * 64, 64) {
                    read_bytes &= !byte_mask(from as u32, to as u32 - 1);
                }
            }
            for_write = if write_bytes != 0 { for_write | bit } else { for_write & !bit };
            for_read = if read_bytes != 0 { for_read | bit } else { for_read & !bit };
            slot.for_write.store(write_bytes, Relaxed);
            slot.for_read.store(read_bytes, Relaxed);
        }
        table.words()[2 * page].store(for_write, Relaxed);
        table.words()[2 * page + 1].store(for_read, Relaxed);
    }

    fn refresh_over(&self, addr: PAddr, len: u32) {
        page_parts(addr, len).for_each(|part| self.refresh_guard_words(part.page));
    }

    /// Which bytes of the pages surfaces cover, so that a write beside a surface stays cheap. Taking marks back
    /// may take back more than the range; the caller then sets again what other surfaces cover there.
    pub fn set_surface_cells(&self, addr: PAddr, len: u32, covered: bool) {
        for PagePart { page, first, last } in page_parts(addr, len) {
            {
                let _lock = self.late.lock();
                if covered {
                    self.cells.add_covered(page, first, last);
                } else {
                    self.cells.remove_covered(page, first, last);
                }
            }
            self.refresh_guard_words(page);
        }
    }

    pub fn clear_surface_cells(&self) {
        {
            let _lock = self.late.lock();
            self.cells.clear_covered();
        }
        self.holds_newer.iter().for_each(|newer| newer.store(false, Relaxed));
        if self.guard_words.get().is_some() {
            (0..GPU_CELL_PAGES).for_each(|page| self.refresh_guard_words(page));
        }
    }

    /// The rasterizer looked at the pages for a read of the game. `newer`: a surface there is newer than
    /// memory, so from now on only reads that touch what a surface covers are announced. `false` when it marks
    /// the pages readable, or no longer: the next announced read looks again.
    pub fn note_holds_newer(&self, addr: PAddr, len: u32, newer: bool) {
        for part in page_parts(addr, len) {
            self.holds_newer[part.page].store(newer, Relaxed);
            self.refresh_guard_words(part.page);
        }
    }

    /// Whether [`Self::note_holds_newer`] said so of the page of the address.
    pub(crate) fn holds_newer(&self, addr: PAddr) -> bool {
        cell_page(addr).is_some_and(|page| self.holds_newer[page].load(Relaxed))
    }

    pub(crate) fn touches_covered(&self, addr: PAddr, len: u32) -> bool {
        page_parts(addr, len).any(|part| self.cells.touches_covered(part.page, part.first, part.last))
    }

    /// Whether the range touches what the GPU is known to write.
    pub(crate) fn touches_gpu_written(&self, addr: PAddr, len: u32) -> bool {
        page_parts(addr, len).any(|part| self.cells.touches_written(part.page, part.first, part.last))
    }

    /// For the classification of a wait: what the decoder reads there, if it reads the cells of the range
    /// and not only others of the page. A guess, as the decoder may be about to change it.
    ///
    /// The cells only grow, so they say nothing of a page that is not armed. Ask for the part of the range on
    /// one armed page at a time, after [`Self::touches_covered`] for the same part.
    pub(crate) fn write_wait_on_reference(&self, addr: PAddr, len: u32) -> Option<GpuWait> {
        let part = page_parts(addr, len).find(|part| self.read_cells[part.page].load(Relaxed) & part.cells() != 0)?;
        Some(match self.read_as(part.page) {
            GpuUse::VertexData => GpuWait::WriteVertexData,
            GpuUse::IndexData => GpuWait::WriteIndexData,
            GpuUse::Texture => GpuWait::WriteTexture,
            GpuUse::CalledList => GpuWait::WriteCalledList,
            GpuUse::Other => GpuWait::WriteOtherReference,
        })
    }

    fn read_as(&self, page: usize) -> GpuUse {
        GpuUse::from_u8(self.read_as[page].load(Relaxed))
    }

    /// For the reports of a profiling build, the part of `DescribePage` that is known here: 32 found to hold
    /// something newer, 64 the address's cell is covered, 128 written by the GPU, 256 the guard word has it
    /// for stores, 512 for loads, 1024 its byte is covered, 2048 written.
    pub(crate) fn describe(&self, addr: PAddr) -> u32 {
        let Some(page) = cell_page(addr) else {
            return 0;
        };
        let cell = (addr.0 & PAGE_MASK) >> 6;
        let has = |word: u64, bit: u32| word >> bit & 1 != 0;
        let word =
            |which: usize| self.guard_words.get().map_or(0, |table| table.words()[2 * page + which].load(Relaxed));
        [
            self.holds_newer[page].load(Relaxed),
            has(self.cells.surface_cells(page), cell),
            has(self.cells.written_cells(page), cell),
            has(word(0), cell),
            has(word(1), cell),
            has(self.cells.covered_bytes(page, cell), addr.0 & 63),
            has(self.cells.written_bytes(page, cell), addr.0 & 63),
        ]
        .iter()
        .enumerate()
        .fold(0, |bits, (i, &set)| bits | u32::from(set) << (5 + i))
    }

    // What the decoder notes.

    /// Decoder thread: starts or stops recording. While off, every access waits instead.
    pub fn track_references(&self, on: bool) {
        self.tracks.store(on, SeqCst);
    }

    /// Decoder thread: queued work read or wrote the range.
    pub fn note_gpu_read(&self, addr: PAddr, len: u32, what: GpuUse) {
        if self.tracks.load(Relaxed) && len != 0 {
            let decoder = &mut *self.decoder.lock();
            let reader = decoder.reader;
            self.note_pages(decoder, addr, len, reader, what);
        }
    }

    pub fn note_gpu_written(&self, addr: PAddr, len: u32) {
        self.gpu_writes.note(addr, len);
        #[cfg(any(test, feature = "checked"))]
        self.checks.note_gpu_written(addr, len);
        if self.tracks.load(Relaxed) && len != 0 {
            self.note_pages(&mut self.decoder.lock(), addr, len, NOTED_WRITTEN, GpuUse::Other);
        }
    }

    fn note_pages(&self, decoder: &mut DecoderSide, addr: PAddr, len: u32, bit: u8, what: GpuUse) {
        let noted =
            NotedStretch { stretch: u64::from(addr.0) << 32 | u64::from(len), what: u32::from(bit) << 8 | what as u32 };
        let place = &mut decoder.stretches[(noted.stretch.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52) as usize];
        if mem::replace(place, noted) == noted {
            return;
        }
        for part in page_parts(addr, len) {
            let page = part.page;
            if bit == NOTED_WRITTEN {
                if decoder.note_written(part) {
                    self.noted.lock().written_parts.push(part);
                }
            } else {
                self.read_cells[page].fetch_or(part.cells(), Relaxed);
                self.read_as[page].store(what as u8, Relaxed);
            }
            if decoder.noted[page] & bit != 0 {
                continue;
            }
            decoder.noted[page] |= bit;
            if bit != NOTED_WRITTEN {
                self.first_reads[what as usize].fetch_add(1, Relaxed);
            }
            let mut lists = self.noted.lock();
            match bit {
                LIST_READS => &mut lists.list_reads,
                NOTED_WRITTEN => &mut lists.written,
                _ => &mut lists.transfer_reads,
            }
            .push(page as u32);
        }
    }

    /// Decoder thread: what it does now is a transfer, not a list. What it reads is armed again only for work
    /// of that kind.
    pub fn set_reader_is_transfer(&self, transfer: bool) {
        let mut decoder = self.decoder.lock();
        decoder.reader = if transfer { TRANSFER_READS } else { LIST_READS };
        if self.note_written_anew.load(Relaxed) {
            self.note_written_anew.store(false, Relaxed);
            decoder.noted.iter_mut().for_each(|noted| *noted &= !NOTED_WRITTEN);
            decoder.stretches.fill(NotedStretch::default());
        }
        if self.has_forgotten.load(Relaxed) {
            let pages = {
                let mut lists = self.noted.lock();
                self.has_forgotten.store(false, Relaxed);
                mem::take(&mut lists.forgotten)
            };
            for page in pages {
                decoder.noted[page as usize] &= !(LIST_READS | TRANSFER_READS);
            }
            decoder.stretches.fill(NotedStretch::default());
        }
    }

    // Arming, on the emulation thread.

    /// Emulation thread, when it hands work over.
    pub fn arm(&self, request: &ArmRequest<'_>) -> ArmedReads {
        self.arm_on(&*self.host(), request)
    }

    fn arm_on(&self, host: &dyn PageHost, request: &ArmRequest<'_>) -> ArmedReads {
        let vblank = self.late.vblank();
        let emu = &mut *self.emulation.lock();
        self.learn(emu, request, vblank);
        let armed = self.copy_volatile(emu, host, request, vblank);
        if request.for_list {
            let pages = mem::take(&mut emu.to_arm);
            self.mark_pages(emu, host, pages, PageMark::Armed);
        }
        if request.for_transfer {
            let pages = mem::take(&mut emu.to_arm_transfer);
            self.mark_pages(emu, host, pages, PageMark::Armed);
        }
        let pages = mem::take(&mut emu.to_shut);
        self.mark_pages(emu, host, pages, PageMark::Shut);
        #[cfg(any(test, feature = "checked"))]
        self.sweep_checked(emu, host);
        armed
    }

    fn add_gpu_written(&self, part: PagePart) {
        let PagePart { page, first, last } = part;
        if !self.cells.writes_all_of(page, first, last) {
            let _lock = self.late.lock();
            self.cells.add_written(page, first, last);
        }
        self.refresh_guard_words(page);
    }

    /// Takes over what the decoder noted and what the request names.
    fn learn(&self, emu: &mut EmulationSide, request: &ArmRequest<'_>, vblank: u64) {
        let mut fresh = {
            let mut lists = self.noted.lock();
            let uncopied = if self.has_uncopied.load(Relaxed) {
                self.has_uncopied.store(false, Relaxed);
                mem::take(&mut lists.uncopied)
            } else {
                Vec::new()
            };
            Noted {
                list_reads: mem::take(&mut lists.list_reads),
                transfer_reads: mem::take(&mut lists.transfer_reads),
                written: mem::take(&mut lists.written),
                written_parts: mem::take(&mut lists.written_parts),
                uncopied,
                forgotten: Vec::new(),
            }
        };
        for page in fresh.uncopied {
            if let Ok(at) = emu.volatile.binary_search_by_key(&page, |entry| entry.page) {
                emu.volatile[at].always_until = vblank + ALWAYS_COPIED_FOR;
            }
        }
        for &page in &fresh.written {
            emu.gpu_wrote[page as usize] = vblank;
        }
        fresh.written_parts.into_iter().for_each(|part| self.add_gpu_written(part));
        if let Some((addr, len)) = request.source.filter(|_| request.for_transfer) {
            fresh.transfer_reads.extend(page_parts(addr, len).map(|part| part.page as u32));
        }
        for part in request.written.iter().flat_map(|&(addr, len)| page_parts(addr, len)) {
            self.add_gpu_written(part);
            emu.gpu_wrote[part.page] = vblank;
            fresh.written.push(part.page as u32);
        }
        for (pages, waiting, known) in [
            (fresh.list_reads, &mut emu.to_arm, LIST_READS),
            (fresh.transfer_reads, &mut emu.to_arm_transfer, TRANSFER_READS),
            (fresh.written, &mut emu.to_shut, GPU_WRITES),
        ] {
            for page in pages {
                let state = &mut emu.state[page as usize];
                if *state & known == 0 {
                    *state |= known;
                    waiting.push(page);
                }
            }
        }
    }

    /// Frees volatile pages that are armed for work that is done.
    fn free_volatile(emu: &mut EmulationSide, host: &dyn PageHost, at: usize, done: u64) {
        let entry = &emu.volatile[at];
        let page = entry.page as usize;
        if emu.state[page] & ARMED != 0 && entry.disarm_after != NEVER && done >= entry.disarm_after {
            host.mark(cell_page_address(page), PAGE_SIZE, PageMark::Armed, false);
            emu.state[page] &= !ARMED;
        }
    }

    /// Copies the volatile pages that the work may read, and looks whether some have become quiet.
    fn copy_volatile(
        &self,
        emu: &mut EmulationSide,
        host: &dyn PageHost,
        request: &ArmRequest<'_>,
        vblank: u64,
    ) -> ArmedReads {
        let mut wanted = Vec::new();
        let mut forgotten = Vec::new();
        for at in 0..emu.volatile.len() {
            let page = emu.volatile[at].page as usize;
            if emu.is(page, ARMED) && emu.volatile[at].disarm_after == NEVER {
                emu.volatile[at].disarm_after = request.queued_before;
            }
            Self::free_volatile(emu, host, at, request.done);
            if !(request.for_list && emu.is(page, LIST_READS) || request.for_transfer && emu.is(page, TRANSFER_READS)) {
                continue;
            }
            let entry = &emu.volatile[at];
            if request.narrow && !entry.wanted && vblank >= entry.always_until && self.read_as(page).is_draw_data() {
                emu.narrowed_out += 1;
                emu.policy.note_saved_copy();
                if self.volatile_flag[page].load(Relaxed) == READ_UNCOPIED {
                    self.volatile_flag[page].store(IS_VOLATILE, Relaxed);
                }
                self.look(emu, at, vblank, &mut forgotten, || hash_page(host, page).unwrap_or(0));
                continue;
            }
            wanted.push(at);
        }

        let mut armed = ArmedReads::default();
        if !wanted.is_empty() {
            let bytes = self.buffers.take(wanted.len() * PAGE_SIZE as usize);
            let mut pages = Vec::with_capacity(wanted.len());
            for (slot, &at) in wanted.iter().enumerate() {
                let page = emu.volatile[at].page;
                let copy = bytes.at(slot * PAGE_SIZE as usize);
                // SAFETY: a whole page of the buffer, which nobody else has.
                let content = unsafe {
                    match host.page(cell_page_address(page as usize)) {
                        Some(from) => copy_guest(from, copy, PAGE_SIZE as usize),
                        None => copy.write_bytes(0, PAGE_SIZE as usize),
                    }
                    std::slice::from_raw_parts(copy.as_ptr(), PAGE_SIZE as usize)
                };
                pages.push(page);
                self.look(emu, at, vblank, &mut forgotten, || hash64(content));
            }
            armed.snapshot_pages = pages.len() as u32;
            armed.snapshot_bytes = pages.len() as u64 * u64::from(PAGE_SIZE);
            armed.snapshot = Some(Arc::new(GpuSnapshot { pages, bytes: Some(bytes) }));
            emu.copied_bytes += armed.snapshot_bytes;
        }

        let state = &emu.state;
        emu.volatile.retain(|entry| {
            let page = entry.page as usize;
            let stays = state[page] & VOLATILE != 0;
            if !stays {
                self.volatile_flag[page].store(NOT_VOLATILE, Relaxed);
                self.volatile_count.fetch_sub(1, Relaxed);
            }
            stays
        });
        if !forgotten.is_empty() {
            for &page in &forgotten {
                self.snapshot_last_read[page as usize].store(0, Relaxed);
            }
            emu.forgotten += forgotten.len() as u32;
            let mut lists = self.noted.lock();
            lists.forgotten.append(&mut forgotten);
            self.has_forgotten.store(true, Relaxed);
        }
        armed
    }

    /// Now and then: ends a page's being volatile if the decoder no longer reads it, or the game no longer
    /// writes it.
    fn look(
        &self,
        emu: &mut EmulationSide,
        at: usize,
        vblank: u64,
        forgotten: &mut Vec<u32>,
        checksum: impl FnOnce() -> u64,
    ) {
        let entry = &mut emu.volatile[at];
        if vblank < entry.next_look {
            return;
        }
        entry.next_look = vblank + LOOK_EVERY;
        let page = entry.page;
        let state = &mut emu.state[page as usize];
        let read_turn = self.snapshot_last_read[page as usize].load(Relaxed);
        if read_turn != entry.read_turn {
            entry.read_turn = read_turn;
            entry.read_vblank = vblank;
        } else if *state & ARMED == 0 && vblank - entry.read_vblank > FORGET_AFTER {
            *state &= !(LIST_READS | TRANSFER_READS | VOLATILE);
            forgotten.push(page);
            return;
        }
        let checksum = checksum();
        if checksum != entry.checksum {
            entry.checksum = checksum;
            entry.same = 0;
            return;
        }
        entry.same += 1;
        if entry.same >= entry.looks_needed && *state & ARMED == 0 {
            *state &= !VOLATILE;
            emu.queue_arming(page);
            emu.armed_again_at[page as usize] = vblank;
            emu.armed_again += 1;
        }
    }

    /// Arms or shuts pages, in runs.
    fn mark_pages(&self, emu: &mut EmulationSide, host: &dyn PageHost, mut pages: Vec<u32>, mark: PageMark) {
        let arms = mark == PageMark::Armed;
        let now = if arms { ARMED } else { SHUT };
        pages.retain(|&page| {
            let page = page as usize;
            if emu.is(page, now) || arms && emu.is(page, VOLATILE) {
                return false;
            }
            emu.state[page] |= now;
            #[cfg(any(test, feature = "checked"))]
            self.check_from_now_on(emu, host, page, arms);
            true
        });
        pages.sort_unstable();
        // (Main memory and VRAM have numbers next to each other, but no addresses.)
        for run in pages.chunk_by(|a, b| b - a == 1 && *b as usize != FCRAM_PAGES) {
            host.mark(cell_page_address(run[0] as usize), run.len() as u32 * PAGE_SIZE, mark, true);
        }
    }

    fn add_volatile(&self, emu: &mut EmulationSide, page: usize, vblank: u64) {
        if emu.is(page, VOLATILE) || emu.volatile.len() >= MAX_VOLATILE_PAGES {
            return;
        }
        emu.state[page] |= VOLATILE;
        self.volatile_flag[page].store(IS_VOLATILE, Relaxed);
        self.volatile_count.fetch_add(1, Relaxed);
        let armed_again_at = mem::take(&mut emu.armed_again_at[page]);
        let looks_needed = if armed_again_at != 0 {
            emu.written_again += 1;
            looks_needed_on_repromotion(emu.looks_taken[page], vblank - armed_again_at)
        } else {
            1
        };
        emu.looks_taken[page] = looks_needed as u8;
        let entry = VolatilePage {
            page: page as u32,
            same: 0,
            looks_needed,
            next_look: vblank + (page as u64 & 7),
            checksum: 0,
            disarm_after: NEVER,
            read_turn: self.snapshot_last_read[page].load(Relaxed),
            read_vblank: vblank,
            wanted: false,
            always_until: 0,
        };
        let at = emu.volatile.partition_point(|other| other.page < entry.page);
        emu.volatile.insert(at, entry);
    }

    /// Emulation thread, after it waited for the decoder: the game reads or (`written`) writes the range now.
    /// The pages are free until the next hand-over. A page that was armed for reads and is written becomes
    /// volatile, and a shut page the GPU has not written for long is the game's again.
    pub fn disarm_range(&self, addr: PAddr, len: u32, written: bool) {
        // Asked before the host is looked up: without a decoder thread this is all there is to it.
        if self.tracks.load(Relaxed) && len != 0 {
            self.disarm_range_on(&*self.host(), addr, len, written);
        }
    }

    fn disarm_range_on(&self, host: &dyn PageHost, addr: PAddr, len: u32, written: bool) {
        let vblank = self.late.vblank();
        let emu = &mut *self.emulation.lock();
        for PagePart { page, .. } in page_parts(addr, len) {
            let start = cell_page_address(page);
            if emu.is(page, ARMED) {
                #[cfg(any(test, feature = "checked"))]
                self.check_before_access(emu, host, page, written);
                if written {
                    host.mark(start, PAGE_SIZE, PageMark::Armed, false);
                    emu.state[page] &= !ARMED;
                    self.add_volatile(emu, page, vblank);
                    if !emu.is(page, VOLATILE) {
                        emu.queue_arming(page as u32);
                    }
                }
            }
            if emu.is(page, SHUT) {
                host.mark(start, PAGE_SIZE, PageMark::Shut, false);
                emu.state[page] &= !SHUT;
                if written && should_give_back_written(vblank - emu.gpu_wrote[page]) {
                    emu.state[page] &= !GPU_WRITES;
                    emu.gpu_written.given_back += 1;
                } else {
                    emu.to_shut.push(page as u32);
                }
            }
        }
    }

    /// Work up to `serial` is done: its references no longer hold writes back. Volatile pages that were
    /// still armed for it are freed. The others stay armed for the work to come; a write to one finds the
    /// decoder idle and frees it by [`Self::disarm_range`]. The next [`Self::arm`] does the same by itself.
    pub fn disarm(&self, serial: u64) {
        self.disarm_on(&*self.host(), serial);
    }

    fn disarm_on(&self, host: &dyn PageHost, serial: u64) {
        let emu = &mut *self.emulation.lock();
        for at in 0..emu.volatile.len() {
            Self::free_volatile(emu, host, at, serial);
        }
    }

    /// Frees every page, to be armed again at the next hand-over. With the decoder idle: before the state is
    /// written out, page tables and all.
    pub fn disarm_all(&self) {
        self.disarm_all_on(&*self.host());
    }

    fn disarm_all_on(&self, host: &dyn PageHost) {
        let emu = &mut *self.emulation.lock();
        for page in 0..GPU_CELL_PAGES {
            let addr = cell_page_address(page);
            if emu.is(page, ARMED) {
                host.mark(addr, PAGE_SIZE, PageMark::Armed, false);
                emu.state[page] &= !ARMED;
                if !emu.is(page, VOLATILE) {
                    emu.queue_arming(page as u32);
                }
            }
            if emu.is(page, SHUT) {
                host.mark(addr, PAGE_SIZE, PageMark::Shut, false);
                emu.state[page] &= !SHUT;
                emu.to_shut.push(page as u32);
            }
        }
        for entry in &mut emu.volatile {
            entry.disarm_after = NEVER;
        }
        #[cfg(any(test, feature = "checked"))]
        emu.checked.clear();
    }

    /// Emulation thread: the game writes an armed page while the decoder has work, but not what the decoder
    /// reads of it. The page is copied at hand-overs from now on, and stays armed until what is queued is done.
    pub fn want_volatile(&self, addr: PAddr, len: u32) {
        let vblank = self.late.vblank();
        let emu = &mut *self.emulation.lock();
        for PagePart { page, .. } in page_parts(addr, len) {
            if emu.is(page, ARMED) {
                #[cfg(any(test, feature = "checked"))]
                emu.checked.forget(page);
                self.add_volatile(emu, page, vblank);
            }
        }
    }

    // Write counts.

    pub fn write_counts(&self, addr: PAddr, len: u32) -> WriteCounts {
        WriteCounts { cpu: self.cpu_writes.count(addr, len), gpu: self.gpu_writes.count(addr, len) }
    }

    /// The rasterizer was told that the game wrote what a surface covers. Counted apart from the content: a
    /// game that writes a texture again as it was has not changed it. Also for a write that bypassed the guest
    /// path, such as a DMA by a service.
    pub fn note_cpu_written(&self, addr: PAddr, len: u32) {
        self.cpu_writes.note(addr, len);
    }

    // Copies.

    /// Emulation thread. The range changes between frames while the GPU reads it, so a copy at hand-over
    /// saves waits.
    pub fn is_volatile(&self, addr: PAddr, len: u32) -> bool {
        !self.emulation.lock().volatile_in(addr, len).is_empty()
    }

    /// Emulation thread, before it follows a list's draws: takes the marks of the last list back. `false`
    /// if no volatile page holds vertex or index data, or following does not pay for now; then every volatile
    /// page is copied.
    pub fn begin_wanted_copies(&self) -> bool {
        let emu = &mut *self.emulation.lock();
        let mut any = false;
        for entry in &mut emu.volatile {
            entry.wanted = false;
            any |= self.read_as(entry.page as usize).is_draw_data();
        }
        any && emu.policy.is_active(self.late.vblank())
    }

    /// Emulation thread: the list about to be handed over reads the range.
    pub fn want_copy(&self, addr: PAddr, len: u32) {
        let emu = &mut *self.emulation.lock();
        let range = emu.volatile_in(addr, len);
        emu.volatile[range].iter_mut().for_each(|entry| entry.wanted = true);
    }

    /// Emulation thread: how many draws the list had that was just followed. Where following costs more than
    /// the copies it saves, [`Self::begin_wanted_copies`] says no for a while.
    pub fn note_draws_followed(&self, draws: u32) {
        self.emulation.lock().policy.note_draws(draws, self.late.vblank());
    }

    /// Decoder thread: reads through this snapshot until the next call.
    pub fn use_snapshot(&self, snapshot: Option<Arc<GpuSnapshot>>) {
        let decoder = &mut *self.decoder.lock();
        if let Some(old) = decoder.snapshot.take() {
            let turn = self.snapshot_turn.fetch_add(1, Relaxed);
            let mut read = 0;
            for (&page, &was_read) in old.pages.iter().zip(&decoder.read) {
                decoder.slots[page as usize] = 0;
                if was_read {
                    read += 1;
                    self.snapshot_last_read[page as usize].store(turn, Relaxed);
                }
            }
            self.snapshot_given.fetch_add(old.pages.len() as u32, Relaxed);
            self.snapshot_read.fetch_add(read, Relaxed);
            decoder.stitched.clear();
        }
        if let Some(new) = &snapshot {
            decoder.read.clear();
            decoder.read.resize(new.pages.len(), false);
            for (slot, &page) in new.pages.iter().enumerate() {
                decoder.slots[page as usize] = slot as u16 + 1;
            }
        }
        self.uses_snapshot.store(snapshot.is_some(), Relaxed);
        decoder.snapshot = snapshot;
    }

    /// Where the decoder reads a stretch from instead of `direct`, the memory itself: the snapshot, or a mix of
    /// both put together. `None` for memory. `direct` has to be readable for `len` bytes.
    fn read_instead(&self, addr: PAddr, len: u32, direct: NonNull<u8>) -> Option<NonNull<u8>> {
        // Both change only on this thread, or while it is idle: most reads end here.
        let uses_snapshot = self.uses_snapshot.load(Relaxed);
        let any_volatile = self.volatile_count.load(Relaxed) != 0;
        if !uses_snapshot && !any_volatile {
            return None;
        }
        let pages = page_span(addr, len)?;
        let decoder = &mut *self.decoder.lock();
        if decoder.reader == LIST_READS && any_volatile {
            self.note_uncopied_reads(decoder, pages.clone());
        }
        let snapshot = decoder.snapshot.as_ref()?;
        let mut copied = 0;
        for slot in &decoder.slots[pages.clone()] {
            if let Some(at) = usize::from(*slot).checked_sub(1) {
                decoder.read[at] = true;
                copied += 1;
            }
        }
        let in_page = addr.0 & PAGE_MASK;
        let copy_of = |page: usize| Some(snapshot.page(usize::from(decoder.slots[page]).checked_sub(1)?));
        if copied == 0 {
            return None;
        }
        if copied == pages.clone().count() {
            // Pages next to each other are so in the snapshot.
            // SAFETY: inside the first page of the copy.
            return Some(unsafe { copy_of(*pages.start())?.add(in_page as usize) });
        }
        let whole = self.buffers.take(len as usize);
        let mut done = 0;
        for page in pages.clone() {
            let from = if page == *pages.start() { in_page } else { 0 };
            let take = (len - done).min(PAGE_SIZE - from);
            // SAFETY: `from + take` stays in the page of the copy, and `done + take` in `len`.
            unsafe {
                let source = match copy_of(page) {
                    Some(copy) => copy.add(from as usize),
                    None => direct.add(done as usize),
                };
                copy_guest(source, whole.at(done as usize), take as usize);
            }
            done += take;
        }
        let start = whole.at(0);
        decoder.stitched.push(whole);
        Some(start)
    }

    /// A list reads volatile pages for which it has no copy: they are copied for every list for a while.
    fn note_uncopied_reads(&self, decoder: &DecoderSide, pages: std::ops::RangeInclusive<usize>) {
        for page in pages {
            let flag = &self.volatile_flag[page];
            if flag.load(Relaxed) == NOT_VOLATILE || decoder.slots[page] != 0 {
                continue;
            }
            self.uncopied_reads.fetch_add(1, Relaxed);
            if flag.swap(READ_UNCOPIED, Relaxed) == IS_VOLATILE {
                let mut lists = self.noted.lock();
                lists.uncopied.push(page as u32);
                self.has_uncopied.store(true, Relaxed);
            }
        }
    }

    // Late writes.

    /// Emulation thread: the rasterizer gives the game this range late from now on. Reads of it go to memory
    /// as it is, for as long as late writes keep coming.
    pub fn exempt_reads(&self, addr: PAddr, len: u32) {
        self.late.exempt_reads(addr, len, |addr, len| self.refresh_over(addr, len));
    }

    pub(crate) fn is_exempt_read(&self, addr: PAddr, len: u32) -> bool {
        self.late.is_exempt(addr, len)
    }

    /// A write that waits until the next VBlank. Any thread. Dropped if [`Self::exempt_reads`] does not hold
    /// for the range any more.
    pub fn post_late_write(&self, addr: PAddr, data: Vec<u8>) {
        self.late.post(addr, data);
    }

    /// Emulation thread, once a VBlank: this is also the clock of the guard.
    pub fn apply_late_writes(&self, memory: &GuestMemory) {
        self.apply_late_writes_by(|addr, data| {
            memory.write_phys_from_gpu(addr, data);
        });
    }

    fn apply_late_writes_by(&self, mut write: impl FnMut(PAddr, &[u8])) {
        let vblank = self.late.advance_vblank();
        {
            let mut emu = self.emulation.lock();
            if vblank >= emu.next_note_written {
                emu.next_note_written = vblank + WRITTEN_NOTED_EVERY;
                self.note_written_anew.store(true, Relaxed);
            }
        }
        let count = self.late.apply(
            |addr, data| {
                write(addr, data);
                #[cfg(any(test, feature = "checked"))]
                page_parts(addr, data.len() as u32).for_each(|part| self.emulation.lock().checked.forget(part.page));
            },
            |addr, len| self.refresh_over(addr, len),
        );
        self.emulation.lock().late_writes += count;
    }

    // Figures.

    /// A write of the game is about to wait because queued work writes its (first) page.
    pub(crate) fn note_wait_for_gpu_written(&self, addr: PAddr, len: u32) {
        let Some(part) = page_parts(addr, len).next().filter(|part| Some(part.page) == cell_page(addr)) else {
            return;
        };
        let beside = !self.cells.touches_covered(part.page, part.first, part.last);
        let vblank = self.late.vblank();
        let emu = &mut *self.emulation.lock();
        let age = vblank - emu.gpu_wrote[part.page];
        emu.gpu_written.waited[if age <= 2 { 0 } else { 1 + usize::from(age > WRITTEN_FOR) }] += 1;
        emu.gpu_written.beside_surfaces += u32::from(beside);
        if emu.gpu_written_pages.len() < 4096 {
            *emu.gpu_written_pages.entry(part.page as u32).or_default() += 1;
        }
    }

    pub fn take_figures(&self) -> GuardFigures {
        let emu = &mut *self.emulation.lock();
        let first_reads_as = self.first_reads.each_ref().map(|count| count.swap(0, Relaxed));
        let gpu_written = self.take_gpu_written(emu);
        let mut volatile_ages = [0; 8];
        for entry in &emu.volatile {
            volatile_ages[entry.same.min(7) as usize] += 1;
        }
        GuardFigures {
            narrow_passes: mem::take(&mut emu.narrowed_out),
            first_reads: first_reads_as.iter().sum(),
            snapshot_reads: self.snapshot_read.swap(0, Relaxed),
            snapshot_misses: self.uncopied_reads.swap(0, Relaxed),
            gpu_written_waits: gpu_written.waited.iter().sum(),
            late_writes: mem::take(&mut emu.late_writes),
            volatile_ages,
            first_reads_as,
            volatile_pages: emu.volatile.len() as u32,
            copied_bytes: mem::take(&mut emu.copied_bytes),
            snapshot_given: self.snapshot_given.swap(0, Relaxed),
            volatile: self.take_volatile(emu),
            gpu_written,
        }
    }

    fn take_volatile(&self, emu: &mut EmulationSide) -> VolatileFigures {
        let mut figures = VolatileFigures {
            forgotten: mem::take(&mut emu.forgotten),
            armed_again: mem::take(&mut emu.armed_again),
            written_again: mem::take(&mut emu.written_again),
            ..Default::default()
        };
        let (Some(first), Some(last)) = (emu.volatile.first(), emu.volatile.last()) else {
            return figures;
        };
        figures.first = cell_page_address(first.page as usize);
        figures.last = cell_page_address(last.page as usize);
        figures.runs = emu.volatile.chunk_by(|a, b| b.page == a.page + 1).count() as u32;
        let turn = self.snapshot_turn.load(Relaxed);
        for entry in &emu.volatile {
            let page = entry.page as usize;
            let when = match self.snapshot_last_read[page].load(Relaxed) {
                0 => 3,
                last => match turn.wrapping_sub(last) {
                    0..=256 => 0,
                    257..=2048 => 1,
                    _ => 2,
                },
            };
            let what = self.read_as(page) as usize;
            figures.read[when] += 1;
            figures.read_as[what] += 1;
            figures.read_as_lately[what] += u32::from(when == 0);
        }
        figures
    }

    fn take_gpu_written(&self, emu: &mut EmulationSide) -> GpuWrittenFigures {
        let mut figures = mem::take(&mut emu.gpu_written);
        let mut pages: Vec<(u32, u32)> = emu.gpu_written_pages.drain().collect();
        pages.sort_unstable_by_key(|&(page, times)| (std::cmp::Reverse(times), page));
        for (place, (page, times)) in figures.most.iter_mut().zip(pages) {
            let page = page as usize;
            let age = self.late.vblank() - emu.gpu_wrote[page];
            *place = GpuWrittenPage { addr: cell_page_address(page), times, age };
        }
        figures
    }

    /// Forgets everything but who the guard belongs to. With the decoder idle, after the marks of the pages
    /// were taken back. Recording is off afterwards.
    pub(crate) fn reset(&self) {
        self.tracks.store(false, Relaxed);
        *self.emulation.lock() = EmulationSide::new();
        *self.decoder.lock() = DecoderSide::new();
        *self.noted.lock() = Noted::default();
        for flag in [
            &self.note_written_anew,
            &self.has_forgotten,
            &self.has_uncopied,
            &self.uses_snapshot,
            &self.plugin_framebuffer,
        ] {
            flag.store(false, Relaxed);
        }
        for bytes in [&self.read_as, &self.volatile_flag, &self.marks] {
            bytes.iter().for_each(|byte| byte.store(0, Relaxed));
        }
        self.read_cells.iter().for_each(|cells| cells.store(0, Relaxed));
        self.holds_newer.iter().for_each(|newer| newer.store(false, Relaxed));
        let counters = [&self.volatile_count, &self.uncopied_reads, &self.snapshot_given, &self.snapshot_read];
        for count in counters.into_iter().chain(&self.first_reads).chain(&self.snapshot_last_read) {
            count.store(0, Relaxed);
        }
        self.snapshot_turn.store(1, Relaxed);
        #[cfg(any(test, feature = "checked"))]
        self.checks.reset();
        {
            let _lock = self.late.lock();
            self.cells.reset();
        }
        self.cpu_writes.reset();
        self.gpu_writes.reset();
        self.late.reset();
        self.fill_guard_words();
    }
}

impl GuestMemory {
    /// Decoder thread: `MemorySystem::GpuRead`. From the snapshot in use if it has the range, else from
    /// memory; the read is noted either way.
    pub fn gpu_read(&self, addr: PAddr, len: u32, what: GpuUse) -> Option<GuestSlice<'_>> {
        self.guard.note_gpu_read(addr, len, what);
        self.gpu_peek(addr, len)
    }

    /// Decoder thread: the same without a note, for a read whose range is noted elsewhere: facts about a
    /// draw, single vertices.
    pub fn gpu_peek(&self, addr: PAddr, len: u32) -> Option<GuestSlice<'_>> {
        let memory = self.phys(addr, len)?;
        let direct = NonNull::new(memory.as_ptr().cast_mut())?;
        Some(match self.guard.read_instead(addr, len, direct) {
            Some(copy) => moved_to(memory, copy),
            None => memory,
        })
    }
}

/// A slice of the same length at `ptr`, which has to stay readable as long as the guest memory.
// ponytail: `GuestSlice` has no constructor and its fields belong to core-root-memory. Replace this with
// `GuestSlice::from_raw(ptr, len)` once there is one.
fn moved_to<'a>(slice: GuestSlice<'a>, ptr: NonNull<u8>) -> GuestSlice<'a> {
    const { assert!(size_of::<GuestSlice<'_>>() == 2 * size_of::<usize>(), "GuestSlice is a pointer and a length") };
    let mut out = slice;
    let words: *mut *const u8 = (&raw mut out).cast();
    // Which of the two words is the pointer is the compiler's choice.
    for word in [words, words.wrapping_add(1)] {
        // SAFETY: both words are inside `out` and initialized. The one that is replaced equals the
        // pointer, and not the length: no memory is as long as its own address.
        unsafe {
            if *word == slice.as_ptr() {
                *word = ptr.as_ptr();
                break;
            }
        }
    }
    out
}
