// SPDX-License-Identifier: GPL-3.0-or-later
//! What draws: the Vulkan and the software rasterizer. Contract of wave 0 (`rasterizer_interface.h`).
//!
//! It runs on the decoder thread with the `GpuCore` lock held. Code outside of it uses
//! `RasterizerHooks`, which takes the lock.

use crate::core::PicaState;
use crate::regs::{DisplayTransferConfig, MemoryFillConfig};
use crate::shader::OutputVertex;
use cal3ds_api::PAddr;
use cal3ds_common::math::Rect;
use std::sync::atomic::AtomicBool;

/// What `PicaCore` found out about a draw.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrawHints {
    pub overwrites_colour: bool,
    pub overwrites_depth: bool,
    /// Only resets the depth buffer, without colour.
    pub resets_depth: bool,
    /// Texture units that read the pixel being drawn.
    pub own_pixel_units: u32,
    /// Texture units that step one texel per pixel.
    pub texel_step_units: u32,
    pub native_blur_target: bool,
    pub subpixel_all_culled: bool,
    pub subpixel_cull_mask: u64,
    pub vertex_colour: Option<[u8; 4]>,
    pub vertex_depth: Option<f32>,
    /// Part of each texture that is read, as x0, y0, x1, y1.
    pub texel_bounds: [Option<[f32; 4]>; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadStage {
    Prepare,
    Preload,
    Decompile,
    Build,
    Complete,
}
/// Stage, done, total, text.
pub type LoadProgress<'a> = &'a (dyn Fn(LoadStage, usize, usize, &str) + Sync);

/// A draw that the rasterizer left out because its pipeline was not ready.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeftOutDraw {
    pub why: u32,
    pub pipeline: u64,
    pub frame: u64,
}

pub trait Rasterizer: Send {
    /// Draws with the vertex shader on the GPU. `false` if the caller must do the vertices.
    fn draw_accelerated(&mut self, pica: &mut PicaState, indexed: bool, hints: &DrawHints) -> bool;
    /// `triangles` holds three vertices each.
    fn draw_triangles(&mut self, pica: &mut PicaState, triangles: &[OutputVertex], hints: &DrawHints);

    /// These return `false` if the caller must do it in memory.
    fn fill(&mut self, config: &MemoryFillConfig) -> bool;
    fn display_transfer(&mut self, config: &DisplayTransferConfig) -> bool;
    fn texture_copy(&mut self, config: &DisplayTransferConfig) -> bool;

    fn flush(&mut self, addr: PAddr, len: u32);
    fn invalidate(&mut self, addr: PAddr, len: u32);
    fn flush_and_invalidate(&mut self, addr: PAddr, len: u32) {
        self.flush(addr, len);
        self.invalidate(addr, len);
    }
    /// Writes back without changing what is cached, so that a check does not change the picture.
    fn write_back_for_check(&mut self, addr: PAddr, len: u32) {
        self.flush(addr, len);
    }
    fn flush_all(&mut self);
    fn clear_all(&mut self, flush: bool);
    fn submit_pending(&mut self) {}

    fn is_upscaled(&self) -> bool {
        false
    }
    fn reset_heuristics(&mut self) {}
    fn wants_depth_resets(&self, _stencil_too: bool) -> bool {
        false
    }
    /// The render target whose parts are still to be fetched from elsewhere (`MemoryWithPartsLeftBehind`), as start and
    /// end. A draw that samples it has the renderer fetch them.
    fn partly_left_out(&self) -> Option<(PAddr, PAddr)> {
        None
    }
    /// Whether it has something newer than memory in the range.
    fn holds_newer(&self, _addr: PAddr, _len: u32) -> bool {
        false
    }
    fn take_left_out_draw(&mut self) -> Option<LeftOutDraw> {
        None
    }
    fn draws_not_drawn(&self) -> u64 {
        0
    }
    /// `None` if it cannot keep the picture of a command list for `list_repeat`.
    fn list_results(&mut self) -> Option<&mut dyn ListResults> {
        None
    }

    fn load_disk_resources(&mut self, _stop: &AtomicBool, _progress: LoadProgress<'_>) {}
    fn switch_disk_resources(&mut self, _title_id: u64) {}
    fn disk_resources_load_crashed(&self, _title_id: u64) -> bool {
        false
    }
    fn set_free_camera(&mut self, _matrix: &[f32; 16], _skip_2d: bool) {}
    fn set_accurate_mul(&mut self, _on: bool) {}
    /// Takes over changed settings.
    fn apply_settings(&mut self, _settings: &std::sync::Arc<cal3ds_api::Settings>) {}
}

/// Pictures of command lists that were seen before, by slot.
pub trait ListResults {
    fn capture(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool;
    fn restore(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool;
    fn release(&mut self, slot: u32);
    fn fits(&mut self, _pica: &PicaState, _slot: u32, _area: &Rect<i32>, _depth: bool) -> bool {
        true
    }
    /// Pixels that differ from the kept picture. `None` if it cannot compare.
    fn verify(&mut self, _pica: &PicaState, _slot: u32, _area: &Rect<i32>) -> Option<u32> {
        None
    }
}

/// Everything is done in memory by the caller.
pub struct NullRasterizer;
impl Rasterizer for NullRasterizer {
    fn draw_accelerated(&mut self, _: &mut PicaState, _: bool, _: &DrawHints) -> bool {
        true
    }
    fn draw_triangles(&mut self, _: &mut PicaState, _: &[OutputVertex], _: &DrawHints) {}
    fn fill(&mut self, _: &MemoryFillConfig) -> bool {
        false
    }
    fn display_transfer(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn texture_copy(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn flush(&mut self, _: PAddr, _: u32) {}
    fn invalidate(&mut self, _: PAddr, _: u32) {}
    fn flush_all(&mut self) {}
    fn clear_all(&mut self, _: bool) {}
}
