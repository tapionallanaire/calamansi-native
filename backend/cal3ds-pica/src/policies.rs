// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: Pure heuristics: render-target scale, blur, readback and culling policies, and frame pacing and resolution policies.
//!
//! The two heuristics that `draw_facts` needs. The others are in `cal3ds-video/src/policies.rs`; the
//! same unit owns both files.

use crate::regs::RegsInternal;

/// Finds blur passes, whose targets stay at native size.
#[derive(Default)]
pub struct BlurTapDetector {
    _private: (),
}
impl BlurTapDetector {
    /// `taps` holds the texture coordinates of a full screen draw by unit.
    pub fn is_blur(&mut self, regs: &RegsInternal, taps: &[[f32; 2]]) -> bool {
        todo!("raster-cache-policies")
    }
}

/// Finds triangles smaller than a pixel.
#[derive(Default)]
pub struct SubpixelCull {
    _private: (),
}
impl SubpixelCull {
    /// Bit per triangle of the first 64 that covers no sample, and whether all do not.
    pub fn cull(&mut self, positions: &[[f32; 4]], viewport: (f32, f32), scale: f32) -> (u64, bool) {
        todo!("raster-cache-policies")
    }
}
