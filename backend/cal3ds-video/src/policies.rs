// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: Pure heuristics: render-target scale, blur, readback and culling policies, and frame pacing and resolution policies.
//!
//! Heuristics that decide without touching the GPU, one struct each, as in `video_core/heuristics`.
//! `blur_target` and `subpixel_cull` are in `cal3ds-pica/src/policies.rs`.

use crate::surface::SurfaceParams;
use cal3ds_api::PAddr;
use cal3ds_common::math::ResolutionScale;
use std::time::Duration;

/// Small surfaces that the CPU reads each frame: their readback comes one frame late instead of making
/// the CPU wait.
#[derive(Default)]
pub struct LateReadback {
    entries: Vec<(PAddr, u32, u64, u32)>,
}
impl LateReadback {
    /// `true` once the range is read late.
    pub fn note_read(&mut self, addr: PAddr, len: u32, frame: u64) -> bool {
        todo!("raster-cache-policies")
    }
    pub fn late(&self) -> Vec<(PAddr, u32)> {
        todo!("raster-cache-policies")
    }
}

/// Render targets that are only shown halved are drawn at half the scale.
#[derive(Default)]
pub struct DownscaledTargets {
    _private: (),
}
impl DownscaledTargets {
    pub fn note_transfer(&mut self, source: &SurfaceParams, halved: (bool, bool)) {
        todo!("raster-cache-policies")
    }
    pub fn note_other_use(&mut self, addr: PAddr, len: u32) {
        todo!("raster-cache-policies")
    }
    /// Axes to halve.
    pub fn halves(&self, params: &SurfaceParams) -> (bool, bool) {
        todo!("raster-cache-policies")
    }
}

/// Which scale a surface gets: top or bottom screen, or neither.
#[derive(Default)]
pub struct ScreenScales {
    _private: (),
}
impl ScreenScales {
    pub fn note_shown(&mut self, addr: PAddr, bottom: bool) {
        todo!("raster-cache-policies")
    }
    pub fn scale_of(&self, params: &SurfaceParams, top: ResolutionScale, bottom: ResolutionScale) -> ResolutionScale {
        todo!("raster-cache-policies")
    }
}

/// Lowers the resolution while the host GPU misses frames.
pub struct DynamicResolution {
    _private: (),
}
impl DynamicResolution {
    pub fn new(asked: ResolutionScale) -> Self {
        todo!("raster-cache-policies")
    }
    pub fn frame(&mut self, gpu: Duration, budget: Duration) -> ResolutionScale {
        todo!("raster-cache-policies")
    }
}

/// When to hand a frame to a display that shows the front buffer.
#[derive(Default)]
pub struct FrontBufferPacing {
    _private: (),
}
impl FrontBufferPacing {
    pub fn delay(&mut self, work: Duration, period: Duration) -> Duration {
        todo!("raster-cache-policies")
    }
}
/// How many frames may be queued.
#[derive(Default)]
pub struct LowLatencyPacing {
    _private: (),
}
impl LowLatencyPacing {
    pub fn queue_depth(&mut self, work: Duration, period: Duration, missed: bool) -> u32 {
        todo!("raster-cache-policies")
    }
}
