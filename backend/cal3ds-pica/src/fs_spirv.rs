// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: Fragment config and SPIR-V fragment shader generator.
//!
//! SPIR-V fragment shaders, written with `rspirv`. They are SPIR-V 1.3, for Vulkan 1.1.
//!
//! - `interface` declares what the shader reads and writes.
//! - `texture` and `proctex` write a function for each texture unit.
//! - `lighting` and `combiner` write the colour.
//! - `module` is what they write with.
//!
//! The combiners work with bytes, which half precision holds exactly: what comes out of one after the rounding is the
//! same byte or, for a product in 2 to 5 out of a hundred pairs of bytes, the one next to it. Depth, indices of tables,
//! coordinates and lighting always have full precision.
//!
//! It differs from the C++ in these points:
//!
//! - A blend between two levels of the procedural texture is written for all four components. In the C++ its type is that
//!   of one, which is no valid SPIR-V. The level after the last one is the last one, where the C++ reads past its table.
//! - A filter of the procedural texture that does not exist gives zero, as in the software renderer. The C++ writes a
//!   value that was never made.
//!
//! As in the C++ and its GLSL generator, whether a table is looked up by the absolute value goes by the light in the slot
//! with the number of the light, not by the light itself. The software renderer takes the light itself.

use crate::fs_config::FsConfig;
use crate::regs::{CompareFunc, DepthBuffering, FogMode, LogicOp, ScissorMode};
use crate::shader_gen::Profile;
use interface::{Interface, member};
use module::{Id, Known, Loaded, Module, V};
use rspirv::spirv::{Capability, ExecutionMode};
use std::cell::OnceCell;

mod combiner;
mod interface;
mod lighting;
mod module;
mod proctex;
#[cfg(test)]
mod tests;
mod texture;

/// `half_combiners`: TEV arithmetic in 16-bit floats. `light_blocks`: branch around lights that do
/// nothing.
///
/// Both belong into the key of a stored shader, beside the config and the profile. What [`FsConfig::needs_glsl`] names is
/// left out.
pub fn fragment(config: &FsConfig, profile: &Profile, half_combiners: bool, light_blocks: bool) -> Vec<u32> {
    let mut config = *config;
    config.apply_profile(profile);
    let module = Module::new();
    let m = &module;
    m.capability(Capability::Shader);
    m.capability(Capability::SampledBuffer);
    let io = Interface::new(m, &config, profile);
    let mut generator = Generator {
        m,
        config: &config,
        io: &io,
        half_combiners,
        light_blocks,
        units: [0; 4],
        lighting_table: OnceCell::new(),
    };
    generator.units = [0, 1, 2, 3].map(|unit| generator.texture_unit(unit));

    let main = m.begin_function(None);
    generator.main();
    m.end_function();
    m.execution_mode(main, ExecutionMode::OriginUpperLeft);
    if !config.framebuffer.depth_from_viewport() {
        m.execution_mode(main, ExecutionMode::DepthReplacing);
    }
    drop(generator);
    drop(io);
    module.finish(main)
}

struct Generator<'m, 'a> {
    m: &'m Module,
    /// With the profile applied.
    config: &'a FsConfig,
    io: &'a Interface<'m>,
    half_combiners: bool,
    light_blocks: bool,
    /// The function of each texture unit.
    units: [Id; 4],
    /// The table with lighting and fog, once the main function has loaded it.
    lighting_table: OnceCell<Loaded<'m>>,
}

impl<'m> Generator<'m, '_> {
    fn main(&self) {
        let (m, framebuffer) = (self.m, &self.config.framebuffer);
        // Do not do any sort of processing if it's obvious we're not going to pass the alpha test.
        if framebuffer.alpha_test_func() == CompareFunc::NEVER {
            return m.kill();
        }
        let depth = self.depth();
        self.scissor();
        if framebuffer.color_unused() {
            // Nobody reads the colour: where the fragment is and how deep is all that is left.
            return m.ret();
        }

        let lights = self.lighting();
        let mut color = m.relaxed(self.half_combiners, || self.combiners(lights));
        self.alpha_test(color);
        match self.config.texture.fog_mode() {
            FogMode::FOG => color = self.fog(color, depth),
            FogMode::GAS => {
                // TODO: gas is not implemented. A transparent pixel takes the place of the colour, because just discarding
                // the pixel causes graphical issues in some MH games.
                log::error!(target: "Render", "Unimplemented gas mode");
                self.io.color.store(m.vec([0.0; 4]));
                return m.ret();
            }
            _ => {}
        }
        let color = m.relaxed(self.half_combiners, || round_to_bytes(color));
        self.io.color.store(match framebuffer.logic_op() {
            LogicOp::CLEAR => m.vec([0.0; 4]),
            LogicOp::SET => m.vec([1.0; 4]),
            // `COPY_INVERTED` needs the format of the framebuffer and is not done.
            // With `NO_OP` the colour has to go, but not necessarily the depth. A fragment shader alone cannot do that, so
            // the mask of the colour does.
            LogicOp::COPY | LogicOp::COPY_INVERTED | LogicOp::NO_OP => color,
            other => {
                log::error!(target: "HW.GPU", "Unhandled logic_op {other:?}");
                color
            }
        });
        m.ret();
    }

    /// The depth as the PICA has it, which is also written if the viewport does not map it.
    fn depth(&self) -> V<'m> {
        let framebuffer = &self.config.framebuffer;
        let Some(output) = self.io.depth else {
            // The depth range of the viewport already applied the depth mapping of the PICA. Not writing depth here lets
            // the host GPU reject hidden fragments before running this shader.
            return self.io.position.load().at(2);
        };
        let depth = if framebuffer.depthmap_enable() == DepthBuffering::W_BUFFERING {
            // With W-buffering the depth is (z / w * scale + offset) * w = z * scale + offset * w, linear in the clip
            // coordinates: the vertex stage works it out at the vertices (`attribute::W_DEPTH`) and it comes here
            // interpolated with perspective, which is the same number without a division for every fragment.
            self.io.w_depth.expect("declared for this").load()
        } else {
            let z_over_w = -self.io.position.load().at(2);
            z_over_w.mul_add(self.uniform(member::DEPTH_SCALE), self.uniform(member::DEPTH_OFFSET))
        };
        output.store(depth);
        depth
    }

    fn scissor(&self) {
        let mode = self.config.framebuffer.scissor_test_mode();
        if mode == ScissorMode::DISABLED {
            return;
        }
        let corner = |x, y| self.m.construct(&[self.uniform(x), self.uniform(y)].map(V::to_float));
        let at = self.io.position.load().xy();
        let after_start = at.ge(corner(member::SCISSOR_X1, member::SCISSOR_Y1));
        let before_end = at.lt(corner(member::SCISSOR_X2, member::SCISSOR_Y2));
        let is_inside = self.m.construct(&[after_start, before_end]).all();
        self.m.kill_if(if mode == ScissorMode::INCLUDE { is_inside.not() } else { is_inside });
    }

    fn alpha_test(&self, color: V<'m>) {
        let func = self.config.framebuffer.alpha_test_func();
        if func == CompareFunc::ALWAYS {
            return;
        }
        let mut alpha = color.at(3) * 255.0;
        if self.half_combiners {
            // The value of a byte may be a little too small in half precision.
            alpha = alpha.round();
        }
        let (alpha, reference) = (alpha.to_int(), self.uniform(member::ALPHATEST_REF));
        // The function says what is kept.
        self.m.kill_if(match func {
            CompareFunc::EQUAL => alpha.ne(reference),
            CompareFunc::NOT_EQUAL => alpha.eq(reference),
            CompareFunc::LESS_THAN => alpha.ge(reference),
            CompareFunc::LESS_THAN_OR_EQUAL => alpha.gt(reference),
            CompareFunc::GREATER_THAN => alpha.le(reference),
            // `GREATER_THAN_OR_EQUAL`. `NEVER` does not come here, and the field has no other values.
            _ => alpha.lt(reference),
        });
    }

    fn fog(&self, color: V<'m>, depth: V<'m>) -> V<'m> {
        let m = self.m;
        let depth = if self.config.texture.fog_flip() { 1.0 - depth } else { depth };
        let position = depth * 128.0;
        let index = position.floor().clamp(0.0, 127.0);
        let at = index.to_int() + self.uniform(member::FOG_LUT_OFFSET);
        let factor = interpolated(self.lighting_table().fetch(at), position - index).saturate();
        m.relaxed(self.half_combiners, || {
            let mixed = self.uniform(member::FOG_COLOR).mix(color.rgb(), factor.repeat(3));
            mixed.shuffle(color, &[0, 1, 2, 6])
        })
    }

    /// Loaded where it is first asked for, so that must not be in a block that others do not come from.
    fn lighting_table(&self) -> Loaded<'m> {
        *self.lighting_table.get_or_init(|| self.io.lighting_table.load())
    }
}

/// An entry of a table has a value and the difference to the next one.
fn interpolated<'m>(entry: V<'m>, part: V<'m>) -> V<'m> {
    let (value, difference) = (entry.at(0), entry.at(1));
    difference.mul_add(part, value)
}
/// Rounds to the nearest 1/255th, unless it is known to hold nothing else already.
fn round_to_bytes(value: V<'_>) -> V<'_> {
    if value.is_rounded() {
        return value;
    }
    ((value * 255.0).round() * (1.0 / 255.0)).noted(Known::Rounded)
}
