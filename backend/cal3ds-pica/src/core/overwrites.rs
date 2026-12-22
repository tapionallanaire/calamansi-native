// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: what of a draw can be told from its registers alone. `draw_facts` builds on it.

use crate::regs::{
    BlendEquation, BlendFactor, CompareFunc, FogMode, FragmentOperationMode, LogicOp, RegsInternal, ScissorMode,
    StencilAction, UseGs, id,
};

/// The most vertices of a draw that is looked at for whether it covers its viewport.
pub const MAX_COVER_VERTICES: u32 = 36;
/// The same for a mesh that would reset the depth buffer, which is looked at pixel by pixel.
pub const MAX_COVER_VERTICES_LARGE: u32 = 1024;

/// What a draw overwrites if its triangles cover the viewport: every pixel of the colour buffer in the area it is
/// confined to, every pixel of depth and stencil there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Overwrites {
    pub colour: bool,
    pub depth: bool,
    /// Every pixel's depth there, whatever becomes of its stencil.
    pub depth_values: bool,
}

/// `MayOverwriteArea`: whether the triangles cover the viewport and face the way that is drawn is for others to find
/// out.
pub fn may_overwrite(regs: &RegsInternal) -> Overwrites {
    let (target, merger) = (regs.framebuffer.framebuffer(), regs.framebuffer.output_merger());
    // Few triangles, and no fragment of them is dropped.
    if regs.pipeline.num_vertices() > MAX_COVER_VERTICES_LARGE
        || merger.alpha_test().enable()
        || regs.rasterizer.clip_enable()
        || merger.fragment_operation_mode() != FragmentOperationMode::DEFAULT
        || merger.depth_test_enable() && merger.depth_test_func() != CompareFunc::ALWAYS
    {
        return Overwrites::default();
    }
    let has_stencil = regs.framebuffer.has_stencil();
    let stencil = merger.stencil_test();
    let tests_stencil = has_stencil && stencil.enable();
    if tests_stencil && stencil.func() != CompareFunc::ALWAYS {
        return Overwrites::default();
    }
    // The scissor leaves all of the viewport.
    let scissor = regs.rasterizer.scissor_test();
    match scissor.mode() {
        ScissorMode::EXCLUDE => return Overwrites::default(),
        ScissorMode::INCLUDE => {
            let viewport = regs.rasterizer.viewport_rect();
            if scissor.x1() as i32 > viewport.left
                || scissor.y1() as i32 > viewport.bottom
                || (scissor.x2() as i32) + 1 < viewport.right
                || (scissor.y2() as i32) + 1 < viewport.top
            {
                return Overwrites::default();
            }
        }
        _ => {}
    }

    // All of each pixel is written, and nothing of what it held goes into the result.
    let writes_colour = target.allow_color_write() != 0
        && merger.red_enable()
        && merger.green_enable()
        && merger.blue_enable()
        && merger.alpha_enable();
    let replaces = if merger.alphablend_enable() {
        let blending = merger.alpha_blending();
        [blending.factor_source_rgb(), blending.factor_source_a()] == [BlendFactor::ONE; 2]
            && [blending.factor_dest_rgb(), blending.factor_dest_a()] == [BlendFactor::ZERO; 2]
            && [blending.blend_equation_rgb(), blending.blend_equation_a()] == [BlendEquation::ADD; 2]
    } else {
        merger.logic_op() == LogicOp::COPY
    };
    // Depth and stencil are one buffer, so both have to be all new.
    let writes_depth = target.allow_depth_stencil_write() != 0 && merger.depth_write_enable();
    let new_stencil = !has_stencil
        || tests_stencil
            && stencil.write_mask() == 0xFF
            && matches!(stencil.action_depth_pass(), StencilAction::REPLACE | StencilAction::ZERO);
    Overwrites { colour: writes_colour && replaces, depth: writes_depth && new_stencil, depth_values: writes_depth }
}

/// Which parts of a light a draw goes by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UsedOfLight {
    /// Where it is or comes from, and its configuration.
    pub vector: bool,
    pub spot: bool,
    pub distance: bool,
}

/// `ForTwinRegisters`: calls `range` with the first register and the one behind the last of each stretch that two draws
/// with the same result must have in common. With `clears` only those that a clear done with a quad goes by.
///
/// `ints_read` has a bit per int uniform that the vertex shader counts a loop by, and `used_of_light` says it for the
/// light in a slot.
pub fn for_state_registers(
    regs: &RegsInternal,
    clears: bool,
    light_vectors: bool,
    ints_read: u32,
    used_of_light: impl Fn(u32) -> UsedOfLight,
    mut range: impl FnMut(u32, u32),
) {
    let units = regs.texturing.main_config();
    // Culling, viewport, depth range and scissor, and the output map as far as it is used.
    range(0x040, 0x050);
    range(0x050, 0x050 + regs.rasterizer.vs_output_total().min(7));
    range(0x057, 0x070);
    // The texture units that are on, and the combiner. What an idle one holds was left there by earlier draws and
    // differs between the two passes.
    range(0x080, 0x081);
    if units.texture0_enable() {
        range(0x081, 0x08F);
    }
    if units.texture1_enable() {
        range(0x091, 0x097);
    }
    if units.texture2_enable() {
        range(0x099, 0x09F);
    }
    if units.texture3_enable() {
        range(0x0A8, 0x0AE);
    }
    // The fog's colour and the gas only where the draw has fog. Not the fog table's port, which holds what was last put
    // through it: that was before the draw or after the one before it, as it comes. A draw goes by the table.
    range(0x0C0, id::FOG_COLOR);
    if regs.texturing.fog_mode() != FogMode::NONE {
        range(id::FOG_COLOR, id::FOG_LUT_OFFSET);
    }
    range(id::FOG_LUT_DATA + 8, 0x100);
    // Blending, the tests and the masks; the target.
    range(0x100, 0x108);
    range(0x116, 0x11F);
    // Whether the fragments are lit at all.
    range(id::LIGHTING_DISABLE, id::LIGHTING_DISABLE + 1);
    if clears {
        // Which program of the vertex shader's memory a clear runs does not matter, and what else that memory holds
        // changes between the two.
        return;
    }
    if !regs.lighting.disable() {
        // The lights that are on, as with the texture units (Metal Gear Solid: Snake Eater 3D draws most of a scene
        // with the first of two, and the second holds what the frame before or this frame last set).
        for slot in 0..=regs.lighting.max_light_index() {
            // Its colours say whether the rest of it is used.
            let light = 0x140 + regs.lighting.light_enable().num(slot) * 0x10;
            let used = used_of_light(slot);
            range(light, light + 0x04);
            if used.vector {
                if light_vectors {
                    range(light + 0x04, light + 0x06);
                }
                range(light + 0x09, light + 0x0A);
            }
            if used.spot && light_vectors {
                range(light + 0x06, light + 0x08);
            }
            if used.distance {
                range(light + 0x0A, light + 0x0C);
            }
        }
        range(0x1C0, 0x1C5);
        range(0x1D0, 0x1D3);
        range(0x1D9, 0x1DA);
    }
    // Where the vertices and indices are and how many; the stages after the vertex shader.
    range(0x200, 0x22B);
    range(0x242, 0x243);
    range(0x244, 0x245);
    range(0x24A, 0x24B);
    range(0x251, 0x254);
    range(0x25E, 0x25F);
    // The vertex shader's bool uniforms; its int uniforms as far as its program counts a loop by them; the rest of its
    // configuration.
    range(0x2B0, 0x2B1);
    for index in (0..4).filter(|index| ints_read >> index & 1 != 0) {
        range(0x2B1 + index, 0x2B2 + index);
    }
    range(0x2B5, 0x2BE);
    if regs.pipeline.use_gs() != UseGs::NO {
        range(0x280, 0x28E);
    }
}
