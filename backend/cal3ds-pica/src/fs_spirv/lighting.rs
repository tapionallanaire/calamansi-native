// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: the lights of a fragment.

use super::interface::{Basis, LightMember};
use super::module::{Id, Known, V};
use super::{Generator, interpolated};
use crate::fs_config::{Flat, Light, LightingFsConfig, Lut};
use crate::regs::{LightingBumpMode, LightingConfig, LightingLutInput, LightingSampler};
use cal3ds_common::logging::Experiment;

/// The two colours that lighting gives to the combiners.
#[derive(Clone, Copy)]
pub struct Lights<'m> {
    /// Diffuse and ambient light.
    pub primary: V<'m>,
    /// Highlights.
    pub secondary: V<'m>,
}

/// The surface at the fragment, as the view sees it.
struct Surface<'m> {
    normal: V<'m>,
    tangent: V<'m>,
    view: V<'m>,
}
/// One light at the fragment.
struct Incidence<'m> {
    /// Towards the light, of length one.
    to_light: V<'m>,
    /// The sum of the directions to the viewer and to the light. Not normalized.
    half: V<'m>,
    spot_direction: V<'m>,
}
/// A block that is skipped at some fragments.
struct Block<'m> {
    head: Id,
    body: Id,
    merge: Id,
    /// The sums as they are where it is skipped.
    before: Lights<'m>,
}

impl<'m> Generator<'m, '_> {
    pub fn lighting(&self) -> Lights<'m> {
        let (m, config) = (self.m, &self.config.lighting);
        if !config.enable() {
            // Both colours stay zero, which the combiner stages that take them then know.
            let zero = m.vec([0.0; 4]).noted(Known::Zero);
            return Lights { primary: zero, secondary: zero };
        }
        if Experiment::SkipLightingMath.on() {
            return Lights { primary: m.vec([0.5, 0.5, 0.5, 1.0]), secondary: m.vec([0.0, 0.0, 0.0, 1.0]) };
        }
        // The block of a light must not be the first to load the tables, which the lights after it could not use from
        // there.
        if self.light_blocks {
            self.lighting_table();
        }

        let surface = self.surface();
        let shadow = if config.enable_shadow() {
            let shadow = self.sample_unit(config.shadow_selector() as usize);
            if config.shadow_invert() { 1.0 - shadow } else { shadow }
        } else {
            m.vec([1.0; 4])
        };

        let black = m.vec([0.0, 0.0, 0.0, 1.0]);
        let mut sums = Lights { primary: black, secondary: black };
        for slot in 0..config.src_num() {
            sums = self.add_light(slot, &surface, shadow, sums);
        }

        // The shadow goes into the alpha components as the fresnel term does.
        if config.shadow_alpha() {
            let factor = m.construct(&[m.vec([1.0; 3]), shadow.at(3)]);
            if config.enable_primary_alpha() {
                sums.primary = sums.primary * factor;
            }
            if config.enable_secondary_alpha() {
                sums.secondary = sums.secondary * factor;
            }
        }
        let ambient = m.construct(&[self.uniform(super::member::GLOBAL_AMBIENT), m.f32(0.0)]);
        Lights { primary: (sums.primary + ambient).saturate(), secondary: sums.secondary.saturate() }
    }

    /// Normal and tangent, with the bump map in them.
    fn surface(&self) -> Surface<'m> {
        let (m, config) = (self.m, &self.config.lighting);
        let bump_map = || self.sample_unit(config.bump_selector() as usize).rgb() * 2.0 - 1.0;
        // Without a bump map both are unit vectors of the surface. A map changes one of them, and the other stays one.
        let (mut normal, mut tangent) = (m.vec([0.0, 0.0, 1.0]), m.vec([1.0, 0.0, 0.0]));
        match config.bump_mode() {
            LightingBumpMode::NORMAL_MAP => {
                normal = bump_map();
                // z is worked out again if 'renorm' is enabled, which is more precise.
                if config.bump_renorm() {
                    let (x, y) = (normal.at(0), normal.at(1));
                    let z = (1.0 - x.mul_add(x, y * y)).max(0.0).sqrt();
                    normal = m.construct(&[x, y, z]);
                }
            }
            // Mathematically, z of the tangent does not matter for what comes, which is also confirmed on a 3DS. So it is
            // not worked out again even if 'renorm' is enabled.
            LightingBumpMode::TANGENT_MAP => tangent = bump_map(),
            _ => {}
        }

        let (normal, tangent) = match self.io.basis {
            Basis::Vectors(base_normal, base_tangent) => {
                self.turn_by_basis(base_normal.load().normalize(), base_tangent.load(), normal, tangent)
            }
            _ => {
                let quaternion = self.quaternion().normalize();
                (rotate(quaternion, normal), rotate(quaternion, tangent))
            }
        };
        Surface { normal, tangent, view: self.io.view.load() }
    }
    fn turn_by_basis(&self, base_normal: V<'m>, given_tangent: V<'m>, normal: V<'m>, tangent: V<'m>) -> (V<'m>, V<'m>) {
        let m = self.m;
        let mode = self.config.lighting.bump_mode();
        if !matches!(mode, LightingBumpMode::NORMAL_MAP | LightingBumpMode::TANGENT_MAP) {
            return (base_normal, given_tangent.normalize());
        }
        // The two were interpolated each on its own, so the tangent is made orthogonal again. If nothing is left of it,
        // it stays as it was.
        let across = given_tangent - base_normal * given_tangent.dot(base_normal);
        let length2 = across.dot(across);
        let is_left = length2.gt(0.0);
        let across = across * is_left.select(length2, m.f32(1.0)).inverse_sqrt();
        let base_tangent = is_left.repeat(3).select(across, given_tangent.normalize());
        let base_bitangent = base_normal.cross(base_tangent);
        let turn = |v: V<'m>| base_tangent * v.at(0) + base_bitangent * v.at(1) + base_normal * v.at(2);
        if mode == LightingBumpMode::NORMAL_MAP { (turn(normal), base_tangent) } else { (base_normal, turn(tangent)) }
    }
    fn quaternion(&self) -> V<'m> {
        match self.io.basis {
            Basis::Quaternion(quaternion) => quaternion.load(),
            Basis::Corners(corners, place) => {
                let first = corners.load(0);
                let place = place.load();
                let corner = |n: u32| {
                    let quaternion = corners.load(n as i32);
                    let is_opposite = first.dot(quaternion).lt(0.0).repeat(4);
                    is_opposite.select(-quaternion, quaternion) * place.at(n)
                };
                first * place.at(0) + (corner(1) + corner(2))
            }
            Basis::Vectors(..) => unreachable!("these are no quaternion"),
        }
    }

    /// Adds the light in a slot.
    fn add_light(&self, slot: u32, surface: &Surface<'m>, shadow: V<'m>, mut sums: Lights<'m>) -> Lights<'m> {
        let (m, config) = (self.m, &self.config.lighting);
        let light = config.light(slot as usize);
        let member = |member| self.light(light.num(), member);
        let zero = || m.f32(0.0);
        let one = || m.f32(1.0);
        let look_up = |lut, incidence: &Incidence<'m>| self.shared_table(lut, light, surface, incidence);

        let position = member(LightMember::Position);
        let (to_light, distance) = if light.directional() {
            // The direction to a directional light and its distance are the same for every fragment. They come worked out.
            (position, member(LightMember::Distance))
        } else {
            let to_light = position + surface.view;
            (to_light.normalize(), to_light.length())
        };
        let incidence = Incidence {
            to_light,
            half: surface.view.normalize() + to_light,
            spot_direction: member(LightMember::SpotDirection),
        };
        let cosine = to_light.dot(surface.normal);
        let cosine = if light.two_sided_diffuse() { cosine.abs() } else { cosine.max(0.0) };

        // A term whose colour is black adds nothing: it is left out, with what only feeds it.
        let (has_specular_0, has_specular_1) = (!light.specular_0_zero(), !light.specular_1_zero());
        let (has_diffuse, has_ambient) = (!light.diffuse_zero(), !light.ambient_zero());
        let has_primary = has_diffuse || has_ambient;
        let has_secondary = has_specular_0 || has_specular_1;
        let is_used = has_primary || has_secondary;

        // Whether an attenuation of the light comes out of a table, and so can be zero.
        let mut is_attenuated = false;
        let mut attenuation = one();
        if is_used && light.dist_atten_enable() {
            is_attenuated = true;
            let at = member(LightMember::DistanceScale).mul_add(distance, member(LightMember::DistanceBias));
            let table = LightingSampler::distance_attenuation(light.num());
            attenuation = self.look_up_unsigned(table, at.clamp(0.0, 1.0));
        }

        // Only the last of the slots applies the fresnel factor.
        if slot == config.src_num() - 1 && config.uses(Lut::Fr) {
            let fresnel = look_up(Lut::Fr, &incidence);
            if config.enable_primary_alpha() {
                sums.primary = sums.primary.with(3, fresnel);
            }
            if config.enable_secondary_alpha() {
                sums.secondary = sums.secondary.with(3, fresnel);
            }
        }

        if is_used && light.spot_atten_enable() && config.uses(Lut::Sp) {
            let lut = config.lut(Lut::Sp);
            let spot = if light.spot_one() {
                m.f32(lut.scale())
            } else {
                is_attenuated = true;
                let table = LightingSampler::spotlight_attenuation(light.num());
                m.f32(lut.scale()) * self.table(table, lut.input(), lut.abs_input(), light, surface, &incidence)
            };
            // Both attenuations scale every term of the light: they are multiplied with each other once, as scalars,
            // instead of each with the three components of both sums.
            attenuation = attenuation * spot;
        }

        // Where the attenuation is zero the light adds zero to both sums, and so it does where it faces away from the
        // surface if it has no ambient part and its highlights go by the same sign. The rest of the light is in a block of
        // its own that such pixels skip: the tables it looks up are not fetched for them, and a GPU that runs more pixels
        // at once the fewer values a shader holds (Adreno) holds one light's at a time, not those of all lights side by
        // side as its compiler orders them otherwise. (Not zero or not a number: what the terms come to then is left to
        // them.) It is worth a branch only where a table is looked up in the block.
        let facing_scales_all = !has_ambient && (!has_secondary || config.clamp_highlights());
        let looks_up = |luts: &[Lut]| luts.iter().any(|&lut| config.uses(lut) && config.lut(lut).flat().is_none());
        let block_looks_up =
            has_specular_0 && looks_up(&[Lut::D0]) || has_specular_1 && looks_up(&[Lut::D1, Lut::Rr, Lut::Rg, Lut::Rb]);
        let block =
            (self.light_blocks && is_used && block_looks_up && (facing_scales_all || is_attenuated)).then(|| {
                let adds = if facing_scales_all { attenuation * cosine } else { attenuation }.ne(0.0);
                let block = Block { head: m.label(), body: m.label(), merge: m.label(), before: sums };
                m.branch(block.head);
                m.begin(block.head);
                m.branch_if(adds, block.body, block.merge);
                m.begin(block.body);
                block
            });

        let has_factor_0 = light.geometric_factor_0() && has_specular_0;
        let has_factor_1 = light.geometric_factor_1() && has_specular_1;
        let geometric_factor = (has_factor_0 || has_factor_1).then(|| {
            let length2 = incidence.half.dot(incidence.half);
            length2.eq(0.0).select(zero(), (cosine / length2).min(1.0))
        });

        let mut specular = None;
        if has_specular_0 {
            let factor = if config.uses(Lut::D0) { look_up(Lut::D0, &incidence) } else { one() };
            let mut term = member(LightMember::Specular0) * factor;
            if let Some(factor) = geometric_factor.filter(|_| has_factor_0) {
                term = term * factor;
            }
            specular = Some(term);
        }
        if has_specular_1 {
            let red = if config.uses(Lut::Rr) { look_up(Lut::Rr, &incidence) } else { one() };
            // Green and blue are as red without tables of their own.
            let [green, blue] =
                [Lut::Rg, Lut::Rb].map(|lut| if config.uses(lut) { look_up(lut, &incidence) } else { red });
            let factor = if config.uses(Lut::D1) { look_up(Lut::D1, &incidence) } else { one() };
            let mut term = m.construct(&[red, green, blue]) * factor * member(LightMember::Specular1);
            if let Some(factor) = geometric_factor.filter(|_| has_factor_1) {
                term = term * factor;
            }
            specular = Some(specular.map_or(term, |first| first + term));
        }

        let has_shadow = |is_on| is_on && light.shadow_enable();
        let padded = |rgb: V<'m>| m.construct(&[rgb, zero()]);
        if has_primary {
            // The shadow only attenuates diffuse light, not the ambient light.
            let diffuse = has_diffuse.then(|| {
                let diffuse = member(LightMember::Diffuse) * cosine;
                if has_shadow(config.shadow_primary()) { diffuse * shadow.rgb() } else { diffuse }
            });
            let ambient = has_ambient.then(|| member(LightMember::Ambient));
            let both = match (diffuse, ambient) {
                (Some(diffuse), Some(ambient)) => diffuse + ambient,
                (one, other) => one.or(other).expect("one of them"),
            };
            sums.primary = sums.primary + padded(both * attenuation);
        }
        if let Some(specular) = specular {
            // If enabled, there are no highlights where the light does not reach the surface.
            let highlights = if config.clamp_highlights() { cosine.sign() } else { one() };
            let mut specular = specular * (highlights * attenuation);
            if has_shadow(config.shadow_secondary()) {
                specular = specular * shadow.rgb();
            }
            sums.secondary = sums.secondary + padded(specular);
        }

        if let Some(Block { head, body, merge, before }) = block {
            m.branch(merge);
            m.begin(merge);
            if has_primary {
                sums.primary = m.phi([(sums.primary, body), (before.primary, head)]);
            }
            if has_secondary {
                sums.secondary = m.phi([(sums.secondary, body), (before.secondary, head)]);
            }
        }
        sums
    }

    /// The value of a table that the lights share, times its scale.
    fn shared_table(&self, lut: Lut, light: Light, surface: &Surface<'m>, incidence: &Incidence<'m>) -> V<'m> {
        let config = self.config.lighting.lut(lut);
        match config.flat() {
            Some(Flat::Zero) => self.m.f32(0.0),
            Some(Flat::One) => self.m.f32(config.scale()),
            None => {
                let value = self.table(lut.sampler(), config.input(), config.abs_input(), light, surface, incidence);
                self.m.f32(config.scale()) * value
            }
        }
    }
    fn table(
        &self,
        table: LightingSampler,
        input: LightingLutInput,
        is_absolute: bool,
        light: Light,
        surface: &Surface<'m>,
        incidence: &Incidence<'m>,
    ) -> V<'m> {
        let config: &LightingFsConfig = &self.config.lighting;
        let (normal, half) = (surface.normal, || incidence.half.normalize());
        let at = match input {
            LightingLutInput::NH => normal.dot(half()),
            LightingLutInput::VH => surface.view.normalize().dot(half()),
            LightingLutInput::NV => normal.dot(surface.view.normalize()),
            LightingLutInput::LN => incidence.to_light.dot(normal),
            LightingLutInput::SP => incidence.to_light.dot(incidence.spot_direction),
            // Only this configuration has it.
            LightingLutInput::CP if config.config() == LightingConfig::CONFIG7 => {
                // Even if the normal vector is modified by the normal map, and so is not the normal of the tangent plane
                // any more, the half angle vector is still projected with the modified normal vector.
                let half = half();
                let projected = half - normal * normal.dot(half);
                // The projection is confirmed not normalized before the dot product. The result is in fact not cos(phi) as
                // the name suggests.
                projected.dot(surface.tangent)
            }
            LightingLutInput::CP => self.m.f32(0.0),
            other => {
                log::error!(target: "HW.GPU", "Unknown lighting LUT input {other:?}");
                self.m.f32(0.0)
            }
        };
        if !is_absolute {
            return self.look_up_signed(table, at);
        }
        // The slot with the number of the light, as in the C++. See the top of `fs_spirv.rs`.
        let is_two_sided = config.light(light.num() as usize).two_sided_diffuse();
        self.look_up_unsigned(table, if is_two_sided { at.abs() } else { at.max(0.0) })
    }

    /// `at` is 0 to 1.
    fn look_up_unsigned(&self, table: LightingSampler, at: V<'m>) -> V<'m> {
        let index = (at * 256.0).floor().clamp(0.0, 255.0).to_int();
        self.look_up(table, index, at.mul_add(256.0, -index.to_float()))
    }
    /// `at` is -1 to 1. The second half of the table is for the negative ones.
    fn look_up_signed(&self, table: LightingSampler, at: V<'m>) -> V<'m> {
        let index = (at * 128.0).floor().clamp(-128.0, 127.0).to_int();
        let part = at.mul_add(128.0, -index.to_float());
        let half = index.lt(0).select(self.m.i32(256), self.m.i32(0));
        self.look_up(table, index + half, part)
    }
    fn look_up(&self, table: LightingSampler, index: V<'m>, part: V<'m>) -> V<'m> {
        let entry = self.lighting_table().fetch(self.lighting_lut_offset(table.0) + index);
        interpolated(entry, part)
    }
}

/// Turns the vector `v` by the quaternion `q`.
fn rotate<'m>(q: V<'m>, v: V<'m>) -> V<'m> {
    let xyz = q.rgb();
    v + xyz.cross(xyz.cross(v) + v * q.at(3)) * 2.0
}
