// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer`: RasterizerVulkan: draw orchestration, vertex paths, texture sync, accelerated transfers.
//!
//! Draws whose pipeline is not built: with the stand-in for their fragment shader, with their vertices shaded on the CPU so
//! that the vertex shader is not missed, or not at all.

use super::VulkanRasterizer;
use super::draw::{Chosen, FS, GS, VS, fragment_config};
use super::vertices::software_layout;
use crate::pipelines::{Bindings, BuildFor, Pipeline, StaticPipelineState};
use crate::stand_in::{self, StandInConfig, StandInUniforms};
use ash::vk;
use bytemuck::bytes_of;
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::{ResolutionScale, hash_combine};
use cal3ds_pica::PicaState;
use cal3ds_pica::draw_facts::small_draw_viewport_share;
use cal3ds_pica::regs::{BlendFactor, TriangleTopology};
use cal3ds_pica::shader_gen::Profile;
use cal3ds_video::surface::PixelFormat;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LOG: &str = super::LOG;
/// What shading on the CPU so that no draw is left out may take of a frame.
const CPU_TIME_A_FRAME: Duration = Duration::from_millis(8);
const CPU_VERTICES_A_FRAME: u32 = 32000;

/// Variants of the stand-in's shader (`vk_stand_in_config.h`): the plain ones, those that write a shadow map by the kind of
/// texture 0, and the simple one that reads its own pixel.
const PLAIN_VARIANTS: std::ops::Range<u32> = 0..12;
const SHADOW_VARIANTS: std::ops::Range<u32> = 17..20;
const OWN_PIXEL_VARIANT: u32 = 20;

/// Counted since the last line in the log.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Counts {
    draws: u32,
    not_ready: u32,
    not_known: u32,
    cpu_draws: u32,
    cpu_taken: u32,
    cpu_vertices: u32,
    cpu_not_drawn: u32,
    cpu_shading: Duration,
    cpu_longest: Duration,
    cpu_worst_frame: Duration,
    cpu_drawing: Duration,
}
pub(super) struct Waiting {
    /// The buffer set for draws with the stand-in, whose fragment block has its configuration as well.
    set: Option<vk::DescriptorSet>,
    profile: Profile,
    /// What the stand-in needs for a draw and its variant, by the draw's own shader. `None` if it does not know it.
    configs: HashMap<u64, Option<(StandInConfig, u32)>>,
    /// Targets for which its pipelines were asked for, in the pipeline cache of this generation.
    warmed: HashSet<u64>,
    warmed_for: Option<u64>,

    /// Since when the CPU shades a draw that would be left out otherwise.
    cpu_since: Option<Instant>,
    /// This frame.
    cpu_time: Duration,
    cpu_vertices: u32,
    /// Triangles are to come of a draw that waits for its pipeline. For the log.
    batch: bool,
    counts: Counts,
    logged_frame: u64,
}
impl Waiting {
    pub fn new(set: Option<vk::DescriptorSet>, profile: Profile) -> Self {
        Self {
            set,
            profile,
            configs: HashMap::new(),
            warmed: HashSet::new(),
            warmed_for: None,
            cpu_since: None,
            cpu_time: Duration::ZERO,
            cpu_vertices: 0,
            batch: false,
            counts: Counts::default(),
            logged_frame: 0,
        }
    }
    #[cfg(test)]
    pub fn stand_in_draws(&self) -> u32 {
        self.counts.draws
    }
    pub fn not_ready(&self) -> u32 {
        self.counts.not_ready
    }
    pub fn set_not_ready(&mut self, count: u32) {
        self.counts.not_ready = count;
    }
    pub fn enter_batch(&mut self) {
        self.batch = true;
    }
    pub fn is_batch(&self) -> bool {
        self.batch
    }
    pub fn is_cpu_draw(&self) -> bool {
        self.cpu_since.is_some()
    }

    fn has_budget(&self, vertices: u32) -> bool {
        // One of the same batch may be at it.
        let time = self.cpu_time + self.cpu_since.map_or(Duration::ZERO, |since| since.elapsed());
        time < CPU_TIME_A_FRAME && self.cpu_vertices.saturating_add(vertices) <= CPU_VERTICES_A_FRAME
    }
    fn begin_shading(&mut self, vertices: u32) {
        self.end_shading();
        self.cpu_vertices = self.cpu_vertices.saturating_add(vertices);
        self.counts.cpu_vertices = self.counts.cpu_vertices.saturating_add(vertices);
        self.counts.cpu_taken += 1;
        self.cpu_since = Some(Instant::now());
    }
    /// The vertices are shaded, if that was one of these draws. Gives the time at which drawing them begins.
    pub fn end_shading(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let took = now - self.cpu_since.take()?;
        self.cpu_time += took;
        self.counts.cpu_shading += took;
        self.counts.cpu_longest = self.counts.cpu_longest.max(took);
        Some(now)
    }
    pub fn note_cpu_draw(&mut self, begun: Instant, stood_in: bool, is_drawn: bool) {
        self.counts.cpu_draws += u32::from(stood_in);
        self.counts.cpu_not_drawn += u32::from(!is_drawn);
        self.counts.cpu_drawing += begun.elapsed();
    }
    /// The triangles have come. Whether they were of a draw that waited.
    pub fn leave_cpu_draw(&mut self) -> bool {
        self.end_shading();
        std::mem::take(&mut self.batch)
    }

    /// The counts, if it is time to log them.
    fn end_frame(&mut self, frame: u64, logs: bool) -> Option<Counts> {
        self.cpu_vertices = 0;
        let took = std::mem::take(&mut self.cpu_time);
        let counts = &mut self.counts;
        counts.cpu_worst_frame = counts.cpu_worst_frame.max(took);
        let is_any = counts.draws | counts.not_ready | counts.not_known | counts.cpu_taken != 0;
        (logs && is_any && frame - self.logged_frame >= 30).then(|| std::mem::take(counts))
    }
}

/// Two to the power of this is the side of the square of pixels that a fragment of the stand-in is for: no larger than a
/// pixel of the console in the draw's own target, and than the samples allow. Not every target has the scale games are
/// rendered at: a shadow map keeps the console's size, and is drawn to between the draws of the scene.
fn shading_rate(scale: ResolutionScale, samples: u32, most: u32) -> u32 {
    let of_scale = match scale.steps() / ResolutionScale::STEPS {
        4.. => 2,
        2.. => 1,
        _ => 0,
    };
    let of_samples = match samples {
        5.. => 0,
        2.. => 1,
        _ => 2,
    };
    of_scale.min(of_samples).min(most)
}

impl VulkanRasterizer {
    pub(super) fn end_waiting_frame(&mut self) {
        let logged = self.waiting.logged_frame;
        if let Some(counts) = self.waiting.end_frame(self.frame, self.stand_in.is_some()) {
            let ms = |time: Duration| time.as_secs_f64() * 1000.0;
            log::info!(
                target: LOG,
                "Stand-in fragment shader, frames {logged} to {}: {} draws drawn with it ({} of them batches with their \
                 vertices shaded on the CPU: {} draws, {} vertices, {:.1} ms of shading, the longest draw {:.1} ms, the \
                 most in a frame {:.1} ms, {:.1} ms of drawing, {} batches not drawn), {} left out with its pipeline not \
                 there either, {} left out that it does not know",
                self.frame,
                counts.draws,
                counts.cpu_draws,
                counts.cpu_taken,
                counts.cpu_vertices,
                ms(counts.cpu_shading),
                ms(counts.cpu_longest),
                ms(counts.cpu_worst_frame),
                ms(counts.cpu_drawing),
                counts.cpu_not_drawn,
                counts.not_ready,
                counts.not_known
            );
            self.waiting.logged_frame = self.frame;
        }
        if let Some(stand_in) = &mut self.stand_in {
            stand_in.end_frame();
        }
    }

    /// Whether the vertices of a draw without a pipeline are to be shaded on the CPU, which shows it now.
    pub(super) fn may_shade_on_cpu(&mut self, pica: &mut PicaState, vertices: u32) -> bool {
        if Experiment::StandInNoCpuVertices.on() || !self.waiting.has_budget(vertices) {
            return false;
        }
        // What will draw the triangles: the stand-in, where it is in use and knows the draw, if the draw's own fragment
        // shader cannot. Without the stand-in only that shader can, in a pipeline with the pass-through vertex shader: the
        // draw is taken if that pipeline is there now, which it is when only the vertex side was missing (the fragment part
        // is built, and the two are put together without the driver compiling anything). A GPU the stand-in is not used on,
        // one that cannot shade coarsely, left every such draw out.
        let stands_in = self.stand_in.is_some() && {
            let rate = self.stand_in_rate();
            self.stand_in_config(pica, rate).is_some()
        };
        let may = stands_in || self.has_pipeline_for_cpu_vertices(pica);
        if may {
            self.waiting.begin_shading(vertices);
        }
        may
    }
    /// The state of the draw, with vertices that the CPU shaded.
    fn state_for_cpu_vertices(&mut self, pica: &PicaState) -> (StaticPipelineState, Chosen) {
        let vs = Chosen::from(self.pipelines.disk.trivial_vertex_shader(pica.draws_wide));
        let mut state = self.draw.state;
        let mut raster = state.raster();
        raster.set_topology(TriangleTopology::LIST.0);
        state.rasterization = raster.0;
        state.vertex = software_layout();
        (state.shaders[VS], state.shaders[GS]) = (vs.hash, 0);
        (state, vs)
    }
    fn has_pipeline_for_cpu_vertices(&mut self, pica: &PicaState) -> bool {
        let (state, _vs) = self.state_for_cpu_vertices(pica);
        // Not waited for; if it has to be built, that begins here and it is there for the frames that follow.
        self.pipelines.find(&mut self.runtime.gfx, &state, &self.draw.pass, BuildFor::Background).is_some()
    }

    fn stand_in_rate(&self) -> u32 {
        if Experiment::StandInAtFullRate.on() {
            return 0;
        }
        let most = self.runtime.gfx.device.features.shading_rate_log2;
        self.draw.target.map_or(0, |target| {
            let framebuffer = &self.cache.framebuffers[target.framebuffer];
            shading_rate(framebuffer.scale, self.draw.state.samples, most)
        })
    }
    fn stand_in_config(&mut self, pica: &PicaState, rate: u32) -> Option<(StandInConfig, u32)> {
        let regs = &pica.regs.internal;
        let options = &self.draw.options;
        // By the shader, by what unit 0 holds, by how coarsely the draw is shaded, and by the normal map: draws whose colour
        // nobody reads share a shader whatever kind of texture is bound there, and the stand-in has to declare that kind; and
        // the configuration says the rate.
        let unit_0 = regs.texturing.texture0().texture_type().0;
        let key = [unit_0.into(), rate.into(), options.custom_normal.into()]
            .into_iter()
            .fold(self.draw.chosen[FS].hash, hash_combine);
        let Waiting { configs, profile, .. } = &mut self.waiting;
        if configs.len() >= 4096 {
            configs.clear();
        }
        *configs.entry(key).or_insert_with(|| {
            let mut config = fragment_config(regs, options);
            config.apply_profile(profile);
            stand_in::configure(&config, options, unit_0, rate)
                .inspect_err(|why| {
                    log::info!(target: LOG, "Stand-in fragment shader: a draw it does not know ({why})");
                })
                .ok()
        })
    }
    /// The draw's pipeline with the stand-in for its fragment shader, if it can be had at once, and what to bind with it.
    pub(super) fn find_stand_in(&mut self, pica: &mut PicaState) -> Option<(Arc<Pipeline>, Bindings)> {
        let rate = self.stand_in_rate();
        let Some((config, variant)) = self.stand_in_config(pica, rate) else {
            self.waiting.counts.not_known += 1;
            return None;
        };
        // Put together from the draw's vertex stage and the stand-in's fragment stage if both are built. If not, the vertex
        // stage is new as well: the pipeline is built from here on, ahead of those that draws can be left out for (it needs
        // the vertex stage only, which the draw's own pipeline waits for too), and the draw is left out this time.
        let mut state = self.draw.state;
        let pipeline = self.stand_in_pipeline(&mut state, variant, rate, BuildFor::WaitingDraw);
        let Some(pipeline) = pipeline.filter(|pipeline| pipeline.is_ready()) else {
            self.waiting.counts.not_ready += 1;
            return None;
        };

        // The fragment stage's block with the stand-in's configuration after it, where the set of such draws has it.
        let uniforms = StandInUniforms { fs: self.uniforms.fs, config };
        let size = self.sizes.stand_in;
        let (offset, began_again) = self.uniform_buffer.map(&mut self.runtime.gfx, size, self.sizes.alignment);
        self.uniform_buffer.data(offset, size_of::<StandInUniforms>() as u32).copy_from_slice(bytes_of(&uniforms));
        self.uniform_buffer.commit(&self.runtime.gfx.scheduler, size);
        if began_again {
            // The buffer began anew with this: the draw's other blocks are written again.
            (self.uniforms.vs_dirty, self.uniforms.fs_dirty, pica.vs.uniforms_dirty) = (true, true, true);
            self.upload_uniforms(pica, true);
        }
        let mut bindings = self.pipelines.bindings;
        bindings.sets[0] = self.waiting.set?;
        bindings.offsets[2] = offset;
        self.waiting.counts.draws += 1;
        Some((pipeline, bindings))
    }
    fn stand_in_pipeline(
        &mut self,
        state: &mut StaticPipelineState,
        variant: u32,
        rate: u32,
        build: BuildFor,
    ) -> Option<Arc<Pipeline>> {
        // Kept until the pipeline has it.
        let _shader = self.stand_in.as_ref()?.shader(variant);
        state.shaders[FS] = stand_in::shader_number(variant, rate);
        self.pipelines.find(&mut self.runtime.gfx, state, &self.draw.pass, build)
    }

    /// Asks for the stand-in's pipelines for the draw's target, with vertices shaded on the CPU, when the first draw goes
    /// there: so that targets with RGB8 or RGB565, no depth, reads of their own pixel, or shadow maps do not miss the
    /// stand-in on their first cold draw.
    pub(super) fn refresh_stand_in(&mut self, pica: &PicaState) {
        // Its parts are asked for anew in the shader cache of another title.
        let generation = self.pipelines.generation();
        if self.waiting.warmed_for.replace(generation) != Some(generation) {
            self.waiting.warmed.clear();
        }
        let rate = self.stand_in_rate();
        let state = &self.draw.state;
        let [colour, depth] = state.attachments;
        let key = [colour, depth, state.samples, state.colour_input, rate, pica.draws_wide.into()]
            .into_iter()
            .fold(0, |key, value| hash_combine(key, value.into()));
        let is_first = self.waiting.warmed.is_empty();
        if self.waiting.warmed.len() >= 64 || !self.waiting.warmed.insert(key) {
            return;
        }
        if is_first && let Some(target) = self.draw.target {
            let scale = self.cache.framebuffers[target.framebuffer].scale;
            log::info!(
                target: LOG,
                "Stand-in fragment shader: one fragment for {side}x{side} pixels in targets at {}x (the GPU does up to \
                 {most}x{most})",
                scale.steps() / ResolutionScale::STEPS,
                side = 1 << rate,
                most = 1 << self.runtime.gfx.device.features.shading_rate_log2
            );
        }

        let reads_own_pixel = state.colour_input != 0;
        let (mut state, _vs) = self.state_for_cpu_vertices(pica);
        let mut warm = |variant, rate| {
            self.stand_in_pipeline(&mut state, variant, rate, BuildFor::Background);
        };
        if [colour, depth] == [PixelFormat::Invalid as u32; 2] {
            SHADOW_VARIANTS.for_each(|variant| warm(variant, 0));
        } else {
            PLAIN_VARIANTS.for_each(|variant| warm(variant, rate));
            if reads_own_pixel {
                warm(OWN_PIXEL_VARIANT, 0);
            }
        }
    }

    /// Whether a small draw would be missed if it were left out this time.
    pub(super) fn small_draw_must_show(&self, pica: &mut PicaState, indexed: bool) -> bool {
        // A quarter of the viewport and more is a pass over the screen, which what is drawn after it builds on; less is a
        // sprite, a glyph or a particle.
        const PASS_SHARE: f32 = 0.25;
        // What is drawn once has to be drawn: nothing would bring it back.
        if !self.targets.is_redrawn {
            log::debug!(target: LOG, "Small draw waits for its pipeline: its target is not drawn anew");
            return true;
        }
        let share = small_draw_viewport_share(&self.memory, pica, indexed);
        // Unless all it does is lay something over what is there: blended with the picture below and leaving depth and
        // stencil as they are, a fade, a tint or a glow comes a frame late as unnoticed as a sprite does. What replaces the
        // picture cannot.
        let state = &self.draw.state;
        let is_overlay = state.blend_enable != 0
            && state.blend().dst_color() != BlendFactor::ZERO.0
            && !state.writes_depth(&self.draw.dynamic, pica.regs.internal.framebuffer.has_stencil());
        let must_show = share >= PASS_SHARE && !is_overlay;
        log::debug!(
            target: LOG,
            "Small draw {} its pipeline: {:.0}% of the viewport{}",
            if must_show { "waits for" } else { "left out without" },
            share * 100.0,
            if share >= PASS_SHARE && is_overlay { ", laid over what is there" } else { "" }
        );
        must_show
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_coarsely_the_stand_in_shades() {
        let rate = |scale, samples, most| shading_rate(ResolutionScale::whole(scale), samples, most);
        assert_eq!([1, 2, 3, 4, 7].map(|scale| rate(scale, 1, 2)), [0, 1, 1, 2, 2]);
        assert_eq!([1, 2, 4, 8].map(|samples| rate(7, samples, 2)), [2, 1, 1, 0]);
        assert_eq!([0, 1].map(|most| rate(7, 1, most)), [0, 1]);
    }

    #[test]
    fn shading_on_the_cpu_has_a_budget() {
        let profile = Profile::default();
        let mut waiting = Waiting::new(None, profile);
        assert!(waiting.has_budget(CPU_VERTICES_A_FRAME) && !waiting.has_budget(CPU_VERTICES_A_FRAME + 1));
        waiting.begin_shading(1000);
        assert!(waiting.is_cpu_draw() && !waiting.has_budget(CPU_VERTICES_A_FRAME));
        assert!(!waiting.has_budget(u32::MAX));
        assert!(waiting.end_shading().is_some() && waiting.end_shading().is_none());
        waiting.cpu_time = CPU_TIME_A_FRAME;
        assert!(!waiting.has_budget(1));

        assert_eq!(waiting.end_frame(29, true), None);
        assert!(waiting.has_budget(CPU_VERTICES_A_FRAME), "of a new frame");
        assert_eq!(waiting.end_frame(30, false), None);
        let counts = waiting.end_frame(30, true).unwrap();
        assert_eq!((counts.cpu_taken, counts.cpu_vertices), (1, 1000));
        assert_eq!(counts.cpu_worst_frame, CPU_TIME_A_FRAME);
        assert_eq!(waiting.end_frame(90, true), None, "nothing since");
    }
}
