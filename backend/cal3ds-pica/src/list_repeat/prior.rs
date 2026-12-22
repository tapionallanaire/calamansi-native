// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: what the area of a list's target held before its first draw.
//!
//! If that is known, a run whose draws leave part of the area as it was can still be put back: it goes into the key of the
//! first draw. Colour and depth are told apart, as games clear them with fills of their own.

use cal3ds_api::PAddr;
use cal3ds_common::math::{Rect, hash_combine};
use cal3ds_mem::GuestMemory;

/// Colour or depth buffer of a target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buffer {
    pub addr: PAddr,
    pub bytes: u32,
}
impl Buffer {
    pub fn is_none(self) -> bool {
        self.addr.is_null() || self.bytes == 0
    }
    pub fn overlaps(self, addr: PAddr, bytes: u32) -> bool {
        let end = |addr: PAddr, bytes: u32| u64::from(addr.0) + u64::from(bytes);
        self.bytes != 0
            && bytes != 0
            && u64::from(addr.0) < end(self.addr, self.bytes)
            && u64::from(self.addr.0) < end(addr, bytes)
    }
    /// Every write to it, the emulated GPU's and the game's. Both only grow, so the sum stays the same only if neither
    /// changed.
    fn writes(self, memory: &GuestMemory) -> u32 {
        let counts = memory.guard.write_counts(self.addr, self.bytes);
        counts.cpu.wrapping_add(counts.gpu)
    }
}

#[derive(Clone, Copy)]
struct Fill {
    range: Buffer,
    key: u64,
    /// Writes right after it.
    writes: u32,
}
/// What a list left whose draws all have keys. (Captain Toad: Treasure Tracker draws its touch screen with one list over
/// what another drew.)
#[derive(Clone, Copy)]
struct Left {
    key: u64,
    area: Rect<i32>,
    /// Colour, and depth if it was known before the list, with their writes right after it.
    buffers: [Option<(Buffer, u32)>; 2],
}

/// The rules that tell what was there. Each gives a key for it or does not apply, and the first that applies is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum PriorRule {
    /// The first draw makes all of the area over: nothing of before is left to know.
    FirstDraw,
    /// A fill made all of the buffer over, and nothing was written there since.
    Fill,
    /// The last to draw in the buffer was such a list, over all of the area (what is outside of its own is not known), and
    /// nothing was written there since.
    ListResult,
}
impl PriorRule {
    pub const COUNT: usize = Self::ListResult as usize + 1;
}

/// The last of both kinds.
#[derive(Default)]
pub struct PriorContent {
    fills: [Option<Fill>; 8],
    next_fill: usize,
    lists: [Option<Left>; 4],
    next_list: usize,
}
impl PriorContent {
    pub fn note_fill(&mut self, memory: &GuestMemory, start: PAddr, end: PAddr, value: u32, mode: u32) {
        let Some(bytes) = end.0.checked_sub(start.0).filter(|&bytes| bytes != 0) else { return };
        let range = Buffer { addr: start, bytes };
        let key = [end.0, value, mode].into_iter().fold(start.0.into(), |key, part| hash_combine(key, part.into()));
        self.fills[self.next_fill] = Some(Fill { range, key, writes: range.writes(memory) });
        self.next_fill = (self.next_fill + 1) % self.fills.len();
    }
    /// `keys` of its draws.
    pub fn note_list(
        &mut self,
        memory: &GuestMemory,
        keys: impl Iterator<Item = u64>,
        area: Rect<i32>,
        colour: Buffer,
        depth: Option<Buffer>,
    ) {
        if colour.is_none() {
            return;
        }
        let place = hash_combine(colour.addr.0.into(), depth.map_or(0, |depth| depth.addr.0.into()));
        let counted = |buffer: Buffer| (buffer, buffer.writes(memory));
        self.lists[self.next_list] = Some(Left {
            key: keys.fold(place, hash_combine),
            area,
            buffers: [Some(counted(colour)), depth.filter(|depth| !depth.is_none()).map(counted)],
        });
        self.next_list = (self.next_list + 1) % self.lists.len();
    }
    /// What `buffer` held in `area`, and how that is known.
    pub fn key(
        &self,
        memory: &GuestMemory,
        buffer: Buffer,
        area: &Rect<i32>,
        overwritten: bool,
    ) -> Option<(u64, PriorRule)> {
        let (key, rule) = if overwritten {
            (0, PriorRule::FirstDraw)
        } else if buffer.is_none() {
            return None;
        } else if let Some(key) = self.filled(memory, buffer) {
            (key, PriorRule::Fill)
        } else {
            (self.left(memory, buffer, area)?, PriorRule::ListResult)
        };
        Some((hash_combine(key, rule as u64), rule))
    }
    fn filled(&self, memory: &GuestMemory, buffer: Buffer) -> Option<u64> {
        let end = |it: Buffer| u64::from(it.addr.0) + u64::from(it.bytes);
        let fill = self.fills.iter().flatten().find(|fill| {
            fill.range.addr.0 <= buffer.addr.0
                && end(buffer) <= end(fill.range)
                && fill.range.writes(memory) == fill.writes
        })?;
        Some(fill.key)
    }
    fn left(&self, memory: &GuestMemory, buffer: Buffer, area: &Rect<i32>) -> Option<u64> {
        self.lists.iter().flatten().filter(|list| contains(&list.area, area)).find_map(|list| {
            // The first that it is, as in the C++, even if colour and depth are one buffer.
            let which = list.buffers.iter().position(|it| it.is_some_and(|(it, _)| it == buffer))?;
            let (_, writes) = list.buffers[which]?;
            (writes == buffer.writes(memory)).then(|| hash_combine(list.key, which as u64 + 1))
        })
    }
}
/// Whether `inner` is all in `outer`. In the terms of the viewport, where the top is above the bottom.
pub fn contains(outer: &Rect<i32>, inner: &Rect<i32>) -> bool {
    inner.left >= outer.left && inner.right <= outer.right && inner.bottom >= outer.bottom && inner.top <= outer.top
}
