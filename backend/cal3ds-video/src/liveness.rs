// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-liveness`: Frame liveness graph, memory ranges, trust policy and run-ahead GPU skipping.
//!
//! Which work of a frame reaches the screen: ranges of memory followed from the display back to the
//! draws. Pure functions; `frame_liveness` feeds them.

use cal3ds_api::PAddr;

/// Kind of image in the top bits, then bits per pixel and width. 0 is unknown.
pub type MemoryLayout = u32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryRange {
    pub start: PAddr,
    pub end: PAddr,
    pub layout: MemoryLayout,
}
/// Lines with gaps, as one eye's half of a side by side picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinePattern {
    pub origin: PAddr,
    pub line: u32,
    pub gap: u32,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryRanges {
    ranges: Vec<MemoryRange>,
    gaps: Vec<(MemoryRange, LinePattern)>,
}
impl MemoryRanges {
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty() && self.gaps.is_empty()
    }
    pub fn intersects(&self, range: &MemoryRange) -> bool {
        todo!("raster-cache-liveness")
    }
    pub fn add(&mut self, range: MemoryRange) {
        todo!("raster-cache-liveness")
    }
    pub fn remove(&mut self, range: &MemoryRange) {
        todo!("raster-cache-liveness")
    }
    pub fn remove_lines(&mut self, range: &MemoryRange, lines: &LinePattern) {
        todo!("raster-cache-liveness")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StepKind {
    #[default]
    Draw,
    Copy,
    Transfer,
    Fill,
    GuestRead,
}
/// How rows of an output come from rows of an input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Link {
    Whole,
    Rows { buffer: u8 },
    Mapped { buffer: u8, scale: f32, offset: f32, row_bytes: u32, rows: u32, edge: Edge },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Stops,
    Repeats,
    Mirrors,
}
/// One piece of work in a frame. Colour, depth and stencil are its three writes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step {
    pub key: u64,
    pub kind: StepKind,
    pub writes: [MemoryRange; 3],
    pub reads: Vec<(MemoryRange, Option<Link>)>,
    pub rows: (u32, u32),
    pub buffer_start: [PAddr; 3],
    pub row_bytes: [u32; 3],
    pub lines: LinePattern,
    pub replaces: bool,
    pub replaces_depth: bool,
    pub replaces_stencil: bool,
    pub renews: bool,
    pub shown: bool,
    pub always_carried_out: bool,
    pub is_image: bool,
}

#[derive(Default)]
pub struct Solver {
    _private: (),
}
impl Solver {
    /// Whether each step of `current` is needed, given that `previous` ran before and that `shown` was
    /// on screen lately (range, last frame). `None` if it did not settle.
    pub fn solve(&mut self, previous: &[Step], current: &[Step], shown: &[(MemoryRange, u32)]) -> Option<Vec<bool>> {
        todo!("raster-cache-liveness")
    }
}

/// How long a key must have been unseen before it is left out, and what it costs to be wrong.
#[derive(Default)]
pub struct Trust {
    _private: (),
}
impl Trust {
    pub fn note(&mut self, key: u64, unseen: bool, frame: u64) {
        todo!("raster-cache-liveness")
    }
    pub fn may_leave_out(&self, key: u64, frame: u64) -> bool {
        todo!("raster-cache-liveness")
    }
    pub fn was_wrong(&mut self, key: u64, frame: u64) {
        todo!("raster-cache-liveness")
    }
}

/// `run_ahead_gpu_skip_policy`: which work of a suppressed frame the following frames read.
#[derive(Default)]
pub struct RunAheadSkip {
    _private: (),
}
impl RunAheadSkip {
    pub fn learn(&mut self, suppressed: &[Step], next: &[Step]) {
        todo!("raster-cache-liveness")
    }
    pub fn may_skip(&self, step: &Step) -> bool {
        todo!("raster-cache-liveness")
    }
    pub fn may_skip_all(&self) -> bool {
        todo!("raster-cache-liveness")
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
