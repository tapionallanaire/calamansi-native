// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-exec`: Shader units: setup, uniforms, interpreter, vertex loader, geometry pipeline, primitive assembly.
//!
//! Shader programs and their interpreter, vertex loading, primitive assembly and the geometry pipeline.

use crate::F24;
use crate::regs::ShaderRegs;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::{State, StateError, StateReader, StateWriter};

pub mod bytecode;
mod geometry_pipeline;
mod interpreter;
mod primitives;
mod setup;
#[cfg(test)]
mod tests;
mod vertex_loader;

pub use geometry_pipeline::GeometryPipeline;
pub use interpreter::{Interpreter, TraceStep};
pub use primitives::{OutputVertex, PrimitiveAssembler};
pub use setup::{Reached, ShaderSetup};
pub use vertex_loader::VertexLoader;

/// Words of program and of swizzle memory.
pub const PROGRAM_WORDS: usize = 4096;
pub type FloatUniforms = [[F24; 4]; 96];
pub type AttributeBuffer = [[F24; 4]; 16];

/// Offsets are used by the JIT.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C, align(16))]
pub struct Uniforms {
    pub f: FloatUniforms,
    /// 0 or 1.
    pub b: [u8; 16],
    pub i: [[u8; 4]; 4],
}

/// Registers of a running shader. The JIT reads and writes it by offset.
///
/// A geometry shader's outputs have two banks. When it emits several vertices and leaves an output unwritten between
/// two of them, the output has the value of two emits ago, so the GPU seems to switch between banks at each emit.
/// This was verified on hardware, and M2's games such as 3D Thunder Blade, which have malformed shaders, need it.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C, align(16))]
pub struct ShaderUnit {
    pub input: AttributeBuffer,
    pub temporary: AttributeBuffer,
    pub output: [AttributeBuffer; 2],
    /// a0.x, a0.y and the loop counter aL.
    pub address: [i32; 3],
    /// Condition codes, 0 or 1.
    pub condition: [u8; 2],
    pub output_bank: u8,
    padding: u8,
}

/// What a geometry shader's `emit` and `setemit` do.
pub trait Emitter {
    fn set(&mut self, vertex: u8, primitive: bool, winding: bool);
    fn emit(&mut self, output: &AttributeBuffer);
}

/// Runs programs: the interpreter here, or the JIT.
///
/// One engine serves the vertex and the geometry shader in turns, so what belongs to a program is kept in its setup:
/// `entry` and `cached_shader`.
pub trait ShaderEngine: Send {
    /// Before a run of vertices with one program. Sets [`ShaderSetup::entry`].
    fn prepare(&mut self, setup: &mut ShaderSetup, entry: u32);
    /// The same for a batch too small to hold the caller up for. `false` if the shader is not ready: the engine gets
    /// it ready in the background, and the caller runs this batch with the [`Interpreter`]. Sets
    /// [`ShaderSetup::entry`] in any case.
    fn prepare_if_ready(&mut self, setup: &mut ShaderSetup, entry: u32) -> bool {
        self.prepare(setup, entry);
        true
    }
    fn run(&self, setup: &ShaderSetup, unit: &mut ShaderUnit, emitter: Option<&mut dyn Emitter>);
}
/// The JIT if it is wanted and the host has one.
pub fn engine(jit: bool) -> Box<dyn ShaderEngine> {
    if jit && let Some(engine) = crate::shader_jit::JitEngine::new() {
        return Box::new(engine);
    }
    Box::new(Interpreter)
}

impl Default for ShaderUnit {
    fn default() -> Self {
        Self::zeroed()
    }
}
impl ShaderUnit {
    /// Attributes to the registers that the configuration gives them. The other registers stay as they are.
    pub fn load_input(&mut self, config: &ShaderRegs, input: &AttributeBuffer) {
        for (attribute, value) in input.iter().enumerate().take(config.max_input_attribute_index() as usize + 1) {
            self.input[config.register_for_attribute(attribute)] = *value;
        }
    }
    /// The outputs that the mask names, one after the other, and zeroes behind them.
    pub fn output(&self, config: &ShaderRegs) -> AttributeBuffer {
        let mut buffer = AttributeBuffer::zeroed();
        pack_outputs(&self.output[self.bank()], config.output_mask(), &mut buffer);
        buffer
    }
    /// Index of the current bank in `output`.
    pub fn bank(&self) -> usize {
        usize::from(self.output_bank & 1)
    }
    pub fn conditions(&self) -> [bool; 2] {
        self.condition.map(|code| code != 0)
    }
}
impl State for ShaderUnit {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(self);
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let unit: Self = r.pod()?;
        if unit.output_bank > 1 || unit.condition.iter().any(|&code| code > 1) {
            return Err(StateError::Invalid("shader unit"));
        }
        *self = unit;
        Ok(())
    }
}

fn pack_outputs(output: &AttributeBuffer, mask: u32, buffer: &mut AttributeBuffer) {
    let used = output.iter().enumerate().filter(|(register, _)| mask >> register & 1 != 0);
    for (to, (_, from)) in buffer.iter_mut().zip(used) {
        *to = *from;
    }
}
