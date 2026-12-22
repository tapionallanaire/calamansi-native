// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-hitch-tracker`: the counters behind the lower part of the summary.
//!
//! They only go up. Who reads them remembers where they were ([`Counts`]), so the overlay and the log do not take each
//! other's counts.

use super::{GpuCall, ListWords, PixelMove};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reader {
    Log,
    Overlay,
}
pub const READERS: usize = 2;
pub const TEXTURE_FORMATS: usize = 32;

// Where each group starts.
/// By [`GpuCall`].
pub const GPU_CALLS: usize = 0;
/// By [`PixelMove`]: pixels, and times.
pub const PIXELS: usize = GPU_CALLS + 9;
pub const MOVES: usize = PIXELS + 6;
/// Words, those that are the same, lists, and those that are the same.
pub const COMMAND_LISTS: usize = MOVES + 6;
pub const CALLED_LISTS: usize = COMMAND_LISTS + 4;
/// Draws, the same, fresh, and seven groups of registers that differ.
pub const DRAW_SITES: usize = CALLED_LISTS + 4;
/// Draws, lights, those without colour, and draws with one of them.
pub const LIT: usize = DRAW_SITES + 10;
/// Draws and pixels.
pub const CLEARS: usize = LIT + 4;
/// By the reason why it is not a clear.
pub const FULL_AREA: usize = CLEARS + 2;
/// Draws that sample a format.
const BINDS: usize = FULL_AREA + 16;
/// For each reader and format: textures since its last summary, and their bytes on the host and on the console.
const TEXTURES: usize = BINDS + TEXTURE_FORMATS;
const COUNT: usize = TEXTURES + READERS * TEXTURE_FORMATS * 3;

pub type Counts = [u64; COUNT];
pub const NONE: Counts = [0; COUNT];

pub struct Counters {
    all: [AtomicU64; COUNT],
    names: [OnceLock<&'static str>; TEXTURE_FORMATS],
    /// Of the summary each reader makes next. Never 0xFFFF, which is in textures that were not sampled yet.
    summaries: [AtomicU32; READERS],
}

/// What was sampled of a format since the last summary of a reader.
#[derive(Debug, PartialEq, Eq)]
pub struct TextureUse {
    pub name: &'static str,
    pub binds: u64,
    pub textures: u64,
    pub host_bytes: u64,
    pub guest_bytes: u64,
}

impl Counters {
    pub const fn new() -> Self {
        Self {
            all: [const { AtomicU64::new(0) }; COUNT],
            names: [const { OnceLock::new() }; TEXTURE_FORMATS],
            summaries: [const { AtomicU32::new(0) }; READERS],
        }
    }
    fn add(&self, which: usize, amount: impl Into<u64>) {
        self.all[which].fetch_add(amount.into(), Relaxed);
    }
    fn add_all<const N: usize>(&self, first: usize, amounts: [u32; N]) {
        for (which, amount) in (first..).zip(amounts) {
            self.add(which, amount);
        }
    }

    pub fn gpu_calls(&self, call: GpuCall, count: u32) {
        self.add(GPU_CALLS + call as usize, count);
    }
    pub fn pixels_moved(&self, kind: PixelMove, pixels: u64) {
        self.add(PIXELS + kind as usize, pixels);
        self.add(MOVES + kind as usize, 1u32);
    }
    pub fn command_lists(&self, lists: ListWords) {
        self.lists(COMMAND_LISTS, lists);
    }
    pub fn called_lists(&self, lists: ListWords) {
        self.lists(CALLED_LISTS, lists);
    }
    fn lists(&self, first: usize, lists: ListWords) {
        self.add_all(first, [lists.words, lists.same_words, lists.lists, lists.identical_lists]);
    }
    pub fn draw_sites(&self, draws: u32, same: u32, fresh: u32, differ: [u32; 7]) {
        self.add_all(DRAW_SITES, [draws, same, fresh]);
        self.add_all(DRAW_SITES + 3, differ);
    }
    pub fn lit_draw(&self, lights: u32, colourless: u32) {
        self.add_all(LIT, [1, lights, colourless, u32::from(colourless != 0)]);
    }
    pub fn draw_as_clear(&self, pixels: u64) {
        self.add(CLEARS, 1u32);
        self.add(CLEARS + 1, pixels);
    }
    pub fn full_area_draw(&self, why: u32) {
        self.add(FULL_AREA + why.min(15) as usize, 1u32);
    }
    pub fn texture_sampled(
        &self,
        format: usize,
        name: &'static str,
        host_bytes: u64,
        guest_bytes: u64,
        sampled_in: &mut u32,
    ) {
        if format >= TEXTURE_FORMATS {
            return;
        }
        self.add(BINDS + format, 1u32);
        self.names[format].get_or_init(|| name);
        let summaries = [0, 1].map(|reader: usize| self.summaries[reader].load(Relaxed));
        for (reader, summary) in summaries.into_iter().enumerate() {
            if *sampled_in >> (16 * reader) & 0xFFFF != summary {
                let first = TEXTURES + (reader * TEXTURE_FORMATS + format) * 3;
                self.add(first, 1u32);
                self.add(first + 1, host_bytes);
                self.add(first + 2, guest_bytes);
            }
        }
        *sampled_in = summaries[0] | summaries[1] << 16;
    }

    /// What was counted since `before`, which becomes the state of now. Textures count again after this.
    pub fn since(&self, reader: Reader, before: &mut Counts) -> Counts {
        let summary = &self.summaries[reader as usize];
        // Two threads do not get here at once: the state of the tracker is locked.
        summary.store((summary.load(Relaxed) + 1) % 0xFFFF, Relaxed);
        std::array::from_fn(|which| {
            let now = self.all[which].load(Relaxed);
            now - std::mem::replace(&mut before[which], now)
        })
    }
    pub fn textures(&self, reader: Reader, counts: &Counts) -> impl Iterator<Item = TextureUse> {
        (0..TEXTURE_FORMATS).filter_map(move |format| {
            let first = TEXTURES + (reader as usize * TEXTURE_FORMATS + format) * 3;
            let (binds, name) = (counts[BINDS + format], *self.names[format].get()?);
            let (textures, host_bytes, guest_bytes) = (counts[first], counts[first + 1], counts[first + 2]);
            (binds != 0).then_some(TextureUse { name, binds, textures, host_bytes, guest_bytes })
        })
    }
}
