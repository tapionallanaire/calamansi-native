// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: Fragment config and SPIR-V fragment shader generator.
//!
//! What a fragment shader depends on. Same config, same shader.
//!
//! The structs are keys of the shader cache on disk and are stored as they are. Any change of their layout, or of what a
//! bit means, has to change [`FsConfig::VERSION`].

use crate::F24;
use crate::regs::{
    BlendEquation, BlendFactor, CompareFunc, DepthBuffering, FogMode, FramebufferRegs, LightColor, LightingBumpMode,
    LightingConfig, LightingLutInput, LightingRegs, LightingSampler, LogicOp, ProcTexClamp, ProcTexCombiner,
    ProcTexFilter, ProcTexShift, RasterizerRegs, RegsInternal, ScissorMode, TevOperation, TevStageConfig, TextureType,
    TexturingRegs, WrapMode,
};
use crate::shader_gen::Profile;
use bytemuck::{Pod, Zeroable};

#[cfg(test)]
mod tests;

/// Packed as in `pica_fs_config.h`; its bit fields become accessors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct FsConfig {
    pub framebuffer: FramebufferFsConfig,
    pub texture: TextureFsConfig,
    pub lighting: LightingFsConfig,
    pub proctex: ProcTexFsConfig,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct FramebufferFsConfig {
    pub raw: u32,
    /// Equation, source and destination factor for the shader to do.
    pub rgb_blend: [u32; 3],
    pub alpha_blend: [u32; 3],
    /// The one of the registers. The one that the shader does is [`Self::logic_op`].
    pub logic_op: u32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct TextureFsConfig {
    pub raw: u32,
    /// Of each unit whether the shader does the border: bit 0 for s, bit 1 for t. See [`Self::border`].
    pub borders: [u32; 3],
    /// Sources, modifiers, operations, scales of a TEV stage. [`Self::stage`] has them with names.
    pub stages: [[u32; 4]; 6],
    /// s and t: [`WrapMode`].
    pub wrap: [[u32; 2]; 3],
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct LightingFsConfig {
    pub raw: u32,
    /// Flags and scale of D0, D1, SP, FR, RR, RG, RB. [`Self::lut`] has them with names.
    pub luts: [[u32; 2]; 7],
    /// [`Light`].
    pub lights: [u16; 8],
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct ProcTexFsConfig {
    pub raw: u32,
    pub lut_width: i32,
    pub lut_offsets: [i32; 4],
    pub lod_min: u16,
    pub lod_max: u16,
}
/// What the shader has to know of one lighting table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct LutFsConfig {
    pub raw: u32,
    pub scale_bits: u32,
}
/// What the shader has to know of the light in one slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(transparent)]
pub struct Light {
    pub raw: u16,
}
/// The stored bytes have no holes, and these sizes.
const _: () = {
    assert!(size_of::<FramebufferFsConfig>() == 32);
    assert!(size_of::<TextureFsConfig>() == 136);
    assert!(size_of::<LightingFsConfig>() == 76);
    assert!(size_of::<ProcTexFsConfig>() == 28);
    assert!(size_of::<FsConfig>() == 272);
};

/// Place of a table in [`LightingFsConfig::luts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lut {
    D0,
    D1,
    Sp,
    Fr,
    Rr,
    Rg,
    Rb,
}
impl Lut {
    /// The table, or for `Sp` the one of light 0.
    pub fn sampler(self) -> LightingSampler {
        match self {
            Self::D0 => LightingSampler::DISTRIBUTION0,
            Self::D1 => LightingSampler::DISTRIBUTION1,
            Self::Sp => LightingSampler::SPOTLIGHT_ATTENUATION,
            Self::Fr => LightingSampler::FRESNEL,
            Self::Rr => LightingSampler::REFLECT_RED,
            Self::Rg => LightingSampler::REFLECT_GREEN,
            Self::Rb => LightingSampler::REFLECT_BLUE,
        }
    }
}
/// A table that holds the same value everywhere, with no slope, gives that value for any input. 0 and 1 are put into the
/// shader in place of the lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flat {
    Zero,
    One,
}

/// A type of a bit field.
trait Bits {
    fn unpack(bits: u32) -> Self;
    fn pack(self) -> u32;
}
impl Bits for bool {
    fn unpack(bits: u32) -> Self {
        bits != 0
    }
    fn pack(self) -> u32 {
        self.into()
    }
}
impl Bits for u32 {
    fn unpack(bits: u32) -> Self {
        bits
    }
    fn pack(self) -> u32 {
        self
    }
}
impl Bits for Option<Flat> {
    fn unpack(bits: u32) -> Self {
        match bits {
            1 => Some(Flat::Zero),
            2 => Some(Flat::One),
            _ => None,
        }
    }
    fn pack(self) -> u32 {
        match self {
            None => 0,
            Some(Flat::Zero) => 1,
            Some(Flat::One) => 2,
        }
    }
}
macro_rules! named_values {
    ($($name:ident)*) => {$(
        impl Bits for $name {
            fn unpack(bits: u32) -> Self {
                Self(bits)
            }
            fn pack(self) -> u32 {
                self.0
            }
        }
    )*};
}
named_values! {
    CompareFunc ScissorMode DepthBuffering LogicOp TextureType FogMode LightingBumpMode LightingConfig LightingLutInput
    ProcTexClamp ProcTexCombiner ProcTexFilter ProcTexShift
}
/// Accessors of the bits in `raw`: `get, set: type = first bit, bits;`.
macro_rules! bits {
    ($(impl $block:ident: $word:ty {
        $($(#[$doc:meta])* $get:ident, $set:ident: $ty:ty = $pos:literal, $len:literal;)*
    })*) => {$(
        impl $block {$(
            $(#[$doc])*
            pub fn $get(&self) -> $ty {
                Bits::unpack(u32::from(self.raw) >> $pos & ((1 << $len) - 1))
            }
            pub fn $set(&mut self, value: $ty) {
                const MASK: u32 = ((1 << $len) - 1) << $pos;
                self.raw = (u32::from(self.raw) & !MASK | value.pack() << $pos & MASK) as $word;
            }
        )*}
    )*};
}
bits! {
    impl FramebufferFsConfig: u32 {
        /// `ALWAYS` if the test is off.
        alpha_test_func, set_alpha_test_func: CompareFunc = 0, 3;
        scissor_test_mode, set_scissor_test_mode: ScissorMode = 3, 2;
        depthmap_enable, set_depthmap_enable: DepthBuffering = 5, 1;
        /// What the shader does itself, because the host cannot.
        logic_op, set_logic_op: LogicOp = 6, 4;
        shadow_rendering, set_shadow_rendering: bool = 10, 1;
        alphablend_enable, set_alphablend_enable: bool = 11, 1;
        /// The renderer maps depth through the viewport (see [`viewport_depth_range`]), so the shader must not write
        /// depth itself. Who draws sets it.
        depth_from_viewport, set_depth_from_viewport: bool = 12, 1;
        /// Nothing reads the colour that the shader would compute: no colour is written and the alpha test passes
        /// whatever it is. The shader then only places the fragment (scissor) and gives it its depth.
        /// See [`FsConfig::keep_depth_only`].
        color_unused, set_color_unused: bool = 13, 1;
    }
    impl TextureFsConfig: u32 {
        texture0_type, set_texture0_type: TextureType = 0, 3;
        texture2_use_coord1, set_texture2_use_coord1: bool = 3, 1;
        /// Which stages write to the combiner buffer: four bits for the colour, then four for alpha.
        combiner_buffer_input, set_combiner_buffer_input: u32 = 4, 8;
        fog_mode, set_fog_mode: FogMode = 12, 3;
        fog_flip, set_fog_flip: bool = 15, 1;
        shadow_texture_orthographic, set_shadow_texture_orthographic: bool = 16, 1;
        /// A bit for each texture unit whose texture has one level only. Such a texture is sampled at that level, with
        /// no level of detail to work out for every fragment.
        single_level, set_single_level: u32 = 17, 3;
        /// The GPU picks the level of detail of the other textures itself. Who draws sets it when it renders above the
        /// console's resolution (a `resolution_factor` other than 1, also the 0 that follows the window): derivatives
        /// are then taken per host pixel, which already puts the level log2(scale) below the console's. So reproducing
        /// the console's formula for it by hand buys nothing, and that takes a round of derivative operations on the
        /// GPU's texture unit for every sample.
        hardware_lod, set_hardware_lod: bool = 20, 1;
        /// A bit for each texture unit whose texture has its rows from the top: an ETC1 texture that the renderer keeps
        /// in its blocks. Set from the surface that is bound, not from the registers; the shader turns t over for those
        /// units only.
        rows_from_top, set_rows_from_top: u32 = 21, 3;
        /// A bit for each texture unit whose texture is the colour buffer the draw goes into, taken at the very pixel
        /// each fragment is written to (a filter over the picture done in place). Who draws sets it: the shader reads
        /// the pixel from the framebuffer for those units and samples no texture.
        own_pixel, set_own_pixel: u32 = 24, 3;
    }
    impl LutFsConfig: u32 {
        enable, set_enable: bool = 0, 1;
        abs_input, set_abs_input: bool = 1, 1;
        /// `type` in the C++.
        input, set_input: LightingLutInput = 2, 3;
        flat, set_flat: Option<Flat> = 5, 2;
    }
    impl Light: u16 {
        num, set_num: u32 = 0, 3;
        directional, set_directional: bool = 3, 1;
        two_sided_diffuse, set_two_sided_diffuse: bool = 4, 1;
        dist_atten_enable, set_dist_atten_enable: bool = 5, 1;
        spot_atten_enable, set_spot_atten_enable: bool = 6, 1;
        geometric_factor_0, set_geometric_factor_0: bool = 7, 1;
        geometric_factor_1, set_geometric_factor_1: bool = 8, 1;
        shadow_enable, set_shadow_enable: bool = 9, 1;
        // Which of the light's colours are zero. A term that is multiplied by such a colour is left out of the shader,
        // with the table lookups that only feed it: games give every material the lights of the scene and leave the
        // terms it does not have black (the registers hold material times light), and a lookup is the costly part of a
        // light.
        specular_0_zero, set_specular_0_zero: bool = 10, 1;
        specular_1_zero, set_specular_1_zero: bool = 11, 1;
        diffuse_zero, set_diffuse_zero: bool = 12, 1;
        ambient_zero, set_ambient_zero: bool = 13, 1;
        /// The light's spot table holds 1 in every entry with no slope: its attenuation is the table's scale, no
        /// lookup. See [`LightingFsConfig::fold_flat_tables`].
        spot_one, set_spot_one: bool = 14, 1;
    }
    impl LightingFsConfig: u32 {
        enable, set_enable: bool = 0, 1;
        src_num, set_src_num: u32 = 1, 4;
        bump_mode, set_bump_mode: LightingBumpMode = 5, 2;
        bump_selector, set_bump_selector: u32 = 7, 2;
        bump_renorm, set_bump_renorm: bool = 9, 1;
        clamp_highlights, set_clamp_highlights: bool = 10, 1;
        config, set_config: LightingConfig = 11, 4;
        enable_primary_alpha, set_enable_primary_alpha: bool = 15, 1;
        enable_secondary_alpha, set_enable_secondary_alpha: bool = 16, 1;
        enable_shadow, set_enable_shadow: bool = 17, 1;
        shadow_primary, set_shadow_primary: bool = 18, 1;
        shadow_secondary, set_shadow_secondary: bool = 19, 1;
        shadow_invert, set_shadow_invert: bool = 20, 1;
        shadow_alpha, set_shadow_alpha: bool = 21, 1;
        shadow_selector, set_shadow_selector: u32 = 22, 2;
    }
    impl ProcTexFsConfig: u32 {
        enable, set_enable: bool = 0, 1;
        coord, set_coord: u32 = 1, 2;
        u_clamp, set_u_clamp: ProcTexClamp = 3, 3;
        v_clamp, set_v_clamp: ProcTexClamp = 6, 3;
        color_combiner, set_color_combiner: ProcTexCombiner = 9, 4;
        alpha_combiner, set_alpha_combiner: ProcTexCombiner = 13, 4;
        lut_filter, set_lut_filter: ProcTexFilter = 17, 3;
        separate_alpha, set_separate_alpha: bool = 20, 1;
        noise_enable, set_noise_enable: bool = 21, 1;
        u_shift, set_u_shift: ProcTexShift = 22, 2;
        v_shift, set_v_shift: ProcTexShift = 24, 2;
    }
}

impl FsConfig {
    /// Goes into the key of stored shaders.
    pub const VERSION: u32 = 1;

    /// What only the renderer knows is not set: [`FramebufferFsConfig::depth_from_viewport`] and in the
    /// [`TextureFsConfig`] `hardware_lod`, `rows_from_top` and `own_pixel`.
    pub fn new(regs: &RegsInternal) -> Self {
        Self {
            framebuffer: FramebufferFsConfig::new(&regs.framebuffer, &regs.rasterizer),
            texture: TextureFsConfig::new(&regs.texturing),
            lighting: LightingFsConfig::new(&regs.lighting),
            proctex: ProcTexFsConfig::new(&regs.texturing),
        }
    }
    /// Drops what the host does itself.
    pub fn apply_profile(&mut self, profile: &Profile) {
        self.framebuffer.apply_profile(profile);
        self.texture.apply_profile(profile);
    }
    /// For a draw whose colour nobody reads ([`FramebufferFsConfig::color_unused`]): drops everything that only shapes
    /// the colour, so that all such draws share one small shader for each way of doing scissor and depth. Games draw
    /// stencil masks and depth-only geometry with the lighting and combiner state of the scene still set, and a GPU that
    /// cannot tell the result is unused runs that whole program for every pixel of the mask.
    pub fn keep_depth_only(&mut self) {
        let old = self.framebuffer;
        *self = Self::default();
        let new = &mut self.framebuffer;
        new.set_scissor_test_mode(old.scissor_test_mode());
        new.set_depthmap_enable(old.depthmap_enable());
        new.set_depth_from_viewport(old.depth_from_viewport());
        new.set_alpha_test_func(CompareFunc::ALWAYS);
        new.set_logic_op(LogicOp::COPY);
        new.logic_op = LogicOp::COPY.0;
        new.set_color_unused(true);
    }
    /// Shadow rendering, shadow cubes and emulated min/max blending exist only in GLSL.
    pub fn needs_glsl(&self) -> bool {
        let has_min_max =
            |[equation, ..]: [u32; 3]| matches!(BlendEquation(equation), BlendEquation::MIN | BlendEquation::MAX);
        self.texture.texture0_type() == TextureType::SHADOW_CUBE
            || self.framebuffer.shadow_rendering()
            || has_min_max(self.framebuffer.rgb_blend)
            || has_min_max(self.framebuffer.alpha_blend)
    }
    pub fn hash64(&self) -> u64 {
        cal3ds_common::math::hash64(bytemuck::bytes_of(self))
    }
}

/// Minimum and maximum depth if the viewport can do the depth map.
///
/// The PICA maps depth as z/w * scale + offset. With Z-buffering that is linear in the rasterized depth, so the viewport
/// transform can do it whenever both ends are in 0 to 1. Fragment shaders then leave depth alone, which keeps early depth
/// testing. W-buffering and other ranges give `None` and keep the depth write of each fragment.
pub fn viewport_depth_range(regs: &RegsInternal) -> Option<(f32, f32)> {
    let regs = &regs.rasterizer;
    if regs.depthmap_enable() != DepthBuffering::Z_BUFFERING {
        return None;
    }
    let scale = F24::from_raw(regs.viewport_depth_range()).get();
    let offset = F24::from_raw(regs.viewport_depth_near_plane()).get();
    // The rasterized depth is -z/w in 0 to 1, so depth = offset - scale * rasterized depth.
    let (min, max) = (offset, offset - scale);
    ((0.0..=1.0).contains(&min) && (0.0..=1.0).contains(&max)).then_some((min, max))
}

impl FramebufferFsConfig {
    /// Equation of a blend that the shader has nothing to do for: `BlendConfig::SetMinMaxEmulationDisabled`.
    pub const NO_BLEND_EMULATION: u32 = u32::MAX;

    fn new(regs: &FramebufferRegs, rasterizer: &RasterizerRegs) -> Self {
        let merger = regs.output_merger();
        let alpha_test = merger.alpha_test();
        let mut new = Self { logic_op: merger.logic_op().0, ..Self::default() };
        new.set_scissor_test_mode(rasterizer.scissor_test().mode());
        new.set_depthmap_enable(rasterizer.depthmap_enable());
        new.set_shadow_rendering(regs.is_shadow_rendering());
        new.set_alpha_test_func(if alpha_test.enable() { alpha_test.func() } else { CompareFunc::ALWAYS });
        new.set_alphablend_enable(merger.alphablend_enable());
        new.set_logic_op(LogicOp::COPY);
        if merger.alphablend_enable() {
            let blend = merger.alpha_blending();
            new.rgb_blend = [blend.blend_equation_rgb().0, blend.factor_source_rgb().0, blend.factor_dest_rgb().0];
            new.alpha_blend = [blend.blend_equation_a().0, blend.factor_source_a().0, blend.factor_dest_a().0];
        }
        new
    }
    fn apply_profile(&mut self, profile: &Profile) {
        if !self.alphablend_enable() {
            // Emulate the logic operation in the shader if needed and not supported.
            if !profile.logic_op {
                self.set_logic_op(LogicOp(self.logic_op));
            }
            return;
        }
        for blend in [&mut self.rgb_blend, &mut self.alpha_blend] {
            // Minimum and maximum of Vulkan ignore the factors, unlike those of the PICA. With factors of one that is
            // the same.
            if profile.blend_minmax_factor || blend[1..] == [BlendFactor::ONE.0; 2] {
                blend[0] = Self::NO_BLEND_EMULATION;
            }
        }
    }
}

impl TextureFsConfig {
    fn new(regs: &TexturingRegs) -> Self {
        let update = regs.tev_combiner_buffer_input();
        let mut new = Self::default();
        new.set_texture0_type(regs.texture0().texture_type());
        new.set_texture2_use_coord1(regs.main_config().texture2_use_coord1());
        new.set_combiner_buffer_input(update.update_mask_rgb() | update.update_mask_a() << 4);
        new.set_fog_mode(regs.fog_mode());
        new.set_fog_flip(regs.fog_flip());
        new.set_shadow_texture_orthographic(regs.shadow().orthographic());

        let mut single_level = 0;
        for (unit, texture) in regs.textures().iter().enumerate() {
            let config = texture.config;
            new.wrap[unit] = [config.wrap_s().0, config.wrap_t().0];
            // A texture without smaller levels is sampled at its only one whatever the level of detail comes to, so that
            // need not be worked out: most of what games sample is like that, everything they render into first of all.
            // A unit that is off gets a texture of one level, and only plain 2D textures are sampled with a level of
            // detail.
            let is_plain = unit != 0 || config.texture_type() == TextureType::TEXTURE_2D;
            single_level |= u32::from(!texture.enabled || !is_plain || config.lod().max_level() == 0) << unit;
        }
        new.set_single_level(single_level);

        for (to, stage) in new.stages.iter_mut().zip(regs.tev_stages()) {
            *to = [stage.sources_raw(), stage.modifiers_raw(), stage.ops_raw(), stage.scales_raw()];
            if stage.color_op() == TevOperation::DOT3_RGBA {
                // Alpha has the result of the colour, and its own part does not count.
                to[0] &= 0xFFF;
                to[1] &= 0xFFF;
                to[2] &= 0xF;
            }
        }
        new
    }
    /// Emulates the border colour if the host has none of a game's own.
    fn apply_profile(&mut self, profile: &Profile) {
        if profile.custom_border_color {
            return;
        }
        for (border, wrap) in self.borders.iter_mut().zip(&self.wrap) {
            let [s, t] = wrap.map(|mode| u32::from(WrapMode(mode) == WrapMode::CLAMP_TO_BORDER));
            *border = s | t << 1;
        }
    }
    /// Whether the shader does the border of a texture unit, for s and for t.
    pub fn border(&self, unit: usize) -> [bool; 2] {
        [0, 1].map(|bit| self.borders[unit] >> bit & 1 != 0)
    }
    /// Without the constant colour, which is a uniform.
    pub fn stage(&self, index: usize) -> TevStageConfig {
        let [sources, modifiers, ops, scales] = self.stages[index];
        TevStageConfig([sources, modifiers, ops, 0, scales])
    }
    /// Stages 4 and 5 never write.
    pub fn stage_updates_color(&self, index: usize) -> bool {
        index < 4 && self.combiner_buffer_input() >> index & 1 != 0
    }
    pub fn stage_updates_alpha(&self, index: usize) -> bool {
        index < 4 && self.combiner_buffer_input() >> 4 >> index & 1 != 0
    }
}

impl LutFsConfig {
    pub fn scale(&self) -> f32 {
        f32::from_bits(self.scale_bits)
    }
}
impl LightingFsConfig {
    fn new(regs: &LightingRegs) -> Self {
        let mut new = Self::default();
        if regs.disable() {
            return new;
        }
        let (config, disabled) = (regs.config0(), regs.config1());
        new.set_enable(true);
        new.set_src_num(regs.max_light_index() + 1);
        new.set_config(config.config());
        new.set_enable_primary_alpha(config.enable_primary_alpha());
        new.set_enable_secondary_alpha(config.enable_secondary_alpha());
        new.set_bump_mode(config.bump_mode());
        new.set_bump_selector(config.bump_selector());
        new.set_bump_renorm(!config.disable_bump_renorm());
        new.set_clamp_highlights(config.clamp_highlights());
        new.set_enable_shadow(config.enable_shadow());
        if config.enable_shadow() {
            new.set_shadow_primary(config.shadow_primary());
            new.set_shadow_secondary(config.shadow_secondary());
            new.set_shadow_invert(config.shadow_invert());
            new.set_shadow_alpha(config.shadow_alpha());
            new.set_shadow_selector(config.shadow_selector());
        }

        for slot in 0..=regs.max_light_index() {
            let num = regs.light_enable().num(slot);
            let source = &regs.light()[num as usize];
            let is_black = |color: &LightColor| [color.r(), color.g(), color.b()] == [0; 3];
            let mut light = Light::default();
            light.set_num(num);
            light.set_directional(source.config().directional());
            light.set_two_sided_diffuse(source.config().two_sided_diffuse());
            light.set_geometric_factor_0(source.config().geometric_factor_0());
            light.set_geometric_factor_1(source.config().geometric_factor_1());
            light.set_dist_atten_enable(!regs.is_dist_atten_disabled(num));
            light.set_spot_atten_enable(!regs.is_spot_atten_disabled(num));
            light.set_shadow_enable(!regs.is_shadow_disabled(num));
            light.set_specular_0_zero(is_black(source.specular_0()));
            light.set_specular_1_zero(is_black(source.specular_1()));
            light.set_diffuse_zero(is_black(source.diffuse()));
            light.set_ambient_zero(is_black(source.ambient()));
            new.lights[slot as usize] = light.raw;
        }

        let (signed, input, scale) = (regs.abs_lut_input(), regs.lut_input(), regs.lut_scale());
        // The spotlight has no register that turns it off for all lights.
        new.luts = [
            (disabled.disable_lut_d0(), signed.disable_d0(), input.d0(), scale.d0()),
            (disabled.disable_lut_d1(), signed.disable_d1(), input.d1(), scale.d1()),
            (false, signed.disable_sp(), input.sp(), scale.sp()),
            (disabled.disable_lut_fr(), signed.disable_fr(), input.fr(), scale.fr()),
            (disabled.disable_lut_rr(), signed.disable_rr(), input.rr(), scale.rr()),
            (disabled.disable_lut_rg(), signed.disable_rg(), input.rg(), scale.rg()),
            (disabled.disable_lut_rb(), signed.disable_rb(), input.rb(), scale.rb()),
        ]
        .map(|(is_off, is_signed, input, scale)| {
            let mut lut = LutFsConfig::default();
            if !is_off {
                lut.set_enable(true);
                lut.set_abs_input(!is_signed);
                lut.set_input(input);
                lut.scale_bits = scale.factor().to_bits();
            }
            bytemuck::cast(lut)
        });
        new
    }
    pub fn lut(&self, lut: Lut) -> LutFsConfig {
        bytemuck::cast(self.luts[lut as usize])
    }
    pub fn light(&self, slot: usize) -> Light {
        Light { raw: self.lights[slot] }
    }
    /// Whether the lighting asks this table: it is on, and the configuration has it.
    pub fn uses(&self, lut: Lut) -> bool {
        self.lut(lut).enable() && self.config().supports(lut.sampler())
    }

    /// Puts in what the tables that hold one value in every entry, with no slope, give: `zero` and `one` have a bit for
    /// each of the 24 tables ([`LightingSampler`]) that holds 0 or 1 so. A zero in a light's attenuation makes the light
    /// add nothing, in a distribution table its specular term; a one leaves the factor at the table's scale. Either way
    /// the lookup is gone, with the vectors and dot products only it needed.
    pub fn fold_flat_tables(&mut self, zero: u32, one: u32) {
        if !self.enable() || zero | one == 0 {
            return;
        }
        let flat = |sampler: LightingSampler| {
            if zero >> sampler.0 & 1 != 0 { Some(Flat::Zero) } else { (one >> sampler.0 & 1 != 0).then_some(Flat::One) }
        };
        // The tables the lights share: a flat one is a constant, and what it is looked up by goes.
        for lut in [Lut::D0, Lut::D1, Lut::Fr, Lut::Rr, Lut::Rg, Lut::Rb] {
            let value = flat(lut.sampler());
            if value.is_some() && self.uses(lut) {
                let config: &mut LutFsConfig = bytemuck::cast_mut(&mut self.luts[lut as usize]);
                config.set_flat(value);
                config.set_abs_input(false);
                config.set_input(LightingLutInput::NH);
            }
        }

        // The first specular term is D0 times a colour, the second D1 times the reflection, whose green and blue are the
        // red one's where they are not looked up.
        let is_zero = |lut| self.lut(lut).flat() == Some(Flat::Zero);
        let reflects_nothing = |lut| is_zero(if self.uses(lut) { lut } else { Lut::Rr });
        let no_specular_0 = is_zero(Lut::D0);
        let no_specular_1 =
            is_zero(Lut::D1) || is_zero(Lut::Rr) && reflects_nothing(Lut::Rg) && reflects_nothing(Lut::Rb);

        let has_spot = self.config().supports(LightingSampler::SPOTLIGHT_ATTENUATION);
        let spot_scale = self.lut(Lut::Sp).scale();
        let count = self.src_num() as usize;
        for raw in &mut self.lights[..count] {
            let mut light = Light { raw: *raw };
            if no_specular_0 {
                light.set_specular_0_zero(true);
            }
            if no_specular_1 {
                light.set_specular_1_zero(true);
            }
            if light.dist_atten_enable() {
                match flat(LightingSampler::distance_attenuation(light.num())) {
                    Some(Flat::Zero) => light.put_out(),
                    // The attenuation is the table's value itself.
                    Some(Flat::One) => light.set_dist_atten_enable(false),
                    None => {}
                }
            }
            if light.spot_atten_enable() && has_spot {
                match flat(LightingSampler::spotlight_attenuation(light.num())) {
                    Some(Flat::Zero) => light.put_out(),
                    Some(Flat::One) if spot_scale == 1.0 => light.set_spot_atten_enable(false),
                    Some(Flat::One) => light.set_spot_one(true),
                    None => {}
                }
            }
            *raw = light.raw;
        }
    }
}
impl Light {
    /// Both attenuations scale every term of their light, so with a zero in one of them nothing is left of it.
    fn put_out(&mut self) {
        self.set_specular_0_zero(true);
        self.set_specular_1_zero(true);
        self.set_diffuse_zero(true);
        self.set_ambient_zero(true);
        self.set_dist_atten_enable(false);
        self.set_spot_atten_enable(false);
        self.set_spot_one(false);
    }
}

impl ProcTexFsConfig {
    fn new(regs: &TexturingRegs) -> Self {
        let mut new = Self::default();
        if !regs.main_config().texture3_enable() {
            return new;
        }
        let (config, lut, offsets) = (regs.proctex(), regs.proctex_lut(), regs.proctex_lut_offset());
        new.set_enable(true);
        new.set_coord(regs.main_config().texture3_coordinates());
        new.set_u_clamp(config.u_clamp());
        new.set_v_clamp(config.v_clamp());
        new.set_color_combiner(config.color_combiner());
        new.set_alpha_combiner(config.alpha_combiner());
        new.set_separate_alpha(config.separate_alpha());
        new.set_noise_enable(config.noise_enable());
        new.set_u_shift(config.u_shift());
        new.set_v_shift(config.v_shift());
        new.set_lut_filter(lut.filter());
        new.lut_width = lut.width() as i32;
        new.lut_offsets = [offsets.level0(), offsets.level1(), offsets.level2(), offsets.level3()].map(|v| v as i32);
        new.lod_min = lut.lod_min() as u16;
        new.lod_max = lut.lod_max() as u16;
        new
    }
}
