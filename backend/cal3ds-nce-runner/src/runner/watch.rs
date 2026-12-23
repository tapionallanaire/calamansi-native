// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner.c. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: the emulator's tables of what the renderer keeps ([`Watch`]), as the runner reads
//! them.

use crate::shared::{EDGE_PROBES, EDGE_SLOTS, PAGE, Watch, edge_hash};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// 32-bit words of a slot of the emulator's second table
pub const EDGE_WORDS: usize = 10;

/// Bits `first` to `last` of 64
fn bits(first: u32, last: u32) -> u64 {
    (!0 >> (63 - last)) & (!0 << first)
}

/// The 64-bit word whose lower half is at `at`
fn long(words: &[AtomicU32], at: usize) -> u64 {
    u64::from(words[at + 1].load(Relaxed)) << 32 | u64::from(words[at].load(Relaxed))
}

/// Whether the emulator wants to be handed an access to the bytes `first` to `last` of the page
/// `cell_page` of its table `guard` (four words a page: for stores low and high, for loads low and
/// high). `edges` is its table of the cells that are its business only in part.
pub fn is_kept(
    guard: &[AtomicU32],
    edges: Option<&[AtomicU32]>,
    cell_page: u32,
    first: u32,
    last: u32,
    load: bool,
) -> bool {
    let cells = long(guard, 4 * cell_page as usize + if load { 2 } else { 0 }) & bits(first / 64, last / 64);
    cells != 0 && !edges.is_some_and(|edges| beside_edges(edges, cell_page, first, last, cells, load))
}

/// Whether the bytes `first` to `last` of a page are none of those the emulator wants to be handed, in
/// the cells of `cells` (the cells of the access that the table names): each of them has a slot that
/// says which of its bytes are the emulator's.
fn beside_edges(edges: &[AtomicU32], cell_page: u32, first: u32, last: u32, cells: u64, load: bool) -> bool {
    (first / 64..=last / 64).filter(|c| (cells >> c) & 1 != 0).all(|c| {
        let name = u64::from(cell_page * 64 + c) + 1;
        let mut at = edge_hash(cell_page * 64 + c);
        for _ in 0..EDGE_PROBES {
            let slot = EDGE_WORDS * at;
            let here = long(edges, slot);
            if here == name {
                let start = c * 64;
                let bytes = bits(first.saturating_sub(start), (last - start).min(63));
                return long(edges, slot + if load { 8 } else { 6 }) & bytes == 0;
            }
            if here == 0 {
                return false;
            }
            at = (at + 1) & (EDGE_SLOTS - 1);
        }
        false
    })
}

/// How far `at` is into the `length` from `start` on, if it is
fn within(at: u32, start: &AtomicU32, length: &AtomicU32) -> Option<u32> {
    let offset = at.wrapping_sub(start.load(Relaxed));
    (offset < length.load(Relaxed)).then_some(offset)
}

impl Watch {
    /// The page of the backing that shows at the emulated page `page`, by where main and video memory
    /// show in an emulated address space.
    pub fn backing_page_at(&self, page: u32) -> Option<u32> {
        let shown = |address: &AtomicU32, pages: &AtomicU32, first: &AtomicU32| {
            let offset = page.wrapping_sub(address.load(Relaxed) / PAGE);
            (offset < pages.load(Relaxed)).then(|| first.load(Relaxed).wrapping_add(offset))
        };
        shown(&self.new_linear_address, &self.new_linear_pages, &self.fcram_page)
            .or_else(|| shown(&self.linear_address, &self.linear_pages, &self.fcram_page))
            .or_else(|| shown(&self.vram_address, &self.vram_pages, &self.vram_page))
    }

    /// Which page of the emulator's table the page `page` of the backing is.
    pub fn cell_page_of(&self, page: u32) -> Option<u32> {
        within(page, &self.fcram_page, &self.fcram_pages)
            .or_else(|| {
                let offset = within(page, &self.vram_page, &self.vram_pages)?;
                Some(self.fcram_pages.load(Relaxed) + offset)
            })
            .filter(|&page| page < self.guard_pages.load(Relaxed))
    }
}
