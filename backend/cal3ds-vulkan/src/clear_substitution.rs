// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: Clear substitution, depth-first draws, reused command list results.
//!
//! Draws that give one colour or one depth to a rectangle become clears.

#[cfg(test)]
pub(crate) mod tests;

use crate::Gfx;
use crate::texture_runtime::{Framebuffer, Surface, TextureRuntime};
use ash::vk;
use cal3ds_common::hitch_tracker;
use cal3ds_common::host::SlotVector;
use cal3ds_common::math::Rect;
use cal3ds_pica::frame_state;
use cal3ds_pica::rasterizer::DrawHints;
use cal3ds_pica::regs::{
    AlphaModifier, BlendEquation, BlendFactor, ColorModifier, CompareFunc, FogMode, FragmentOperationMode, LogicOp,
    RegsInternal, ScissorMode, TevOperation, TevSource, TevStageConfig,
};
use cal3ds_video::Runtime;
use cal3ds_video::surface::{ClearValue, TextureClear};

/// Colour of every pixel of the draw. `Err` is the reason for the statistics
/// ([`hitch_tracker::note_full_area_draw`]), the first that is found.
///
/// With `depth_stencil_cleared` the draw may write depth and a stencil that always passes: both are cleared with the colour.
pub fn constant_colour(regs: &RegsInternal, hints: &DrawHints, depth_stencil_cleared: bool) -> Result<[u8; 4], u32> {
    let merger = regs.framebuffer.output_merger();
    let (alpha, stencil, blend) = (merger.alpha_test(), merger.stencil_test(), merger.alpha_blending());
    let keeps_source = || {
        let equations = [blend.blend_equation_rgb(), blend.blend_equation_a()];
        equations == [BlendEquation::ADD; 2]
            && [blend.factor_source_rgb(), blend.factor_source_a()] == [BlendFactor::ONE; 2]
            && [blend.factor_dest_rgb(), blend.factor_dest_a()] == [BlendFactor::ZERO; 2]
    };
    let writes_all = merger.red_enable() && merger.green_enable() && merger.blue_enable() && merger.alpha_enable();
    let no = if merger.fragment_operation_mode() != FragmentOperationMode::DEFAULT
        || regs.texturing.fog_mode() != FogMode::NONE
    {
        1
    } else if alpha.enable() && alpha.func() != CompareFunc::ALWAYS {
        2
    } else if stencil.enable() && !(depth_stencil_cleared && stencil.func() == CompareFunc::ALWAYS) {
        3
    } else if merger.depth_test_enable() && merger.depth_test_func() != CompareFunc::ALWAYS {
        4
    } else if merger.depth_write_enable() && !depth_stencil_cleared {
        5
    } else if !writes_all || regs.framebuffer.framebuffer().allow_color_write() == 0 {
        6
    } else if regs.rasterizer.scissor_test().mode() == ScissorMode::EXCLUDE {
        7
    } else if merger.alphablend_enable() && !keeps_source() {
        8
    } else if !merger.alphablend_enable() && merger.logic_op() != LogicOp::COPY {
        9
    } else {
        0
    };
    if no != 0 {
        return Err(no);
    }

    // As the shader begins: the combiner buffer is empty and its next value the buffer colour, the output is zero.
    let mut output = [0u8; 4];
    let mut buffer = [0u8; 4];
    let mut next = regs.texturing.tev_combiner_buffer_color().raw().to_le_bytes();
    let updates = regs.texturing.tev_combiner_buffer_input();
    for (index, stage) in regs.texturing.tev_stages().into_iter().enumerate() {
        if !passes_through(stage) {
            let known = Known { is_first: index == 0, primary: hints.vertex_colour, output, buffer };
            output = known.after(stage)?;
        }
        buffer = next;
        if updates.stage_updates_color(index) {
            next[..3].copy_from_slice(&output[..3]);
        }
        if updates.stage_updates_alpha(index) {
            next[3] = output[3];
        }
    }
    Ok(output)
}

fn passes_through(stage: &TevStageConfig) -> bool {
    (stage.color_op(), stage.alpha_op()) == (TevOperation::REPLACE, TevOperation::REPLACE)
        && (stage.color_source1(), stage.alpha_source1()) == (TevSource::PREVIOUS, TevSource::PREVIOUS)
        && stage.color_modifier1() == ColorModifier::SOURCE_COLOR
        && stage.alpha_modifier1() == AlphaModifier::SOURCE_ALPHA
        && (stage.color_multiplier(), stage.alpha_multiplier()) == (1, 1)
}

/// What is known of a stage's sources.
struct Known {
    is_first: bool,
    /// The colour of all vertices.
    primary: Option<[u8; 4]>,
    output: [u8; 4],
    buffer: [u8; 4],
}
const VERTEX_COLOUR: u32 = 11;
const TEXTURE: u32 = 12;
const OTHER_SOURCE: u32 = 13;
impl Known {
    /// The first stage's "previous" is its third source, as in the shader.
    fn source(&self, stage: &TevStageConfig, from: TevSource, third: TevSource) -> Result<[u8; 4], u32> {
        match if self.is_first && from == TevSource::PREVIOUS { third } else { from } {
            TevSource::CONSTANT => Ok(stage.const_color().to_le_bytes()),
            TevSource::PREVIOUS => Ok(self.output),
            TevSource::PREVIOUS_BUFFER => Ok(self.buffer),
            TevSource::PRIMARY_COLOR => self.primary.ok_or(VERTEX_COLOUR),
            TevSource::TEXTURE0 | TevSource::TEXTURE1 | TevSource::TEXTURE2 | TevSource::TEXTURE3 => Err(TEXTURE),
            _ => Err(OTHER_SOURCE),
        }
    }
    fn colour(&self, stage: &TevStageConfig, from: TevSource, modifier: ColorModifier) -> Result<[u8; 3], u32> {
        let [r, g, b, a] = self.source(stage, from, stage.color_source3())?;
        let picked = match ColorModifier(modifier.0 & !1) {
            ColorModifier::SOURCE_COLOR => [r, g, b],
            ColorModifier::SOURCE_ALPHA => [a; 3],
            ColorModifier::SOURCE_RED => [r; 3],
            ColorModifier::SOURCE_GREEN => [g; 3],
            ColorModifier::SOURCE_BLUE => [b; 3],
            // Counted with the vertex colour, whose number is 0.
            _ => return Err(VERTEX_COLOUR),
        };
        // The odd ones are one minus the one before.
        Ok(if modifier.0 & 1 != 0 { picked.map(|value| !value) } else { picked })
    }
    fn alpha(&self, stage: &TevStageConfig, from: TevSource, modifier: AlphaModifier) -> Result<u8, u32> {
        let [r, g, b, a] = self.source(stage, from, stage.alpha_source3())?;
        let picked = [a, r, g, b][(modifier.0 >> 1 & 3) as usize];
        Ok(if modifier.0 & 1 != 0 { !picked } else { picked })
    }
    /// The output of the stage.
    fn after(&self, stage: &TevStageConfig) -> Result<[u8; 4], u32> {
        let (colour_op, alpha_op) = (stage.color_op(), stage.alpha_op());
        // Those that give whole numbers. The GPU rounds what the others give in its own way.
        let is_exact = |op| matches!(op, TevOperation::REPLACE | TevOperation::ADD | TevOperation::SUBTRACT);
        if !is_exact(colour_op) || !is_exact(alpha_op) {
            return Err(10);
        }
        let first = self.colour(stage, stage.color_source1(), stage.color_modifier1());
        let second = match colour_op {
            TevOperation::REPLACE => Ok([0; 3]),
            _ => self.colour(stage, stage.color_source2(), stage.color_modifier2()),
        };
        let colour = both(first, second)?;
        let first = self.alpha(stage, stage.alpha_source1(), stage.alpha_modifier1());
        let second = match alpha_op {
            TevOperation::REPLACE => Ok(0),
            _ => self.alpha(stage, stage.alpha_source2(), stage.alpha_modifier2()),
        };
        let alpha = both(first, second)?;

        let value = |op, first: u8, second: u8, multiplier: u32| {
            let combined = match op {
                TevOperation::ADD => first.saturating_add(second),
                TevOperation::SUBTRACT => first.saturating_sub(second),
                _ => first,
            };
            (u32::from(combined) * multiplier).min(255) as u8
        };
        let [r, g, b] = std::array::from_fn(|n| value(colour_op, colour.0[n], colour.1[n], stage.color_multiplier()));
        Ok([r, g, b, value(alpha_op, alpha.0, alpha.1, stage.alpha_multiplier())])
    }
}
/// The reason of the second operand goes before that of the first.
fn both<T>(first: Result<T, u32>, second: Result<T, u32>) -> Result<(T, T), u32> {
    match (first, second) {
        (Ok(first), Ok(second)) => Ok((first, second)),
        (_, Err(why)) | (Err(why), _) => Err(why),
    }
}

fn as_floats(colour: [u8; 4]) -> [f32; 4] {
    colour.map(|value| f32::from(value) / 255.0)
}

/// `draw` is what the draw is confined to, for the pass that begins with it, and `area` what is cleared.
pub fn draw_as_clear(gfx: &mut Gfx, target: &Framebuffer, draw: Rect<u32>, area: Rect<u32>, colour: [u8; 4]) {
    // Draws of the pass that are held back come before it.
    gfx.record_held();
    // As for a draw: a pass that begins here does not load the colour it overwrites. It samples nothing.
    gfx.passes.note_draw_reads(&[]);
    gfx.begin_pass(target, draw, true, false);
    let (width, height) = (area.width(), area.height());
    let attachment = vk::ClearAttachment {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        color_attachment: 0,
        clear_value: vk::ClearValue { color: vk::ClearColorValue { float32: as_floats(colour) } },
    };
    let rect = vk::ClearRect {
        rect: vk::Rect2D {
            offset: vk::Offset2D { x: area.left as i32, y: area.bottom as i32 },
            extent: vk::Extent2D { width, height },
        },
        base_array_layer: 0,
        layer_count: 1,
    };
    gfx.scheduler.record(move |device, commands| {
        // SAFETY: a pass with a colour attachment is open, and the rectangle lies in its area.
        unsafe { device.cmd_clear_attachments(commands, &[attachment], &[rect]) };
    });
    frame_state::line(|| {
        format!("  vk draw done as a clear of {width}x{height} to {:08X}", u32::from_be_bytes(colour))
    });
    hitch_tracker::note_draw_as_clear(u64::from(width) * u64::from(height));
}

/// What a draw leaves in all of `area`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthClear {
    pub area: Rect<u32>,
    pub depth: f32,
    /// 0 if the target has none.
    pub stencil: u8,
    /// `None` if the draw writes none. The target has a colour surface otherwise.
    pub colour: Option<[u8; 4]>,
}

/// The part of `area` in whole granules, where a tiled GPU stores what it rendered the fast way, and what is left of
/// `area` around it. All of it if there is none. An edge on the framebuffer's needs no granule: what is past it is padding.
fn split(area: Rect<u32>, (unit_x, unit_y): (u32, u32), (width, height): (u32, u32)) -> (Rect<u32>, Vec<Rect<u32>>) {
    let down = |edge: u32, unit: u32, end: u32| if edge == end { edge } else { edge / unit * unit };
    let mut core = Rect {
        left: area.left.next_multiple_of(unit_x),
        top: down(area.top, unit_y, height),
        right: down(area.right, unit_x, width),
        bottom: area.bottom.next_multiple_of(unit_y),
    };
    if core.right <= core.left || core.top <= core.bottom {
        core = area;
    }
    let strips = [
        Rect { right: core.left, ..area },
        Rect { left: core.right, ..area },
        Rect { top: core.bottom, bottom: area.bottom, ..core },
        Rect { top: area.top, bottom: core.top, ..core },
    ];
    (core, strips.into_iter().filter(|strip| strip.left < strip.right && strip.bottom < strip.top).collect())
}

/// As the clears that a pass begins with. The rasterizer has seen to it that the draw does no more than this, that the
/// target has a depth surface, one sample and no levels in use but the first, and that its pass is not open.
pub fn draw_as_depth_clear(
    runtime: &mut TextureRuntime,
    surfaces: &mut SlotVector<Surface>,
    target: &Framebuffer,
    clear: &DepthClear,
) {
    let pass = runtime.gfx.passes.get(&target.pass);
    // SAFETY: the render pass is one of this device's.
    let granule = unsafe { runtime.gfx.device.raw.get_render_area_granularity(pass) };
    clear_in_granules(runtime, surfaces, target, clear, (granule.width.max(1), granule.height.max(1)));
}
fn clear_in_granules(
    runtime: &mut TextureRuntime,
    surfaces: &mut SlotVector<Surface>,
    target: &Framebuffer,
    clear: &DepthClear,
    granule: (u32, u32),
) {
    let &DepthClear { area, depth, stencil, colour } = clear;
    // Draws of the pass that are held back come before it.
    runtime.gfx.record_held();
    let (core, strips) = split(area, granule, (target.width, target.height));

    // All of `area` is cleared below, in pieces: a copy that waits to be put within it (a list's depth put back,
    // `copy_when_used`) is given up before the first piece would carry it out.
    runtime.note_overwritten(&mut surfaces[target.params.depth], &area);
    let mut clear = |runtime: &mut TextureRuntime, rect: Rect<u32>| {
        let clear = |value| TextureClear { level: 0, layer: 0, rect, value };
        runtime.clear(&mut surfaces[target.params.depth], &clear(ClearValue::Depth(depth, stencil)));
        if let Some(colour) = colour {
            runtime.clear(&mut surfaces[target.params.colour], &clear(ClearValue::Colour(as_floats(colour))));
        }
    };
    // The strips at once, on their own; then the pass's area, held back for the pass to begin with. Where it cannot, the
    // clears are carried out before it and it loads what they left: the draws after see the same either way.
    if !strips.is_empty() {
        runtime.gfx.set_clear_deferral(false);
        for strip in &strips {
            clear(runtime, *strip);
        }
        runtime.gfx.set_clear_deferral(true);
    }
    clear(runtime, core);
    runtime.gfx.passes.note_draw_reads(&[]);
    runtime.gfx.begin_pass(target, core, false, false);
    frame_state::line(|| {
        let colour = colour.map_or("kept".into(), |colour| format!("{:08X}", u32::from_be_bytes(colour)));
        format!(
            "  vk draw done as the clears its pass begins with: depth {depth} stencil {stencil:02X} colour {colour} over \
             {}x{} at {},{}, {} strips beyond it cleared first",
            core.width(),
            core.height(),
            core.left,
            core.bottom,
            strips.len()
        )
    });
    hitch_tracker::note_draw_as_clear(u64::from(area.width()) * u64::from(area.height()));
}
