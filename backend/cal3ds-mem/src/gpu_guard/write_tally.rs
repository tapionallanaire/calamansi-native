// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory/write_counts.h. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-gpu-guard`: how often the GPU and the game wrote each page, and which cells of it.

use super::page_cells::{GPU_CELL_PAGES, page_parts};
use super::zeroed;
use cal3ds_api::PAddr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// One counter a page and the cells ever written. A count is of the page, so a stretch whose cells were
/// written once changes with every later write to the page.
///
/// Only the GPU side uses it (the decoder thread, or the emulation thread while the decoder is idle), so
/// nothing is ordered by these atomics.
pub(crate) struct WriteTally {
    counts: Box<[AtomicU32]>,
    cells: Box<[AtomicU64]>,
}

impl WriteTally {
    pub fn new() -> Self {
        Self { counts: zeroed(GPU_CELL_PAGES), cells: zeroed(GPU_CELL_PAGES) }
    }

    pub fn note(&self, addr: PAddr, len: u32) {
        for part in page_parts(addr, len) {
            self.counts[part.page].fetch_add(1, Relaxed);
            self.cells[part.page].fetch_or(part.cells(), Relaxed);
        }
    }

    pub fn count(&self, addr: PAddr, len: u32) -> u32 {
        page_parts(addr, len)
            .filter(|part| self.cells[part.page].load(Relaxed) & part.cells() != 0)
            .fold(0, |sum, part| sum.wrapping_add(self.counts[part.page].load(Relaxed)))
    }

    pub fn reset(&self) {
        self.counts.iter().for_each(|count| count.store(0, Relaxed));
        self.cells.iter().for_each(|cells| cells.store(0, Relaxed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::regions::{FCRAM_PADDR, VRAM_PADDR_END};

    #[test]
    fn counts_by_page_and_tells_cells_apart() {
        let tally = WriteTally::new();
        let p = PAddr(FCRAM_PADDR + 0x30000);
        assert_eq!(tally.count(p, 64), 0);
        tally.note(p, 64);
        assert_eq!(tally.count(p, 64), 1);
        assert_eq!(tally.count(p.offset(128), 64), 0);
        tally.note(p.offset(128), 64);
        assert_eq!(tally.count(p, 64), 2, "the counter is the page's");
        // Over a page border: one each, and a stretch over both sums them.
        tally.note(p.offset(0xFFF), 2);
        assert_eq!(tally.count(p.offset(0xFC0), 0x80), 3 + 1);
        tally.note(p, 0);
        assert_eq!(tally.count(p, 0), 0);
        // Beyond the end of VRAM is nothing.
        tally.note(PAddr(VRAM_PADDR_END - 1), 0x2000);
        assert_eq!(tally.count(PAddr(VRAM_PADDR_END - 64), 0x2000), 1);
        tally.reset();
        assert_eq!(tally.count(p, 0x2000), 0);
    }
}
