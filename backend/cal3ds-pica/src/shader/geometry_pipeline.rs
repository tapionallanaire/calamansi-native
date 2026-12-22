// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-exec`: vertices on their way through the geometry shader (`pica/geometry_pipeline.cpp`).

use super::{AttributeBuffer, Emitter, ShaderEngine, ShaderSetup, ShaderUnit, pack_outputs};
use crate::F24;
use crate::regs::{GsMode, RegsInternal, ShaderMode, UseGs};
use bytemuck::Zeroable;
use cal3ds_api::{State, StateError, StateReader, StateWriter};

/// How vertices get to the geometry shader. `per_vertex` is the number of outputs of the vertex shader.
#[derive(Clone, Copy)]
#[allow(clippy::large_enum_variant)] // there is one of it
enum Input {
    /// No geometry shader: they go straight to the assembler.
    Off,
    /// To its input registers. It runs when they are full: with 6 inputs and 2 attributes per vertex, for every third
    /// vertex.
    // TODO: what happens when the inputs are not a multiple of the outputs?
    Point { per_vertex: usize, inputs: usize, filled: usize, buffer: AttributeBuffer },
    /// To its float uniforms from the second on. The first holds the number of vertices, which comes from the index
    /// buffer, before the vertices themselves. Mostly for subdivision.
    Variable {
        per_vertex: usize,
        /// This many vertices come with all attributes, those after them only with the first, mostly the position.
        main_vertices: u32,
        main_left: u32,
        /// Vertices to come. `None` if the next index is their number.
        left: Option<u32>,
        /// Next uniform. 0 if the number of vertices has not been written yet.
        at: usize,
    },
    /// To its float uniforms, the same number of vertices each time. Mostly for particles.
    Fixed { per_vertex: usize, begin: usize, at: usize, end: usize },
}

impl Input {
    fn is_empty(&self) -> bool {
        match *self {
            Self::Off => true,
            Self::Point { filled, .. } => filled == 0,
            Self::Variable { left, .. } => left.is_none(),
            Self::Fixed { begin, at, .. } => at == begin,
        }
    }
    /// Whether the geometry shader has all it needs and is to run.
    fn submit(
        &mut self,
        regs: &RegsInternal,
        gs: &mut ShaderSetup,
        unit: &mut ShaderUnit,
        vertex: &AttributeBuffer,
    ) -> bool {
        // The registers can ask for more uniforms than there are. The rest is lost; the C++ writes over what follows.
        let mut to_uniforms = |at: &mut usize, values: &[[F24; 4]]| {
            for value in values {
                if let Some(uniform) = gs.uniforms.f.get_mut(*at) {
                    *uniform = *value;
                }
                *at += 1;
            }
        };
        match self {
            Self::Off => unreachable!("vertices go past a geometry shader that is off"),
            Self::Point { per_vertex, inputs, filled, buffer } => {
                buffer[*filled..][..*per_vertex].copy_from_slice(&vertex[..*per_vertex]);
                *filled += *per_vertex;
                if filled != inputs {
                    return false;
                }
                *filled = 0;
                unit.load_input(&regs.gs, buffer);
                true
            }
            Self::Variable { per_vertex, main_left, left, at, .. } => {
                let count = left.expect("the index buffer gives the number of vertices first");
                if *at == 0 {
                    to_uniforms(at, &[[F24::new(count as f32); 4]]);
                }
                let attributes = if *main_left != 0 { *per_vertex } else { 1 };
                to_uniforms(at, &vertex[..attributes]);
                *main_left = main_left.saturating_sub(1);
                // A number of 0 wraps, as in the C++, so that these vertices never come to an end.
                let count = count.wrapping_sub(1);
                *left = (count != 0).then_some(count);
                left.is_none()
            }
            Self::Fixed { per_vertex, begin, at, end } => {
                to_uniforms(at, &vertex[..*per_vertex]);
                if at != end {
                    return false;
                }
                *at = *begin;
                true
            }
        }
    }
}

/// The triangle that a geometry shader is making. Vertices keep their place until it writes there again.
struct GeometryEmitter {
    vertex: u8,
    primitive: bool,
    winding: bool,
    output_mask: u32,
    buffer: [AttributeBuffer; 3],
}
struct EmitTo<'a> {
    emitter: &'a mut GeometryEmitter,
    out: &'a mut Vec<(bool, AttributeBuffer)>,
}
impl Emitter for EmitTo<'_> {
    fn set(&mut self, vertex: u8, primitive: bool, winding: bool) {
        (self.emitter.vertex, self.emitter.primitive, self.emitter.winding) = (vertex, primitive, winding);
    }
    fn emit(&mut self, output: &AttributeBuffer) {
        let GeometryEmitter { vertex, primitive, winding, output_mask, buffer } = &mut *self.emitter;
        assert!(*vertex < 3, "a geometry shader emits a fourth vertex of a triangle");
        pack_outputs(output, *output_mask, &mut buffer[usize::from(*vertex)]);
        if *primitive {
            let [a, b, c] = *buffer;
            self.out.extend([(*winding, a), (false, b), (false, c)]);
        }
    }
}

/// Feeds vertices to the geometry shader, in one of its three input modes, or straight on.
///
/// It has the registers of the shader unit that runs geometry shaders. They keep their values from one run to the next.
pub struct GeometryPipeline {
    input: Input,
    unit: ShaderUnit,
    emitter: GeometryEmitter,
}
impl GeometryPipeline {
    pub fn new() -> Self {
        Self {
            input: Input::Off,
            unit: ShaderUnit::default(),
            emitter: GeometryEmitter {
                vertex: 0,
                primitive: false,
                winding: false,
                output_mask: 0,
                buffer: Zeroable::zeroed(),
            },
        }
    }
    /// At the start of a draw. Panics where the C++ ends the program: if vertices wait for more, or if the registers
    /// contradict each other.
    pub fn reconfigure(&mut self, regs: &RegsInternal) {
        assert!(self.is_empty(), "vertices still wait for the geometry shader");
        let pipeline = &regs.pipeline;
        if pipeline.use_gs() == UseGs::NO {
            self.input = Input::Off;
            return;
        }
        // This assumes that shader unit 3 is set up for geometry shaders whenever one is in use.
        // TODO: what happens if it is not?
        assert_eq!(regs.gs.shader_mode(), ShaderMode::GS);
        assert_eq!(pipeline.use_gs(), UseGs::YES);
        assert_eq!(pipeline.vs_outmap_total_minus_1_a(), pipeline.vs_outmap_total_minus_1_b());
        self.emitter.output_mask = regs.gs.output_mask();

        let config = pipeline.gs_config();
        let per_vertex = pipeline.vs_outmap_total_minus_1_a() as usize + 1;
        let (variable, to_uniform) = (pipeline.variable_primitive(), regs.gs.input_to_uniform());
        self.input = match config.mode() {
            GsMode::POINT => {
                assert_eq!((variable, to_uniform), (false, 0));
                let inputs = regs.gs.max_input_attribute_index() as usize + 1;
                assert!(inputs.is_multiple_of(per_vertex), "{per_vertex} outputs do not fill {inputs} inputs");
                Input::Point { per_vertex, inputs, filled: 0, buffer: Zeroable::zeroed() }
            }
            GsMode::VARIABLE_PRIMITIVE => {
                assert_eq!((variable, to_uniform), (true, 1));
                let main_vertices = pipeline.variable_vertex_main_num_minus_1().wrapping_add(1);
                Input::Variable { per_vertex, main_vertices, main_left: 0, left: None, at: 0 }
            }
            GsMode::FIXED_PRIMITIVE => {
                assert_eq!((variable, to_uniform), (false, 1));
                assert_eq!(per_vertex, config.stride_minus_1() as usize + 1);
                let begin = config.start_index() as usize;
                let vertices = config.fixed_vertex_num_minus_1() as usize + 1;
                Input::Fixed { per_vertex, begin, at: begin, end: begin + per_vertex * vertices }
            }
            mode => panic!("unknown input mode of the geometry shader: {mode:?}"),
        };
    }
    /// Prepares the program if a geometry shader is in use. Before a run of vertices, after [`Self::reconfigure`], and
    /// again whenever the game may have written the program.
    pub fn setup(&self, regs: &RegsInternal, gs: &mut ShaderSetup, engine: &mut dyn ShaderEngine) {
        if !matches!(self.input, Input::Off) {
            engine.prepare(gs, regs.gs.main_offset());
        }
    }
    /// Whether the next index is a number of vertices, for [`Self::submit_index`], and not a vertex.
    pub fn needs_index_input(&self) -> bool {
        matches!(self.input, Input::Variable { left: None, .. })
    }
    pub fn submit_index(&mut self, index: u32) {
        let Input::Variable { main_vertices, main_left, left: left @ None, at, .. } = &mut self.input else {
            panic!("an index for a geometry shader that does not take one");
        };
        *main_left = *main_vertices;
        *left = Some(index);
        *at = 0;
    }
    /// `out` gets what comes out for the assembler, with a winding flag before a vertex. [`Self::setup`] comes first.
    pub fn submit_vertex(
        &mut self,
        regs: &RegsInternal,
        gs: &mut ShaderSetup,
        engine: &mut dyn ShaderEngine,
        input: &AttributeBuffer,
        out: &mut Vec<(bool, AttributeBuffer)>,
    ) {
        if matches!(self.input, Input::Off) {
            out.push((false, *input));
        } else if self.input.submit(regs, gs, &mut self.unit, input) {
            engine.run(gs, &mut self.unit, Some(&mut EmitTo { emitter: &mut self.emitter, out }));
            // Set after every run. A program that clears it first can tell the first run of a batch by it.
            gs.uniforms.b[15] = 1;
        }
    }
    /// Registers of the unit that runs geometry shaders.
    pub fn unit(&self) -> &ShaderUnit {
        &self.unit
    }
    /// Whether no vertices wait for the geometry shader.
    pub fn is_empty(&self) -> bool {
        self.input.is_empty()
    }
}
impl Default for GeometryPipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl State for GeometryPipeline {
    fn save(&self, w: &mut StateWriter<'_>) {
        self.unit.save(w);
        let GeometryEmitter { vertex, primitive, winding, output_mask, buffer } = &self.emitter;
        w.pod(vertex);
        w.flag(*primitive);
        w.flag(*winding);
        w.pod(output_mask);
        w.pod(buffer);
        let (mode, numbers) = match self.input {
            Input::Off => (0u8, [0; 5]),
            Input::Point { per_vertex, inputs, filled, .. } => {
                (1, [per_vertex as u32, inputs as u32, filled as u32, 0, 0])
            }
            Input::Variable { per_vertex, main_vertices, main_left, left, at } => {
                let mode = if left.is_some() { 3 } else { 2 };
                (mode, [per_vertex as u32, main_vertices, main_left, left.unwrap_or(0), at as u32])
            }
            Input::Fixed { per_vertex, begin, at, end } => {
                (4, [per_vertex as u32, begin as u32, at as u32, end as u32, 0])
            }
        };
        w.pod(&mode);
        w.pod(&numbers);
        if let Input::Point { buffer, .. } = &self.input {
            w.pod(buffer);
        }
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let mut unit = ShaderUnit::default();
        unit.load(r)?;
        let emitter = GeometryEmitter {
            vertex: r.pod()?,
            primitive: r.flag()?,
            winding: r.flag()?,
            output_mask: r.pod()?,
            buffer: r.pod()?,
        };
        let mode: u8 = r.pod()?;
        let numbers: [u32; 5] = r.pod()?;
        let [per_vertex, b, c, d, e] = numbers.map(|number| number as usize);
        // Just what keeps the indices good and lets the input fill up.
        let mut valid = mode == 0 || (1..=16).contains(&per_vertex);
        let mut fills = |begin: usize, at: usize, end: usize| {
            valid = valid && begin <= at && at < end && (end - at).is_multiple_of(per_vertex);
        };
        let input = match mode {
            0 => Input::Off,
            1 => {
                fills(0, c, b);
                valid &= b <= 16;
                Input::Point { per_vertex, inputs: b, filled: c, buffer: r.pod()? }
            }
            2 | 3 => Input::Variable {
                per_vertex,
                main_vertices: numbers[1],
                main_left: numbers[2],
                left: (mode == 3).then_some(numbers[3]),
                at: e,
            },
            4 => {
                fills(b, c, d);
                Input::Fixed { per_vertex, begin: b, at: c, end: d }
            }
            _ => return Err(StateError::Invalid("mode of the geometry pipeline")),
        };
        if !valid {
            return Err(StateError::Invalid("geometry pipeline"));
        }
        *self = Self { input, unit, emitter };
        Ok(())
    }
}
