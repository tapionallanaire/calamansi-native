// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-draw-facts`: Draw analysis (DrawFacts), coverage and texture-use policies, 16:9 widescreen.
//!
//! Widening of the 3D view, and its per-title `[Patch]` file.
//!
//! The top screen may be shown wider than the 5:3 of the console. Draws that go by the game's perspective projection, which
//! is found among the uniforms of the vertex shader, are then squeezed so that more of the scene shows. So are flat ones
//! onto the whole top screen, about the middle, to keep the shape of what they show. What fills the screen, what filters a
//! picture of the GPU's own and the bottom screen are left as they are.

// `!(a < b)` puts a value that is not a number on the side it has in the C++.
#![allow(clippy::neg_cmp_op_on_partial_ord)]

use crate::F24;
use crate::core::PicaState;
use crate::draw_facts::{DrawBox, is_full_screen_quads, small_draw_box, uses_fragment_lighting};
use crate::rasterizer::Rasterizer;
use crate::regs::{BlendEquation, BlendFactor, LogicOp, RegsInternal, TextureFormat, TriangleTopology, UseGs};
use crate::shader::{FloatUniforms, OutputVertex, ShaderEngine};
use cal3ds_common::logging::PROFILING;
use cal3ds_mem::GuestMemory;
use std::path::Path;

#[cfg(test)]
mod tests;

/// Scales of clip space that the vertices of a draw get.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WideScales {
    // For vertices with perspective.
    pub x: f32,
    pub y: f32,
    /// Along y, for those without (w is 1).
    pub flat: f32,
    /// Flat vertices that are squeezed go to the edges of host pixels. See [`flat_snap_half_height`].
    pub snap_flat: bool,
}
impl Default for WideScales {
    fn default() -> Self {
        Self { x: 1.0, y: 1.0, flat: 1.0, snap_flat: false }
    }
}

/// How far w may be off 1 in a vertex without perspective. The host's vertex shaders have the same number.
const FLAT_W_TOLERANCE: f32 = 1e-4;
/// Where a draw counts as reaching the edge of the screen, in normalized device coordinates.
const FULL_SCREEN_EDGE: f32 = 0.98;
/// Vertices of a small draw: up to two triangles.
const MAX_SMALL_DRAW_VERTICES: u32 = 6;
/// 32 quads. Persona Q2 blurs the background of its cutscenes with 20.
pub(crate) const MAX_MULTI_QUAD_VERTICES: u32 = 192;

pub struct WideScreen {
    /// Shape of the console's screen as a part of the shape shown, 15/16 at 16:9.
    pub factor: f32,
    pub enabled: bool,
    /// Whether flat draws keep their shape. If not, they are stretched with the screen.
    pub keeps_flat_shape: bool,
    /// Width by height of the projections that are widened. 0 is none.
    pub ratios: [f32; 4],
    /// The uniforms that were looked at last (`ShaderSetup::uniforms_epoch`), and the axis of clip space that the
    /// projection in them squeezes.
    pub projection: Option<(u32, Option<Axis>)>,
    pub figures: WideFigures,
}
impl Default for WideScreen {
    fn default() -> Self {
        Self {
            factor: 1.0,
            enabled: true,
            keeps_flat_shape: true,
            ratios: [5.0 / 3.0, 0.0, 0.0, 0.0],
            projection: None,
            figures: WideFigures::default(),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
}
/// What draws were taken for, for the log of builds that say more.
#[derive(Clone, Copy, Debug, Default)]
pub struct WideFigures {
    draws: u32,
    with_projection: u32,
    flat: u32,
    full_screen: u32,
    bottom_screen: u32,
    gpu_picture: u32,
}

/// What costs something to find out of a draw, asked in this order and only where the registers do not tell.
trait Look {
    /// It takes a picture that the GPU made.
    fn takes_gpu_picture(&mut self, regs: &RegsInternal) -> bool;
    fn small_draw_box(&mut self, pica: &mut PicaState) -> Option<DrawBox>;
    fn is_full_screen_quads(&mut self, pica: &mut PicaState) -> bool;
}
struct Looks<'a> {
    memory: &'a GuestMemory,
    rasterizer: &'a dyn Rasterizer,
    engine: &'a mut dyn ShaderEngine,
    indexed: bool,
}
impl Look for Looks<'_> {
    fn takes_gpu_picture(&mut self, regs: &RegsInternal) -> bool {
        regs.texturing.textures().iter().any(|texture| {
            if !texture.enabled || texture.format.0 >= TextureFormat::ETC1.0 {
                return false;
            }
            let size = texture.config.width() * texture.config.height() * texture.format.nibbles_per_pixel() / 2;
            size != 0 && self.rasterizer.holds_newer(texture.config.physical_address(), size)
        })
    }
    fn small_draw_box(&mut self, pica: &mut PicaState) -> Option<DrawBox> {
        small_draw_box(self.memory, pica, self.indexed, false)
    }
    fn is_full_screen_quads(&mut self, pica: &mut PicaState) -> bool {
        is_full_screen_quads(self.memory, pica, self.engine, self.indexed)
    }
}

impl WideScreen {
    /// What is known of the title, and then its file if there is one.
    pub fn load_patch(&mut self, title_id: u64, file: &Path) {
        /// Titles whose projection is not in the console's plain 5:3.
        const KNOWN: [(u64, f32); 1] = [
            // Luigi's Mansion: Dark Moon (USA) draws its scene in two halves, one above the other, each at twice the
            // height.
            (0x0004_0000_0005_5F00, 10.0 / 3.0),
        ];
        *self = Self { factor: self.factor, figures: self.figures, ..Self::default() };
        if let Some((_, ratio)) = KNOWN.iter().find(|(title, _)| *title == title_id) {
            self.ratios[1] = *ratio;
        }
        let Some(text) = cal3ds_common::files::read(file).ok().filter(|text| !text.is_empty()) else { return };
        self.parse(&String::from_utf8_lossy(&text));
        let (scene, flat) = (
            if self.enabled { "drawn for the shape the top screen is shown at" } else { "left as it is" },
            if self.enabled && self.keeps_flat_shape { "keeps its proportions" } else { "is stretched" },
        );
        log::info!(target: "HW.GPU", "{}: the scene is {scene}, what is drawn flat {flat}", file.display());
    }
    /// Lines of `key = value`, with comments behind `#`.
    fn parse(&mut self, text: &str) {
        for line in text.split('\n') {
            let line = line.split('#').next().unwrap_or_default();
            let line: String = line.chars().filter(|c| !matches!(c, ' ' | '\t' | '\r')).collect();
            match &*line.to_ascii_lowercase() {
                "widen=off" => self.enabled = false,
                "hud=stretch" => self.keeps_flat_shape = false,
                line => {
                    if let Some(ratio) = line.strip_prefix("ratio=").map(leading_float)
                        && ratio >= 1.0
                        && let Some(free) = self.ratios.iter_mut().find(|ratio| **ratio == 0.0)
                    {
                        *free = ratio;
                    }
                }
            }
        }
    }

    /// Scales for the draw that is about to be made. What shades vertices (`draw_facts::small_draw_box`, whether it is
    /// several quads that fill the screen) comes last, and so does asking the rasterizer whether it `holds_newer`.
    pub fn scales(
        &mut self,
        memory: &GuestMemory,
        pica: &mut PicaState,
        rasterizer: &dyn Rasterizer,
        engine: &mut dyn ShaderEngine,
        indexed: bool,
    ) -> WideScales {
        self.decide(pica, &mut Looks { memory, rasterizer, engine, indexed })
    }
    fn decide(&mut self, pica: &mut PicaState, look: &mut dyn Look) -> WideScales {
        let mut scales = WideScales::default();
        if self.factor == 1.0 || !self.enabled {
            return scales;
        }
        let regs = &pica.regs.internal;
        let viewport = &regs.rasterizer;
        let half = [viewport.viewport_size_x(), viewport.viewport_size_y()].map(|half| F24::from_raw(half).get());
        // The bottom screen (240x320, either way round) always keeps its shape.
        if half == [120.0, 160.0] || half == [160.0, 120.0] {
            self.figures.bottom_screen += 1;
            return scales;
        }
        let epoch = pica.vs.uniforms_epoch;
        let axis = match self.projection {
            Some((seen, axis)) if seen == epoch => axis,
            _ => {
                let axis = projection_axis(&pica.vs.uniforms.f, &self.ratios);
                self.projection = Some((epoch, axis));
                axis
            }
        };
        match axis {
            Some(Axis::X) => scales.x = self.factor,
            Some(Axis::Y) => scales.y = self.factor,
            None => {}
        }

        let mut is_flat_full_screen = false;
        let corner = viewport.viewport_corner();
        let whole_top_screen = half == [120.0, 200.0] && (corner.x(), corner.y()) == (0, 0);
        if whole_top_screen {
            let gpu_picture = self.keeps_flat_shape && look.takes_gpu_picture(regs);
            let squeezes_flat = self.keeps_flat_shape && !gpu_picture;
            if squeezes_flat {
                scales.flat = self.factor;
            }
            self.figures.gpu_picture += u32::from(gpu_picture);

            let may_be_overlay = axis.is_some() && is_overlay(regs);
            if (squeezes_flat || may_be_overlay) && regs.pipeline.num_vertices() <= MAX_SMALL_DRAW_VERTICES {
                if let Some(bounds) = look.small_draw_box(pica) {
                    let regs = &pica.regs.internal;
                    let fills_height = bounds.bottom <= -FULL_SCREEN_EDGE && bounds.top >= FULL_SCREEN_EDGE;
                    let fills = squeezes_flat && (fills_height || clears_corner(regs, &bounds));
                    if fills {
                        scales.flat = 1.0;
                        is_flat_full_screen = is_flat(&bounds);
                    }
                    let overlays = may_be_overlay && is_full_screen_overlay(regs, &bounds);
                    if overlays {
                        (scales.x, scales.y) = (1.0, 1.0);
                    }
                    self.figures.full_screen += u32::from(fills || overlays);
                }
            } else if squeezes_flat && may_be_multi_quad(regs) && look.is_full_screen_quads(pica) {
                scales.flat = 1.0;
                is_flat_full_screen = true;
                self.figures.full_screen += 1;
            }
        }
        // A lit mesh in 3D has vertices whose w passes 1: with another scale for those, single vertices of an animated mesh
        // would jump sideways (Mario Golf's Toad at 480x400, meshes that take a shadow map).
        let regs = &pica.regs.internal;
        let merger = regs.framebuffer.output_merger();
        let is_lit_mesh = uses_fragment_lighting(regs) && (merger.depth_test_enable() || merger.depth_write_enable());
        if scales.x == 1.0 && scales.y != 1.0 && !is_flat_full_screen && is_lit_mesh {
            scales.flat = scales.y;
        }
        scales.snap_flat = whole_top_screen && scales.flat != 1.0 && !is_lit_mesh;
        self.note(axis.is_some(), &scales);
        scales
    }
    fn note(&mut self, with_projection: bool, scales: &WideScales) {
        const LOG_EVERY: u32 = 16384;
        let figures = &mut self.figures;
        figures.draws += 1;
        figures.with_projection += u32::from(with_projection);
        figures.flat += u32::from(scales.flat != 1.0);
        if figures.draws < LOG_EVERY {
            return;
        }
        let WideFigures { draws, with_projection, flat, full_screen, bottom_screen, gpu_picture } =
            std::mem::take(figures);
        if PROFILING {
            log::info!(
                target: "HW.GPU",
                "Top screen of another shape (factor {:.4}): of the last {draws} draws {with_projection} carried the game's \
                 projection and have their vertices with perspective squeezed, {flat} onto the whole top screen have those \
                 without squeezed about the middle, {full_screen} small ones are left to fill the screen from side to side, \
                 {gpu_picture} flat ones take a picture the GPU made and are left as they are; besides those, \
                 {bottom_screen} onto the bottom screen are left as they are",
                self.factor
            );
        }
    }
}

/// The number that a text begins with, 0 if it does not (`strtof`).
fn leading_float(text: &str) -> f32 {
    (1..=text.len()).rev().find_map(|end| text.get(..end)?.parse().ok()).unwrap_or(0.0)
}

/// Finds a perspective projection of a known shape among the uniforms, and the axis of clip space that is to be squeezed.
///
/// Its last row is (0, 0, 1 or -1, 0). The first two scale x and y, either as they are or, for the top screen, which lies on
/// its side, swapped. A shadow map's is square and stays.
fn projection_axis(uniforms: &FloatUniforms, ratios: &[f32; 4]) -> Option<Axis> {
    const RATIO_TOLERANCE: f32 = 0.006;
    const Z_TOLERANCE: f32 = 1e-3;
    uniforms.windows(4).find_map(|rows| {
        let [x, y, z, w] = rows[3].map(F24::get);
        // (Written so that values that are not numbers fall on the side they do in the C++.)
        if x != 0.0 || y != 0.0 || (z.abs() - 1.0).abs() > Z_TOLERANCE || w != 0.0 {
            return None;
        }
        let [xx, xy] = [rows[0][0].get(), rows[0][1].get()];
        let [yx, yy] = [rows[1][0].get(), rows[1][1].get()];
        let (one, other) = if xx == 0.0 && xy != 0.0 && yx != 0.0 && yy == 0.0 {
            (xy.abs(), yx.abs())
        } else if xx != 0.0 && xy == 0.0 && yx == 0.0 && yy != 0.0 {
            (xx.abs(), yy.abs())
        } else {
            return None;
        };
        let ratio = if one < other { other / one } else { one / other };
        let known = ratios.iter().any(|&known| known > 0.0 && (ratio - known).abs() <= RATIO_TOLERANCE * known);
        known.then_some(if one < other { Axis::X } else { Axis::Y })
    })
}

/// Not lit, and leaves the depth buffer alone.
fn is_overlay(regs: &RegsInternal) -> bool {
    let merger = regs.framebuffer.output_merger();
    regs.lighting.disable() && !(merger.depth_test_enable() && merger.depth_write_enable())
}
/// A quad over the whole screen, parallel to it, at some distance in the scene: a tint of the air, or the fade of a layout
/// (NW4C). It would leave stripes at the sides if it were squeezed with the scene.
fn is_full_screen_overlay(regs: &RegsInternal, bounds: &DrawBox) -> bool {
    /// How far out a vertex may be: some for the parallax between the eyes, less than a wall close to the camera has.
    const MAX_NDC: f32 = 1.25;
    /// How far w, as a part of itself, and depth may differ between the vertices.
    const PARALLEL_TOLERANCE: f32 = 1e-3;
    is_overlay(regs)
        && bounds.left <= -FULL_SCREEN_EDGE
        && bounds.right >= FULL_SCREEN_EDGE
        && bounds.bottom <= -FULL_SCREEN_EDGE
        && bounds.top >= FULL_SCREEN_EDGE
        && bounds.min_w > 0.0
        && bounds.max_w >= bounds.min_w
        && bounds.max_abs_ndc <= MAX_NDC
        && bounds.max_w - bounds.min_w <= PARALLEL_TOLERANCE * bounds.max_w
        && bounds.max_z - bounds.min_z <= PARALLEL_TOLERANCE
}
/// Flat, or a box without distances.
fn is_flat(bounds: &DrawBox) -> bool {
    let is_one = |w: f32| (w - 1.0).abs() < FLAT_W_TOLERANCE;
    bounds.min_w == 0.0 || is_one(bounds.min_w) && is_one(bounds.max_w)
}
/// A flat quad that clears colour and depth of a corner of the screen, where the game then draws a small picture that it
/// copies out from a fixed place (the bloom of Fire Emblem Awakening).
fn clears_corner(regs: &RegsInternal, bounds: &DrawBox) -> bool {
    let (merger, units) = (regs.framebuffer.output_merger(), regs.texturing.main_config());
    let blending = merger.alpha_blending();
    let replaces = if merger.alphablend_enable() {
        blending.blend_equation_rgb() == BlendEquation::ADD
            && (blending.factor_source_rgb(), blending.factor_dest_rgb()) == (BlendFactor::ONE, BlendFactor::ZERO)
    } else {
        merger.logic_op() == LogicOp::COPY
    };
    let is_far = |w: f32| (w - 1.0).abs() > FLAT_W_TOLERANCE;
    regs.lighting.disable()
        && !merger.depth_test_enable()
        && merger.depth_write_enable()
        && !merger.alpha_test().enable()
        && !merger.stencil_test().enable()
        && merger.red_enable()
        && merger.green_enable()
        && merger.blue_enable()
        && replaces
        && !(units.texture0_enable() || units.texture1_enable() || units.texture2_enable())
        && !(bounds.min_w > 0.0 && (is_far(bounds.min_w) || is_far(bounds.max_w)))
        && (bounds.left <= -FULL_SCREEN_EDGE || bounds.right >= FULL_SCREEN_EDGE)
        && (bounds.bottom <= -FULL_SCREEN_EDGE || bounds.top >= FULL_SCREEN_EDGE)
}
/// Whether it is worth it to look at the quads of a draw one by one, for [`MultiQuad`].
pub(crate) fn may_be_multi_quad(regs: &RegsInternal) -> bool {
    let (pipeline, count) = (&regs.pipeline, regs.pipeline.num_vertices());
    pipeline.use_gs() == UseGs::NO
        && matches!(pipeline.triangle_topology(), TriangleTopology::LIST | TriangleTopology::SHADER)
        && count > MAX_SMALL_DRAW_VERTICES
        && count <= MAX_MULTI_QUAD_VERTICES
        && count.is_multiple_of(6)
        && !regs.framebuffer.output_merger().depth_write_enable()
}

/// Tells several flat quads that fill the screen, each a little off the others (the blur of Persona Q2), from the sprites of
/// a HUD that are drawn together.
pub(crate) struct MultiQuad {
    quads: u32,
    /// Around all quads, cut to the viewport.
    low: [f32; 2],
    high: [f32; 2],
}
impl Default for MultiQuad {
    fn default() -> Self {
        Self { quads: 0, low: [1.0; 2], high: [-1.0; 2] }
    }
}
impl MultiQuad {
    /// Takes the six vertices of the next quad, in clip space. `false` if the draw is something else.
    pub fn add(&mut self, vertices: [[f32; 4]; 6]) -> bool {
        /// Of the 2 that the viewport is wide and high.
        const MIN_SPAN: f32 = 1.90;
        /// How far each quad reaches at least, on all four sides: it may be off by up to a fifth of the screen.
        const CENTRE_EDGE: f32 = 0.80;
        /// More than what a blur sticks out.
        const MAX_ABS_NDC: f32 = 1.35;

        let (mut low, mut high) = ([f32::MAX; 2], [f32::MIN; 2]);
        for [x, y, z, w] in vertices {
            let at = [x / w, y / w];
            // (Written so that values that are not numbers do not pass.)
            if !((w - 1.0).abs() < FLAT_W_TOLERANCE)
                || !(z / w).is_finite()
                || !at.iter().all(|at| at.abs() <= MAX_ABS_NDC)
            {
                return false;
            }
            for axis in 0..2 {
                (low[axis], high[axis]) = (low[axis].min(at[axis]), high[axis].max(at[axis]));
            }
        }
        let axes = || [0, 1].into_iter();
        // A strip beside the viewport, which softens the edge of a quad, covers nothing of it (Persona Q2 frames each of
        // its quads with four of them, 10 pixels wide).
        if axes().any(|axis| high[axis] <= -1.0 || low[axis] >= 1.0) {
            return true;
        }
        if !axes()
            .all(|axis| high[axis] - low[axis] >= MIN_SPAN && low[axis] <= -CENTRE_EDGE && high[axis] >= CENTRE_EDGE)
        {
            return false;
        }
        for axis in axes() {
            self.low[axis] = self.low[axis].min(low[axis].max(-1.0));
            self.high[axis] = self.high[axis].max(high[axis].min(1.0));
        }
        self.quads += 1;
        true
    }
    pub fn covers_viewport(&self) -> bool {
        self.quads >= 2
            && self.low.iter().all(|&low| low <= -FULL_SCREEN_EDGE)
            && self.high.iter().all(|&high| high >= FULL_SCREEN_EDGE)
    }
}

/// Half the height of the viewport in host pixels, for [`widen`] to put flat vertices that are squeezed on the edges of host
/// pixels. 0 if they are not to be, or if the viewport does not lie on whole pixels.
///
/// The edge of a quad on a whole pixel of the console may be squeezed right onto the middle of a host pixel, which then takes
/// the texel behind the edge of the quad's part of an atlas: seams in the dialogue boxes of Fire Emblem Awakening.
pub fn flat_snap_half_height(scales: &WideScales, viewport_y: f32, viewport_height: f32) -> f32 {
    let half = viewport_height * 0.5;
    let is_whole = |value: f32| value.is_finite() && value == value.floor();
    let snaps =
        scales.snap_flat && scales.flat != 1.0 && viewport_height > 0.0 && is_whole(viewport_y) && is_whole(half);
    if snaps { half } else { 0.0 }
}
/// Scales a vertex that was shaded here, as the host's vertex shaders do it for those they shade.
pub fn widen(scales: &WideScales, vertex: &mut OutputVertex, flat_snap_half_height: f32) {
    if *scales == WideScales::default() {
        return;
    }
    let [x, y, _, w] = &mut vertex.position;
    if (w.get() - 1.0).abs() < FLAT_W_TOLERANCE {
        let mut flat = y.get() * scales.flat;
        if flat_snap_half_height > 0.0 {
            flat = (flat * flat_snap_half_height + 0.5).floor() / flat_snap_half_height;
        }
        *y = F24::new(flat);
    } else {
        *x = F24::new(x.get() * scales.x);
        *y = F24::new(y.get() * scales.y);
    }
}
