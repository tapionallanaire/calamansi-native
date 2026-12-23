// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: texture unit 3, which makes its texture itself.

use super::interface::member;
use super::module::{Loaded, V};
use super::{Generator, interpolated};
use crate::regs::{ProcTexClamp, ProcTexCombiner, ProcTexFilter, ProcTexShift};

/// What the function of the unit loads and declares only once.
struct Tables<'m> {
    /// Noise, and the maps for colour and alpha.
    maps: Loaded<'m>,
    colors: Loaded<'m>,
}

impl<'m> Generator<'m, '_> {
    pub fn procedural_texture(&self) -> V<'m> {
        let (m, config) = (self.m, &self.config.proctex);
        // Offsets for level 4-7 seem to be hardcoded.
        let [a, b, c, d] = config.lut_offsets;
        let level_offset = m.local_table([a, b, c, d, 0xF0, 0xF8, 0xFC, 0xFE]);
        let noise_tables = config.noise_enable().then(|| {
            (
                m.local_table([0, 4, 10, 8, 4, 9, 7, 12, 5, 15, 13, 14, 11, 15, 2, 11]),
                m.local_table([10, 2, 15, 8, 0, 7, 4, 5, 5, 13, 2, 6, 13, 9, 3, 14]),
            )
        });
        let tables = Tables { maps: self.io.proctex_maps.load(), colors: self.io.proctex_colors.load() };

        let coord = self.io.texcoords.get(config.coord() as usize).unwrap_or_else(|| {
            log::error!(target: "Render", "Unexpected proctex.coord >= 3");
            &self.io.texcoords[0]
        });
        let mut uv = coord.load().abs();
        let level = self.level(uv);

        // Get shift offset before noise generation.
        let u_shift = self.shift(uv.at(1), config.u_shift(), config.u_clamp());
        let v_shift = self.shift(uv.at(0), config.v_shift(), config.v_clamp());
        if let Some((first, second)) = noise_tables {
            let noise = self.noise(&tables, &first, &second, uv);
            uv = (uv + self.uniform(member::PROCTEX_NOISE_A) * noise).abs();
        }
        let u = self.clamp(uv.at(0) + u_shift, config.u_clamp());
        let v = self.clamp(uv.at(1) + v_shift, config.v_clamp());

        let at = self.combine_and_map(&tables, config.color_combiner(), u, v, member::PROCTEX_COLOR_MAP_OFFSET);
        let color = |level| self.color(&tables, at, level_offset(level), level);
        let color = match config.lut_filter() {
            ProcTexFilter::NEAREST | ProcTexFilter::LINEAR => color(m.i32(0)),
            ProcTexFilter::NEAREST_MIPMAP_NEAREST | ProcTexFilter::LINEAR_MIPMAP_NEAREST => {
                color(level.round().to_int())
            }
            ProcTexFilter::NEAREST_MIPMAP_LINEAR | ProcTexFilter::LINEAR_MIPMAP_LINEAR => {
                let whole = level.to_int();
                // There is none after level 7, and nothing of it is taken.
                let next = whole.lt(7).select(whole + 1, whole);
                color(whole).mix(color(next), level.fract().repeat(4))
            }
            other => {
                log::error!(target: "Render", "Unknown proctex filter {other:?}");
                m.vec([0.0; 4])
            }
        };
        if !config.separate_alpha() {
            return color;
        }
        // Alpha then skips the table of colours and is what the map gives.
        color.with(3, self.combine_and_map(&tables, config.alpha_combiner(), u, v, member::PROCTEX_ALPHA_MAP_OFFSET))
    }

    /// The level of detail.
    ///
    /// This formula is the same as the upper limit defined in OpenGL: f(x, y) <= m_u + m_v + m_w
    /// (See OpenGL 4.6 spec, 8.14.1 - Scale Factor and Level-of-Detail)
    /// It is different from the one normal 2D textures use.
    fn level(&self, uv: V<'m>) -> V<'m> {
        let config = &self.config.proctex;
        let step = uv.derivative_x().abs().max(uv.derivative_y().abs());
        // Unlike with a normal texture, the bias is inside of the logarithm.
        let bias = self.uniform(member::PROCTEX_BIAS);
        let scale = (self.m.f32(config.lut_width as f32) * bias).abs();
        let level = (scale * (step.at(0) + step.at(1))).log2();
        let level = bias.eq(0.0).select(self.m.f32(0.0), level);
        level.clamp(f32::from(config.lod_min), f32::from(config.lod_max).min(7.0))
    }

    /// How far a coordinate is moved, by the other one.
    fn shift(&self, other: V<'m>, mode: ProcTexShift, clamp: ProcTexClamp) -> V<'m> {
        let offset = if clamp == ProcTexClamp::MIRRORED_REPEAT { 1.0 } else { 0.5 };
        let whole = || other.to_int();
        let row = match mode {
            ProcTexShift::NONE => return self.m.f32(0.0),
            ProcTexShift::ODD => whole(),
            ProcTexShift::EVEN => whole() + 1,
            other => {
                log::error!(target: "Render", "Unknown shift mode {other:?}");
                return self.m.f32(0.0);
            }
        };
        (row / 2).modulo(2).to_float() * offset
    }

    fn clamp(&self, coord: V<'m>, mode: ProcTexClamp) -> V<'m> {
        let (zero, one) = (self.m.f32(0.0), self.m.f32(1.0));
        match mode {
            ProcTexClamp::TO_ZERO => coord.gt(1.0).select(zero, coord),
            ProcTexClamp::TO_EDGE => coord.min(1.0),
            ProcTexClamp::SYMMETRICAL_REPEAT => coord.fract(),
            ProcTexClamp::MIRRORED_REPEAT => {
                let part = coord.fract();
                coord.to_int().modulo(2).eq(0).select(part, 1.0 - part)
            }
            ProcTexClamp::PULSE => coord.gt(0.5).select(one, zero),
            other => {
                log::error!(target: "Render", "Unknown clamp mode {other:?}");
                coord.min(1.0)
            }
        }
    }

    fn combine_and_map(
        &self,
        tables: &Tables<'m>,
        combiner: ProcTexCombiner,
        u: V<'m>,
        v: V<'m>,
        map: super::interface::Member,
    ) -> V<'m> {
        let squares = || u.mul_add(u, v * v);
        let value = match combiner {
            ProcTexCombiner::U => u,
            ProcTexCombiner::U2 => u * u,
            ProcTexCombiner::V => v,
            ProcTexCombiner::V2 => v * v,
            ProcTexCombiner::ADD => (u + v) * 0.5,
            ProcTexCombiner::ADD2 => squares() * 0.5,
            ProcTexCombiner::SQRT_ADD2 => squares().sqrt().min(1.0),
            ProcTexCombiner::MIN => u.min(v),
            ProcTexCombiner::MAX => u.max(v),
            ProcTexCombiner::R_MAX => ((u + v).mul_add(0.5, squares().sqrt()) * 0.5).min(1.0),
            other => {
                log::error!(target: "Render", "Unknown combiner {other:?}");
                self.m.f32(0.0)
            }
        };
        self.map(tables, map, value)
    }

    /// For NoiseLUT/ColorMap/AlphaMap, coord=0.0 is lut[0], coord=127.0/128.0 is lut[127] and coord=1.0 is
    /// lut[127]+lut_diff[127]. For other indices, the result is interpolated using value entries and difference entries.
    fn map(&self, tables: &Tables<'m>, map: super::interface::Member, coord: V<'m>) -> V<'m> {
        let coord = coord * 128.0;
        let index = coord.floor().clamp(0.0, 127.0);
        let entry = tables.maps.fetch(index.to_int() + self.uniform(map));
        interpolated(entry, coord - index).clamp(0.0, 1.0)
    }

    /// A colour of one level.
    fn color(&self, tables: &Tables<'m>, at: V<'m>, offset: V<'m>, level: V<'m>) -> V<'m> {
        let config = &self.config.proctex;
        // coord=0.0 is lut[offset] and coord=1.0 is lut[offset+width-1].
        let width = self.m.i32(config.lut_width).shift_right_signed(level);
        let at = at * (width - 1).to_float();
        let table = self.uniform(member::PROCTEX_LUT_OFFSET);
        match config.lut_filter() {
            ProcTexFilter::LINEAR | ProcTexFilter::LINEAR_MIPMAP_LINEAR | ProcTexFilter::LINEAR_MIPMAP_NEAREST => {
                let index = at.to_int() + offset;
                let value = tables.colors.fetch(index + table);
                let difference = tables.colors.fetch(index + self.uniform(member::PROCTEX_DIFF_LUT_OFFSET));
                value + difference * at.fract()
            }
            _ => tables.colors.fetch((at + offset.to_float()).round().to_int() + table),
        }
    }

    // The console's noise is random numbers at the corners of a grid, and between them a blend by a table.

    fn noise(
        &self,
        tables: &Tables<'m>,
        first: &impl Fn(V<'m>) -> V<'m>,
        second: &impl Fn(V<'m>) -> V<'m>,
        uv: V<'m>,
    ) -> V<'m> {
        let m = self.m;
        let random_1d = |v: V<'m>| ((v.modulo(9) + 2) * 3).and(0xF).xor(first((v / 9).and(0xF)));
        let random_2d = |point: V<'m>| {
            let u = random_1d(point.at(0).to_int());
            let v = random_1d(point.at(1).to_int());
            let v = v + u.and(3).eq(1).select(m.i32(4), m.i32(0));
            let v = v.xor(u.and(1) * 6);
            let v = (v + (u + 10)).and(0xF);
            v.xor(second(u)).to_float().mul_add(2.0 / 15.0, -1.0)
        };

        let frequency = self.uniform(member::PROCTEX_NOISE_F) * 9.0;
        let grid = frequency * (uv + self.uniform(member::PROCTEX_NOISE_P)).abs();
        let point = grid.floor();
        let part = grid - point;
        let (x, y) = (part.at(0), part.at(1));
        let along = x + y;
        let corner = |x, y| random_2d(if (x, y) == (0.0, 0.0) { point } else { point + m.vec([x, y]) });
        let g0 = corner(0.0, 0.0) * along;
        let g1 = corner(1.0, 0.0) * (along - 1.0);
        let g2 = corner(0.0, 1.0) * (along - 1.0);
        let g3 = corner(1.0, 1.0) * (along - 2.0);
        let x_part = self.map(tables, member::PROCTEX_NOISE_LUT_OFFSET, x);
        let y_part = self.map(tables, member::PROCTEX_NOISE_LUT_OFFSET, y);
        g0.mix(g1, x_part).mix(g2.mix(g3, x_part), y_part)
    }
}
