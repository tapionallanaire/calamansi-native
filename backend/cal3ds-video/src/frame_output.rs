// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-frame-output`: Frame pacer, renderer base, renderer factory and user shader lookup.
//!
//! Pacing of presentation, the renderer that needs no host GPU, and the list of post-processing shaders.

use crate::layout::FramebufferLayout;
use crate::renderer::Renderer;
use cal3ds_api::Settings;
use cal3ds_api::host::Display;
use cal3ds_mem::GuestMemory;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Figures of the pacer for the overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PacerStatus {
    pub active: bool,
    pub locked: bool,
    pub overloaded: bool,
    pub speed: f64,
    pub period_ms: f64,
    pub lead_ms: f64,
    pub target_ms: f64,
    pub minimum_ms: f64,
    pub work_ms: f64,
    pub ready_ms: f64,
    pub slips: u32,
    pub misses: u32,
}

/// Locks the emulation to the display: says when each image should be shown and by how much the
/// emulation has to run faster or slower. Shared by the emulation and the present thread.
pub struct FramePacer {
    _private: (),
}
impl FramePacer {
    pub fn new() -> Self {
        todo!("video-root-frame-output")
    }
    pub fn set_display(&self, period: Duration, can_schedule: bool) {
        todo!("video-root-frame-output")
    }
    pub fn set_image_period(&self, period: Duration) {
        todo!("video-root-frame-output")
    }
    /// `margin`: how long before its deadline the image was ready, if the driver says so.
    pub fn note_displayed(&self, present: u32, at_ns: u64, margin: Option<i64>) {
        todo!("video-root-frame-output")
    }
    pub fn note_queued(&self, present: u32, now: Instant) {
        todo!("video-root-frame-output")
    }
    pub fn image_wait(&self, began: Instant, ended: Instant) {
        todo!("video-root-frame-output")
    }
    /// Time for `VkPresentTimeGOOGLE`; 0 is "as soon as possible".
    pub fn schedule(&self, present: u32, vblank: u64, now: Instant) -> u64 {
        todo!("video-root-frame-output")
    }
    pub fn reset(&self) {
        todo!("video-root-frame-output")
    }
    pub fn set_low_latency(&self, on: bool) {
        todo!("video-root-frame-output")
    }
    pub fn is_active(&self) -> bool {
        todo!("video-root-frame-output")
    }
    /// Goes to `Pacing` for the frame limiter.
    pub fn speed_scale(&self) -> f64 {
        todo!("video-root-frame-output")
    }
    pub fn status(&self) -> PacerStatus {
        todo!("video-root-frame-output")
    }
}

/// What every renderer does at the end of a frame (`RendererBase`): layout per display and counters.
pub struct FrameState {
    pub layouts: [Option<FramebufferLayout>; 2],
    pub vblanks: u64,
    pub presented: u64,
}
impl FrameState {
    pub fn new(settings: &Settings) -> Self {
        todo!("video-root-frame-output")
    }
    pub fn resize(&mut self, display: Display, width: u32, height: u32, settings: &Settings) {
        todo!("video-root-frame-output")
    }
    pub fn end_frame(&mut self, vblank: u64) {
        todo!("video-root-frame-output")
    }
}

/// Draws with `cal3ds_pica::software` and shows nothing but screenshots. For tests without a GPU.
pub fn software_renderer(memory: Arc<GuestMemory>, settings: &Arc<Settings>) -> Box<dyn Renderer> {
    todo!("video-root-frame-output")
}

/// Names of the shaders in the user's folder.
pub fn post_shader_list(folder: &Path, anaglyph: bool) -> Vec<String> {
    todo!("video-root-frame-output")
}
pub fn post_shader_source(folder: &Path, name: &str, anaglyph: bool) -> Option<String> {
    todo!("video-root-frame-output")
}
