// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: Pure heuristics: render-target scale, blur, readback and culling policies, and frame pacing and resolution policies.
//!
//! Heuristics that decide without touching the GPU, one struct each, as in `video_core/heuristics`. The detectors of
//! blurs and of triangles smaller than a pixel are in `cal3ds-pica/src/policies.rs`.
//!
//! `Reset` of the C++ is an assignment of the default value. Frame numbers count VBlanks, and differences between them
//! wrap as in the C++: a frame before the one that was noted is very long ago.

mod downscaled;
mod front_buffer;
mod late_readback;
mod low_latency;
mod render_pacing;
mod resolution;
mod screen_scales;
mod small_buffers;
#[cfg(test)]
mod tests;

pub use downscaled::DownscaledTargets;
pub use front_buffer::{
    CopyFeedback, CopySchedule, Display, FrontBufferPacing, IdleWindow, SecondaryClock, SecondaryProbe,
};
pub use late_readback::{LateReadback, ReadTiming};
pub use low_latency::{LeadTargets, LowLatencyPacing};
pub use render_pacing::RenderPacing;
pub use resolution::{DynamicResolution, Governor, GpuLoad, ResolutionDecision, ScaleChange};
pub use screen_scales::{Screen, ScreenScales, TargetUseId};
pub use small_buffers::{BlurTargets, TexelSteppedBuffers, TiledCopy};
