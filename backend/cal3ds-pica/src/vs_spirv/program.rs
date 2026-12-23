// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: writes a game's vertex shader.

use super::control_flow::{
    Blocks, Exit, Failure, KnownBools, PROGRAM_END, Program, Range, Result, Stretch, blocks, source_count,
};
use super::module::{Id, Module};
use super::stage::{self, Features, Stage};
use crate::regs::Semantic;
use crate::shader::ShaderSetup;
use crate::shader::bytecode::{ConditionOp, Instruction, Op as Pica, Operands, Swizzle};
use crate::shader_gen::{VsConfig, VsExtra, load};
use rspirv::spirv::{Capability, ExecutionModel, GlslStd450Op as Glsl, Op, StorageClass};
use std::collections::HashMap;

/// Members of [`crate::shader_gen::VsPicaUniforms`].
mod member {
    pub const BOOLS: i32 = 0;
    pub const INTS: i32 = 1;
    pub const FLOATS: i32 = 2;
}
/// Index of the uniform that is all ones.
const ONES: u32 = 96;

pub fn generate(setup: &ShaderSetup, config: &VsConfig, extra: &VsExtra) -> Result<Vec<u32>> {
    let bools = KnownBools { mask: config.bool_mask, values: config.bool_values };
    let program = Program::new(setup, config.entry, bools)?;
    let mut m = Module::new();
    let t = m.types;
    let ints = m.uniform_array(t.uvec4, 4);
    let floats = m.uniform_array(t.vec4, 97);
    let uniforms = m.uniform_block(0, &[(t.u32, 0), (ints, 16), (floats, 80)]);
    let stage = (!extra.geometry_shader).then(|| {
        let wide = config.wide_top_screen != 0;
        Stage::new(&mut m, Features { clip_planes: extra.clip_planes, wide, tangent_basis: extra.tangent_basis })
    });

    // Attributes keep the type that the host reads them with.
    let used = |mask: u16| (0..16).filter(move |n| mask >> n & 1 != 0);
    let attributes: Vec<_> = used(program.usage.inputs)
        .map(|n| {
            let flags = extra.load_flags[n];
            let ty = match flags {
                _ if flags & load::FLOAT != 0 => t.vec4,
                _ if flags & load::SIGNED != 0 => t.ivec4,
                _ if flags & load::UNSIGNED != 0 => t.uvec4,
                _ => t.vec4,
            };
            (n, ty, m.interface_variable(StorageClass::Input, ty, n as u32))
        })
        .collect();
    let (inputs, temporaries) = (program.usage.inputs, program.usage.temporaries);
    let mut registers = |mask: u16| {
        std::array::from_fn(|n| if mask >> n & 1 != 0 { m.global_variable(StorageClass::Private, t.vec4) } else { 0 })
    };
    let (inputs, temporaries): ([Id; 16], [Id; 16]) = (registers(inputs), registers(temporaries));
    // With a geometry shader these are the outputs of the stage. Otherwise it is worked out from them.
    let output_storage = if stage.is_some() { StorageClass::Private } else { StorageClass::Output };
    let outputs: Vec<_> = (0..config.outputs)
        .map(|n| match output_storage {
            StorageClass::Output => m.interface_variable(output_storage, t.vec4, n),
            _ => m.global_variable(output_storage, t.vec4),
        })
        .collect();
    let mut variable = |used: bool, ty| if used { m.global_variable(StorageClass::Private, ty) } else { 0 };
    let conditions = variable(program.usage.conditions, t.bvec2);
    let address = variable(program.usage.address, t.ivec3);
    let loop_depth = variable(program.nested_loops, t.u32);

    let mut writer = Writer {
        accurate: extra.accurate_mul,
        multiply: if program.usage.multiplies && extra.accurate_mul { write_multiply(&mut m) } else { 0 },
        relative: if program.usage.relative { write_relative(&mut m, uniforms) } else { 0 },
        m,
        program,
        setup,
        config,
        uniforms,
        inputs,
        temporaries,
        outputs,
        output_storage,
        conditions,
        address,
        loop_depth,
        functions: HashMap::new(),
    };
    let run = writer.function((config.entry, PROGRAM_END))?;
    let Writer { mut m, outputs, inputs, .. } = writer;

    m.capability(Capability::Shader);
    let main = m.begin_function(t.void, &[]).0;
    for (n, ty, attribute) in attributes {
        let mut value = m.load(ty, attribute);
        if ty == t.ivec4 {
            value = m.op(Op::ConvertSToF, t.vec4, &[value]);
        } else if ty == t.uvec4 {
            value = m.op(Op::ConvertUToF, t.vec4, &[value]);
        }
        if extra.load_flags[n] & load::ZERO_W != 0 {
            let zero = m.f32(0.0);
            value = m.with(value, 3, zero);
        }
        m.store(inputs[n], value);
    }
    let start = m.vec4([0.0, 0.0, 0.0, 1.0]);
    for &register in outputs.iter().chain(temporaries.iter().filter(|&&register| register != 0)) {
        m.store(register, start);
    }
    if conditions != 0 {
        let no = m.bool(false);
        let start = m.constants(t.bvec2, &[no; 2]);
        m.store(conditions, start);
    }
    if address != 0 {
        let zero = m.i32(0);
        let start = m.constants(t.ivec3, &[zero; 3]);
        m.store(address, start);
    }
    if loop_depth != 0 {
        let zero = m.u32(0);
        m.store(loop_depth, zero);
    }
    m.call(t.bool, run, &[]);

    if let Some(stage) = stage {
        let count = config.outputs.min(config.gs.gs_outputs);
        let values = stage::semantics(&mut m, &config.gs.semantic_map(), count, |m, output| {
            m.load(t.vec4, outputs[output as usize])
        });
        let position = stage::construct(&mut m, t.vec4, &values, Semantic::POSITION_X);
        stage.put_position(&mut m, position);
        let quaternion = stage::construct(&mut m, t.vec4, &values, Semantic::QUATERNION_X);
        stage.put_quaternion(&mut m, quaternion);
        stage.put_attributes(&mut m, &values);
    }
    m.ret();
    m.end_function();
    Ok(m.finish(ExecutionModel::Vertex, main))
}

/// A product in which 0 times infinity is 0, as on the PICA. Not a number stays so if an operand was that already.
fn write_multiply(m: &mut Module) -> Id {
    let t = m.types;
    let (function, params) = m.begin_function(t.vec4, &[t.vec4, t.vec4]);
    let product = m.op(Op::FMul, t.vec4, &params);
    let mut result = m.vec4([0.0; 4]);
    for operand in [params[1], params[0]] {
        let is_nan = m.op(Op::IsNan, t.bvec4, &[operand]);
        result = m.op(Op::Select, t.vec4, &[is_nan, product, result]);
    }
    let is_nan = m.op(Op::IsNan, t.bvec4, &[product]);
    let result = m.op(Op::Select, t.vec4, &[is_nan, result, product]);
    m.ret_value(result);
    m.end_function();
    function
}
/// Reads a uniform relative to an address register. An offset that does not fit a signed byte does nothing, the sum has
/// seven bits, and behind the last uniform there are ones.
fn write_relative(m: &mut Module, uniforms: Id) -> Id {
    let t = m.types;
    let (function, params) = m.begin_function(t.vec4, &[t.i32, t.i32]);
    let [index, offset] = params[..] else { unreachable!() };
    let (low, high, zero, mask) = (m.i32(-128), m.i32(127), m.i32(0), m.i32(0x7F));
    let above = m.op(Op::SGreaterThanEqual, t.bool, &[offset, low]);
    let below = m.op(Op::SLessThanEqual, t.bool, &[offset, high]);
    let fits = m.op(Op::LogicalAnd, t.bool, &[above, below]);
    let offset = m.op(Op::Select, t.i32, &[fits, offset, zero]);
    let sum = m.op(Op::IAdd, t.i32, &[index, offset]);
    let sum = m.op(Op::BitwiseAnd, t.i32, &[sum, mask]);
    let sum = m.op(Op::Bitcast, t.u32, &[sum]);
    let (floats, ones) = (m.i32(member::FLOATS), m.u32(ONES));
    let index = m.glsl(Glsl::UMin, t.u32, &[sum, ones]);
    let at = m.chain(StorageClass::Uniform, t.vec4, uniforms, &[floats, index]);
    let value = m.load(t.vec4, at);
    m.ret_value(value);
    m.end_function();
    function
}

struct Writer<'a> {
    m: Module,
    program: Program<'a>,
    setup: &'a ShaderSetup,
    config: &'a VsConfig,
    uniforms: Id,
    // Registers, 0 for those that are not used.
    inputs: [Id; 16],
    temporaries: [Id; 16],
    outputs: Vec<Id>,
    output_storage: StorageClass,
    conditions: Id,
    /// a0.x, a0.y and the loop counter.
    address: Id,
    /// How many loops are running. Only for programs with loops inside of loops.
    loop_depth: Id,
    /// Results that are no numbers have to be as on the PICA, not only what a game can be expected to use.
    accurate: bool,
    /// See [`write_multiply`]. 0 if it is not needed.
    multiply: Id,
    relative: Id,
    functions: HashMap<Range, Id>,
}

/// How the function being written carries out jumps.
enum Jumps {
    None,
    /// All of them go forward. The stretches stand one after the other, each inside of an `if` that asks whether to run
    /// it. That needs no loop and no switch, which the host's compiler could not take apart again: a program for skinned
    /// models got 10 to 30% longer by them.
    Forward {
        target: Id,
        /// The stretch being written.
        stretch: u32,
        /// Ends of the "if the jump was not taken" blocks that are open.
        open: Vec<Id>,
    },
    /// A switch over the label, inside of a loop.
    Any {
        target: Id,
        next_round: Id,
    },
}

/// A register that an instruction writes to.
#[derive(Clone, Copy)]
struct Register(Id, StorageClass);
/// What it writes there.
#[derive(Clone, Copy)]
enum Value {
    Vector(Id),
    /// The same for each component.
    Scalar(Id),
}

impl Writer<'_> {
    // Functions.

    fn function(&mut self, range: Range) -> Result<Id> {
        if let Some(&function) = self.functions.get(&range) {
            return Ok(function);
        }
        let piece = self.program.piece(range)?.clone();
        // Only one function can be written at a time. The analysis found no piece that runs itself.
        for &callee in &piece.callees {
            self.function(callee)?;
        }
        let t = self.m.types;
        let function = self.m.begin_function(t.bool, &[]).0;
        self.functions.insert(range, function);
        let target = if piece.jumps { self.m.local_variable(t.u32) } else { 0 };
        let round = if piece.loops.is_empty() { 0 } else { self.m.local_variable(t.u32) };

        let stretches = piece.stretches(range.1);
        if !piece.jumps {
            self.stretch(stretches[0], &mut Jumps::None, round)?;
        } else {
            let begin = self.m.u32(range.0);
            self.m.store(target, begin);
            if piece.forward {
                self.forward_stretches(&stretches, target, round)?;
            } else {
                self.any_stretches(&stretches, target, round)?;
            }
        }
        self.return_if_open(false);
        self.m.end_function();
        Ok(function)
    }
    fn return_if_open(&mut self, ended: bool) {
        if self.m.is_open() {
            let ended = self.m.bool(ended);
            self.m.ret_value(ended);
        }
    }

    fn forward_stretches(&mut self, stretches: &[Stretch], target: Id, round: Id) -> Result<()> {
        let t = self.m.types;
        for stretch in stretches {
            let label = self.m.u32(stretch.begin);
            let wanted = self.m.load(t.u32, target);
            let runs = self.m.op(Op::ULessThanEqual, t.bool, &[wanted, label]);
            let (body, after) = (self.m.label(), self.m.label());
            self.m.branch_if(runs, body, after, after);
            self.m.begin(body);
            self.m.store(target, label);
            let mut jumps = Jumps::Forward { target, stretch: stretch.begin, open: Vec::new() };
            let end = self.stretch(*stretch, &mut jumps, round)?;
            if self.m.is_open() && end > stretch.end && end != PROGRAM_END {
                self.jump(end, &jumps);
            } else if stretch.returns && end != PROGRAM_END {
                self.return_if_open(false);
            }
            let Jumps::Forward { open, .. } = jumps else { unreachable!() };
            for merge in open.into_iter().rev().chain([after]) {
                if self.m.is_open() {
                    self.m.branch(merge);
                }
                self.m.begin(merge);
            }
        }
        Ok(())
    }
    fn any_stretches(&mut self, stretches: &[Stretch], target: Id, round: Id) -> Result<()> {
        let t = self.m.types;
        let [header, body, next, after, next_round, default] = [(); 6].map(|()| self.m.label());
        self.m.branch(header);
        self.m.begin(header);
        self.m.loop_merge(after, next);
        self.m.branch(body);
        self.m.begin(body);
        let wanted = self.m.load(t.u32, target);
        let cases: Vec<_> = stretches.iter().map(|stretch| (stretch.begin, self.m.label())).collect();
        self.m.switch(wanted, default, &cases, next_round);
        for (n, stretch) in stretches.iter().enumerate() {
            self.m.begin(cases[n].1);
            let mut jumps = Jumps::Any { target, next_round };
            let end = self.stretch(*stretch, &mut jumps, round)?;
            if !self.m.is_open() {
                continue;
            }
            if end > stretch.end && end != PROGRAM_END {
                self.jump(end, &jumps);
            } else if stretch.returns {
                self.return_if_open(false);
            } else {
                self.m.branch(cases.get(n + 1).map_or(default, |case| case.1));
            }
        }
        self.m.begin(default);
        self.return_if_open(false);
        self.m.begin(next_round);
        self.m.branch(next);
        self.m.begin(next);
        self.m.branch(header);
        self.m.begin(after);
        Ok(())
    }
    /// Returns where it is left: behind its end if there is a label inside of an `if` or a loop.
    fn stretch(&mut self, stretch: Stretch, jumps: &mut Jumps, round: Id) -> Result<u32> {
        let mut at = stretch.begin;
        while at < stretch.end && self.m.is_open() {
            at = self.instruction(at, jumps, round)?;
        }
        Ok(at)
    }

    // Control flow. Each of these returns where it goes on, `PROGRAM_END` if nowhere.

    fn instruction(&mut self, at: u32, jumps: &mut Jumps, round: Id) -> Result<u32> {
        let instruction = self.program.instruction(at)?;
        if let Some(operands) = instruction.operands() {
            self.arithmetic(instruction, operands)?;
            return Ok(at + 1);
        }
        let taken = self.program.bools.taken(instruction);
        let Blocks { first, second, next } = blocks(at, instruction)?;
        match instruction.op() {
            Pica::End => {
                self.return_if_open(true);
                Ok(PROGRAM_END)
            }
            Pica::Nop | Pica::Emit | Pica::SetEmit => Ok(next),
            Pica::JmpC | Pica::JmpU => match taken {
                Some(false) => Ok(next),
                Some(true) => {
                    self.jump(instruction.target(), jumps);
                    Ok(PROGRAM_END)
                }
                None => {
                    self.jump_if(instruction, jumps);
                    Ok(next)
                }
            },
            Pica::Loop => self.repeat(instruction, first, next, round),
            Pica::Call | Pica::CallC | Pica::CallU | Pica::IfC | Pica::IfU => {
                let second = (second.0 != second.1).then_some(second);
                match taken {
                    Some(true) => self.run(first)?,
                    Some(false) => second.map_or(Ok(()), |second| self.run(second))?,
                    None => self.choose(instruction, first, second)?,
                }
                Ok(if self.m.is_open() { next } else { PROGRAM_END })
            }
            _ => Err(Failure("unhandled instruction")),
        }
    }
    fn jump(&mut self, to: u32, jumps: &Jumps) {
        let label = self.m.u32(to);
        match *jumps {
            Jumps::None => unreachable!("the analysis saw every jump"),
            Jumps::Forward { target, .. } => self.m.store(target, label),
            Jumps::Any { target, next_round } => {
                self.m.store(target, label);
                self.m.branch(next_round);
            }
        }
    }
    fn jump_if(&mut self, instruction: Instruction, jumps: &mut Jumps) {
        let t = self.m.types;
        let condition = self.condition(instruction);
        let (then, after) = (self.m.label(), self.m.label());
        self.m.branch_if(condition, then, after, after);
        self.m.begin(then);
        self.jump(instruction.target(), jumps);
        if self.m.is_open() {
            self.m.branch(after);
        }
        self.m.begin(after);
        if let Jumps::Forward { target, stretch, open } = jumps {
            // What follows up to the next label runs only if the jump was not taken.
            let (wanted, stretch) = (self.m.load(t.u32, *target), self.m.u32(*stretch));
            let stays = self.m.op(Op::IEqual, t.bool, &[wanted, stretch]);
            let (body, merge) = (self.m.label(), self.m.label());
            self.m.branch_if(stays, body, merge, merge);
            self.m.begin(body);
            open.push(merge);
        }
    }
    fn choose(&mut self, instruction: Instruction, first: Range, second: Option<Range>) -> Result<()> {
        let condition = self.condition(instruction);
        let (then, merge) = (self.m.label(), self.m.label());
        let or = if second.is_some() { self.m.label() } else { merge };
        self.m.branch_if(condition, then, or, merge);
        let mut meets = second.is_none();
        for (label, range) in [(then, Some(first)), (or, second)] {
            let Some(range) = range else { continue };
            self.m.begin(label);
            self.run(range)?;
            if self.m.is_open() {
                self.m.branch(merge);
                meets = true;
            }
        }
        self.m.begin(merge);
        if !meets {
            self.m.unreachable();
        }
        Ok(())
    }
    /// Runs a piece, and ends the program if that did.
    fn run(&mut self, range: Range) -> Result<()> {
        let function = *self.functions.get(&range).ok_or(Failure("code that no path comes to"))?;
        let ended = self.m.call(self.m.types.bool, function, &[]);
        match self.program.piece(range)?.exit {
            Exit::AlwaysEnd => self.return_if_open(true),
            Exit::Conditional => {
                let (ends, goes_on) = (self.m.label(), self.m.label());
                self.m.branch_if(ended, ends, goes_on, goes_on);
                self.m.begin(ends);
                self.return_if_open(true);
                self.m.begin(goes_on);
            }
            _ => {}
        }
        Ok(())
    }
    /// x of the uniform is how often the body runs again, y the start of the loop counter, and z what is added to it.
    fn repeat(&mut self, instruction: Instruction, body: Range, next: u32, round: Id) -> Result<u32> {
        let t = self.m.types;
        let (ints, index) = (self.m.i32(member::INTS), self.m.u32(instruction.int_uniform() as u32));
        let at = self.m.chain(StorageClass::Uniform, t.uvec4, self.uniforms, &[ints, index]);
        let uniform = self.m.load(t.uvec4, at);
        let [last, start, step] = [0, 1, 2].map(|n| self.m.component_of(t.u32, uniform, n));
        let [start, step] = [start, step].map(|value| self.m.op(Op::Bitcast, t.i32, &[value]));
        let (zero, one) = (self.m.u32(0), self.m.u32(1));
        let counter = self.address_register(2);
        let previous = self.m.load(t.i32, counter);
        self.m.store(counter, start);
        self.m.store(round, zero);
        if self.loop_depth != 0 {
            self.change_loop_depth(Op::IAdd);
        }

        let [header, check, inside, again, after] = [(); 5].map(|()| self.m.label());
        self.m.branch(header);
        self.m.begin(header);
        self.m.loop_merge(after, again);
        self.m.branch(check);
        self.m.begin(check);
        let done = self.m.load(t.u32, round);
        let goes_on = self.m.op(Op::ULessThanEqual, t.bool, &[done, last]);
        self.m.branch_in_loop(goes_on, inside, after);
        self.m.begin(inside);
        self.run(body)?;
        if self.m.is_open() {
            self.m.branch(again);
        }
        self.m.begin(again);
        let value = self.m.load(t.i32, counter);
        let value = self.m.op(Op::IAdd, t.i32, &[value, step]);
        self.m.store(counter, value);
        let done = self.m.load(t.u32, round);
        let done = self.m.op(Op::IAdd, t.u32, &[done, one]);
        self.m.store(round, done);
        self.m.branch(header);

        self.m.begin(after);
        if self.program.piece(body)?.exit == Exit::AlwaysEnd {
            // The check lets the first round in, but as written it could come here.
            self.return_if_open(true);
            return Ok(PROGRAM_END);
        }
        if self.loop_depth != 0 {
            // A surrounding loop gets its counter back, as with the interpreter and the JIT. The C++ generator leaves
            // it with that of the inner loop, so its picture depends on where a vertex is shaded.
            let depth = self.change_loop_depth(Op::ISub);
            let nested = self.m.op(Op::INotEqual, t.bool, &[depth, zero]);
            let value = self.m.load(t.i32, counter);
            let value = self.m.op(Op::Select, t.i32, &[nested, previous, value]);
            self.m.store(counter, value);
        }
        Ok(next)
    }
    fn change_loop_depth(&mut self, op: Op) -> Id {
        let t = self.m.types;
        let (depth, one) = (self.m.load(t.u32, self.loop_depth), self.m.u32(1));
        let depth = self.m.op(op, t.u32, &[depth, one]);
        self.m.store(self.loop_depth, depth);
        depth
    }

    /// Whether a jump, call or branch is taken.
    fn condition(&mut self, instruction: Instruction) -> Id {
        let t = self.m.types;
        if matches!(instruction.op(), Pica::JmpU | Pica::CallU | Pica::IfU) {
            let (bools, bit, zero) =
                (self.m.i32(member::BOOLS), self.m.u32(1 << instruction.bool_uniform()), self.m.u32(0));
            let at = self.m.chain(StorageClass::Uniform, t.u32, self.uniforms, &[bools]);
            let bools = self.m.load(t.u32, at);
            let value = self.m.op(Op::BitwiseAnd, t.u32, &[bools, bit]);
            let if_clear = instruction.op() == Pica::JmpU && instruction.jumps_if_clear();
            return self.m.op(if if_clear { Op::IEqual } else { Op::INotEqual }, t.bool, &[value, zero]);
        }
        let codes = self.m.load(t.bvec2, self.conditions);
        let reference = instruction.condition_reference();
        let mut code = |n: usize| {
            let code = self.m.component_of(t.bool, codes, n as u32);
            if reference[n] { code } else { self.m.op(Op::LogicalNot, t.bool, &[code]) }
        };
        let op = match instruction.condition_op() {
            ConditionOp::JustX => return code(0),
            ConditionOp::JustY => return code(1),
            ConditionOp::Or => Op::LogicalOr,
            ConditionOp::And => Op::LogicalAnd,
        };
        let codes = [code(0), code(1)];
        self.m.op(op, t.bool, &codes)
    }

    // Registers.

    fn address_register(&mut self, n: u32) -> Id {
        let n = self.m.u32(n);
        self.m.chain(StorageClass::Private, self.m.types.i32, self.address, &[n])
    }
    /// Operand `n` as the instruction sees it.
    fn source(&mut self, operands: &Operands, swizzle: Swizzle, n: usize) -> Id {
        let t = self.m.types;
        let register = operands.sources[n] as usize;
        let mut value = match register {
            0..0x10 => self.m.load(t.vec4, self.inputs[register]),
            0x10..0x20 => self.m.load(t.vec4, self.temporaries[register - 0x10]),
            _ if n == operands.wide && operands.address != 0 => {
                let at = self.address_register(operands.address as u32 - 1);
                let (index, offset) = (self.m.i32(register as i32 - 0x20), self.m.load(t.i32, at));
                self.m.call(t.vec4, self.relative, &[index, offset])
            }
            _ => {
                let (floats, index) = (self.m.i32(member::FLOATS), self.m.u32(register as u32 - 0x20));
                let at = self.m.chain(StorageClass::Uniform, t.vec4, self.uniforms, &[floats, index]);
                self.m.load(t.vec4, at)
            }
        };
        let from = [0, 1, 2, 3].map(|component| swizzle.selector(n, component) as u32);
        if from != [0, 1, 2, 3] {
            value = self.m.shuffle(t.vec4, value, value, &from);
        }
        if swizzle.negates(n) { self.m.op(Op::FNegate, t.vec4, &[value]) } else { value }
    }
    /// `None` for an output that nothing reads.
    fn dest(&self, operands: &Operands) -> Option<Register> {
        match operands.dest {
            register @ 0..0x10 => {
                let output = self.config.output_map[register] as usize;
                self.outputs.get(output).map(|&id| Register(id, self.output_storage))
            }
            register => Some(Register(self.temporaries[register - 0x10], StorageClass::Private)),
        }
    }
    fn write(&mut self, to: Option<Register>, swizzle: Swizzle, value: Value) {
        let Some(Register(register, storage)) = to else { return };
        let t = self.m.types;
        let written: Vec<u32> = (0..4).filter(|&n| swizzle.writes(n as usize)).collect();
        if let [n] = written[..] {
            let value = match value {
                Value::Vector(value) => self.m.component(value, n),
                Value::Scalar(value) => value,
            };
            let n = self.m.u32(n);
            let at = self.m.chain(storage, t.f32, register, &[n]);
            self.m.store(at, value);
        } else if !written.is_empty() {
            let mut value = match value {
                Value::Vector(value) => value,
                Value::Scalar(value) => self.m.splat(t.vec4, value),
            };
            if written.len() < 4 {
                let old = self.m.load(t.vec4, register);
                let from = [0, 1, 2, 3].map(|n| if written.contains(&n) { 4 + n } else { n });
                value = self.m.shuffle(t.vec4, old, value, &from);
            }
            self.m.store(register, value);
        }
    }

    // Arithmetic.

    fn arithmetic(&mut self, instruction: Instruction, operands: Operands) -> Result<()> {
        let t = self.m.types;
        let op = instruction.op();
        let swizzle = Swizzle(self.setup.swizzles[operands.descriptor]);
        let sources: Vec<_> = (0..source_count(op)?).map(|n| self.source(&operands, swizzle, n)).collect();
        let value = match op {
            Pica::Add => Value::Vector(self.m.op(Op::FAdd, t.vec4, &sources)),
            Pica::Mul => Value::Vector(self.multiply(sources[0], sources[1])),
            Pica::Mad | Pica::MadI => {
                let product = self.multiply(sources[0], sources[1]);
                Value::Vector(self.m.op(Op::FAdd, t.vec4, &[product, sources[2]]))
            }
            Pica::Mov => Value::Vector(sources[0]),
            Pica::Flr => Value::Vector(self.m.glsl(Glsl::Floor, t.vec4, &sources)),
            Pica::Max | Pica::Min => Value::Vector(self.larger_or_smaller(op, &sources)),
            Pica::Sge | Pica::SgeI | Pica::Slt | Pica::SltI => {
                let compare =
                    if matches!(op, Pica::Sge | Pica::SgeI) { Op::FOrdGreaterThanEqual } else { Op::FOrdLessThan };
                let holds = self.m.op(compare, t.bvec4, &sources);
                let (ones, zeroes) = (self.m.vec4([1.0; 4]), self.m.vec4([0.0; 4]));
                Value::Vector(self.m.op(Op::Select, t.vec4, &[holds, ones, zeroes]))
            }
            Pica::Dp3 | Pica::Dp4 | Pica::Dph | Pica::DphI => Value::Scalar(self.dot(op, sources[0], sources[1])),
            Pica::Rcp | Pica::Rsq => {
                self.reciprocal(op, sources[0], self.dest(&operands), swizzle);
                return Ok(());
            }
            Pica::Ex2 | Pica::Lg2 => {
                let x = self.m.component(sources[0], 0);
                Value::Scalar(self.m.glsl(if op == Pica::Ex2 { Glsl::Exp2 } else { Glsl::Log2 }, t.f32, &[x]))
            }
            Pica::Mova => {
                for n in (0..2).filter(|&n| swizzle.writes(n as usize)) {
                    let value = self.m.component(sources[0], n);
                    let value = self.m.op(Op::ConvertFToS, t.i32, &[value]);
                    let to = self.address_register(n);
                    self.m.store(to, value);
                }
                return Ok(());
            }
            Pica::Cmp => {
                self.compare(instruction, sources[0], sources[1]);
                return Ok(());
            }
            _ => return Err(Failure("unhandled arithmetic instruction")),
        };
        self.write(self.dest(&operands), swizzle, value);
        Ok(())
    }
    fn multiply(&mut self, a: Id, b: Id) -> Id {
        let t = self.m.types;
        if self.accurate { self.m.call(t.vec4, self.multiply, &[a, b]) } else { self.m.op(Op::FMul, t.vec4, &[a, b]) }
    }
    fn larger_or_smaller(&mut self, op: Pica, sources: &[Id]) -> Id {
        let t = self.m.types;
        let larger = op == Pica::Max;
        if self.accurate {
            // For what is not a number the PICA gives the second operand. The functions of GLSL may give either.
            let compare = if larger { Op::FOrdGreaterThan } else { Op::FOrdLessThan };
            let first = self.m.op(compare, t.bvec4, sources);
            return self.m.op(Op::Select, t.vec4, &[first, sources[0], sources[1]]);
        }
        self.m.glsl(if larger { Glsl::FMax } else { Glsl::FMin }, t.vec4, sources)
    }
    fn dot(&mut self, op: Pica, mut a: Id, b: Id) -> Id {
        let t = self.m.types;
        let one = self.m.f32(1.0);
        if matches!(op, Pica::Dph | Pica::DphI) {
            a = self.m.with(a, 3, one);
        }
        let (mut a, mut b) = if self.accurate { (self.multiply(a, b), self.m.vec4([1.0; 4])) } else { (a, b) };
        if op == Pica::Dp3 {
            [a, b] = [a, b].map(|x| self.m.shuffle(t.vec3, x, x, &[0, 1, 2]));
        }
        self.m.op(Op::Dot, t.f32, &[a, b])
    }
    /// 1 / x, or 1 / sqrt(x). Without accurate products it leaves the register as it is where that is no number: infinity
    /// would go on to products with 0.
    fn reciprocal(&mut self, op: Pica, source: Id, to: Option<Register>, swizzle: Swizzle) {
        let t = self.m.types;
        if to.is_none() || !(0..4).any(|n| swizzle.writes(n)) {
            return;
        }
        let x = self.m.component(source, 0);
        let mut after = None;
        if !self.accurate {
            let zero = self.m.f32(0.0);
            let test = if op == Pica::Rcp { Op::FUnordNotEqual } else { Op::FOrdGreaterThan };
            let valid = self.m.op(test, t.bool, &[x, zero]);
            let (then, merge) = (self.m.label(), self.m.label());
            self.m.branch_if(valid, then, merge, merge);
            self.m.begin(then);
            after = Some(merge);
        }
        let result = if op == Pica::Rcp {
            let one = self.m.f32(1.0);
            self.m.op(Op::FDiv, t.f32, &[one, x])
        } else {
            self.m.glsl(Glsl::InverseSqrt, t.f32, &[x])
        };
        self.write(to, swizzle, Value::Scalar(result));
        if let Some(merge) = after {
            self.m.branch(merge);
            self.m.begin(merge);
        }
    }
    fn compare(&mut self, instruction: Instruction, a: Id, b: Id) {
        let t = self.m.types;
        let comparisons = instruction.comparisons();
        let ops = comparisons.map(|comparison| {
            let op = match comparison {
                0 => Op::FOrdEqual,
                1 => Op::FUnordNotEqual,
                2 => Op::FOrdLessThan,
                3 => Op::FOrdLessThanEqual,
                4 => Op::FOrdGreaterThan,
                5 => Op::FOrdGreaterThanEqual,
                _ => {
                    log::error!("Unknown shader comparison {comparison}");
                    return None;
                }
            };
            Some(op)
        });
        let [Some(x), Some(y)] = ops else { return };
        let codes = if x == y {
            let [a, b] = [a, b].map(|v| self.m.shuffle(t.vec2, v, v, &[0, 1]));
            self.m.op(x, t.bvec2, &[a, b])
        } else {
            let codes = [(0, x), (1, y)].map(|(n, op)| {
                let (a, b) = (self.m.component(a, n), self.m.component(b, n));
                self.m.op(op, t.bool, &[a, b])
            });
            self.m.op(Op::CompositeConstruct, t.bvec2, &codes)
        };
        self.m.store(self.conditions, codes);
    }
}
