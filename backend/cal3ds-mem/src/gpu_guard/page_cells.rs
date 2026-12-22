// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory/page_address.h. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-gpu-guard`: numbers of the pages that the GPU can reach, and masks of parts of them.

use cal3ds_api::PAddr;
use cal3ds_api::regions::*;

pub(crate) const FCRAM_PAGES: usize = (FCRAM_N3DS_SIZE >> PAGE_BITS) as usize;
/// Pages of main memory (New 3DS size) plus VRAM.
pub(crate) const GPU_CELL_PAGES: usize = FCRAM_PAGES + (VRAM_SIZE >> PAGE_BITS) as usize;

/// Dense number of a page of FCRAM or VRAM, below [`GPU_CELL_PAGES`].
pub(crate) fn cell_page(addr: PAddr) -> Option<usize> {
    match addr.0 {
        a @ FCRAM_PADDR..FCRAM_N3DS_PADDR_END => Some(((a - FCRAM_PADDR) >> PAGE_BITS) as usize),
        a @ VRAM_PADDR..VRAM_PADDR_END => Some(FCRAM_PAGES + ((a - VRAM_PADDR) >> PAGE_BITS) as usize),
        _ => None,
    }
}

/// Inverse of [`cell_page`].
pub(crate) fn cell_page_address(page: usize) -> PAddr {
    PAddr(match page.checked_sub(FCRAM_PAGES) {
        None => FCRAM_PADDR + ((page as u32) << PAGE_BITS),
        Some(in_vram) => VRAM_PADDR + ((in_vram as u32) << PAGE_BITS),
    })
}

/// The 64-byte cells that bytes `first..=last` of a page lie in.
pub(crate) const fn cell_mask(first: u32, last: u32) -> u64 {
    (!0 >> (63 - (last >> 6))) & (!0 << (first >> 6))
}

/// Bytes `first..=last` of a cell, one bit each.
pub(crate) const fn byte_mask(first: u32, last: u32) -> u64 {
    (!0 >> (63 - last)) & (!0 << first)
}

/// Bytes `first..=last` of page `page`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PagePart {
    pub page: usize,
    pub first: u32,
    pub last: u32,
}

impl PagePart {
    pub fn cells(self) -> u64 {
        cell_mask(self.first, self.last)
    }
}

/// Splits a stretch by page. What is neither FCRAM nor VRAM is left out.
pub(crate) fn page_parts(addr: PAddr, len: u32) -> impl Iterator<Item = PagePart> {
    let start = u64::from(addr.0);
    let end = start + u64::from(len);
    let pages = if len == 0 { 0..0 } else { start >> PAGE_BITS..((end - 1) >> PAGE_BITS) + 1 };
    pages.filter_map(move |number| {
        let at = number << PAGE_BITS;
        Some(PagePart {
            page: cell_page(PAddr(at as u32))?,
            first: start.saturating_sub(at) as u32,
            last: (end - 1 - at).min(u64::from(PAGE_MASK)) as u32,
        })
    })
}

/// First and last page of a stretch that has both ends in the same memory or in order, else `None`.
pub(crate) fn page_span(addr: PAddr, len: u32) -> Option<std::ops::RangeInclusive<usize>> {
    if len == 0 {
        return None;
    }
    let first = cell_page(addr)?;
    let last = cell_page(addr.offset(len - 1))?;
    (last >= first).then_some(first..=last)
}
