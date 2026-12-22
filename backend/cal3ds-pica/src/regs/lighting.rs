// SPDX-License-Identifier: GPL-3.0-or-later
//! Fragment lighting (`regs_lighting.h`).
//!
//! Each part of a light has a table of its own: reflectance per channel, two distributions for the specular parts,
//! fresnel and spotlight. A [`LightingConfig`] says which of them are used. More tables cost the console more cycles.

use super::LightingRegs;

enums! {
    /// Number of a lighting table.
    LightingSampler {
        DISTRIBUTION0 = 0, DISTRIBUTION1 = 1, FRESNEL = 3, REFLECT_BLUE = 4, REFLECT_GREEN = 5, REFLECT_RED = 6,
        /// Of light 0. The other lights follow.
        SPOTLIGHT_ATTENUATION = 8,
        /// Of light 0. The other lights follow.
        DISTANCE_ATTENUATION = 16,
    }
    LightingConfig {
        /// Reflect Red, Distribution 0, Spotlight.
        CONFIG0 = 0,
        /// Reflect Red, Fresnel, Spotlight.
        CONFIG1 = 1,
        /// Reflect Red, Distribution 0/1.
        CONFIG2 = 2,
        /// Distribution 0/1, Fresnel.
        CONFIG3 = 3,
        /// Reflect Red/Green/Blue, Distribution 0/1, Spotlight.
        CONFIG4 = 4,
        /// Reflect Red/Green/Blue, Distribution 0, Fresnel, Spotlight.
        CONFIG5 = 5,
        /// Reflect Red, Distribution 0/1, Fresnel, Spotlight.
        CONFIG6 = 6,
        /// Reflect Red/Green/Blue, Distribution 0/1, Fresnel, Spotlight. It is 8 on purpose: 7 seems to be invalid.
        CONFIG7 = 8,
    }
    /// Factor for the output of a table.
    LightingScale { SCALE1 = 0, SCALE2 = 1, SCALE4 = 2, SCALE8 = 3, SCALE1_4 = 6, SCALE1_2 = 7 }
    /// The angle whose cosine goes into a table.
    LightingLutInput {
        /// Normal and half-angle vector.
        NH = 0,
        /// View and half-angle vector.
        VH = 1,
        /// Normal and view vector.
        NV = 2,
        /// Light and normal vector.
        LN = 3,
        /// Light and inverse spotlight vector.
        SP = 4,
        /// Tangent and projection of the half-angle vector.
        CP = 5,
    }
    LightingBumpMode { NONE = 0, NORMAL_MAP = 1, TANGENT_MAP = 2 }
}

impl LightingSampler {
    pub const COUNT: usize = 24;
    pub const fn spotlight_attenuation(light: u32) -> Self {
        Self(Self::SPOTLIGHT_ATTENUATION.0 + light)
    }
    pub const fn distance_attenuation(light: u32) -> Self {
        Self(Self::DISTANCE_ATTENUATION.0 + light)
    }
}
impl LightingConfig {
    /// Whether this configuration uses the table. For spotlights, ask with `SPOTLIGHT_ATTENUATION`.
    ///
    /// Panics for tables that no configuration selects, as the C++ does.
    pub fn supports(self, sampler: LightingSampler) -> bool {
        match sampler {
            LightingSampler::DISTRIBUTION0 => self != Self::CONFIG1,
            LightingSampler::DISTRIBUTION1 => !matches!(self, Self::CONFIG0 | Self::CONFIG1 | Self::CONFIG5),
            LightingSampler::SPOTLIGHT_ATTENUATION => !matches!(self, Self::CONFIG2 | Self::CONFIG3),
            LightingSampler::FRESNEL => !matches!(self, Self::CONFIG0 | Self::CONFIG2 | Self::CONFIG4),
            LightingSampler::REFLECT_RED => self != Self::CONFIG3,
            LightingSampler::REFLECT_GREEN | LightingSampler::REFLECT_BLUE => {
                matches!(self, Self::CONFIG4 | Self::CONFIG5 | Self::CONFIG7)
            }
            _ => unreachable!("no lighting configuration selects {sampler:?}"),
        }
    }
}
impl LightingScale {
    /// 0 for a value that is not known.
    pub fn factor(self) -> f32 {
        match self {
            Self::SCALE1 => 1.0,
            Self::SCALE2 => 2.0,
            Self::SCALE4 => 4.0,
            Self::SCALE8 => 8.0,
            Self::SCALE1_4 => 0.25,
            Self::SCALE1_2 => 0.5,
            _ => 0.0,
        }
    }
}

blocks! {
    LightColor: 1;
    /// One light. Colours are already multiplied with those of the material.
    LightSrc: 0x10;
    LightConfig: 1;
    LightingConfig0: 1;
    LightingConfig1: 1;
    LightingLutConfig: 1;
    AbsLutInput: 1;
    LutInput: 1;
    LutScale: 1;
    LightEnable: 1;
}

fields! {
    impl LightingRegs {
        /// Number of enabled lights minus one.
        max_light_index, set_max_light_index: u32 = 0x82, 0, 3;
        disable, set_disable: bool = 0x86, 0, 1;
    }
    impl LightColor {
        b, set_b: u32 = 0, 0, 10;
        g, set_g: u32 = 0, 10, 10;
        r, set_r: u32 = 0, 20, 10;
    }
    impl LightSrc {
        /// float16
        x, set_x: u32 = 4, 0, 16;
        /// float16
        y, set_y: u32 = 4, 16, 16;
        /// float16
        z, set_z: u32 = 5, 0, 16;
        /// Inverse direction of the spotlight, fixed1.1.11.
        spot_x, set_spot_x: i32 = 6, 0, 13;
        spot_y, set_spot_y: i32 = 6, 16, 13;
        spot_z, set_spot_z: i32 = 7, 0, 13;
        /// float20
        dist_atten_bias, set_dist_atten_bias: u32 = 0xA, 0, 20;
        /// float20
        dist_atten_scale, set_dist_atten_scale: u32 = 0xB, 0, 20;
    }
    impl LightConfig {
        directional, set_directional: bool = 0, 0, 1;
        /// If not set, a negative dot product counts as 0.
        two_sided_diffuse, set_two_sided_diffuse: bool = 0, 1, 1;
        geometric_factor_0, set_geometric_factor_0: bool = 0, 2, 1;
        geometric_factor_1, set_geometric_factor_1: bool = 0, 3, 1;
    }
    impl LightingConfig0 {
        enable_shadow, set_enable_shadow: bool = 0, 0, 1;
        enable_primary_alpha, set_enable_primary_alpha: bool = 0, 2, 1;
        enable_secondary_alpha, set_enable_secondary_alpha: bool = 0, 3, 1;
        config, set_config: LightingConfig = 0, 4, 4;
        shadow_primary, set_shadow_primary: bool = 0, 16, 1;
        shadow_secondary, set_shadow_secondary: bool = 0, 17, 1;
        shadow_invert, set_shadow_invert: bool = 0, 18, 1;
        shadow_alpha, set_shadow_alpha: bool = 0, 19, 1;
        /// Texture unit of the bump map.
        bump_selector, set_bump_selector: u32 = 0, 22, 2;
        /// Texture unit of the shadow.
        shadow_selector, set_shadow_selector: u32 = 0, 24, 2;
        clamp_highlights, set_clamp_highlights: bool = 0, 27, 1;
        bump_mode, set_bump_mode: LightingBumpMode = 0, 28, 2;
        disable_bump_renorm, set_disable_bump_renorm: bool = 0, 30, 1;
    }
    impl LightingConfig1 {
        raw, set_raw: u32 = 0, 0, 32;
        /// Bit per light.
        disable_shadow, set_disable_shadow: u32 = 0, 0, 8;
        /// Bit per light.
        disable_spot_atten, set_disable_spot_atten: u32 = 0, 8, 8;
        disable_lut_d0, set_disable_lut_d0: bool = 0, 16, 1;
        // Bit 18 looks like a `disable_lut_sp`, but it is always set and does nothing.
        disable_lut_d1, set_disable_lut_d1: bool = 0, 17, 1;
        disable_lut_fr, set_disable_lut_fr: bool = 0, 19, 1;
        disable_lut_rr, set_disable_lut_rr: bool = 0, 20, 1;
        disable_lut_rg, set_disable_lut_rg: bool = 0, 21, 1;
        disable_lut_rb, set_disable_lut_rb: bool = 0, 22, 1;
        /// Bit per light.
        disable_dist_atten, set_disable_dist_atten: u32 = 0, 24, 8;
    }
    impl LightingLutConfig {
        /// Where the next word goes.
        index, set_index: u32 = 0, 0, 8;
        /// `type` in the C++: a [`LightingSampler`].
        lut_type, set_lut_type: LightingSampler = 0, 8, 5;
    }
    // If not disabled, the index is an absolute value in 0 to 1, otherwise it is in -1 to 1.
    impl AbsLutInput {
        disable_d0, set_disable_d0: bool = 0, 1, 1;
        disable_d1, set_disable_d1: bool = 0, 5, 1;
        disable_sp, set_disable_sp: bool = 0, 9, 1;
        disable_fr, set_disable_fr: bool = 0, 13, 1;
        disable_rb, set_disable_rb: bool = 0, 17, 1;
        disable_rg, set_disable_rg: bool = 0, 21, 1;
        disable_rr, set_disable_rr: bool = 0, 25, 1;
    }
    impl LutInput {
        d0, set_d0: LightingLutInput = 0, 0, 3;
        d1, set_d1: LightingLutInput = 0, 4, 3;
        sp, set_sp: LightingLutInput = 0, 8, 3;
        fr, set_fr: LightingLutInput = 0, 12, 3;
        rb, set_rb: LightingLutInput = 0, 16, 3;
        rg, set_rg: LightingLutInput = 0, 20, 3;
        rr, set_rr: LightingLutInput = 0, 24, 3;
    }
    impl LutScale {
        d0, set_d0: LightingScale = 0, 0, 3;
        d1, set_d1: LightingScale = 0, 4, 3;
        sp, set_sp: LightingScale = 0, 8, 3;
        fr, set_fr: LightingScale = 0, 12, 3;
        rb, set_rb: LightingScale = 0, 16, 3;
        rg, set_rg: LightingScale = 0, 20, 3;
        rr, set_rr: LightingScale = 0, 24, 3;
    }
}
parts! {
    impl LightingRegs {
        light, light_mut: [LightSrc; 8] = 0x00;
        /// Emission + material.ambient * lighting.ambient.
        global_ambient, global_ambient_mut: LightColor = 0x80;
        config0, config0_mut: LightingConfig0 = 0x83;
        config1, config1_mut: LightingConfig1 = 0x84;
        lut_config, lut_config_mut: LightingLutConfig = 0x85;
        /// A write to any of these goes to the table in `lut_config`, at its index, which then goes up.
        lut_data, lut_data_mut: [u32; 8] = 0x88;
        abs_lut_input, abs_lut_input_mut: AbsLutInput = 0x90;
        lut_input, lut_input_mut: LutInput = 0x91;
        lut_scale, lut_scale_mut: LutScale = 0x92;
        light_enable, light_enable_mut: LightEnable = 0x99;
    }
    impl LightSrc {
        specular_0, specular_0_mut: LightColor = 0;
        specular_1, specular_1_mut: LightColor = 1;
        diffuse, diffuse_mut: LightColor = 2;
        ambient, ambient_mut: LightColor = 3;
        config, config_mut: LightConfig = 9;
    }
}

impl LightColor {
    /// The fields have 10 bits, but 255 is 1.0.
    pub fn to_rgb(&self) -> [f32; 3] {
        [self.r(), self.g(), self.b()].map(|value| value as f32 / 255.0)
    }
}
impl LightingRegs {
    pub fn is_dist_atten_disabled(&self, light: u32) -> bool {
        self.config1().disable_dist_atten() >> light & 1 != 0
    }
    pub fn is_spot_atten_disabled(&self, light: u32) -> bool {
        self.config1().disable_spot_atten() >> light & 1 != 0
    }
    pub fn is_shadow_disabled(&self, light: u32) -> bool {
        self.config1().disable_shadow() >> light & 1 != 0
    }
}
impl LightEnable {
    /// The light in a slot. With N lights enabled, the first N of the 8 slots count.
    pub fn num(&self, slot: u32) -> u32 {
        debug_assert!(slot < 8);
        self.0[0] >> (slot * 4) & 7
    }
    pub fn set_num(&mut self, slot: u32, light: u32) {
        debug_assert!(slot < 8);
        super::set_bits(&mut self.0[0], slot * 4, 3, light);
    }
}
