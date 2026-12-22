// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: Clear substitution, depth-first draws, reused command list results.
//!
//! Draws the depth of a run of draws first, so that hidden pixels are not shaded. Has everything a held
//! draw needs, so that it can record without the rasterizer.

use crate::Gfx;
use crate::pipelines::{Bindings, DynamicState, Pipeline};
use ash::vk;
use std::sync::Arc;

pub struct HeldDraw {
    pub pipeline: Arc<Pipeline>,
    /// Writes only depth.
    pub first: Option<Arc<Pipeline>>,
    pub dynamic: DynamicState,
    pub bindings: Bindings,
    pub vertex_buffers: Vec<(vk::Buffer, u64)>,
    /// Buffer, offset, type.
    pub index: Option<(vk::Buffer, u64, vk::IndexType)>,
    pub count: u32,
    pub vertex_offset: i32,
    pub reads_target: bool,
}

#[derive(Default)]
pub struct DepthFirst {
    held: Vec<HeldDraw>,
}
impl DepthFirst {
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
}
impl Gfx {
    pub fn hold_or_record(&mut self, draw: HeldDraw) {
        todo!("vulkan-rasterizer-policies")
    }
    /// Called by `end_pass`.
    pub fn flush_held_draws(&mut self) {
        todo!("vulkan-rasterizer-policies")
    }
}
