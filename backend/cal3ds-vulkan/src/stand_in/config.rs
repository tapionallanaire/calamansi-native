// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-stand-in`: what a generated shader has built in, as the numbers that the stand-in reads.

use super::{StandInConfig, variant};
use crate::disk_cache::FragmentOptions;
use cal3ds_pica::fs_config::{Flat, FramebufferFsConfig, FsConfig, Light, LightingFsConfig, Lut, ProcTexFsConfig};
use cal3ds_pica::regs::{
    AlphaModifier, BlendEquation, ColorModifier, CompareFunc, DepthBuffering, FogMode, LightingBumpMode,
    LightingConfig, LightingLutInput, LogicOp, ScissorMode, TevOperation, TevSource, TextureType,
};

/// Where each value a combiner stage can take is among the shader's `values`, four floats each.
mod value {
    pub const PRIMARY_COLOR: i32 = 0;
    pub const PRIMARY_FRAGMENT_COLOR: i32 = 4;
    pub const SECONDARY_FRAGMENT_COLOR: i32 = 8;
    pub const TEXTURE_0: i32 = 12;
    pub const BUFFER: i32 = 28;
    pub const CONSTANT: i32 = 32;
    pub const PREVIOUS: i32 = 36;
    /// For a source there is none of. That is where the procedural texture goes, which is zero where it is off.
    pub const ZERO: i32 = TEXTURE_0 + 3 * 4;
}
/// The bits of `lighting[3]`.
mod lighting {
    pub const RENORM: i32 = 1;
    pub const CLAMP_HIGHLIGHTS: i32 = 2;
    pub const SHADOW: i32 = 4;
    pub const SHADOW_INVERT: i32 = 8;
    pub const SHADOW_ALPHA: i32 = 16;
    pub const PRIMARY_ALPHA: i32 = 32;
    pub const SECONDARY_ALPHA: i32 = 64;
    pub const HALF_VECTOR: i32 = 128;
    pub const TANGENT: i32 = 256;
}
/// The bits of `lights[..][1]`.
mod light {
    pub const DIRECTIONAL: i32 = 1;
    pub const TWO_SIDED: i32 = 2;
    pub const DISTANCE: i32 = 4;
    pub const SPOT: i32 = 8;
    pub const SPOT_FLAT: i32 = 16;
    pub const FRESNEL: i32 = 32;
    pub const SKIPS: i32 = 64;
    pub const SKIPS_FACING_AWAY: i32 = 128;
    pub const GEOMETRIC: i32 = 256;
    pub const GEOMETRIC_0: i32 = 512;
    pub const GEOMETRIC_1: i32 = 1024;
    pub const SPECULAR_0: i32 = 2048;
    pub const SPECULAR_1: i32 = 4096;
    pub const SHADOW_PRIMARY: i32 = 8192;
    pub const SHADOW_SECONDARY: i32 = 16384;
}
/// How a table comes to its value (`luts[..][0]`).
mod lut {
    pub const CONSTANT: i32 = 0;
    pub const LOOKED_UP: i32 = 1;
    /// The value of the table for red.
    pub const AS_RED: i32 = 3;
}

fn place(source: TevSource) -> i32 {
    match source {
        TevSource::PRIMARY_COLOR => value::PRIMARY_COLOR,
        TevSource::PRIMARY_FRAGMENT_COLOR => value::PRIMARY_FRAGMENT_COLOR,
        TevSource::SECONDARY_FRAGMENT_COLOR => value::SECONDARY_FRAGMENT_COLOR,
        TevSource::PREVIOUS_BUFFER => value::BUFFER,
        TevSource::CONSTANT => value::CONSTANT,
        TevSource::PREVIOUS => value::PREVIOUS,
        _ => texture_unit(source).map_or(value::ZERO, |unit| value::TEXTURE_0 + 4 * unit as i32),
    }
}
fn texture_unit(source: TevSource) -> Option<u32> {
    (TevSource::TEXTURE0.0..=TevSource::TEXTURE3.0).contains(&source.0).then(|| source.0 - TevSource::TEXTURE0.0)
}
/// How many of its three operands an operation takes.
fn operand_count(operation: TevOperation) -> usize {
    match operation {
        TevOperation::REPLACE => 1,
        TevOperation::MODULATE
        | TevOperation::ADD
        | TevOperation::ADD_SIGNED
        | TevOperation::SUBTRACT
        | TevOperation::DOT3_RGB
        | TevOperation::DOT3_RGBA => 2,
        TevOperation::LERP | TevOperation::MULTIPLY_THEN_ADD | TevOperation::ADD_THEN_MULTIPLY => 3,
        _ => 0,
    }
}

/// The value itself, or one minus it: what it is multiplied by, and what is added.
fn sign_and_addend(is_one_minus: bool) -> [f32; 2] {
    if is_one_minus { [-1.0, 1.0] } else { [1.0, 0.0] }
}
/// For a modifier there is none of, the generated shader has one.
const ONE: [f32; 2] = [1.0, 1.0];
/// Where red, green and blue of an operand are among the values, its sign and its addend.
fn color_operand(modifier: ColorModifier, source: TevSource) -> ([i32; 3], [f32; 2]) {
    let at = place(source);
    let component = match modifier {
        ColorModifier::SOURCE_COLOR | ColorModifier::ONE_MINUS_SOURCE_COLOR => None,
        ColorModifier::SOURCE_RED | ColorModifier::ONE_MINUS_SOURCE_RED => Some(0),
        ColorModifier::SOURCE_GREEN | ColorModifier::ONE_MINUS_SOURCE_GREEN => Some(1),
        ColorModifier::SOURCE_BLUE | ColorModifier::ONE_MINUS_SOURCE_BLUE => Some(2),
        ColorModifier::SOURCE_ALPHA | ColorModifier::ONE_MINUS_SOURCE_ALPHA => Some(3),
        _ => return ([value::ZERO; 3], ONE),
    };
    (component.map_or([at, at + 1, at + 2], |component| [at + component; 3]), sign_and_addend(modifier.0 & 1 != 0))
}
fn alpha_operand(modifier: AlphaModifier, source: TevSource) -> (i32, [f32; 2]) {
    let component = match modifier {
        AlphaModifier::SOURCE_ALPHA | AlphaModifier::ONE_MINUS_SOURCE_ALPHA => 3,
        AlphaModifier::SOURCE_RED | AlphaModifier::ONE_MINUS_SOURCE_RED => 0,
        AlphaModifier::SOURCE_GREEN | AlphaModifier::ONE_MINUS_SOURCE_GREEN => 1,
        AlphaModifier::SOURCE_BLUE | AlphaModifier::ONE_MINUS_SOURCE_BLUE => 2,
        _ => return (value::ZERO, ONE),
    };
    (place(source) + component, sign_and_addend(modifier.0 & 1 != 0))
}

/// The comparisons of the alpha with its reference that pass: 1 less, 2 equal, 4 greater.
fn alpha_test_mask(func: CompareFunc) -> i32 {
    match func {
        CompareFunc::NEVER => 0,
        CompareFunc::EQUAL => 2,
        CompareFunc::NOT_EQUAL => 5,
        CompareFunc::LESS_THAN => 1,
        CompareFunc::LESS_THAN_OR_EQUAL => 3,
        CompareFunc::GREATER_THAN => 4,
        CompareFunc::GREATER_THAN_OR_EQUAL => 6,
        _ => 7,
    }
}
/// `None` if the shader has nothing to do for this blend.
fn emulated_blend([equation, source, target]: [u32; 3]) -> Option<[i32; 2]> {
    let equation = match BlendEquation(equation) {
        BlendEquation::MIN => 1,
        BlendEquation::MAX => 2,
        _ => return None,
    };
    Some([equation, (source | target << 8) as i32])
}

/// What the stand-in does not know.
fn check(config: &FsConfig, custom_normal: bool, unit0_type: TextureType, blends: bool) -> Result<(), &'static str> {
    let FsConfig { framebuffer, texture, .. } = config;
    if unit0_type == TextureType::SHADOW_CUBE {
        return Err("a cube of shadow maps");
    }
    let logic_ops = [LogicOp::COPY, LogicOp::CLEAR, LogicOp::SET, LogicOp::COPY_INVERTED, LogicOp::NO_OP];
    if !logic_ops.contains(&framebuffer.logic_op()) {
        return Err("an unimplemented logic operation done in the shader");
    }
    let (own_pixel, shadow) = (texture.own_pixel(), framebuffer.shadow_rendering());
    let is_2d = !matches!(unit0_type, TextureType::SHADOW_2D | TextureType::TEXTURE_CUBE);
    if own_pixel != 0 && (shadow || blends || custom_normal || own_pixel & 1 == 0 && !is_2d) {
        return Err("own-pixel read combined with incompatible shader mode");
    }
    if custom_normal && (shadow || blends || !is_2d) {
        return Err("custom normal map combined with incompatible shader mode");
    }
    if blends && shadow {
        return Err("min/max blend emulation during shadow rendering");
    }
    Ok(())
}

/// Uniforms and shader variant for the configuration that a draw's own shader is made from (with everything the renderer
/// adds to it, and the profile applied). `Err` says what the stand-in does not know.
///
/// `unit0_type` is the kind of texture the draw has in unit 0, which the variant has to declare whether the configuration
/// still names it or not ([`FsConfig::keep_depth_only`]). `rate_log2`: how coarsely the draw is shaded if a variant draws
/// it that can.
pub fn configure(
    config: &FsConfig,
    options: &FragmentOptions,
    unit0_type: u32,
    rate_log2: u32,
) -> Result<(StandInConfig, u32), &'static str> {
    let FsConfig { framebuffer, texture, lighting, proctex } = config;
    let unit0_type = TextureType(unit0_type);
    let is_lit = lighting.enable();
    let custom_normal = options.custom_normal && is_lit && !framebuffer.color_unused();
    let (rgb_blend, alpha_blend) = (emulated_blend(framebuffer.rgb_blend), emulated_blend(framebuffer.alpha_blend));
    let blends = rgb_blend.is_some() || alpha_blend.is_some();
    check(config, custom_normal, unit0_type, blends)?;

    let mut out: StandInConfig = bytemuck::Zeroable::zeroed();
    let kind = match unit0_type {
        TextureType::SHADOW_2D => 1,
        TextureType::TEXTURE_CUBE => 2,
        _ => 0,
    };
    let plain = |is_lit: bool| {
        let writes_depth = u32::from(!framebuffer.depth_from_viewport());
        kind * 2 + writes_depth + if is_lit { 0 } else { variant::LIT }
    };
    out.frame[1] = match framebuffer.depthmap_enable() {
        _ if framebuffer.depth_from_viewport() => 0,
        DepthBuffering::W_BUFFERING => 1,
        _ => 2,
    };
    out.frame[2] = match framebuffer.scissor_test_mode() {
        ScissorMode::DISABLED => 0,
        ScissorMode::INCLUDE => 2,
        _ => 1,
    };
    if framebuffer.color_unused() {
        // Nobody reads the colour: the fragment is placed and given its depth, no more.
        out.stage_count[1] = rate_log2 as i32;
        out.frame[0] = alpha_test_mask(CompareFunc::ALWAYS);
        return Ok((out, plain(false)));
    }
    out.frame[0] = alpha_test_mask(framebuffer.alpha_test_func());
    out.frame[3] = match texture.fog_mode() {
        FogMode::FOG if texture.fog_flip() => 2,
        FogMode::FOG => 1,
        FogMode::GAS => 3,
        _ => 0,
    };
    out.stage_count[2] = logic_op(framebuffer);
    out.stage_count[3] = texture.own_pixel() as i32;

    // A bit for each unit something takes.
    let mut units_taken = 0;
    set_stages(config, &mut out, &mut units_taken);
    if is_lit {
        set_lighting(lighting, options.custom_normal, &mut out, &mut units_taken);
    }
    let uses_proctex = units_taken & 8 != 0 && proctex.enable();
    if uses_proctex {
        set_proctex(proctex, &mut out);
    }
    if let Some([equation, factors]) = rgb_blend {
        out.blend[..2].copy_from_slice(&[equation, factors]);
    }
    if let Some([equation, factors]) = alpha_blend {
        out.blend[2..].copy_from_slice(&[equation, factors]);
    }

    let variant = if framebuffer.shadow_rendering() {
        variant::SHADOW + kind
    } else if texture.own_pixel() != 0 {
        if is_lit || uses_proctex { variant::OWN_PIXEL_FULL } else { variant::OWN_PIXEL_FAST }
    } else if blends {
        if !is_lit && !uses_proctex && kind == 0 { variant::BLEND_FAST } else { variant::BLEND_FULL + kind }
    } else if custom_normal {
        variant::CUSTOM_NORMAL
    } else if uses_proctex {
        if !is_lit && kind == 0 { variant::PROCTEX_UNLIT } else { variant::PROCTEX_LIT + kind }
    } else {
        // The hot common path: nothing in the shader that takes registers and is not used.
        plain(is_lit)
    };
    out.stage_count[1] = if variant < variant::COARSE { rate_log2 as i32 } else { 0 };
    set_units(config, units_taken, &mut out);
    Ok((out, variant))
}

fn logic_op(framebuffer: &FramebufferFsConfig) -> i32 {
    match framebuffer.logic_op() {
        LogicOp::CLEAR => 1,
        LogicOp::SET => 2,
        LogicOp::COPY_INVERTED => 3,
        _ => 0,
    }
}

/// The combiner stages, up to the last that does anything.
fn set_stages(config: &FsConfig, out: &mut StandInConfig, units_taken: &mut u32) {
    let texture = &config.texture;
    for index in 0..out.stages.len() {
        let stage = texture.stage(index);
        let to = &mut out.stages[index];
        let [red, green, blue, alpha] = &mut to.inputs;
        blue[3] = index as i32;
        alpha[3] = i32::from(texture.stage_updates_color(index)) | i32::from(texture.stage_updates_alpha(index)) << 1;
        let (color_op, alpha_op) = (stage.color_op(), stage.alpha_op());
        let (color_scale, alpha_scale) = (stage.color_multiplier(), stage.alpha_multiplier());
        // Passed over where the generated shader passes over it.
        let passes_on = [color_op, alpha_op] == [TevOperation::REPLACE; 2]
            && [stage.color_source1(), stage.alpha_source1()] == [TevSource::PREVIOUS; 2]
            && stage.color_modifier1() == ColorModifier::SOURCE_COLOR
            && stage.alpha_modifier1() == AlphaModifier::SOURCE_ALPHA
            && [color_scale, alpha_scale] == [1; 2];
        if passes_on {
            alpha[3] |= 4;
            continue;
        }
        out.stage_count[0] = index as i32 + 1;

        // The first stage has nothing before it: "previous" is its third source there.
        let sources = |sources: [TevSource; 3]| {
            sources.map(|source| if index == 0 && source == TevSource::PREVIOUS { sources[2] } else { source })
        };
        let color_sources = sources([stage.color_source1(), stage.color_source2(), stage.color_source3()]);
        let alpha_sources = sources([stage.alpha_source1(), stage.alpha_source2(), stage.alpha_source3()]);
        let color_modifiers = [stage.color_modifier1(), stage.color_modifier2(), stage.color_modifier3()];
        let alpha_modifiers = [stage.alpha_modifier1(), stage.alpha_modifier2(), stage.alpha_modifier3()];
        for n in 0..3 {
            let places;
            (places, [to.color_sign[n], to.color_add[n]]) = color_operand(color_modifiers[n], color_sources[n]);
            [red[n], green[n], blue[n]] = places;
            (alpha[n], [to.alpha_sign[n], to.alpha_add[n]]) = alpha_operand(alpha_modifiers[n], alpha_sources[n]);
        }
        // The dot product over all four channels is the alpha as well.
        let alpha_count = if color_op == TevOperation::DOT3_RGBA { 0 } else { operand_count(alpha_op) };
        let taken = color_sources[..operand_count(color_op)].iter().chain(&alpha_sources[..alpha_count]);
        *units_taken |= taken.filter_map(|source| texture_unit(*source)).fold(0, |units, unit| units | 1 << unit);
        (red[3], green[3]) = (color_op.0 as i32, alpha_op.0 as i32);
        (to.color_sign[3], to.color_add[3]) = (color_scale as f32, alpha_scale as f32);
    }
}

fn set_lighting(from: &LightingFsConfig, custom_normal: bool, out: &mut StandInConfig, units_taken: &mut u32) {
    // Whether a table that is looked up is looked up by the half vector.
    let mut by_half_vector = false;
    let mut note_input = |input| {
        by_half_vector |= matches!(input, LightingLutInput::NH | LightingLutInput::VH | LightingLutInput::CP);
    };
    // A shared table: looked up, a constant (flat, or 1 where there is none), or for the green and blue reflection the red
    // one's value. The spot table is each light's own: only how it is looked up is shared.
    for which in [Lut::D0, Lut::D1, Lut::Sp, Lut::Fr, Lut::Rr, Lut::Rg, Lut::Rb] {
        let table = from.lut(which);
        let (how, values) = (&mut out.luts[which as usize], &mut out.lut_values[which as usize]);
        values[0] = table.scale();
        let is_looked_up = match (which, table.flat()) {
            (Lut::Sp, _) => true,
            _ if !from.uses(which) => {
                how[0] = if matches!(which, Lut::Rg | Lut::Rb) { lut::AS_RED } else { lut::CONSTANT };
                values[1] = 1.0;
                false
            }
            (_, Some(flat)) => {
                how[0] = lut::CONSTANT;
                values[1] = if flat == Flat::One { table.scale() } else { 0.0 };
                false
            }
            _ => {
                how[0] = lut::LOOKED_UP;
                note_input(table.input());
                true
            }
        };
        if is_looked_up {
            (how[1], how[2]) = (table.input().0 as i32, table.abs_input().into());
        }
    }
    let looked_up = |which: Lut| out.luts[which as usize][0] == lut::LOOKED_UP;
    let looks_up_0 = looked_up(Lut::D0);
    let looks_up_1 = [Lut::D1, Lut::Rr, Lut::Rg, Lut::Rb].into_iter().any(looked_up);
    let fresnel = from.uses(Lut::Fr);
    let has_spots = from.config().supports(Lut::Sp.sampler());

    let mut count = 0;
    for index in 0..from.src_num() as usize {
        let light = from.light(index);
        let gives_fresnel = fresnel && index + 1 == from.src_num() as usize;
        // A light without a colour adds nothing; only the last one is gone through all the same, for the Fresnel factor it
        // gives.
        let is_used =
            !(light.diffuse_zero() && light.ambient_zero() && light.specular_0_zero() && light.specular_1_zero());
        if !is_used && !gives_fresnel {
            continue;
        }
        let mut bits = set(&[
            (light.directional(), light::DIRECTIONAL),
            (light.two_sided_diffuse(), light::TWO_SIDED),
            (gives_fresnel, light::FRESNEL),
        ]);
        if is_used {
            let has_spot = light.spot_atten_enable() && has_spots;
            if has_spot && !light.spot_one() {
                note_input(from.lut(Lut::Sp).input());
            }
            bits |= light_bits(from, light, has_spot, [looks_up_0, looks_up_1]);
        }
        out.lights[count][..2].copy_from_slice(&[light.num() as i32, bits]);
        count += 1;
    }

    // With lighting on and no light left there is still the scene's ambient colour: the shader goes through no light then,
    // which it does for a count below zero as well.
    out.lighting[0] = if count != 0 { count as i32 } else { -1 };
    let has_shadow = from.enable_shadow();
    if has_shadow {
        out.shadow[0] = from.shadow_selector() as i32;
        *units_taken |= 1 << from.shadow_selector();
    }
    out.lighting[3] = set(&[
        (from.bump_renorm(), lighting::RENORM),
        (from.clamp_highlights(), lighting::CLAMP_HIGHLIGHTS),
        (from.enable_primary_alpha(), lighting::PRIMARY_ALPHA),
        (from.enable_secondary_alpha(), lighting::SECONDARY_ALPHA),
        (has_shadow, lighting::SHADOW),
        (has_shadow && from.shadow_invert(), lighting::SHADOW_INVERT),
        (has_shadow && from.shadow_alpha(), lighting::SHADOW_ALPHA),
        (by_half_vector, lighting::HALF_VECTOR),
        (from.config() == LightingConfig::CONFIG7, lighting::TANGENT),
    ]);
    out.lighting[1] = match from.bump_mode() {
        _ if custom_normal => 3,
        LightingBumpMode::NORMAL_MAP => 1,
        LightingBumpMode::TANGENT_MAP => 2,
        _ => 0,
    };
    if matches!(out.lighting[1], 1 | 2) {
        out.lighting[2] = from.bump_selector() as i32;
        *units_taken |= 1 << from.bump_selector();
    }
}
/// Of a light that has a colour. `looks_up`: whether its first and its second specular term look a table up.
fn light_bits(from: &LightingFsConfig, light: Light, has_spot: bool, looks_up: [bool; 2]) -> i32 {
    let specular = [!light.specular_0_zero(), !light.specular_1_zero()];
    let geometric = [light.geometric_factor_0(), light.geometric_factor_1()];
    // Where the generated shader passes over the rest of a light that adds nothing at a pixel, this one does.
    let facing_scales_all = light.ambient_zero() && (specular == [false; 2] || from.clamp_highlights());
    let is_attenuated = light.dist_atten_enable() || has_spot && !light.spot_one();
    let skips = (0..2).any(|n| specular[n] && looks_up[n]) && (facing_scales_all || is_attenuated);
    set(&[
        (light.dist_atten_enable(), light::DISTANCE),
        (has_spot && light.spot_one(), light::SPOT_FLAT),
        (has_spot && !light.spot_one(), light::SPOT),
        (specular[0], light::SPECULAR_0),
        (specular[1], light::SPECULAR_1),
        (geometric[0], light::GEOMETRIC_0),
        (geometric[1], light::GEOMETRIC_1),
        ((0..2).any(|n| geometric[n] && specular[n]), light::GEOMETRIC),
        (from.shadow_primary() && light.shadow_enable(), light::SHADOW_PRIMARY),
        (from.shadow_secondary() && light.shadow_enable(), light::SHADOW_SECONDARY),
        (skips, light::SKIPS),
        (skips && facing_scales_all, light::SKIPS_FACING_AWAY),
    ])
}
fn set(bits: &[(bool, i32)]) -> i32 {
    bits.iter().filter(|(is_set, _)| *is_set).fold(0, |all, (_, bit)| all | bit)
}

fn set_proctex(from: &ProcTexFsConfig, out: &mut StandInConfig) {
    let coord = if from.coord() < 3 { from.coord() } else { 0 };
    let flags = 1 | coord << 1 | u32::from(from.separate_alpha()) << 3 | u32::from(from.noise_enable()) << 4;
    let clamp = from.u_clamp().0 | from.v_clamp().0 << 4 | from.u_shift().0 << 8 | from.v_shift().0 << 10;
    let combine = from.color_combiner().0 | from.alpha_combiner().0 << 4 | from.lut_filter().0 << 8;
    out.proctex0 = [flags as i32, clamp as i32, combine as i32, from.lut_width];
    out.proctex1 = from.lut_offsets;
    out.proctex2 = [f32::from(from.lod_min), f32::from(from.lod_max).min(7.0), 0.0, 0.0];
}

/// The texture units that are taken: how each is sampled.
fn set_units(config: &FsConfig, units_taken: u32, out: &mut StandInConfig) {
    let texture = &config.texture;
    for (unit, to) in out.units.iter_mut().enumerate().filter(|(unit, _)| units_taken >> unit & 1 != 0) {
        to[0] = match texture.single_level() >> unit & 1 {
            1 => 1,
            _ if texture.hardware_lod() => 2,
            _ => 3,
        };
        let [s, t] = texture.border(unit);
        to[1] = i32::from(s) | i32::from(t) << 1;
        to[2] = (texture.rows_from_top() >> unit & 1) as i32;
    }
    if out.units[0][0] != 0 {
        match texture.texture0_type() {
            TextureType::DISABLED => out.units[0][0] = 0,
            TextureType::PROJECTION_2D => out.units[0][0] = 4,
            TextureType::TEXTURE_2D => {}
            _ => out.units[0][0] = 1,
        }
    }
    out.units[0][3] = texture.shadow_texture_orthographic().into();
    out.units[2][3] = texture.texture2_use_coord1().into();
}
