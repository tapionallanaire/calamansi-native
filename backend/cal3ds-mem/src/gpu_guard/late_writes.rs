// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory/late_writes.h. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-gpu-guard`: small images the game reads back every frame, given to it a frame late.
//!
//! The rasterizer posts the bytes from any thread, and they reach memory at the next VBlank. The game's
//! reads of such a range go to memory as it is, without a wait for the GPU.

use cal3ds_api::PAddr;
use parking_lot::{Mutex, MutexGuard};
use std::mem;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

/// VBlanks without a late write after which a range is read the usual way again.
pub(crate) const RANGE_VBLANKS: u64 = 12;
/// Most ranges at one time; the oldest makes room.
pub(crate) const MAX_RANGES: usize = 16;

#[derive(Clone, Copy, Debug)]
pub(crate) struct LateRange {
    pub addr: PAddr,
    pub len: u32,
    last_vblank: u64,
}

impl LateRange {
    fn holds(&self, addr: PAddr, len: usize) -> bool {
        addr >= self.addr && u64::from(addr.0) + len as u64 <= u64::from(self.addr.0) + u64::from(self.len)
    }
    fn age(&self, vblank: u64) -> u64 {
        vblank.wrapping_sub(self.last_vblank)
    }
    pub fn is_live(&self, vblank: u64) -> bool {
        self.age(vblank) <= RANGE_VBLANKS
    }
    /// The part of `start..start + len` in the range, relative to `start`.
    pub fn overlap(&self, start: u64, len: u64) -> Option<(u64, u64)> {
        let from = u64::from(self.addr.0).max(start);
        let to = (u64::from(self.addr.0) + u64::from(self.len)).min(start + len);
        (from < to).then(|| (from - start, to - start))
    }
}

#[derive(Default)]
pub(crate) struct LateWrites {
    /// Only the emulation thread changes it. The lock is the write guard's: whoever computes the guard
    /// words of a page looks at the ranges too.
    ranges: Mutex<Vec<LateRange>>,
    any_range: AtomicBool,
    /// The guard's clock. Counted by the emulation thread.
    vblank: AtomicU64,
    pending: Mutex<Vec<(PAddr, Vec<u8>)>>,
    has_pending: AtomicBool,
}

impl LateWrites {
    pub fn vblank(&self) -> u64 {
        self.vblank.load(Relaxed)
    }

    pub fn advance_vblank(&self) -> u64 {
        self.vblank.fetch_add(1, Relaxed) + 1
    }

    /// Locks the write guard.
    pub fn lock(&self) -> MutexGuard<'_, Vec<LateRange>> {
        self.ranges.lock()
    }

    pub fn reset(&self) {
        self.lock().clear();
        self.any_range.store(false, Relaxed);
        let mut pending = self.pending.lock();
        pending.clear();
        self.has_pending.store(false, Relaxed);
        drop(pending);
        self.vblank.store(0, Relaxed);
    }

    pub fn is_exempt(&self, addr: PAddr, len: u32) -> bool {
        self.any_range.load(Relaxed) && {
            let vblank = self.vblank();
            self.lock().iter().any(|range| range.holds(addr, len as usize) && range.is_live(vblank))
        }
    }

    /// Adds a range or renews it. `refresh` is called without the lock for each range whose reads have
    /// become exempt or are no longer.
    pub fn exempt_reads(&self, addr: PAddr, len: u32, mut refresh: impl FnMut(PAddr, u32)) {
        if len == 0 {
            return;
        }
        let vblank = self.vblank();
        let mut ranges = self.lock();
        if let Some(range) = ranges.iter_mut().find(|range| range.addr == addr && range.len == len) {
            let was_over = !range.is_live(vblank);
            range.last_vblank = vblank;
            drop(ranges);
            if was_over {
                refresh(addr, len);
            }
            return;
        }
        let dropped = (ranges.len() >= MAX_RANGES).then(|| ranges.remove(0));
        ranges.push(LateRange { addr, len, last_vblank: vblank });
        self.any_range.store(true, Relaxed);
        drop(ranges);
        if let Some(dropped) = dropped {
            refresh(dropped.addr, dropped.len);
        }
        refresh(addr, len);
    }

    pub fn post(&self, addr: PAddr, data: Vec<u8>) {
        let mut pending = self.pending.lock();
        pending.push((addr, data));
        self.has_pending.store(true, Release);
    }

    /// Writes what was posted, through `write`, and returns how many writes that were. What belongs to no
    /// range any more is dropped: the game has read there the usual way since, or written.
    pub fn apply(&self, mut write: impl FnMut(PAddr, &[u8]), mut refresh: impl FnMut(PAddr, u32)) -> u32 {
        let vblank = self.vblank();
        if self.any_range.load(Relaxed) {
            let mut over = self.lock().clone();
            over.retain(|range| range.age(vblank) == RANGE_VBLANKS + 1);
            over.iter().for_each(|range| refresh(range.addr, range.len));
        }
        if !self.has_pending.load(Acquire) {
            return 0;
        }
        let writes = {
            let mut pending = self.pending.lock();
            self.has_pending.store(false, Relaxed);
            mem::take(&mut *pending)
        };
        let mut written = 0;
        for (addr, data) in &writes {
            let fits = |range: &LateRange| range.holds(*addr, data.len()) && range.age(vblank) <= RANGE_VBLANKS + 1;
            let Some(index) = self.lock().iter().position(fits) else {
                continue;
            };
            write(*addr, data);
            written += 1;
            // The index still holds: only this thread changes the list.
            let mut ranges = self.lock();
            let range = &mut ranges[index];
            let was_over = !range.is_live(vblank);
            range.last_vblank = vblank;
            let range = *range;
            drop(ranges);
            if was_over {
                refresh(range.addr, range.len);
            }
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::regions::FCRAM_PADDR;

    const P: PAddr = PAddr(FCRAM_PADDR + 0x30000);

    #[test]
    fn posted_bytes_arrive_at_the_vblank_and_keep_the_range() {
        let late = LateWrites::default();
        let mut refreshed = vec![];
        late.exempt_reads(P, 128, |a, l| refreshed.push((a, l)));
        late.exempt_reads(P, 128, |_, _| panic!("already exempt"));
        assert_eq!(refreshed, [(P, 128)]);
        assert!(late.is_exempt(P, 128));
        assert!(!late.is_exempt(P.offset(1), 128));
        assert!(!late.is_exempt(P.offset(256), 64));

        late.post(P, vec![0x7E; 64]);
        late.post(P.offset(120), vec![1; 9]); // One byte too long: dropped.
        late.advance_vblank();
        let mut got = vec![];
        assert_eq!(late.apply(|a, d| got.push((a, d.to_vec())), |_, _| panic!("still exempt")), 1);
        assert_eq!(got, [(P, vec![0x7E; 64])]);
        assert_eq!(late.apply(|_, _| panic!("delivered twice"), |_, _| ()), 0);
    }

    #[test]
    fn a_range_ends_and_comes_back() {
        let late = LateWrites::default();
        late.exempt_reads(P, 128, |_, _| ());
        let mut refreshes = 0;
        for vblank in 1..=RANGE_VBLANKS + 5 {
            late.advance_vblank();
            late.apply(|_, _| (), |_, _| refreshes += 1);
            assert_eq!(late.is_exempt(P, 4), vblank <= RANGE_VBLANKS);
            assert_eq!(refreshes, u32::from(vblank > RANGE_VBLANKS), "told once that it ended");
        }
        late.post(P, vec![0; 4]);
        assert_eq!(late.apply(|_, _| panic!("too late"), |_, _| ()), 0);
        late.exempt_reads(P, 128, |_, _| refreshes += 1);
        assert_eq!(refreshes, 2);
        // One VBlank over, a write still comes in time and renews the range.
        (0..RANGE_VBLANKS + 1).for_each(|_| _ = late.advance_vblank());
        late.post(P, vec![0; 4]);
        assert_eq!(late.apply(|_, _| (), |_, _| refreshes += 1), 1);
        assert_eq!(refreshes, 4);
        assert!(late.is_exempt(P, 4));
    }

    #[test]
    fn the_oldest_range_makes_room() {
        let late = LateWrites::default();
        for i in 0..MAX_RANGES as u32 {
            late.exempt_reads(P.offset(i * 64), 64, |_, _| ());
        }
        let mut refreshed = vec![];
        late.exempt_reads(P.offset(0x1000), 64, |a, _| refreshed.push(a));
        assert_eq!(refreshed, [P, P.offset(0x1000)]);
        assert!(!late.is_exempt(P, 64));
        assert!(late.is_exempt(P.offset(64), 64));
        late.reset();
        assert!(!late.is_exempt(P.offset(64), 64));
    }
}
