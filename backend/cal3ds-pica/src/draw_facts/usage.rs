// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-draw-facts`: what of the texture units and lights that are on a draw goes by
//! (`texture_usage_policy.h`, `used_of_light.h`).

use crate::core::UsedOfLight;
use crate::regs::{
    LightColor, LightingBumpMode, LightingLutInput, LightingRegs, LightingSampler, RegsInternal, TevOperation,
    TevSource, TevStageConfig, TextureType,
};

/// Operands that an operation takes. All of them for one that is not known.
fn operands(op: TevOperation) -> usize {
    match op {
        TevOperation::REPLACE => 1,
        TevOperation::MODULATE
        | TevOperation::ADD
        | TevOperation::ADD_SIGNED
        | TevOperation::SUBTRACT
        | TevOperation::DOT3_RGB
        | TevOperation::DOT3_RGBA => 2,
        _ => 3,
    }
}
/// The sources of a stage for colour and for alpha, with how many of them it takes.
fn sources(stage: &TevStageConfig) -> [([TevSource; 3], usize); 2] {
    [
        ([stage.color_source1(), stage.color_source2(), stage.color_source3()], operands(stage.color_op())),
        ([stage.alpha_source1(), stage.alpha_source2(), stage.alpha_source3()], operands(stage.alpha_op())),
    ]
}

/// Bit per texture unit (0 to 2) that is on and that the TEV stages, the bump map or the shadow read.
///
/// Some titles leave a unit on that nobody reads: the sky of Dragon Quest XI has unit 0 on the colour buffer it is drawn
/// into, while its stages only take colours. Taken for a read, that would have the renderer copy the target, end the
/// render pass and believe that the picture depends on what it held.
pub fn sampled_units(regs: &RegsInternal) -> u32 {
    let main = regs.texturing.main_config();
    let enabled =
        u32::from(main.texture0_enable() && regs.texturing.texture0().texture_type() != TextureType::DISABLED)
            | u32::from(main.texture1_enable()) << 1
            | u32::from(main.texture2_enable()) << 2;
    if enabled == 0 {
        return 0;
    }

    let mut read = 0;
    for (sources, taken) in regs.texturing.tev_stages().into_iter().flat_map(sources) {
        for source in &sources[..taken] {
            read |= match *source {
                TevSource::TEXTURE0 => 1,
                TevSource::TEXTURE1 => 2,
                TevSource::TEXTURE2 => 4,
                _ => 0,
            };
        }
    }
    if !regs.lighting.disable() {
        // A selector of 3 is the procedural texture, whose bit the units that are on do not have.
        let config = regs.lighting.config0();
        if matches!(config.bump_mode(), LightingBumpMode::NORMAL_MAP | LightingBumpMode::TANGENT_MAP) {
            read |= 1 << config.bump_selector();
        }
        if config.enable_shadow() {
            read |= 1 << config.shadow_selector();
        }
    }
    enabled & read
}

/// Whether a TEV stage reads what the lights make. Draws that leave the lighting on from a pass before and combine only
/// other colours are not lit at all.
pub fn uses_fragment_lighting(regs: &RegsInternal) -> bool {
    let is_light = |source| matches!(source, TevSource::PRIMARY_FRAGMENT_COLOR | TevSource::SECONDARY_FRAGMENT_COLOR);
    !regs.lighting.disable()
        && regs.texturing.tev_stages().into_iter().enumerate().any(|(index, stage)| {
            sources(stage).into_iter().any(|(sources, taken)| {
                // The first stage has none before it. The hardware takes its third source instead.
                let resolve = |source| if index == 0 && source == TevSource::PREVIOUS { sources[2] } else { source };
                sources[..taken].iter().any(|&source| is_light(resolve(source)))
            })
        })
}

/// Whether a stage names the colour that comes from the vertices, taken or not.
pub(super) fn names_vertex_colour(regs: &RegsInternal) -> bool {
    let mut all = regs.texturing.tev_stages().into_iter().flat_map(sources);
    all.any(|(sources, _)| sources.contains(&TevSource::PRIMARY_COLOR))
}

/// What a draw's fragments go by of the light in a slot. The rest of what its registers hold was left there by other
/// draws. (Monster Hunter has lighting on for the Fresnel table alone, which it looks up by the view, with one light that
/// is black: where that points to nobody has set.)
pub fn used_of_light(regs: &LightingRegs, slot: u32) -> UsedOfLight {
    let light = regs.light_enable().num(slot);
    let source = &regs.light()[light as usize];
    let (config, config1, input) = (regs.config0(), regs.config1(), regs.lut_input());
    let is_black = |colour: &LightColor| (colour.r(), colour.g(), colour.b()) == (0, 0, 0);
    let black =
        [source.specular_0(), source.specular_1(), source.diffuse(), source.ambient()].into_iter().all(is_black);
    let has = |sampler| config.config().supports(sampler);
    // The last light is also what the Fresnel table is looked up by, if by a light at all.
    let fresnel = slot == regs.max_light_index()
        && !config1.disable_lut_fr()
        && has(LightingSampler::FRESNEL)
        && (config.enable_primary_alpha() || config.enable_secondary_alpha())
        && input.fr() != LightingLutInput::NV;
    if black && !fresnel {
        return UsedOfLight::default();
    }
    let by_spot = [
        (config1.disable_lut_d0(), input.d0()),
        (config1.disable_lut_d1(), input.d1()),
        (config1.disable_lut_fr(), input.fr()),
        (config1.disable_lut_rr(), input.rr()),
        (config1.disable_lut_rg(), input.rg()),
        (config1.disable_lut_rb(), input.rb()),
    ]
    .contains(&(false, LightingLutInput::SP));
    UsedOfLight {
        vector: true,
        spot: by_spot || !regs.is_spot_atten_disabled(light) && has(LightingSampler::SPOTLIGHT_ATTENUATION),
        distance: !regs.is_dist_atten_disabled(light),
    }
}
