// SPDX-License-Identifier: GPL-3.0-or-later
//! What shows frames: Vulkan in `cal3ds-vulkan`, the software one in `frame_output`. Contract of wave 0
//! (`renderer_base.h`). `cal3ds-core` makes one and hands it to `Gpu::new`.

use crate::frame_output::{EmulationTimes, FrameState};
use cal3ds_api::gpu::Screenshot;
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_api::{PAddr, Settings};
use cal3ds_mem::GuestMemory;
use cal3ds_pica::regs::{FramebufferConfig, LcdRegs};
use cal3ds_pica::{PicaState, Rasterizer};
use std::sync::Arc;
use std::time::Duration;

/// Registers of the two screens at the time of a VBlank.
#[derive(Clone, Copy, Debug)]
pub struct FrameSource {
    pub screens: [FramebufferConfig; 2],
    pub lcd: LcdRegs,
    pub vblank: u64,
}

/// Lives in the `GpuCore` lock. Presentation that must not wait for it runs on the renderer's own thread.
pub trait Renderer: Send {
    fn rasterizer(&mut self) -> &mut dyn Rasterizer;
    /// Composes the frame and queues it for presentation.
    fn present(&mut self, memory: &GuestMemory, pica: &PicaState, source: &FrameSource);
    /// `present` for a frame of a Run-Ahead replay that is not shown: keeps the caches in step only.
    fn skip_present(&mut self, source: &FrameSource) {}
    /// After `present` or `skip_present`, on the same thread (`EndGpuFrame`): waits for the host GPU where it is too far
    /// behind and governs the resolution. `vblank` is the one of the `FrameSource`.
    fn end_frame(&mut self, vblank: u64, times: &EmulationTimes) {}
    /// Layouts, screenshots and scale, for a renderer with windows. `Gpu` tells it what changed on the screens.
    fn frame_state(&mut self) -> Option<&mut FrameState> {
        None
    }

    /// Returns only after the old window is out of use.
    fn set_window(&mut self, display: Display, window: Option<NativeWindow>);
    fn resize(&mut self, display: Display, width: u32, height: u32, portrait: bool);
    fn set_visible(&mut self, display: Display, visible: bool) {}
    /// Shows the last frame again, after a layout or overlay change while paused.
    fn redraw(&mut self, display: Display) {}
    fn screenshot(&mut self, width: u32, height: u32, done: Box<dyn FnOnce(Screenshot) + Send>);
    /// Frames for a video file, until `None` is set.
    fn set_frame_sink(&mut self, sink: Option<Box<dyn FnMut(Screenshot) + Send>>) {}

    fn apply_settings(&mut self, settings: &Arc<Settings>);
    /// Zero if it is not known.
    fn refresh_period(&self) -> Duration {
        Duration::ZERO
    }
    /// Time per frame that the game shows, for the frame pacer.
    fn set_image_period(&mut self, period: Duration) {}
    fn last_gpu_time(&self) -> Duration {
        Duration::ZERO
    }
    fn want_gpu_time(&mut self, on: bool) {}
    /// Pages that Run-Ahead put back.
    fn invalidate_pages(&mut self, pages: &[PAddr]) {}
    /// Waits for the host GPU.
    fn wait_idle(&mut self) {}
}
