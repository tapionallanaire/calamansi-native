// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-exec`: Shader units: setup, uniforms, interpreter, vertex loader, geometry pipeline, primitive assembly.
//!
//! Shader programs and their interpreter, vertex loading, primitive assembly and the geometry pipeline.

use crate::F24;
use crate::regs::{PackedAttribute, PipelineRegs, RasterizerRegs, RegsInternal, ShaderRegs};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::{PAddr, State, StateError, StateReader, StateWriter};
use cal3ds_mem::GuestMemory;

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

/// One shader unit's program, uniforms and entry point.
pub struct ShaderSetup {
    pub uniforms: Uniforms,
    pub uniform_queue: PackedAttribute,
    pub entry: u32,
    pub program: Box<[u32; PROGRAM_WORDS]>,
    pub swizzles: Box<[u32; PROGRAM_WORDS]>,
    pub program_len: u32,
    pub swizzle_len: u32,
    pub uniforms_dirty: bool,
    /// Goes up when a uniform changes.
    pub uniforms_epoch: u32,
    hashes: Option<(u64, u64)>,
}
/// Program as it is reached from an entry point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reached {
    pub code_hash: u64,
    pub swizzle_hash: u64,
    /// Bool uniforms that a branch tests.
    pub tested_bools: u16,
}

impl ShaderSetup {
    pub fn new() -> Self {
        todo!("pica-shader-exec")
    }
    pub fn write_bools(&mut self, value: u32) {
        todo!("pica-shader-exec")
    }
    pub fn write_int(&mut self, index: u32, value: [u8; 4]) {
        todo!("pica-shader-exec")
    }
    /// A run of words to the float uniform port. Returns the first uniform and the count that changed.
    pub fn write_floats(&mut self, config: &mut ShaderRegs, words: &[u32]) -> Option<(u32, u32)> {
        todo!("pica-shader-exec")
    }
    pub fn write_program(&mut self, offset: usize, words: &[u32]) {
        todo!("pica-shader-exec")
    }
    pub fn write_swizzles(&mut self, offset: usize, words: &[u32]) {
        todo!("pica-shader-exec")
    }
    pub fn program_hash(&mut self) -> u64 {
        todo!("pica-shader-exec")
    }
    pub fn swizzle_hash(&mut self) -> u64 {
        todo!("pica-shader-exec")
    }
    pub fn reached(&mut self, entry: u32) -> Reached {
        todo!("pica-shader-exec")
    }
    /// Mask of the bools that the code tests, and their values.
    pub fn bool_specialization(&mut self, bools: u16, entry: u32) -> (u16, u16) {
        todo!("pica-shader-exec")
    }
}
impl State for ShaderSetup {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("pica-shader-exec")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("pica-shader-exec")
    }
}

/// Registers of a running shader. The JIT reads and writes it by offset.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C, align(16))]
pub struct ShaderUnit {
    pub input: AttributeBuffer,
    pub temporary: AttributeBuffer,
    pub output: [AttributeBuffer; 2],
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
pub trait ShaderEngine: Send {
    /// Before a run of vertices with one program.
    fn prepare(&mut self, setup: &mut ShaderSetup, entry: u32);
    fn run(&self, setup: &ShaderSetup, unit: &mut ShaderUnit, emitter: Option<&mut dyn Emitter>);
}
#[derive(Default)]
pub struct Interpreter {
    entry: u32,
}
impl ShaderEngine for Interpreter {
    fn prepare(&mut self, setup: &mut ShaderSetup, entry: u32) {
        self.entry = entry;
    }
    fn run(&self, setup: &ShaderSetup, unit: &mut ShaderUnit, emitter: Option<&mut dyn Emitter>) {
        todo!("pica-shader-exec")
    }
}
/// The JIT if it is wanted and the host has one.
pub fn engine(jit: bool) -> Box<dyn ShaderEngine> {
    match crate::shader_jit::JitEngine::new() {
        Some(engine) if jit => Box::new(engine),
        _ => Box::new(Interpreter::default()),
    }
}
impl ShaderUnit {
    pub fn load_input(&mut self, config: &ShaderRegs, input: &AttributeBuffer) {
        todo!("pica-shader-exec")
    }
    pub fn output(&self, config: &ShaderRegs) -> AttributeBuffer {
        todo!("pica-shader-exec")
    }
}

/// Vertex after the shader, by meaning. Layout of the hardware renderer's vertex buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct OutputVertex {
    pub position: [F24; 4],
    pub quaternion: [F24; 4],
    pub colour: [F24; 4],
    pub tc0: [F24; 2],
    pub tc1: [F24; 2],
    pub tc0_w: F24,
    padding0: u32,
    pub view: [F24; 3],
    padding1: u32,
    pub tc2: [F24; 2],
}
const _: () = assert!(size_of::<OutputVertex>() == 24 * 4);
impl OutputVertex {
    pub fn new(regs: &RasterizerRegs, output: &AttributeBuffer) -> Self {
        todo!("pica-shader-exec")
    }
}

/// Reads vertex attributes from guest memory by the layout in the registers.
pub struct VertexLoader {
    _private: (),
}
impl VertexLoader {
    pub fn new(regs: &PipelineRegs) -> Self {
        todo!("pica-shader-exec")
    }
    pub fn attributes(&self) -> usize {
        todo!("pica-shader-exec")
    }
    /// `defaults` fills attributes that have no array.
    pub fn load(&self, memory: &GuestMemory, base: PAddr, index: u32, defaults: &AttributeBuffer) -> AttributeBuffer {
        todo!("pica-shader-exec")
    }
}

/// Makes triangles from a list, strip or fan.
#[derive(Default)]
pub struct PrimitiveAssembler {
    topology: u32,
    buffer: [OutputVertex; 2],
    len: u32,
    strip_ready: bool,
    winding: bool,
}
impl PrimitiveAssembler {
    pub fn reconfigure(&mut self, topology: u32) {
        *self = Self { topology, ..Self::default() };
    }
    pub fn submit(&mut self, vertex: &OutputVertex, out: &mut Vec<OutputVertex>) {
        todo!("pica-shader-exec")
    }
    pub fn set_winding(&mut self) {
        self.winding = true;
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0 && !self.strip_ready
    }
}
impl State for PrimitiveAssembler {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("pica-shader-exec")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("pica-shader-exec")
    }
}

/// Feeds vertices to the geometry shader, in one of its three input modes, or straight on.
pub struct GeometryPipeline {
    _private: (),
}
impl GeometryPipeline {
    pub fn new() -> Self {
        todo!("pica-shader-exec")
    }
    pub fn reconfigure(&mut self, regs: &RegsInternal) {
        todo!("pica-shader-exec")
    }
    pub fn needs_index_input(&self) -> bool {
        todo!("pica-shader-exec")
    }
    pub fn submit_index(&mut self, index: u32) {
        todo!("pica-shader-exec")
    }
    /// `out` gets what comes out for the assembler, with a winding flag before a vertex.
    pub fn submit_vertex(
        &mut self,
        regs: &RegsInternal,
        gs: &mut ShaderSetup,
        engine: &mut dyn ShaderEngine,
        input: &AttributeBuffer,
        out: &mut Vec<(bool, AttributeBuffer)>,
    ) {
        todo!("pica-shader-exec")
    }
    pub fn is_empty(&self) -> bool {
        todo!("pica-shader-exec")
    }
}
impl State for GeometryPipeline {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("pica-shader-exec")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("pica-shader-exec")
    }
}
