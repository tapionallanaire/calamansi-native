// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: fragment lighting (`sw_lighting.cpp`).

use super::{error_once, std_max, std_min};
use crate::core::Luts;
use crate::regs::{LightingBumpMode, LightingConfig, LightingLutInput, LightingRegs, LightingSampler, LightingScale};
use crate::{F16, F20};
use cal3ds_common::math::{Quaternion, vector};

fn lookup(luts: &Luts, sampler: LightingSampler, index: u8, delta: f32) -> f32 {
    let raw = luts.lighting.get(sampler.0 as usize).map_or(0, |table| table[usize::from(index)]);
    let difference = (raw >> 12 & 0x7FF) as f32 / 2047.0;
    (raw & 0xFFF) as f32 / 4095.0 + if raw >> 23 & 1 != 0 { -difference } else { difference } * delta
}

/// The primary (diffuse) and the secondary (specular) colour. `normal` is normalized.
pub(super) fn colors(
    regs: &LightingRegs,
    luts: &Luts,
    normal: Quaternion,
    view: [f32; 3],
    textures: &[[u8; 4]; 4],
) -> ([u8; 4], [u8; 4]) {
    let (config, disabled) = (regs.config0(), regs.config1());
    let mut shadow = [1.0; 4];
    if config.enable_shadow() {
        shadow = textures[config.shadow_selector() as usize].map(|c| f32::from(c) / 255.0);
        if config.shadow_invert() {
            shadow = shadow.map(|c| 1.0 - c);
        }
    }

    let (mut surface_normal, mut surface_tangent) = ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]);
    let [x, y, z, _] = textures[config.bump_selector() as usize].map(|c| f32::from(c) / 127.5 - 1.0);
    match config.bump_mode() {
        LightingBumpMode::NONE => {}
        LightingBumpMode::NORMAL_MAP => {
            let z = if config.disable_bump_renorm() { z } else { std_max(1.0 - (x * x + y * y), 0.0).sqrt() };
            surface_normal = [x, y, z];
        }
        LightingBumpMode::TANGENT_MAP => surface_tangent = [x, y, z],
        other => {
            error_once!("Unknown bump mode {}", other.0);
            (surface_normal, surface_tangent) = ([0.0; 3], [0.0; 3]);
        }
    }
    let (normal, tangent) = (normal.rotate(surface_normal), normal.rotate(surface_tangent));

    let supports = |sampler| config.config().supports(sampler);
    let (absolute, inputs, scales) = (regs.abs_lut_input(), regs.lut_input(), regs.lut_scale());
    let mut diffuse_sum = [0.0, 0.0, 0.0, 1.0];
    let mut specular_sum = [0.0, 0.0, 0.0, 1.0];

    for slot in 0..=regs.max_light_index() {
        let num = regs.light_enable().num(slot);
        let light = &regs.light()[num as usize];
        let light_config = light.config();
        let position = [light.x(), light.y(), light.z()].map(|raw| F16::from_raw(raw).get());

        // Vectors without length give values that are not numbers, which end as 0.
        let to_light = if light_config.directional() { position } else { vector::add(position, view) };
        let distance = vector::length(to_light);
        let to_light = to_light.map(|v| v / distance);
        let norm_view = vector::normalized(view);
        let half = vector::add(norm_view, to_light);

        let mut dist_atten = 1.0;
        if !regs.is_dist_atten_disabled(num) {
            let scale = F20::from_raw(light.dist_atten_scale()).get();
            let bias = F20::from_raw(light.dist_atten_bias()).get();
            let at = (scale * distance + bias).clamp(0.0, 1.0);
            let index = (at * 256.0).floor().clamp(0.0, 255.0) as u8;
            dist_atten = lookup(luts, LightingSampler::distance_attenuation(num), index, at * 256.0 - f32::from(index));
        }

        let lut_value = |input: LightingLutInput, signed: bool, scale: LightingScale, sampler: LightingSampler| {
            let mut value = match input {
                LightingLutInput::NH => vector::dot(normal, vector::normalized(half)),
                LightingLutInput::VH => vector::dot(norm_view, vector::normalized(half)),
                LightingLutInput::NV => vector::dot(normal, norm_view),
                LightingLutInput::LN => vector::dot(to_light, normal),
                LightingLutInput::SP => {
                    let spot = [light.spot_x(), light.spot_y(), light.spot_z()].map(|v| v as f32 / 2047.0);
                    vector::dot(to_light, spot)
                }
                LightingLutInput::CP if config.config() == LightingConfig::CONFIG7 => {
                    let half = vector::normalized(half);
                    let projected = vector::sub(half, vector::scale(normal, vector::dot(normal, half)));
                    vector::dot(projected, tangent)
                }
                LightingLutInput::CP => 0.0,
                _ => {
                    error_once!("Unknown lighting LUT input {}", input.0);
                    0.0
                }
            };
            let (index, delta) = if signed {
                let index = (value * 128.0).floor().clamp(-128.0, 127.0) as i8;
                (index as u8, value * 128.0 - f32::from(index))
            } else {
                value = if light_config.two_sided_diffuse() { value.abs() } else { std_max(value, 0.0) };
                let index = (value * 256.0).floor().clamp(0.0, 255.0) as u8;
                (index, value * 256.0 - f32::from(index))
            };
            scale.factor() * lookup(luts, sampler, index, delta)
        };

        let mut spot_atten = 1.0;
        if !regs.is_spot_atten_disabled(num) && supports(LightingSampler::SPOTLIGHT_ATTENUATION) {
            let sampler = LightingSampler::spotlight_attenuation(num);
            spot_atten = lut_value(inputs.sp(), absolute.disable_sp(), scales.sp(), sampler);
        }

        let mut d0 = 1.0;
        if !disabled.disable_lut_d0() && supports(LightingSampler::DISTRIBUTION0) {
            d0 = lut_value(inputs.d0(), absolute.disable_d0(), scales.d0(), LightingSampler::DISTRIBUTION0);
        }
        let mut specular_0 = light.specular_0().to_rgb().map(|c| d0 * c);

        // Green and blue are as red without tables of their own.
        let mut reflection = [1.0; 3];
        if !disabled.disable_lut_rr() && supports(LightingSampler::REFLECT_RED) {
            reflection = [lut_value(inputs.rr(), absolute.disable_rr(), scales.rr(), LightingSampler::REFLECT_RED); 3];
        }
        if !disabled.disable_lut_rg() && supports(LightingSampler::REFLECT_GREEN) {
            reflection[1] = lut_value(inputs.rg(), absolute.disable_rg(), scales.rg(), LightingSampler::REFLECT_GREEN);
        }
        if !disabled.disable_lut_rb() && supports(LightingSampler::REFLECT_BLUE) {
            reflection[2] = lut_value(inputs.rb(), absolute.disable_rb(), scales.rb(), LightingSampler::REFLECT_BLUE);
        }

        let mut d1 = 1.0;
        if !disabled.disable_lut_d1() && supports(LightingSampler::DISTRIBUTION1) {
            d1 = lut_value(inputs.d1(), absolute.disable_d1(), scales.d1(), LightingSampler::DISTRIBUTION1);
        }
        let mut specular_1 = vector::mul(reflection.map(|c| d1 * c), light.specular_1().to_rgb());

        // Note: only the last entry in the light slots applies the Fresnel factor
        if slot == regs.max_light_index() && !disabled.disable_lut_fr() && supports(LightingSampler::FRESNEL) {
            let fresnel = lut_value(inputs.fr(), absolute.disable_fr(), scales.fr(), LightingSampler::FRESNEL);
            if config.enable_primary_alpha() {
                diffuse_sum[3] = fresnel;
            }
            if config.enable_secondary_alpha() {
                specular_sum[3] = fresnel;
            }
        }

        let cosine = vector::dot(to_light, normal);
        let cosine = if light_config.two_sided_diffuse() { cosine.abs() } else { std_max(cosine, 0.0) };
        let highlights = if config.clamp_highlights() && cosine == 0.0 { 0.0 } else { 1.0 };

        if light_config.geometric_factor_0() || light_config.geometric_factor_1() {
            let length2 = vector::length2(half);
            let factor = if length2 == 0.0 { 0.0 } else { std_min(cosine / length2, 1.0) };
            if light_config.geometric_factor_0() {
                specular_0 = vector::scale(specular_0, factor);
            }
            if light_config.geometric_factor_1() {
                specular_1 = vector::scale(specular_1, factor);
            }
        }

        let shadow_for = |on: bool, i: usize| if on && !regs.is_shadow_disabled(num) { shadow[i] } else { 1.0 };
        let (diffuse, ambient) = (light.diffuse().to_rgb(), light.ambient().to_rgb());
        for i in 0..3 {
            let lit = diffuse[i] * cosine * shadow_for(config.shadow_primary(), i) + ambient[i];
            diffuse_sum[i] += lit * dist_atten * spot_atten;
            specular_sum[i] += (specular_0[i] + specular_1[i])
                * highlights
                * dist_atten
                * spot_atten
                * shadow_for(config.shadow_secondary(), i);
        }
    }

    // Alpha shadow also uses the Fresnel selector to determine which alpha to apply
    if config.shadow_alpha() {
        if config.enable_primary_alpha() {
            diffuse_sum[3] *= shadow[3];
        }
        if config.enable_secondary_alpha() {
            specular_sum[3] *= shadow[3];
        }
    }
    for (sum, ambient) in diffuse_sum.iter_mut().zip(regs.global_ambient().to_rgb()) {
        *sum += ambient;
    }
    let to_bytes = |color: [f32; 4]| color.map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8);
    (to_bytes(diffuse_sum), to_bytes(specular_sum))
}
