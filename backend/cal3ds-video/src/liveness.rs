// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-liveness`: Frame liveness graph, memory ranges, trust policy and run-ahead GPU skipping.
//!
//! Which work of a frame reaches the screen: ranges of memory followed from the display back to the
//! draws. No GPU, registers or settings in here; `frame_liveness` feeds it.
//!
//! A mistake in here leaves out visible work, so wherever something is not known exactly, it counts as needed.

mod column_use;
mod memory_ranges;
mod run_ahead;
mod solver;
mod trust;

pub use column_use::{ColumnUseTracker, DepthUseTracker, DrawKey};
pub use memory_ranges::{
    LayoutKind, LinePattern, MemoryLayout, MemoryRange, MemoryRanges, cut_out_range, layout_pixels, make_layout,
};
pub use run_ahead::{RunAheadSkip, SkipStats};
pub use solver::{Edge, Link, Look, Outcome, ShownPlace, Solver, StaleRows, Step, StepKind, mix_hash};
pub use trust::{Judgement, Leaving, Trust};

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Hasher for step keys, which are hashes already.
#[derive(Default)]
struct KeyHasher(u64);
impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(byte.into());
        }
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0 ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}
type KeyMap<T> = HashMap<u64, T, BuildHasherDefault<KeyHasher>>;

#[cfg(test)]
mod test_random {
    /// Small repeatable generator (splitmix64) for the comparisons with brute force.
    pub struct Random(pub u64);
    impl Random {
        pub fn below(&mut self, limit: u32) -> u32 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) % u64::from(limit)) as u32
        }
        pub fn one_in(&mut self, n: u32) -> bool {
            self.below(n) == 0
        }
    }
}
