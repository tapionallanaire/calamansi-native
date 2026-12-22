// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: Clear substitution, depth-first draws, reused command list results.
//!
//! Draws the depth of a run of draws first, so that hidden pixels are not shaded. Has everything a held
//! draw needs, so that it can record without the rasterizer.

use crate::Gfx;
use crate::pipelines::{Bindings, DynamicState, Pipeline};
use crate::rasterizer::DepthFirstFacts;
use crate::scheduler::PassSum;
use ash::vk;
use cal3ds_common::logging::Experiment;
use std::sync::Arc;

#[derive(Clone)]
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
/// The pipelines of a draw whose depth is drawn first.
pub struct DepthFirstPipelines {
    /// [`HeldDraw::first`]
    pub first: Arc<Pipeline>,
    /// In place of [`HeldDraw::pipeline`].
    pub then: Arc<Pipeline>,
}

#[derive(Default)]
pub struct DepthFirst {
    held: Vec<HeldDraw>,
}
impl DepthFirst {
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
    /// Forgets what was learnt of targets (`DepthFirstPolicy::Reset`), of which there is nothing yet.
    pub fn reset(&mut self) {}
    /// The renderer passes on what [`crate::render_pass::RenderPasses::take_pass_times`] gives.
    pub fn note_pass_time(&mut self, sum: &PassSum) {
        todo!("vulkan-rasterizer-policies")
    }
}
impl Gfx {
    /// `frame` is the rasterizer's. `make` finds the pipelines with which the depth of this draw comes first, `None` while
    /// they are not built.
    ///
    /// What is held reads vertices where the game has them, and is watched for that under the tick it was handed over in:
    /// it has to be recorded before that is submitted, which the end of the pass sees to.
    pub fn hold_or_record(
        &mut self,
        draw: HeldDraw,
        facts: &DepthFirstFacts,
        frame: u64,
        make: &mut dyn FnMut(&mut Gfx) -> Option<DepthFirstPipelines>,
    ) {
        let asked_for = facts.by_default || Experiment::AlwaysDepthFirst.on() || Experiment::DepthFirstByTurns.on();
        if facts.ends_run || !asked_for || Experiment::NoDepthFirst.on() {
            // What was held is before it in the game's order.
            self.flush_held_draws();
            return self.record_draw(&draw, false);
        }
        todo!("vulkan-rasterizer-policies")
    }
    /// Called by `end_pass`, and before a clear that takes the place of a draw.
    pub fn flush_held_draws(&mut self) {
        if !self.depth_first.is_empty() {
            todo!("vulkan-rasterizer-policies")
        }
    }
    /// With `first` for its depth alone.
    fn record_draw(&mut self, draw: &HeldDraw, first: bool) {
        if draw.reads_target && !first {
            // What the draws before it wrote to the colour attachment has to be there for it.
            self.color_input_barrier();
        }
        let pipeline = draw.first.as_ref().filter(|_| first).unwrap_or(&draw.pipeline);
        self.bind_draw(pipeline, &draw.dynamic, &draw.bindings, draw.count);
        let (buffers, offsets): (Vec<_>, Vec<_>) = draw.vertex_buffers.iter().copied().unzip();
        let &HeldDraw { index, count, vertex_offset, .. } = draw;
        self.scheduler.record(move |device, commands| {
            // SAFETY: the pipeline is bound inside a pass that fits it, and the buffers outlive the commands.
            unsafe {
                device.cmd_bind_vertex_buffers(commands, 0, &buffers, &offsets);
                match index {
                    Some((buffer, offset, kind)) => {
                        device.cmd_bind_index_buffer(commands, buffer, offset, kind);
                        device.cmd_draw_indexed(commands, count, 1, 0, vertex_offset, 0);
                    }
                    None => device.cmd_draw(commands, count, 1, 0, 0),
                }
            }
        });
    }
}
