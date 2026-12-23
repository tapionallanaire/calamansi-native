// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory/cell_marks.h. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-gpu-guard`: which bytes of a page surfaces cover and which the emulated GPU writes.
//!
//! A page has 64 cells of 64 bytes, a bit each. A surface begins and ends anywhere, and the first and the
//! last cell of an image hold the game's own data as often as not: Fire Emblem Awakening reads the word
//! 16 bytes in front of its top screen's framebuffer 450 times a VBlank. So a cell that is covered or
//! written only in part has a slot with a bit for each byte.
//!
//! Writers hold the write guard's lock. Readers on the emulation thread take none.

use super::page_cells::{GPU_CELL_PAGES, byte_mask, cell_mask};
use super::zeroed;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

pub const EDGE_SLOTS: usize = 1 << 13;
pub const EDGE_PROBES: usize = 16;
/// Key of a slot that was in use. A search goes on past it; a slot whose key is 0 ends the search.
pub const EDGE_GIVEN_UP: u64 = !0;

/// A cell covered or written in part, a bit for each byte. The runner of native code reads the table from
/// shared memory, so the layout is fixed: five words.
#[derive(Debug, Default)]
#[repr(C)]
pub struct EdgeSlot {
    /// Number of the cell (64 times its page, plus the cell in the page) plus one.
    pub key: AtomicU64,
    pub covered: AtomicU64,
    pub written: AtomicU64,
    /// The bytes a store, and those a load, has to be handed to the emulator for.
    pub for_write: AtomicU64,
    pub for_read: AtomicU64,
}

const _: () = assert!(size_of::<EdgeSlot>() == 5 * size_of::<u64>() && align_of::<EdgeSlot>() == align_of::<u64>());

enum EdgeTable {
    Own(Box<[EdgeSlot]>),
    Shared(NonNull<[EdgeSlot; EDGE_SLOTS]>),
}

// SAFETY: `Shared` points to atomics that `CellMarks::attach_edges` was promised to stay valid.
unsafe impl Send for EdgeTable {}
// SAFETY: as above.
unsafe impl Sync for EdgeTable {}

/// Where a slot for a cell is looked for first. The same function is in the runner.
pub(crate) const fn edge_hash(cell: u32) -> usize {
    (cell.wrapping_mul(0x9E37_79B1) >> 19) as usize
}

/// The bytes of `first..=last` (of a page) that lie in a cell the stretch touches.
fn bytes_in_cell(first: u32, last: u32, cell: u32) -> u64 {
    byte_mask(first.max(cell * 64) - cell * 64, last.min(cell * 64 + 63) - cell * 64)
}

fn bits(mut mask: u64) -> impl Iterator<Item = u32> {
    std::iter::from_fn(move || {
        let bit = (mask != 0).then(|| mask.trailing_zeros())?;
        mask &= mask - 1;
        Some(bit)
    })
}

fn set(word: &AtomicU64, mask: u64) {
    word.store(word.load(Relaxed) | mask, Relaxed);
}
fn clear(word: &AtomicU64, mask: u64) {
    word.store(word.load(Relaxed) & !mask, Relaxed);
}

/// One of the two things that are known of a cell.
#[derive(Clone, Copy)]
enum What {
    Covered,
    Written,
}

pub(crate) struct CellMarks {
    surface: Box<[AtomicU64]>,
    written: Box<[AtomicU64]>,
    /// The cells that have a slot. One without is whole.
    partial: Box<[AtomicU64]>,
    edges: OnceLock<EdgeTable>,
}

impl CellMarks {
    pub fn new() -> Self {
        Self {
            surface: zeroed(GPU_CELL_PAGES),
            written: zeroed(GPU_CELL_PAGES),
            partial: zeroed(GPU_CELL_PAGES),
            edges: OnceLock::new(),
        }
    }

    /// Keeps the slots in memory shared with the runner, instead of in memory of its own.
    ///
    /// # Safety
    /// `slots` stays valid for as long as `self`, and only atomic accesses are made to it.
    ///
    /// # Panics
    /// If a slot was in use before.
    pub unsafe fn attach_edges(&self, slots: NonNull<[EdgeSlot; EDGE_SLOTS]>) {
        assert!(self.edges.set(EdgeTable::Shared(slots)).is_ok(), "the edge table is attached too late");
        self.clear_edges();
    }

    fn edges(&self) -> &[EdgeSlot] {
        match self.edges.get_or_init(|| EdgeTable::Own(zeroed(EDGE_SLOTS))) {
            EdgeTable::Own(slots) => slots,
            // SAFETY: promised to `attach_edges`.
            EdgeTable::Shared(slots) => unsafe { slots.as_ref() },
        }
    }

    fn clear_edges(&self) {
        for slot in self.edges() {
            for word in [&slot.key, &slot.covered, &slot.written, &slot.for_write, &slot.for_read] {
                word.store(0, Relaxed);
            }
        }
    }

    pub fn reset(&self) {
        for words in [&self.surface, &self.written, &self.partial] {
            words.iter().for_each(|word| word.store(0, Relaxed));
        }
        self.clear_edges();
    }

    fn probes(cell: u32) -> impl Iterator<Item = usize> {
        (0..EDGE_PROBES).map(move |probe| (edge_hash(cell) + probe) % EDGE_SLOTS)
    }

    /// The slot of a cell of a page.
    pub fn find_edge(&self, page: usize, cell: u32) -> Option<&EdgeSlot> {
        let cell = page as u32 * 64 + cell;
        let key = u64::from(cell) + 1;
        let edges = self.edges();
        for at in Self::probes(cell) {
            match edges[at].key.load(Acquire) {
                have if have == key => return Some(&edges[at]),
                0 => return None,
                _ => {}
            }
        }
        None
    }

    /// The slot of a cell, or a new one that says what the cell was as a whole. `None` if there is no room:
    /// then the cell stays whole.
    fn take_edge(&self, page: usize, cell: u32) -> Option<&EdgeSlot> {
        if let Some(slot) = self.find_edge(page, cell) {
            return Some(slot);
        }
        let number = page as u32 * 64 + cell;
        let bit = 1 << cell;
        let slot = Self::probes(number)
            .map(|at| &self.edges()[at])
            .find(|slot| matches!(slot.key.load(Relaxed), 0 | EDGE_GIVEN_UP))?;
        let whole = |words: &[AtomicU64]| if words[page].load(Relaxed) & bit != 0 { !0 } else { 0 };
        slot.covered.store(whole(&self.surface), Relaxed);
        slot.written.store(whole(&self.written), Relaxed);
        slot.for_write.store(!0, Relaxed);
        slot.for_read.store(!0, Relaxed);
        slot.key.store(u64::from(number) + 1, Release);
        set(&self.partial[page], bit);
        Some(slot)
    }

    /// Gives the slot up if the cell is whole again in both respects.
    fn settle_edge(&self, page: usize, cell: u32, slot: &EdgeSlot) {
        let is_whole = |word: &AtomicU64| matches!(word.load(Relaxed), 0 | u64::MAX);
        if is_whole(&slot.covered) && is_whole(&slot.written) {
            clear(&self.partial[page], 1 << cell);
            slot.key.store(EDGE_GIVEN_UP, Release);
        }
    }

    fn words(&self, what: What) -> &[AtomicU64] {
        match what {
            What::Covered => &self.surface,
            What::Written => &self.written,
        }
    }

    fn slot_word(slot: &EdgeSlot, what: What) -> &AtomicU64 {
        match what {
            What::Covered => &slot.covered,
            What::Written => &slot.written,
        }
    }

    fn bytes(&self, what: What, page: usize, cell: u32) -> u64 {
        let bit = 1 << cell;
        if self.words(what)[page].load(Relaxed) & bit == 0 {
            return 0;
        }
        if self.partial[page].load(Relaxed) & bit == 0 {
            return !0;
        }
        self.find_edge(page, cell).map_or(!0, |slot| Self::slot_word(slot, what).load(Relaxed))
    }

    fn touches(&self, what: What, page: usize, first: u32, last: u32) -> bool {
        let hit = self.words(what)[page].load(Relaxed) & cell_mask(first, last);
        if hit & !self.partial[page].load(Relaxed) != 0 {
            return true;
        }
        bits(hit).any(|cell| self.bytes(what, page, cell) & bytes_in_cell(first, last, cell) != 0)
    }

    pub fn covered_bytes(&self, page: usize, cell: u32) -> u64 {
        self.bytes(What::Covered, page, cell)
    }
    pub fn written_bytes(&self, page: usize, cell: u32) -> u64 {
        self.bytes(What::Written, page, cell)
    }
    /// Whether bytes `first..=last` of the page touch what a surface covers.
    pub fn touches_covered(&self, page: usize, first: u32, last: u32) -> bool {
        self.touches(What::Covered, page, first, last)
    }
    pub fn touches_written(&self, page: usize, first: u32, last: u32) -> bool {
        self.touches(What::Written, page, first, last)
    }

    pub fn surface_cells(&self, page: usize) -> u64 {
        self.surface[page].load(Relaxed)
    }
    pub fn written_cells(&self, page: usize) -> u64 {
        self.written[page].load(Relaxed)
    }
    pub fn partial_cells(&self, page: usize) -> u64 {
        self.partial[page].load(Relaxed)
    }

    /// Marks bytes `first..=last` of the page. Under the write guard's lock.
    fn add(&self, what: What, page: usize, first: u32, last: u32) {
        let words = &self.words(what)[page];
        let mut whole = cell_mask(first, last);
        for cell in [first >> 6, last >> 6] {
            let bit = 1 << cell;
            let bytes = bytes_in_cell(first, last, cell);
            if bytes == !0 || whole & bit == 0 {
                continue;
            }
            whole &= !bit;
            if words.load(Relaxed) & bit != 0 && self.partial[page].load(Relaxed) & bit == 0 {
                continue;
            }
            if let Some(slot) = self.take_edge(page, cell) {
                set(Self::slot_word(slot, what), bytes);
                self.settle_edge(page, cell, slot);
            }
            set(words, bit);
        }
        self.store_whole(what, page, whole, !0);
        set(words, whole);
    }

    /// Sets the slots of cells that are now whole, or empty.
    fn store_whole(&self, what: What, page: usize, cells: u64, bytes: u64) {
        for cell in bits(cells & self.partial[page].load(Relaxed)) {
            if let Some(slot) = self.find_edge(page, cell) {
                Self::slot_word(slot, what).store(bytes, Relaxed);
                self.settle_edge(page, cell, slot);
            }
        }
    }

    /// Under the write guard's lock.
    pub fn add_covered(&self, page: usize, first: u32, last: u32) {
        self.add(What::Covered, page, first, last);
    }

    /// Takes the marks back. A cell that has no slot loses its mark as a whole; the caller marks again what
    /// other surfaces cover. Under the write guard's lock.
    pub fn remove_covered(&self, page: usize, first: u32, last: u32) {
        let words = &self.surface[page];
        let mut whole = cell_mask(first, last);
        for cell in [first >> 6, last >> 6] {
            let bit = 1 << cell;
            let bytes = bytes_in_cell(first, last, cell);
            if bytes == !0 || whole & bit == 0 {
                continue;
            }
            whole &= !bit;
            let has_slot = self.partial[page].load(Relaxed) & bit != 0;
            let Some(slot) = has_slot.then(|| self.find_edge(page, cell)).flatten() else {
                clear(words, bit);
                continue;
            };
            clear(&slot.covered, bytes);
            if slot.covered.load(Relaxed) == 0 {
                clear(words, bit);
            }
            self.settle_edge(page, cell, slot);
        }
        self.store_whole(What::Covered, page, whole, 0);
        clear(words, whole);
    }

    /// Whether the whole stretch is known to be written already.
    pub fn writes_all_of(&self, page: usize, first: u32, last: u32) -> bool {
        let cells = cell_mask(first, last);
        self.written[page].load(Relaxed) & cells == cells
            && bits(cells & self.partial[page].load(Relaxed)).all(|cell| {
                let bytes = bytes_in_cell(first, last, cell);
                self.find_edge(page, cell).is_none_or(|slot| slot.written.load(Relaxed) & bytes == bytes)
            })
    }

    /// Under the write guard's lock.
    pub fn add_written(&self, page: usize, first: u32, last: u32) {
        self.add(What::Written, page, first, last);
    }

    /// No surface covers anything any more. Under the write guard's lock.
    pub fn clear_covered(&self) {
        for slot in self.edges() {
            let key = slot.key.load(Relaxed);
            if key == 0 || key == EDGE_GIVEN_UP {
                continue;
            }
            slot.covered.store(0, Relaxed);
            self.settle_edge(((key - 1) / 64) as usize, ((key - 1) % 64) as u32, slot);
        }
        self.surface.iter().for_each(|word| word.store(0, Relaxed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_covered_in_part_has_a_slot_until_it_is_whole() {
        let marks = CellMarks::new();
        marks.add_covered(1, 16, 47);
        assert!(marks.touches_covered(1, 20, 30));
        assert!(!marks.touches_covered(1, 0, 15));
        assert!(!marks.touches_covered(1, 48, 63));
        assert_eq!(marks.partial_cells(1), 1);
        marks.add_covered(1, 0, 15);
        marks.add_covered(1, 48, 63);
        assert!(marks.touches_covered(1, 0, 0));
        assert_eq!(marks.partial_cells(1), 0);

        marks.add_written(2, 80, 95);
        assert!(marks.touches_written(2, 80, 95));
        assert!(!marks.touches_written(2, 64, 79));
        assert!(!marks.touches_written(2, 96, 127));
        assert!(marks.writes_all_of(2, 80, 95));
        assert!(!marks.writes_all_of(2, 79, 95));

        marks.clear_covered();
        assert!(!marks.touches_covered(1, 0, 63));
        assert!(marks.touches_written(2, 80, 95));
    }

    /// Against a byte for each byte. What a slot cannot say is rounded towards "touched".
    #[test]
    fn agrees_with_a_map_of_bytes() {
        let marks = CellMarks::new();
        let mut covered = [false; 4096];
        let mut written = [false; 4096];
        let mut seed = 1u32;
        let mut random = |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % below
        };
        for round in 0..4000 {
            let first = random(4096);
            let last = (first + random(if round % 2 == 0 { 100 } else { 1500 })).min(4095);
            let range = first as usize..=last as usize;
            match random(5) {
                0 | 1 => {
                    marks.add_covered(7, first, last);
                    covered[range].fill(true);
                }
                2 | 3 => {
                    // A whole cell without a slot that is taken back in part goes as a whole.
                    for cell in [first / 64, last / 64] {
                        let of_cell = cell as usize * 64..(cell as usize + 1) * 64;
                        if marks.partial_cells(7) & 1 << cell == 0 {
                            covered[of_cell].fill(false);
                        }
                    }
                    marks.remove_covered(7, first, last);
                    covered[range].fill(false);
                }
                _ if round % 50 == 0 => {
                    marks.clear_covered();
                    covered.fill(false);
                }
                _ => {
                    // Written marks only grow, so keep them few.
                    let last = last.min(first + 5);
                    marks.add_written(7, first, last);
                    written[first as usize..=last as usize].fill(true);
                }
            }
            for cell in 0..64 {
                let mask =
                    |bytes: &[bool; 4096]| (0..64).fold(0u64, |m, b| m | u64::from(bytes[cell as usize * 64 + b]) << b);
                assert_eq!(marks.covered_bytes(7, cell), mask(&covered), "round {round} cell {cell}");
                assert_eq!(marks.written_bytes(7, cell), mask(&written), "round {round} cell {cell}");
            }
            let (from, to) = (random(4096), random(4096));
            let (from, to) = (from.min(to), from.max(to));
            let range = from as usize..=to as usize;
            assert_eq!(marks.touches_covered(7, from, to), covered[range.clone()].contains(&true));
            assert_eq!(marks.touches_written(7, from, to), written[range.clone()].contains(&true));
            assert_eq!(marks.writes_all_of(7, from, to), !written[range].contains(&false));
        }
    }

    #[test]
    fn a_full_table_leaves_cells_whole() {
        let marks = CellMarks::new();
        let mut whole = 0;
        for page in 0..200 {
            for cell in 0..64 {
                marks.add_covered(page, cell * 64 + 8, cell * 64 + 15);
                let bytes = marks.covered_bytes(page, cell);
                assert!(bytes == 0xFF00 || bytes == !0);
                whole += usize::from(bytes == !0);
            }
        }
        assert!(whole >= 200 * 64 - EDGE_SLOTS, "{whole}");
        marks.clear_covered();
        assert!((0..200).all(|page| marks.partial_cells(page) == 0 && marks.surface_cells(page) == 0));
        // Slots given up are used again.
        marks.add_covered(300, 1, 1);
        assert_eq!(marks.covered_bytes(300, 0), 2);
    }

    /// The runner has the same function and finds the slots by it.
    #[test]
    fn slots_are_where_the_runner_looks() {
        assert_eq!(edge_hash(1), 0x9E37_79B1usize >> 19);
        let marks = CellMarks::new();
        let mut table: Box<[EdgeSlot]> = zeroed(EDGE_SLOTS);
        let shared = NonNull::new(table.as_mut_ptr()).unwrap().cast();
        // SAFETY: `table` is dropped after `marks` was last used.
        unsafe { marks.attach_edges(shared) };
        marks.add_covered(5, 64 * 3 + 1, 64 * 3 + 2);
        // SAFETY: as above.
        let slot = unsafe { &shared.cast::<[EdgeSlot; EDGE_SLOTS]>().as_ref()[edge_hash(5 * 64 + 3)] };
        assert_eq!(slot.key.load(Relaxed), 5 * 64 + 3 + 1);
        assert_eq!(slot.covered.load(Relaxed), 0b110);
        assert_eq!((slot.for_write.load(Relaxed), slot.for_read.load(Relaxed)), (!0, !0));
        drop(marks);
    }
}
