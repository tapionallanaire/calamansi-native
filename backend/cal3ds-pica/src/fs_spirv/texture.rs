// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: a function for each texture unit, which gives its colour at the fragment.

use super::Generator;
use super::interface::member;
use super::module::{Id, Image, Level, Ty, V};
use crate::regs::TextureType;

impl<'m> Generator<'m, '_> {
    pub fn texture_unit(&self, unit: usize) -> Id {
        let function = self.m.begin_function(Some(Ty::VEC4));
        self.m.ret_value(self.texture_color(unit));
        self.m.end_function();
        function
    }

    fn texture_color(&self, unit: usize) -> V<'m> {
        let (m, config) = (self.m, &self.config.texture);
        let nothing = || m.vec([0.0; 4]);
        // Only unit 0 respects the type.
        let kind = if unit == 0 { config.texture0_type() } else { TextureType::TEXTURE_2D };
        if unit == 3 {
            return if self.config.proctex.enable() { self.procedural_texture() } else { nothing() };
        }
        if kind == TextureType::DISABLED {
            return nothing();
        }
        if config.own_pixel() >> unit & 1 != 0 {
            // The texture is the colour buffer the draw goes into and the coordinates name the texel the fragment is
            // written to: what the framebuffer holds there, with no texture sampled. The renderer has made sure of both.
            let image = self.io.own_color.expect("declared for this").load();
            return m.relaxed(self.half_combiners, || image.read_here());
        }

        let coord = self.io.texcoords[if unit == 2 && config.texture2_use_coord1() { 1 } else { unit }].load();
        self.border(unit, coord);

        // A texture whose rows go from the top (an ETC1 texture kept in its blocks) has t turned over: one minus t, or of
        // a projected coordinate w minus t. Only the units the configuration names: every other shader is what it was
        // without such textures, as a turn for all of them, by a uniform, cost registers and waves on an Adreno 610 for
        // nothing. (The border is in the coordinates of the game, as it has to be; the derivatives' sizes are the same
        // either way up.)
        let from_top = config.rows_from_top() >> unit & 1 != 0;
        let image = self.io.textures[unit];
        match kind {
            TextureType::TEXTURE_2D => {
                self.plain_texture(unit, image, if from_top { coord.with(1, 1.0 - coord.at(1)) } else { coord })
            }
            TextureType::PROJECTION_2D | TextureType::TEXTURE_CUBE => {
                let image = image.load();
                let w = self.io.texcoord0_w.load();
                let is_projection = kind == TextureType::PROJECTION_2D;
                let t = coord.at(1);
                let coord = m.construct(&[coord.at(0), if is_projection && from_top { w - t } else { t }, w]);
                m.relaxed(self.half_combiners, || {
                    if is_projection { image.sample_projected(coord) } else { image.sample(coord, Level::Implicit) }
                })
            }
            TextureType::SHADOW_2D => self.shadow_map(image, coord),
            other => {
                log::error!(target: "Render", "Unhandled texture type {other:?}");
                nothing()
            }
        }
    }

    /// Returns the border colour where the coordinates are outside, if the host cannot do that.
    fn border(&self, unit: usize, coord: V<'m>) {
        let m = self.m;
        let outside: Vec<_> = (0..2)
            .zip(self.config.texture.border(unit))
            .filter(|(_, is_on)| *is_on)
            .flat_map(|(n, _)| [coord.at(n).lt(0.0), coord.at(n).gt(1.0)])
            .collect();
        if !outside.is_empty() {
            let merge = m.begin_if(m.construct(&outside).any());
            m.ret_value(self.uniform_at(member::BORDER_COLOR, unit));
            m.begin(merge);
        }
    }

    fn plain_texture(&self, unit: usize, image: Image<'m>, coord: V<'m>) -> V<'m> {
        let (m, config) = (self.m, &self.config.texture);
        let image = image.load();
        let level = if config.single_level() >> unit & 1 != 0 {
            // The one level the texture has, whatever the formula below would come to.
            Level::Explicit(m.f32(0.0))
        } else if config.hardware_lod() {
            Level::Biased(self.lod_bias(unit))
        } else {
            // The formula of the PICA for 2D textures. It is the same as the lower limit defined in OpenGL:
            // f(x, y) >= max{m_u, m_v, m_w}
            // (See OpenGL 4.6 spec, 8.14.1 - Scale Factor and Level-of-Detail)
            //
            // The size of the texture comes with the uniforms. Asked of the texture here, it is one more round trip to the
            // GPU's texture unit for every fragment, before the derivatives can even start.
            let texel = coord * self.uniform_at(member::TEXTURE_SIZE, unit).xy();
            let step = texel.derivative_x().abs().max(texel.derivative_y().abs());
            Level::Explicit(step.at(0).max(step.at(1)).log2() + self.lod_bias(unit))
        };
        m.relaxed(self.half_combiners, || image.sample(coord, level))
    }

    /// How much of the light gets to the fragment, from the four texels around it.
    fn shadow_map(&self, image: Image<'m>, coord: V<'m>) -> V<'m> {
        let m = self.m;
        let w = self.io.texcoord0_w.load();
        let coord = if self.config.texture.shadow_texture_orthographic() { coord } else { coord / w.repeat(2) };
        let z = w.abs().min(1.0) * 16777215.0;
        let z = (z.to_int() - self.uniform(member::SHADOW_TEXTURE_BIAS)).max_signed(0).to_uint_bits();

        // The size of the texture and one divided by it are the same for every fragment and come as a uniform: asking the
        // texture is a wait for the texture unit, and dividing by the answer a reciprocal, for each fragment.
        let sizes = self.uniform_at(member::TEXTURE_SIZE, 0);
        let (size, texel_size) = (sizes.xy(), sizes.swizzle(&[2, 3]));
        let place = size.mul_add(coord, -0.5);
        let corner = place.floor();
        let part = place - corner;
        let first = corner.to_int();

        // The four texels around the point are compared, every lit fragment of a scene with shadows does this. They are
        // fetched with one gather instead of one by one: a quarter of the texture lookups. Gathering at the corner the four
        // share returns exactly them, as that corner is half a texel away from where any other four begin.
        let texels = image.load().gather((corner + 1.0) * texel_size);
        let last = size.to_int();
        let light_at = |x: i32, y: i32, component: u32| {
            let place = if (x, y) == (0, 0) { first } else { first + m.ivec2([x, y]) };
            // A texel outside the texture counts as lit. The gather returns what the wrap mode makes of it, which is put
            // aside.
            let is_outside = m.construct(&[place.lt(0), place.ge(last)]).any();
            // 24 bits of depth, and the intensity below.
            let texel = texels.at(component);
            let is_lit_through = texel.shift_right_unsigned(8).le_unsigned(z);
            let intensity = texel.and(255).to_float() * (1.0 / 255.0);
            is_outside.select(m.f32(1.0), is_lit_through.select(m.f32(0.0), intensity))
        };
        let near = m.construct(&[light_at(0, 0, 3), light_at(1, 0, 2)]);
        let far = m.construct(&[light_at(0, 1, 0), light_at(1, 1, 1)]);
        let rows = near.mix(far, part.swizzle(&[1, 1]));
        rows.at(0).mix(rows.at(1), part.at(0)).repeat(4)
    }
}
