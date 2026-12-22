// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: Shader program analysis and command-list repeat (reuse of unchanged render results).
//!
//! Which uniforms and temporaries a shader reads, by walking its code.

use crate::facts::UniformSet;
use crate::regs::RegsInternal;
use crate::shader::{Interpreter, ShaderSetup};

#[derive(Default)]
pub struct ProgramAnalysis {
    _private: (),
}
impl ProgramAnalysis {
    /// Hash of the code that can run from `entry`.
    pub fn runnable_hash(&mut self, setup: &mut ShaderSetup, entry: u32) -> u64 {
        todo!("pica-list-repeat")
    }
    pub fn floats_read(&mut self, setup: &mut ShaderSetup, entry: u32) -> UniformSet {
        todo!("pica-list-repeat")
    }
    pub fn ints_read(&mut self, setup: &mut ShaderSetup, entry: u32) -> u32 {
        todo!("pica-list-repeat")
    }
    /// Uniforms whose value changes the output of this draw, and those of which only the sign of zero
    /// does not matter.
    pub fn floats_that_matter(
        &mut self,
        regs: &RegsInternal,
        setup: &mut ShaderSetup,
        interpreter: &mut Interpreter,
    ) -> (UniformSet, UniformSet) {
        todo!("pica-list-repeat")
    }
    pub fn temporaries_read_first(&mut self, setup: &mut ShaderSetup, entry: u32) -> u32 {
        todo!("pica-list-repeat")
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
