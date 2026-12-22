// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-gpu`: GPU front end: GX command execution, decoder thread, interrupts, VBlank and Run-Ahead hooks.
//!
//! `VideoCore::GPU`: the command queue, the decoder thread, memory fills and transfers, VBlank.
//!
//! `Gpu` is shared by the emulation thread, the decoder thread and the window thread. What draws is in
//! `GpuCore`, behind one lock. `wait_idle` waits for the queue and then takes the lock; the decoder
//! takes it for one command at a time.

use crate::frame_liveness::FrameLiveness;
use crate::renderer::Renderer;
use crate::work_rules::WorkRules;
use cal3ds_api::gpu::{
    FramebufferInfo, GpuPort, GpuWait, GxCommand, RaisedInterrupt, RasterizerHooks, ResetReason, Screenshot,
};
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_api::pacing::Pacing;
use cal3ds_api::{KResult, PAddr, Settings, StateError, StateReader, StateWriter, VAddr};
use cal3ds_mem::GuestMemory;
use cal3ds_pica::PicaCore;
use cal3ds_pica::software::Blitter;
use parking_lot::Mutex;
use std::sync::Arc;

pub struct Gpu {
    core: Mutex<GpuCore>,
    memory: Arc<GuestMemory>,
    liveness: Arc<FrameLiveness>,
    pacing: Arc<Pacing>,
}

/// Fields are separate so that a draw can borrow registers, renderer and rules at once.
pub struct GpuCore {
    pub pica: PicaCore,
    pub renderer: Box<dyn Renderer>,
    pub blitter: Blitter,
    pub rules: WorkRules,
    pub right_eye: RightEyeDisabler,
}

/// `disable_right_eye_render`: leaves out command lists and transfers that only serve the right eye.
#[derive(Default)]
pub struct RightEyeDisabler {
    pub enabled: bool,
}
impl RightEyeDisabler {
    pub fn allows_list(&mut self, pica: &PicaCore, list: PAddr, len: u32) -> bool {
        todo!("video-root-gpu")
    }
    pub fn allows_transfer(&mut self, source: PAddr, len: u32) -> bool {
        todo!("video-root-gpu")
    }
    pub fn end_frame(&mut self) {
        todo!("video-root-gpu")
    }
}

impl Gpu {
    /// The caller binds it to `memory` with `bind_rasterizer`.
    pub fn new(
        memory: Arc<GuestMemory>,
        renderer: Box<dyn Renderer>,
        settings: Arc<Settings>,
        pacing: Arc<Pacing>,
        title_id: u64,
    ) -> Arc<Self> {
        todo!("video-root-gpu")
    }
}

impl RasterizerHooks for Gpu {
    fn flush(&self, addr: PAddr, len: u32) {
        todo!("video-root-gpu")
    }
    fn invalidate(&self, addr: PAddr, len: u32) {
        todo!("video-root-gpu")
    }
    fn flush_and_invalidate(&self, addr: PAddr, len: u32) {
        todo!("video-root-gpu")
    }
    fn has_pending(&self) -> bool {
        todo!("video-root-gpu")
    }
    fn wait_idle(&self, why: GpuWait) {
        todo!("video-root-gpu")
    }
    fn note_access(&self, why: GpuWait) {
        todo!("video-root-gpu")
    }
    fn note_game_access(&self, addr: PAddr, len: u32, write: bool) {
        todo!("video-root-gpu")
    }
    fn read_reg(&self, addr: VAddr) -> u32 {
        todo!("video-root-gpu")
    }
    fn write_reg(&self, addr: VAddr, value: u32) {
        todo!("video-root-gpu")
    }
}
impl GpuPort for Gpu {
    fn submit(&self, now: i64, command: &GxCommand) -> KResult {
        todo!("video-root-gpu")
    }
    fn set_buffer_swap(&self, screen: u32, info: &FramebufferInfo) {
        todo!("video-root-gpu")
    }
    fn set_color_fill(&self, fill: u32) {
        todo!("video-root-gpu")
    }
    fn vblank(&self, now: i64) {
        todo!("video-root-gpu")
    }
    fn end_frame(&self) {
        todo!("video-root-gpu")
    }
    fn completes_early(&self) -> bool {
        todo!("video-root-gpu")
    }
    fn take_interrupts(&self, out: &mut Vec<RaisedInterrupt>) {
        todo!("video-root-gpu")
    }
    fn switch_disk_resources(&self, title_id: u64) {
        todo!("video-root-gpu")
    }
    fn disk_resources_load_crashed(&self) -> bool {
        todo!("video-root-gpu")
    }
    fn apply_settings(&self, settings: &Arc<Settings>, title_id: u64) {
        todo!("video-root-gpu")
    }
    fn reset_heuristics(&self, reason: ResetReason) {
        todo!("video-root-gpu")
    }
    fn set_window(&self, display: Display, window: Option<NativeWindow>) {
        todo!("video-root-gpu")
    }
    fn resize(&self, display: Display, width: u32, height: u32, portrait: bool) {
        todo!("video-root-gpu")
    }
    fn set_visible(&self, display: Display, visible: bool) {
        todo!("video-root-gpu")
    }
    fn redraw(&self) {
        todo!("video-root-gpu")
    }
    fn screenshot(&self) -> Option<Screenshot> {
        todo!("video-root-gpu")
    }
    fn set_free_camera(&self, matrix: &[f32; 16], skip_2d: bool) {
        todo!("video-root-gpu")
    }
    fn last_gpu_time(&self) -> Option<u64> {
        todo!("video-root-gpu")
    }
    fn want_gpu_time(&self, on: bool) {
        todo!("video-root-gpu")
    }
    fn set_run_ahead_suppressed(&self, suppressed: bool) {
        todo!("video-root-gpu")
    }
    fn invalidate_run_ahead_pages(&self, pages: &[PAddr]) {
        todo!("video-root-gpu")
    }
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("video-root-gpu")
    }
    fn load(&self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("video-root-gpu")
    }
    fn sync_next_vblank(&self, ticks: i64) {
        todo!("video-root-gpu")
    }
}
