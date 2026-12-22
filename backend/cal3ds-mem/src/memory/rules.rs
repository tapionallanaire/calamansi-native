// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory.cpp and memory/page_address.h. Copyright Citra / Azahar Emulator
// Project contributors.
//! Unit `core-root-memory`: which accesses of the game the GPU has to hear of, and what is done then.
//!
//! A page is marked as a whole, but most of what a game touches on such a page only shares it with a
//! surface. Waiting for the decoder is what costs, so the chain in [`GuestMemory::announce`] looks for a
//! reason to leave the GPU alone first. It asks the guard ([`crate::GpuGuard`]) what is known of the bytes.

use super::GuestMemory;
use super::backing::{EDGE_OFFSET, FCRAM_OFFSET, GUARD_OFFSET, VRAM_OFFSET};
use super::table::mark::*;
#[cfg(test)]
use crate::gpu_guard::GpuGuard;
use crate::gpu_guard::{EDGE_PROBES, EDGE_SLOTS, GUARD_WORDS, GuardedMarks};
use cal3ds_api::gpu::GpuWait;
use cal3ds_api::regions::*;
use cal3ds_api::{PAddr, VAddr};
use std::sync::atomic::Ordering;

/// What the memory system asks and tells the guard. A trait in tests only, which put a guard with byte-exact
/// ranges in; everywhere else these are the methods of [`GpuGuard`].
#[cfg(test)]
macro_rules! guard_rules {
    ($(fn $name:ident(&self $(, $arg:ident: $ty:ty)*) $(-> $out:ty)?;)*) => {
        pub(super) trait GuardRules {
            $(fn $name(&self $(, $arg: $ty)*) $(-> $out)?;)*
        }
        impl GuardRules for GpuGuard {
            $(fn $name(&self $(, $arg: $ty)*) $(-> $out)? {
                GpuGuard::$name(self $(, $arg)*)
            })*
        }
    };
}
#[cfg(test)]
guard_rules! {
    fn set_page_marks(&self, addr: PAddr, marks: GuardedMarks);
    fn set_plugin_framebuffer(&self, shown: bool);
    fn note_holds_newer(&self, addr: PAddr, len: u32, newer: bool);
    fn holds_newer(&self, addr: PAddr) -> bool;
    fn touches_covered(&self, addr: PAddr, len: u32) -> bool;
    fn touches_gpu_written(&self, addr: PAddr, len: u32) -> bool;
    fn write_wait_on_reference(&self, addr: PAddr, len: u32) -> Option<GpuWait>;
    fn is_exempt_read(&self, addr: PAddr, len: u32) -> bool;
    fn want_volatile(&self, addr: PAddr, len: u32);
    fn note_wait_for_gpu_written(&self, addr: PAddr, len: u32);
    fn disarm_range(&self, addr: PAddr, len: u32, written: bool);
    fn describe(&self, addr: PAddr) -> u32;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FlushMode {
    /// Write surfaces back to memory.
    Flush,
    /// Drop surfaces: memory is about to change.
    Invalidate,
    FlushAndInvalidate,
}

/// Part of a range within one page.
struct Piece {
    vaddr: u32,
    addr: PAddr,
    len: u32,
}

/// `vaddr` and `paddr` have the same offset in their page.
fn pieces(vaddr: u32, paddr: u32, len: u32) -> impl Iterator<Item = Piece> {
    let mut done = 0;
    std::iter::from_fn(move || {
        let take = (len - done).min(PAGE_SIZE - ((paddr + done) & PAGE_MASK));
        let piece = Piece { vaddr: vaddr + done, addr: PAddr(paddr + done), len: take };
        done += take;
        (take != 0).then_some(piece)
    })
}

impl GuestMemory {
    /// `RasterizerFlushVirtualRegion`: the rasterizer hears of an access to memory that it may have
    /// surfaces on, if it has to. Emulation thread, without a lock.
    pub(super) fn announce(&self, start: u32, len: u32, mode: FlushMode) {
        let end = u64::from(start) + u64::from(len);
        let plugin = self.plugin_framebuffer.load(Ordering::Relaxed);
        let areas = [
            (LINEAR_HEAP_VADDR, LINEAR_HEAP_SIZE, FCRAM_PADDR),
            (NEW_LINEAR_HEAP_VADDR, NEW_LINEAR_HEAP_SIZE, FCRAM_PADDR),
            (VRAM_VADDR, VRAM_SIZE, VRAM_PADDR),
            (PLUGIN_3GX_FB_VADDR, if plugin != 0 { PLUGIN_3GX_FB_SIZE } else { 0 }, plugin),
        ];
        for (area, size, physical) in areas {
            let from = start.max(area);
            let to = end.min(u64::from(area) + u64::from(size));
            if u64::from(from) < to {
                self.announce_in_area(from, physical + (from - area), (to - u64::from(from)) as u32, mode);
            }
        }
    }

    fn announce_in_area(&self, vaddr: u32, paddr: u32, len: u32, mode: FlushMode) {
        let Some(gpu) = self.rasterizer() else { return };
        let guard = self.rules();
        let addr = PAddr(paddr);
        let nobody_asks = match mode {
            // A write that touches nothing a surface covers is nobody's business.
            FlushMode::Invalidate => !self.write_needs_announcing(vaddr, paddr, len),
            // Nor is a read of pages that are only armed, or not marked at all, nor one of what merely shares
            // a page with a surface, nor one of what the rasterizer gives the game late.
            FlushMode::Flush => {
                !self.read_needs_announcing(vaddr, len)
                    || !self.read_touches_surface(vaddr, paddr, len)
                    || guard.is_exempt_read(addr, len)
            }
            FlushMode::FlushAndInvalidate => false,
        };
        if nobody_asks {
            return;
        }
        // Nor one beside what the commands still to be decoded write, on a page they write.
        if self.beside_gpu_written(vaddr, paddr, len) {
            return gpu.note_access(GpuWait::BesideGpuWritten);
        }

        let write = mode != FlushMode::Flush;
        let kind = self.access_kind(vaddr, paddr, len, write);
        if kind == GpuWait::WriteBesideReference {
            // On a page the decoder reads from, but not what it reads of it: nothing the decoder or the
            // rasterizer has to know of. While the decoder has work the page stays as it is, for what it does
            // read of it; otherwise the page is free until commands are handed over again.
            gpu.note_access(kind);
            if gpu.has_pending() {
                guard.want_volatile(addr, len);
            } else {
                guard.disarm_range(addr, len, true);
            }
            return;
        }
        if kind == GpuWait::WriteGpuWritten && gpu.has_pending() {
            guard.note_wait_for_gpu_written(addr, len);
        }
        // The rasterizer is about to be used from here: not while the thread that decodes commands is at it.
        gpu.wait_idle(kind);
        gpu.note_game_access(addr, len, write);
        self.announced[usize::from(write)].fetch_add(1, Ordering::Relaxed);
        match mode {
            FlushMode::Flush => gpu.flush(addr, len),
            FlushMode::Invalidate => gpu.invalidate(addr, len),
            FlushMode::FlushAndInvalidate => gpu.flush_and_invalidate(addr, len),
        }
        // The decoder has been waited for: what is read or written here is free to be until commands are
        // handed over again.
        guard.disarm_range(addr, len, write);
    }

    /// Whether a read goes straight to a cached page's memory: nothing newer is held of it, and nothing that
    /// is still to be decoded writes it.
    pub(super) fn reads_direct(&self, vaddr: u32) -> bool {
        self.marks.get(vaddr) & (READABLE | SHUT) == READABLE
    }

    /// Whether the rasterizer has to be asked before a read. Not for pages that are only armed: what the
    /// decoder reads from them is what is in memory.
    pub(super) fn read_needs_announcing(&self, vaddr: u32, len: u32) -> bool {
        len == 0 || pieces(vaddr, vaddr, len).any(|piece| self.marks.has(piece.vaddr, CACHED | WATCHED | SHUT))
    }

    /// Whether the rasterizer has to be told of a write to a marked page: it touches what a surface covers,
    /// or a page that is watched for what a draw reads in place, or that queued work uses.
    fn write_needs_announcing(&self, vaddr: u32, paddr: u32, len: u32) -> bool {
        len == 0
            || self.rules().touches_covered(PAddr(paddr), len)
            || pieces(vaddr, paddr, len).any(|piece| self.marks.has(piece.vaddr, WATCHED | ARMED | SHUT))
    }

    /// Whether a read of cached pages touches what a surface covers (of which the host GPU may hold something
    /// newer), or a page that is watched or that queued commands write.
    ///
    /// A surface seldom begins and ends with a page, and what shares its first and last page is the game's own
    /// data: Kid Icarus: Uprising keeps what it reads 150 times a frame in front of its framebuffer, and each
    /// of those reads waited for the decoder to be told there was nothing to fetch.
    ///
    /// Only on pages the rasterizer has said it cannot let the game read freely (`holds_newer`): a read that
    /// is announced is also what lets the rasterizer look at the page and, with nothing newer anywhere on it,
    /// mark it readable, after which reads of it come here no more. And one in 256 is announced all the same,
    /// so that a page whose surface has since been written back is found out.
    fn read_touches_surface(&self, vaddr: u32, paddr: u32, len: u32) -> bool {
        let guard = self.rules();
        let touches = len == 0
            || pieces(vaddr, paddr, len).any(|piece| {
                self.marks.has(piece.vaddr, WATCHED | SHUT)
                    || !guard.holds_newer(piece.addr)
                    || guard.touches_covered(piece.addr, piece.len)
            });
        touches || self.unannounced_reads.fetch_add(1, Ordering::Relaxed) & 255 == 255
    }

    /// Whether an access is to a page that commands still to be decoded write (shut), but touches nothing of
    /// it that the emulated GPU is known to write, nor what a surface covers, on no page that is watched or
    /// armed: then it has nothing to wait for and nothing to tell. Captain Toad: Treasure Tracker keeps data
    /// of its own beside what the GPU writes; waiting cost 3.5 ms a VBlank. Cells the GPU writes for the first
    /// time are unguarded that first time, as a page it writes for the first time is.
    fn beside_gpu_written(&self, vaddr: u32, paddr: u32, len: u32) -> bool {
        let guard = self.rules();
        let mut shut_seen = false;
        for piece in pieces(vaddr, paddr, len) {
            let marks = self.marks.get(piece.vaddr);
            if marks & (WATCHED | ARMED) != 0 || guard.touches_covered(piece.addr, piece.len) {
                return false;
            }
            if marks & SHUT != 0 {
                if guard.touches_gpu_written(piece.addr, piece.len) {
                    return false;
                }
                shut_seen = true;
            }
        }
        shut_seen
    }

    /// What an access that reaches the rasterizer is to: tells apart what the game waits for.
    fn access_kind(&self, vaddr: u32, paddr: u32, len: u32, write: bool) -> GpuWait {
        let guard = self.rules();
        let mut found = GpuWait::MemoryAccess;
        for piece in pieces(vaddr, paddr, len) {
            let marks = self.marks.get(piece.vaddr);
            if marks & SHUT != 0 {
                return if write { GpuWait::WriteGpuWritten } else { GpuWait::ReadGpuWritten };
            }
            if !write {
                if marks & (CACHED | READABLE) == CACHED {
                    return GpuWait::ReadGpuNewer;
                }
                if marks & WATCHED != 0 {
                    found = GpuWait::ReadWatched;
                }
                continue;
            }
            if guard.touches_covered(piece.addr, piece.len) {
                return GpuWait::WriteSurface;
            }
            let armed = marks & ARMED != 0;
            if armed && let Some(kind) = guard.write_wait_on_reference(piece.addr, piece.len) {
                return kind;
            }
            if marks & WATCHED != 0 {
                found = GpuWait::WriteWatched;
            } else if armed && found == GpuWait::MemoryAccess {
                found = GpuWait::WriteBesideReference;
            }
        }
        found
    }
}

/// Where the native runner finds in the host pool which accesses to marked pages it may make itself: two
/// words for each page of main memory and then of video memory, a bit for each 64-byte cell. The bit is set
/// in the first word where a store has to be handed over, and in the second where a load has to. A second
/// table has the same by the byte for cells that are somebody's business only in part: `edge_slots` slots of
/// five words (the cell's number plus one, by which it is found within `edge_probes` slots from its hash on;
/// two words of our own; the bytes for stores; the bytes for loads). The guard fills both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteGuardLayout {
    pub offset: usize,
    pub pages: usize,
    pub fcram_offset: usize,
    pub fcram_size: usize,
    pub vram_offset: usize,
    pub vram_size: usize,
    pub linear_address: u32,
    pub linear_size: u32,
    pub new_linear_address: u32,
    pub new_linear_size: u32,
    pub vram_address: u32,
    pub edge_offset: usize,
    pub edge_slots: usize,
    pub edge_probes: usize,
}

impl GuestMemory {
    /// `None` unless the pool was made for a native runner; for nobody the table is not kept.
    pub fn write_guard(&self) -> Option<WriteGuardLayout> {
        self.has_write_guard.then_some(WriteGuardLayout {
            offset: GUARD_OFFSET,
            pages: GUARD_WORDS / 2,
            fcram_offset: FCRAM_OFFSET,
            fcram_size: FCRAM_N3DS_SIZE as usize,
            vram_offset: VRAM_OFFSET,
            vram_size: VRAM_SIZE as usize,
            linear_address: LINEAR_HEAP_VADDR,
            linear_size: LINEAR_HEAP_SIZE,
            new_linear_address: NEW_LINEAR_HEAP_VADDR,
            new_linear_size: NEW_LINEAR_HEAP_SIZE,
            vram_address: VRAM_VADDR,
            edge_offset: EDGE_OFFSET,
            edge_slots: EDGE_SLOTS,
            edge_probes: EDGE_PROBES,
        })
    }
    /// For reports of the accesses that came to the emulator: what the page at an address of main or video
    /// memory is. 1 cached, 2 readable, 4 watched, 8 armed, 16 shut, 32 holds something newer, 64 the cell is
    /// covered by a surface, 128 the GPU is known to write the cell, 256 the runner's table has it for stores,
    /// 512 for loads, 1024 the byte is covered, 2048 the GPU is known to write the byte.
    pub fn describe_page(&self, addr: VAddr) -> u32 {
        let known = super::linear_to_phys(addr).map_or(0, |addr| self.rules().describe(addr));
        u32::from(self.marks.get(addr.0)) | known
    }
    /// Says to the guard what marks a physical page has. With the mark lock held: the last to say it has seen
    /// every change.
    pub(super) fn tell_marks(&self, addr: u32) {
        let marks = match addr {
            FCRAM_PADDR..FCRAM_N3DS_PADDR_END => {
                let offset = addr - FCRAM_PADDR;
                // Only half of main memory is in the smaller heap; behind it other things are.
                let low = if offset < LINEAR_HEAP_SIZE { self.marks.get(LINEAR_HEAP_VADDR + offset) } else { 0 };
                low | self.marks.get(NEW_LINEAR_HEAP_VADDR + offset)
            }
            VRAM_PADDR..VRAM_PADDR_END => self.marks.get(addr - VRAM_PADDR + VRAM_VADDR),
            _ => return,
        };
        let has = |bit: u8| marks & bit != 0;
        let marks = GuardedMarks { watched: has(WATCHED), armed: has(ARMED), shut: has(SHUT) };
        self.rules().set_page_marks(PAddr(addr), marks);
    }
}
