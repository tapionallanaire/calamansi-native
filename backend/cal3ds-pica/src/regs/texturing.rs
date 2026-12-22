// SPDX-License-Identifier: GPL-3.0-or-later
//! Texture units, procedural texture, texture combiner and fog (`regs_texturing.h`).

use super::{Rgba8, TexturingRegs, decode_address};
use cal3ds_api::PAddr;

enums! {
    TextureType {
        TEXTURE_2D = 0, TEXTURE_CUBE = 1, SHADOW_2D = 2, PROJECTION_2D = 3, SHADOW_CUBE = 4, DISABLED = 5,
    }
    /// Modes 4 to 7 give odd results on the console and may be invalid.
    WrapMode {
        CLAMP_TO_EDGE = 0, CLAMP_TO_BORDER = 1, REPEAT = 2, MIRRORED_REPEAT = 3,
        /// Positive coordinates clamp to the edge, negative ones repeat.
        CLAMP_TO_EDGE2 = 4,
        /// Positive coordinates clamp to the border, negative ones repeat.
        CLAMP_TO_BORDER2 = 5,
        /// Same as `REPEAT`.
        REPEAT2 = 6,
        /// Same as `REPEAT`.
        REPEAT3 = 7,
    }
    TextureFilter { NEAREST = 0, LINEAR = 1 }
    TextureFormat {
        RGBA8 = 0, RGB8 = 1, RGB5A1 = 2, RGB565 = 3, RGBA4 = 4, IA8 = 5,
        /// HILO8 on 3dbrew.
        RG8 = 6,
        I8 = 7, A8 = 8, IA4 = 9, I4 = 10, A4 = 11, ETC1 = 12, ETC1A4 = 13,
    }
    ProcTexClamp { TO_ZERO = 0, TO_EDGE = 1, SYMMETRICAL_REPEAT = 2, MIRRORED_REPEAT = 3, PULSE = 4 }
    ProcTexCombiner {
        /// u
        U = 0,
        /// u * u
        U2 = 1,
        /// v
        V = 2,
        /// v * v
        V2 = 3,
        /// (u + v) / 2
        ADD = 4,
        /// (u * u + v * v) / 2
        ADD2 = 5,
        /// sqrt(u * u + v * v)
        SQRT_ADD2 = 6,
        /// min(u, v)
        MIN = 7,
        /// max(u, v)
        MAX = 8,
        /// Average of `MAX` and `SQRT_ADD2`.
        R_MAX = 9,
    }
    ProcTexShift { NONE = 0, ODD = 1, EVEN = 2 }
    ProcTexFilter {
        NEAREST = 0, LINEAR = 1, NEAREST_MIPMAP_NEAREST = 2, LINEAR_MIPMAP_NEAREST = 3, NEAREST_MIPMAP_LINEAR = 4,
        LINEAR_MIPMAP_LINEAR = 5,
    }
    ProcTexLutTable { NOISE = 0, COLOR_MAP = 2, ALPHA_MAP = 3, COLOR = 4, COLOR_DIFF = 5 }
    /// Input of a combiner stage.
    TevSource {
        PRIMARY_COLOR = 0, PRIMARY_FRAGMENT_COLOR = 1, SECONDARY_FRAGMENT_COLOR = 2,
        TEXTURE0 = 3, TEXTURE1 = 4, TEXTURE2 = 5, TEXTURE3 = 6,
        PREVIOUS_BUFFER = 13, CONSTANT = 14, PREVIOUS = 15,
    }
    ColorModifier {
        SOURCE_COLOR = 0, ONE_MINUS_SOURCE_COLOR = 1, SOURCE_ALPHA = 2, ONE_MINUS_SOURCE_ALPHA = 3,
        SOURCE_RED = 4, ONE_MINUS_SOURCE_RED = 5, SOURCE_GREEN = 8, ONE_MINUS_SOURCE_GREEN = 9,
        SOURCE_BLUE = 12, ONE_MINUS_SOURCE_BLUE = 13,
    }
    AlphaModifier {
        SOURCE_ALPHA = 0, ONE_MINUS_SOURCE_ALPHA = 1, SOURCE_RED = 2, ONE_MINUS_SOURCE_RED = 3,
        SOURCE_GREEN = 4, ONE_MINUS_SOURCE_GREEN = 5, SOURCE_BLUE = 6, ONE_MINUS_SOURCE_BLUE = 7,
    }
    TevOperation {
        REPLACE = 0, MODULATE = 1, ADD = 2, ADD_SIGNED = 3, LERP = 4, SUBTRACT = 5, DOT3_RGB = 6, DOT3_RGBA = 7,
        MULTIPLY_THEN_ADD = 8, ADD_THEN_MULTIPLY = 9,
    }
    FogMode { NONE = 0, FOG = 5, GAS = 7 }
}

impl TextureFormat {
    /// 0 and a log line for a format that is not known.
    pub fn nibbles_per_pixel(self) -> u32 {
        match self {
            Self::RGBA8 => 8,
            Self::RGB8 => 6,
            Self::RGB5A1 | Self::RGB565 | Self::RGBA4 | Self::IA8 | Self::RG8 => 4,
            Self::I8 | Self::A8 | Self::IA4 => 2,
            Self::I4 | Self::A4 => 1,
            // The C++ has no row for ETC1 either: its callers do not ask.
            _ => {
                log::error!("no pixel size for texture format {self:?}");
                0
            }
        }
    }
}

/// Side of a cube map. The number is also the order of the address registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CubeFace {
    PositiveX,
    NegativeX,
    PositiveY,
    NegativeY,
    PositiveZ,
    NegativeZ,
}
impl CubeFace {
    pub const ALL: [Self; 6] =
        [Self::PositiveX, Self::NegativeX, Self::PositiveY, Self::NegativeY, Self::PositiveZ, Self::NegativeZ];
}

blocks! {
    TextureUnits: 1;
    /// One texture unit. Its format is a register of its own, because unit 0 has other registers in between.
    TextureConfig: 5;
    TextureLod: 1;
    TextureShadow: 1;
    ProcTexConfig: 1;
    ProcTexNoiseConfig: 1;
    ProcTexNoiseFrequency: 1;
    ProcTexLut: 1;
    ProcTexLutOffset: 1;
    ProcTexLutConfig: 1;
    /// One texture combiner stage, like `glTexEnv`.
    TevStageConfig: 5;
    TevCombinerBufferInput: 1;
}

fields! {
    impl TexturingRegs {
        texture0_format, set_texture0_format: TextureFormat = 0x0E, 0, 4;
        fragment_lighting_enable, set_fragment_lighting_enable: bool = 0x0F, 0, 1;
        texture1_format, set_texture1_format: TextureFormat = 0x16, 0, 4;
        texture2_format, set_texture2_format: TextureFormat = 0x1E, 0, 4;
        fog_mode, set_fog_mode: FogMode = 0x60, 0, 3;
        fog_flip, set_fog_flip: bool = 0x60, 16, 1;
        fog_lut_offset, set_fog_lut_offset: u32 = 0x66, 0, 16;
    }
    impl TextureUnits {
        texture0_enable, set_texture0_enable: bool = 0, 0, 1;
        texture1_enable, set_texture1_enable: bool = 0, 1, 1;
        texture2_enable, set_texture2_enable: bool = 0, 2, 1;
        texture3_coordinates, set_texture3_coordinates: u32 = 0, 8, 2;
        texture3_enable, set_texture3_enable: bool = 0, 10, 1;
        texture2_use_coord1, set_texture2_use_coord1: bool = 0, 13, 1;
        /// Not implemented, as in the C++.
        clear_texture_cache, set_clear_texture_cache: bool = 0, 16, 1;
    }
    impl TextureConfig {
        height, set_height: u32 = 1, 0, 11;
        width, set_width: u32 = 1, 16, 11;
        mag_filter, set_mag_filter: TextureFilter = 2, 1, 1;
        min_filter, set_min_filter: TextureFilter = 2, 2, 1;
        wrap_t, set_wrap_t: WrapMode = 2, 8, 3;
        wrap_s, set_wrap_s: WrapMode = 2, 12, 3;
        mip_filter, set_mip_filter: TextureFilter = 2, 24, 1;
        /// `type` in the C++. Only valid for unit 0, says 3dbrew.
        texture_type, set_texture_type: TextureType = 2, 28, 3;
        address, set_address: u32 = 4, 0, 28;
    }
    impl TextureLod {
        /// fixed1.4.8
        bias, set_bias: i32 = 0, 0, 13;
        max_level, set_max_level: u32 = 0, 16, 4;
        min_level, set_min_level: u32 = 0, 24, 4;
    }
    impl TextureShadow {
        /// If not set, coordinates are divided by w.
        orthographic, set_orthographic: bool = 0, 0, 1;
        /// 23-bit fraction.
        bias, set_bias: u32 = 0, 1, 23;
    }
    impl ProcTexConfig {
        u_clamp, set_u_clamp: ProcTexClamp = 0, 0, 3;
        v_clamp, set_v_clamp: ProcTexClamp = 0, 3, 3;
        color_combiner, set_color_combiner: ProcTexCombiner = 0, 6, 4;
        alpha_combiner, set_alpha_combiner: ProcTexCombiner = 0, 10, 4;
        separate_alpha, set_separate_alpha: bool = 0, 14, 1;
        noise_enable, set_noise_enable: bool = 0, 15, 1;
        u_shift, set_u_shift: ProcTexShift = 0, 16, 2;
        v_shift, set_v_shift: ProcTexShift = 0, 18, 2;
        /// Low half of a float16. Not implemented, as in the C++.
        bias_low, set_bias_low: u32 = 0, 20, 8;
    }
    impl ProcTexNoiseConfig {
        /// fixed1.3.12
        amplitude, set_amplitude: i32 = 0, 0, 16;
        /// float16
        phase, set_phase: u32 = 0, 16, 16;
    }
    impl ProcTexNoiseFrequency {
        /// float16
        u, set_u: u32 = 0, 0, 16;
        /// float16
        v, set_v: u32 = 0, 16, 16;
    }
    impl ProcTexLut {
        filter, set_filter: ProcTexFilter = 0, 0, 3;
        lod_min, set_lod_min: u32 = 0, 3, 4;
        lod_max, set_lod_max: u32 = 0, 7, 4;
        width, set_width: u32 = 0, 11, 8;
        /// Not implemented, as in the C++.
        bias_high, set_bias_high: u32 = 0, 19, 8;
    }
    impl ProcTexLutOffset {
        level0, set_level0: u32 = 0, 0, 8;
        level1, set_level1: u32 = 0, 8, 8;
        level2, set_level2: u32 = 0, 16, 8;
        level3, set_level3: u32 = 0, 24, 8;
    }
    impl ProcTexLutConfig {
        index, set_index: u32 = 0, 0, 8;
        ref_table, set_ref_table: ProcTexLutTable = 0, 8, 4;
    }
    impl TevStageConfig {
        sources_raw, set_sources_raw: u32 = 0, 0, 32;
        color_source1, set_color_source1: TevSource = 0, 0, 4;
        color_source2, set_color_source2: TevSource = 0, 4, 4;
        color_source3, set_color_source3: TevSource = 0, 8, 4;
        alpha_source1, set_alpha_source1: TevSource = 0, 16, 4;
        alpha_source2, set_alpha_source2: TevSource = 0, 20, 4;
        alpha_source3, set_alpha_source3: TevSource = 0, 24, 4;
        modifiers_raw, set_modifiers_raw: u32 = 1, 0, 32;
        color_modifier1, set_color_modifier1: ColorModifier = 1, 0, 4;
        color_modifier2, set_color_modifier2: ColorModifier = 1, 4, 4;
        color_modifier3, set_color_modifier3: ColorModifier = 1, 8, 4;
        alpha_modifier1, set_alpha_modifier1: AlphaModifier = 1, 12, 3;
        alpha_modifier2, set_alpha_modifier2: AlphaModifier = 1, 16, 3;
        alpha_modifier3, set_alpha_modifier3: AlphaModifier = 1, 20, 3;
        ops_raw, set_ops_raw: u32 = 2, 0, 32;
        color_op, set_color_op: TevOperation = 2, 0, 4;
        alpha_op, set_alpha_op: TevOperation = 2, 16, 4;
        const_color, set_const_color: u32 = 3, 0, 32;
        const_r, set_const_r: u32 = 3, 0, 8;
        const_g, set_const_g: u32 = 3, 8, 8;
        const_b, set_const_b: u32 = 3, 16, 8;
        const_a, set_const_a: u32 = 3, 24, 8;
        scales_raw, set_scales_raw: u32 = 4, 0, 32;
        color_scale, set_color_scale: u32 = 4, 0, 2;
        alpha_scale, set_alpha_scale: u32 = 4, 16, 2;
    }
    impl TevCombinerBufferInput {
        /// Stages 0 to 3 write to the combiner buffer if their bit is set.
        update_mask_rgb, set_update_mask_rgb: u32 = 0, 8, 4;
        update_mask_a, set_update_mask_a: u32 = 0, 12, 4;
    }
}
parts! {
    impl TexturingRegs {
        main_config, main_config_mut: TextureUnits = 0x00;
        texture0, texture0_mut: TextureConfig = 0x01;
        /// Raw words, the low 22 bits count. [`Self::cube_physical_address`] puts them together.
        cube_address, cube_address_mut: [u32; 5] = 0x06;
        shadow, shadow_mut: TextureShadow = 0x0B;
        texture1, texture1_mut: TextureConfig = 0x11;
        texture2, texture2_mut: TextureConfig = 0x19;
        proctex, proctex_mut: ProcTexConfig = 0x28;
        proctex_noise_u, proctex_noise_u_mut: ProcTexNoiseConfig = 0x29;
        proctex_noise_v, proctex_noise_v_mut: ProcTexNoiseConfig = 0x2A;
        proctex_noise_frequency, proctex_noise_frequency_mut: ProcTexNoiseFrequency = 0x2B;
        proctex_lut, proctex_lut_mut: ProcTexLut = 0x2C;
        proctex_lut_offset, proctex_lut_offset_mut: ProcTexLutOffset = 0x2D;
        proctex_lut_config, proctex_lut_config_mut: ProcTexLutConfig = 0x2F;
        proctex_lut_data, proctex_lut_data_mut: [u32; 8] = 0x30;
        tev_stage0, tev_stage0_mut: TevStageConfig = 0x40;
        tev_stage1, tev_stage1_mut: TevStageConfig = 0x48;
        tev_stage2, tev_stage2_mut: TevStageConfig = 0x50;
        tev_stage3, tev_stage3_mut: TevStageConfig = 0x58;
        /// Shares its word with the fog mode.
        tev_combiner_buffer_input, tev_combiner_buffer_input_mut: TevCombinerBufferInput = 0x60;
        /// Has no alpha.
        fog_color, fog_color_mut: Rgba8 = 0x61;
        fog_lut_data, fog_lut_data_mut: [u32; 8] = 0x68;
        tev_stage4, tev_stage4_mut: TevStageConfig = 0x70;
        tev_stage5, tev_stage5_mut: TevStageConfig = 0x78;
        tev_combiner_buffer_color, tev_combiner_buffer_color_mut: Rgba8 = 0x7D;
    }
    impl TextureConfig {
        border_color, border_color_mut: Rgba8 = 0;
        lod, lod_mut: TextureLod = 3;
    }
}

/// A texture unit with the parts that lie apart in the registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FullTextureConfig<'a> {
    pub enabled: bool,
    pub config: &'a TextureConfig,
    pub format: TextureFormat,
}

impl TexturingRegs {
    pub fn textures(&self) -> [FullTextureConfig<'_>; 3] {
        let main = self.main_config();
        [
            (main.texture0_enable(), self.texture0(), self.texture0_format()),
            (main.texture1_enable(), self.texture1(), self.texture1_format()),
            (main.texture2_enable(), self.texture2(), self.texture2_format()),
        ]
        .map(|(enabled, config, format)| FullTextureConfig { enabled, config, format })
    }
    pub fn tev_stages(&self) -> [&TevStageConfig; 6] {
        [
            self.tev_stage0(),
            self.tev_stage1(),
            self.tev_stage2(),
            self.tev_stage3(),
            self.tev_stage4(),
            self.tev_stage5(),
        ]
    }
    /// The faces after the first share bits 22 to 27 of the main address.
    pub fn cube_physical_address(&self, face: CubeFace) -> PAddr {
        const OWN_BITS: u32 = (1 << 22) - 1;
        let main = self.texture0().address();
        decode_address(match face {
            CubeFace::PositiveX => main,
            _ => (main & !OWN_BITS) | (self.cube_address()[face as usize - 1] & OWN_BITS),
        })
    }
}
impl TextureConfig {
    pub fn physical_address(&self) -> PAddr {
        decode_address(self.address())
    }
}
impl TevStageConfig {
    pub fn color_multiplier(&self) -> u32 {
        multiplier(self.color_scale())
    }
    pub fn alpha_multiplier(&self) -> u32 {
        multiplier(self.alpha_scale())
    }
}
fn multiplier(scale: u32) -> u32 {
    if scale < 3 { 1 << scale } else { 1 }
}
impl TevCombinerBufferInput {
    /// Stages 4 and 5 have no bit and never write.
    pub fn stage_updates_color(&self, stage: usize) -> bool {
        stage < 4 && self.update_mask_rgb() >> stage & 1 != 0
    }
    pub fn stage_updates_alpha(&self, stage: usize) -> bool {
        stage < 4 && self.update_mask_a() >> stage & 1 != 0
    }
}
