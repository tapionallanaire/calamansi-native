// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: Clear substitution, depth-first draws, reused command list results.
//!
//! Draws the depth of a run of draws first, so that hidden pixels are not shaded.
//!
//! The solid draws of a run are drawn for their depth alone, all of them, and then the whole run in the game's order, the
//! solid ones with the depth test at "equal" and depth not written. That shades each pixel for the draw that is seen there
//! and for no other. For depth alone the order is free, so the last draw goes first: what is near tends to come late, and
//! the far draws are then turned away by the depth test in that pass too.
//!
//! # Which draws
//!
//! It makes the same picture, exactly, for a draw that is opaque (replaces what is there in all four channels, no alpha
//! test, no stencil), tests depth with "less or equal" and writes it, has its depth from the rasterizer (not from its
//! fragment shader) and has its vertices shaded on the GPU, by the same vertex shader both times. (Its position is not
//! declared invariant: the two pipelines differ in their fragment shader only, and Turnip on the Adreno 650 gives both the
//! same depths. A driver that compiles the vertex shader differently for the two would leave holes at "equal". Before this
//! is on by default for another driver the position has to be declared invariant.) With "less or equal" the later of two
//! draws of the very same depth wins, before and after. With "less" the earlier one does, which "equal" cannot give: those
//! are drawn as they are.
//!
//! The other draws of the run (blended, alpha-tested, without depth) stay where they are in the order. What they find
//! differs only where a solid draw after them is nearer than they are, and there that draw covers what they did, before and
//! after. That holds as long as the solid draw is seen: a draw that writes depth and lets the colour below it show can hide
//! a solid draw that comes after it, whose depth, drawn first, would still have turned away what was drawn before both and
//! shows through. So such a draw ends the run, as does one that writes depth otherwise than through "less" or "less or
//! equal", or that tests or writes stencil. [`DepthFirstFacts`] has what the rasterizer found of a draw.
//!
//! # Holding draws back
//!
//! The draws of a run are held back (put together as always, uniforms and vertices uploaded, the pipeline found, but not
//! recorded) until the pass ends or a draw comes that ends the run. They are held from the pass's first draw, not from the
//! first solid one: what a game draws before its solid draws (a sky, a backdrop) is mostly covered by them, and is turned
//! away where it is only once their depth is there. In Monster Hunter 4 that is what makes it pay at all. A [`HeldDraw`] has
//! everything it needs, so that it can be recorded without the rasterizer.
//!
//! # Where it is done
//!
//! Whether it pays is measured for each target: see [`policy`]. It is not cheap: the vertices of those draws twice, and a
//! pass over their depth in which an Adreno of the 6xx generation still runs a fragment shader for every pixel. Monster
//! Hunter 4 on an Adreno 650 at 7x, scene pass 6.3 ms: the draws for depth alone about 1.5 ms, the shading they save about as
//! much, the draws before them another 0.5 ms, in all 5.8 ms.
//!
//! It is on only with the app's own Turnip from v21 on, where the turns decide. Elsewhere only if it is asked for
//! ([`Experiment::DepthFirstByTurns`], or [`Experiment::AlwaysDepthFirst`] for every run without measuring). With Mesa's
//! Turnip on an Adreno 650 the GPU hung within seconds when both of Monster Hunter 4's scene passes were drawn with it.
//! Drawing depth first makes long runs of draws that share one program and differ in their descriptors, and the GPU stops on
//! two such draws in a row. Driver v21 gives every draw that keeps its program the vertex shader's state group again, which
//! cures it. Any other Turnip still hangs, and no other driver has been tried.

pub mod policy;
#[cfg(test)]
mod tests;

use crate::Gfx;
use crate::pipelines::{Bindings, DynamicState, Pipeline};
use crate::rasterizer::DepthFirstFacts;
use crate::scheduler::PassSum;
use ash::vk;
use ash::vk::Handle;
use cal3ds_common::logging::Experiment;
use cal3ds_pica::frame_state;
use policy::{DepthFirstPolicy, MIN_ELIGIBLE};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Never,
    /// Where it pays.
    ByTurns,
    Always,
}
/// Notes in [`PassTarget::depth_first`](crate::scheduler::PassTarget): a pass with both is not counted.
const DRAWN_FIRST: u32 = 1;
const NOT_DRAWN_FIRST: u32 = 2;

#[derive(Default)]
pub struct DepthFirst {
    /// Draws of the pass that is open, in the game's order.
    held: Vec<HeldDraw>,
    policy: DepthFirstPolicy,
    /// Of the last draw.
    frame: u64,
    /// The draws of the pass that is open, a letter each. Only for [`Experiment::DepthFirstOrderLog`].
    order: String,
    /// In place of what the driver and the switches say.
    #[cfg(test)]
    pub(crate) forced: Option<Mode>,
}
impl DepthFirst {
    /// Nothing is to be done as the pass ends.
    pub fn is_empty(&self) -> bool {
        self.held.is_empty() && self.order.is_empty()
    }
    /// Forgets what was learnt of targets.
    pub fn reset(&mut self) {
        self.policy = DepthFirstPolicy::default();
    }
    /// The renderer passes on what [`crate::render_pass::RenderPasses::take_pass_times`] gives.
    pub fn note_pass_time(&mut self, sum: &PassSum) {
        let mode = sum.target.depth_first;
        if matches!(mode, DRAWN_FIRST | NOT_DRAWN_FIRST) {
            self.policy.note_pass_time(sum.target.framebuffer, mode == DRAWN_FIRST, sum.time, sum.passes);
        }
    }
    fn mode(&self, facts: &DepthFirstFacts) -> Mode {
        #[cfg(test)]
        if let Some(forced) = self.forced {
            return forced;
        }
        if Experiment::NoDepthFirst.on() {
            Mode::Never
        } else if Experiment::AlwaysDepthFirst.on() {
            Mode::Always
        } else if facts.by_default || Experiment::DepthFirstByTurns.on() {
            Mode::ByTurns
        } else {
            Mode::Never
        }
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
        mut draw: HeldDraw,
        facts: &DepthFirstFacts,
        frame: u64,
        make: &mut dyn FnMut(&mut Gfx) -> Option<DepthFirstPipelines>,
    ) {
        self.depth_first.frame = frame;
        let logs_order = Experiment::DepthFirstOrderLog.on();
        let mode = self.depth_first.mode(facts);
        if facts.ends_run || mode == Mode::Never {
            // What was held is before it in the game's order.
            self.record_held();
            self.record_draw(&draw, false);
            if logs_order {
                self.depth_first.order.push(match facts {
                    DepthFirstFacts { veils: true, .. } => 'V',
                    DepthFirstFacts { ends_run: true, .. } => 'X',
                    DepthFirstFacts { eligible: true, .. } => 'e',
                    _ => '.',
                });
            }
            return;
        }

        let always = mode == Mode::Always;
        let framebuffer = self.passes.open_framebuffer().unwrap_or_default();
        let area = draw.dynamic.viewport.map(|value| value as i32 as u16);
        let mut holds = !self.depth_first.held.is_empty();
        if facts.eligible {
            let target = self.depth_first.policy.target(framebuffer, area, frame);
            target.eligible += 1;
            let is_worth_it = always || target.eligible_before >= MIN_ELIGIBLE;
            if is_worth_it && (always || target.on_now) {
                holds = true;
                if let Some(DepthFirstPipelines { first, then }) = make(self) {
                    draw.first = Some(first);
                    draw.pipeline = then;
                }
            }
            if is_worth_it {
                // For the times of passes with and without. A pass in which a draw's pipelines were not there yet is neither:
                // it has both marks.
                self.passes.note_depth_first(if draw.first.is_some() { DRAWN_FIRST } else { NOT_DRAWN_FIRST });
            }
        } else if !holds && !Experiment::DepthFirstFromFirstSuch.on() {
            // Held from the pass's first draw on, where depth will be drawn first: the draws for depth alone then come before
            // every draw that writes colour, which is what lets the driver keep its coarse depth test for the pass. (A draw
            // for depth alone after one that tests depth and writes colour turns its writing off for the rest of the pass:
            // Turnip, "Depth write + no color writes".)
            let target = self.depth_first.policy.known(framebuffer, area, frame);
            holds = target.is_some_and(|target| target.eligible_before >= MIN_ELIGIBLE && (always || target.on_now));
        }
        if logs_order {
            self.depth_first.order.push(match (&draw.first, facts.eligible) {
                (Some(_), _) => 'D',
                (None, true) => 'e',
                (None, false) if holds => 'h',
                (None, false) => '.',
            });
        }
        if holds {
            self.depth_first.held.push(draw);
        } else {
            self.record_draw(&draw, false);
        }
    }
    /// The pass ends, or is put aside.
    pub fn flush_held_draws(&mut self) {
        self.record_held();
        let DepthFirst { order, frame, .. } = &mut self.depth_first;
        // Now and then, and of passes with something to draw first.
        let such = order.chars().filter(|letter| matches!(letter, 'D' | 'e')).count();
        if *frame % 512 == 0 && such >= MIN_ELIGIBLE as usize {
            log::info!(
                target: "Render.Vulkan",
                "Depth first, the draws of a pass into {:X} (D depth first, e could be, h held, . as it comes, X ends a run, V as X: \
                 writes depth and lets colour through, | held ones recorded): {order}",
                self.passes.open_framebuffer().unwrap_or_default().as_raw()
            );
        }
        order.clear();
    }
    /// The draws that were held back go into the pass that is open. Before a draw that ends their run, and before a clear
    /// that takes the place of one.
    pub(crate) fn record_held(&mut self) {
        if self.depth_first.held.is_empty() {
            return;
        }
        // Taken out first: recording must find nothing held.
        let mut draws = std::mem::take(&mut self.depth_first.held);
        let mut firsts = 0;
        // For depth alone the order is free, the nearest depth is left whichever way: the last draw first. A game that draws
        // what is near last (Monster Hunter 4: its solid draws shade a pixel 2.6 times for the 0.9 times that are seen) then
        // has the near depth down before the far draws come, and they are turned away by the depth test where they would
        // have been drawn and drawn over.
        let in_game_order = Experiment::DepthFirstInGameOrder.on();
        for _ in 0..if Experiment::DepthFirstTwice.on() { 2 } else { 1 } {
            for index in 0..draws.len() {
                let draw = &draws[if in_game_order { index } else { draws.len() - 1 - index }];
                if draw.first.is_some() {
                    self.record_draw(draw, true);
                    firsts += 1;
                }
            }
        }
        let twice = Experiment::DepthFirstPlaceTwice.on();
        for draw in &draws {
            self.record_draw(draw, false);
            if twice && draw.first.is_some() {
                self.record_draw(draw, false);
            }
        }
        if Experiment::DepthFirstOrderLog.on() {
            self.depth_first.order.push('|');
        }
        frame_state::line(|| {
            format!("  vk {} draws that were held recorded, depth first for {firsts} of them", draws.len())
        });
        // Its room is used again.
        draws.clear();
        self.depth_first.held = draws;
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
