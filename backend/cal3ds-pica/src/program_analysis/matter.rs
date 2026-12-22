// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: which float uniforms can make a difference to the fragments of a draw.
//!
//! The vertex shader is run once, on a vertex of nothing but zeroes, and what each register depends on is followed along
//! that run.
//!
//! A branch that depends only on uniforms goes the same way for every vertex, and for other values of the other uniforms:
//! those it depends on are kept with what they held and count among those that matter. A branch that depends on the vertex
//! goes the other way for other vertices: the side this run did not take is gone through as well, if it is plain
//! arithmetic, and where the two sides meet a register depends on what it depends on in either. Anything else that depends
//! on the vertex, and nothing is told.
//!
//! A product with a uniform that holds zero is zero whatever the other factor is (on the console also for an infinite one;
//! not for one that is not a number, which a shader gets from nothing a game gives it), and so depends on that uniform being
//! zero and on nothing else. That is how a game switches a part of its shader off: New Super Mario Bros. 2 moves every
//! vertex sideways for its eye by a term that ends in a product with the depth of the 3D effect, and with that at nothing
//! the uniform the term begins with is not even set for the left eye.
//!
//! A table read at a place the vertex picks (the bones of a skinned model) is not followed into, as in
//! [`floats_read`](super::ProgramAnalysis::floats_read).

use super::bool_bits;
use crate::facts::UniformSet;
use crate::regs::{RegsInternal, Semantic, TexturingRegs, base, id, shader_id};
use crate::shader::bytecode::{ConditionOp, Instruction, Op, Swizzle};
use crate::shader::{AttributeBuffer, Interpreter, PROGRAM_WORDS, ShaderEngine, ShaderSetup, TraceStep, Uniforms};
use bytemuck::Zeroable;
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::{hash_combine, hash_struct, hash64};
use std::array::from_fn;
use std::fmt::Write;
use std::ops::{BitOr, BitOrAssign, Range};

/// What a value in a register depends on: a bit for each float uniform, and one for the vertex's own data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Taint(u128);
impl Taint {
    const VERTEX: Self = Self(1 << 127);
    fn uniform(index: usize) -> Self {
        Self(1 << index)
    }
    fn is_of_vertex(self) -> bool {
        self.0 & Self::VERTEX.0 != 0
    }
    fn uniforms(self) -> UniformSet {
        let bits = self.0 & !Self::VERTEX.0;
        [bits as u64, (bits >> 64) as u64]
    }
}
impl BitOr for Taint {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}
impl BitOrAssign for Taint {
    fn bitor_assign(&mut self, other: Self) {
        *self = *self | other;
    }
}

/// What every register depends on at one point of the run.
#[derive(Clone, Default)]
struct Registers {
    temporary: [[Taint; 4]; 16],
    output: [[Taint; 4]; 16],
    condition: [Taint; 2],
    address: [Taint; 2],
}
impl Registers {
    /// Either this or the other.
    fn join(&mut self, other: &Self) {
        let mine = self.temporary.as_flattened_mut().iter_mut().chain(self.output.as_flattened_mut());
        let mine = mine.chain(&mut self.condition).chain(&mut self.address);
        let theirs = other.temporary.as_flattened().iter().chain(other.output.as_flattened());
        for (mine, theirs) in mine.zip(theirs.chain(&other.condition).chain(&other.address)) {
            *mine |= *theirs;
        }
    }
}

/// What was found for the values that the uniforms had which the program's way depends on.
pub(super) struct Matter {
    control: UniformSet,
    control_values: u64,
    /// Uniforms that matter, and those that a reciprocal is taken of. `None` if nothing can be told.
    pub found: Option<(UniformSet, UniformSet)>,
}

/// Over the program and what else decides its way besides float uniforms, and which of its outputs the fragments are made
/// of.
pub(super) fn key(regs: &RegsInternal, uniforms: &Uniforms, program: u64) -> u64 {
    let words = regs.words();
    let outputs = id::VIEWPORT_DEPTH_NEAR_PLANE as usize + 1; // How many, and what they mean.
    [
        u64::from(regs.vs.main_offset()) | u64::from(bool_bits(uniforms)) << 32,
        hash_struct(&uniforms.i),
        words[(base::VS + shader_id::OUTPUT_MASK) as usize].into(),
        hash64(bytemuck::cast_slice(&words[outputs..outputs + 8])),
        u64::from(words[base::TEXTURING as usize]) | u64::from(regs.lighting.disable()) << 32,
    ]
    .into_iter()
    .fold(program, hash_combine)
}
fn values_of(uniforms: &Uniforms, set: UniformSet) -> u64 {
    let wanted = uniforms.f.iter().enumerate().filter(|(index, _)| set[index / 64] >> (index % 64) & 1 != 0);
    wanted.fold(0, |hash, (_, value)| hash_combine(hash, hash_struct(value)))
}

impl Matter {
    pub fn for_values<'a>(all: &'a [Self], uniforms: &Uniforms) -> Option<&'a Self> {
        // Most results of one program go by the same uniforms, so their values are hashed once.
        let mut hashed: Option<(UniformSet, u64)> = None;
        all.iter().find(|it| {
            let hash = match hashed {
                Some((set, hash)) if set == it.control => hash,
                _ => hashed.insert((it.control, values_of(uniforms, it.control))).1,
            };
            it.control_values == hash
        })
    }

    pub fn follow(
        regs: &RegsInternal,
        setup: &mut ShaderSetup,
        interpreter: &mut Interpreter,
        read: UniformSet,
        explained: &mut Explained,
    ) -> Self {
        let entry = regs.vs.main_offset();
        if entry as usize >= PROGRAM_WORDS {
            return Self { control: [0; 2], control_values: 0, found: None };
        }
        interpreter.prepare(setup, entry);
        let trace = interpreter.trace(setup, &regs.vs, &AttributeBuffer::zeroed());
        let mut run = Followed::new(setup);
        let registers = run.all(&trace);
        let mut matter = run.control | run.influence;
        for_used_outputs(regs, |register, component| matter |= registers.output[register][component]);
        let (known, control, reciprocal) = (run.known, run.control, run.reciprocal);
        if Experiment::ExplainScenePasses.on() {
            explained.tell(regs, setup, &trace, known, [control, matter], read, &registers);
        }
        let control = control.uniforms();
        Self {
            control,
            control_values: values_of(&setup.uniforms, control),
            found: known.then(|| (matter.uniforms(), reciprocal.uniforms())),
        }
    }
}

/// What of the program's outputs matters is what the fragments are made of. A program made for many kinds of draw puts out
/// texture coordinates for three textures and what lighting needs, from uniforms that the game sets only for a draw that has
/// those textures or is lit. The output map says what each component is, and the registers which of them a fragment of this
/// draw is given.
fn for_used_outputs(regs: &RegsInternal, mut each: impl FnMut(usize, usize)) {
    let coordinates = coordinates_in_use(&regs.texturing);
    let lit = !regs.lighting.disable();
    let is_used = |meaning: Semantic| match meaning {
        Semantic::QUATERNION_X
        | Semantic::QUATERNION_Y
        | Semantic::QUATERNION_Z
        | Semantic::QUATERNION_W
        | Semantic::VIEW_X
        | Semantic::VIEW_Y
        | Semantic::VIEW_Z => lit,
        Semantic::TEXCOORD0_U | Semantic::TEXCOORD0_V | Semantic::TEXCOORD0_W => coordinates[0],
        Semantic::TEXCOORD1_U | Semantic::TEXCOORD1_V => coordinates[1],
        Semantic::TEXCOORD2_U | Semantic::TEXCOORD2_V => coordinates[2],
        // Position and colour, and whatever is not known here. A component that means nothing goes nowhere.
        _ => meaning.0 <= Semantic::TEXCOORD2_V.0,
    };
    let mask = regs.vs.output_mask();
    // The outputs that are on are taken in their order by the entries of the map.
    let on = (0..16).filter(|register| mask >> register & 1 != 0);
    let maps = &regs.rasterizer.vs_output_attributes()[..regs.rasterizer.vs_output_total() as usize];
    for (register, map) in on.zip(maps) {
        for (component, meaning) in map.semantics().into_iter().enumerate() {
            if is_used(meaning) {
                each(register, component);
            }
        }
    }
}
fn coordinates_in_use(texturing: &TexturingRegs) -> [bool; 3] {
    let config = texturing.main_config();
    let procedural = |set| config.texture3_enable() && config.texture3_coordinates() == set;
    let (unit2, shares) = (config.texture2_enable(), config.texture2_use_coord1());
    [
        config.texture0_enable() || procedural(0),
        config.texture1_enable() || unit2 && shares || procedural(1),
        unit2 && !shares || procedural(2),
    ]
}

struct Source {
    taints: [Taint; 4],
    /// The float uniform that is read at its own place.
    uniform: Option<usize>,
}

/// Where the two sides of a branch that depends on the vertex meet again, and what the registers depend on if the side the
/// run did not take is taken.
struct Meeting {
    at: u32,
    other: Registers,
    /// The address registers before the branch, and those that the other side sets.
    address: [i32; 2],
    address_unknown: [bool; 2],
}

/// A run that is followed.
struct Followed<'a> {
    uniforms: &'a Uniforms,
    code: &'a [u32],
    swizzles: &'a [u32],
    // As the run left them.
    address: [i32; 2],
    /// The place of the instruction that is followed.
    at: u32,
    /// What the loops begun so far count by, and where the body of each is.
    loops: Vec<([u8; 4], Range<u32>)>,
    /// The code of the calls that the run came by.
    calls: Vec<Range<u32>>,
    /// Uniforms that pin the way this run went and what it found (the branches that depend on uniforms alone, the factors
    /// that are zero, where tables are read): with other values in them another run has to be followed.
    control: Taint,
    /// Those that a branch depends on together with the vertex. Both of its sides are followed, so they pin nothing, but
    /// which side a vertex takes depends on them.
    influence: Taint,
    /// What a reciprocal is taken of: there the sign of a zero is the sign of an infinity.
    reciprocal: Taint,
    known: bool,
    /// The side of a branch that the run did not take is gone through. An address register that is set there holds a value
    /// this run does not have. That is no matter where the vertex picks it (what is read through it is a table that is not
    /// followed into); anything else read through it cannot be told.
    other_side: bool,
    address_unknown: [bool; 2],
}
impl<'a> Followed<'a> {
    fn new(setup: &'a ShaderSetup) -> Self {
        Self {
            uniforms: &setup.uniforms,
            code: &setup.program[..],
            swizzles: &setup.swizzles[..],
            address: [0; 2],
            at: 0,
            loops: Vec::new(),
            calls: Vec::new(),
            control: Taint::default(),
            influence: Taint::default(),
            reciprocal: Taint::default(),
            known: true,
            other_side: false,
            address_unknown: [false; 2],
        }
    }

    /// The registers at the end of the run.
    fn all(&mut self, trace: &[TraceStep]) -> Registers {
        let mut registers = Registers::default();
        let mut meetings: Vec<Meeting> = Vec::new();
        for step in trace {
            if !self.known {
                break;
            }
            let Some(&word) = self.code.get(step.at as usize) else { continue };
            meetings.retain(|meeting| {
                if meeting.at != step.at {
                    return true;
                }
                registers.join(&meeting.other);
                // One that either side has set holds something else for a vertex that took the other. (The C++ misses that
                // if the run's side sets it.)
                for i in 0..2 {
                    self.address_unknown[i] |= meeting.address_unknown[i] || self.address[i] != meeting.address[i];
                }
                false
            });
            let instruction = Instruction(word);
            self.at = step.at;
            if matches!(instruction.op(), Op::Call | Op::CallC | Op::CallU) {
                let body = instruction.target()..instruction.target() + instruction.count();
                if !self.calls.contains(&body) {
                    self.calls.push(body);
                }
            }
            match instruction.op() {
                Op::IfC | Op::JmpC | Op::CallC | Op::BreakC => {
                    let [x, y] = registers.condition;
                    let by = match instruction.condition_op() {
                        ConditionOp::JustX => x,
                        ConditionOp::JustY => y,
                        _ => x | y,
                    };
                    if by.is_of_vertex() {
                        self.influence |= by;
                        meetings.extend(self.untaken_side(step, instruction, &registers));
                    } else {
                        self.control |= by;
                    }
                }
                Op::Loop => {
                    let begun = (self.uniforms.i[instruction.int_uniform()], step.at + 1..instruction.target() + 1);
                    // The last one begun is the last.
                    self.loops.retain(|it| *it != begun);
                    self.loops.push(begun);
                }
                op => {
                    self.apply(instruction, &mut registers);
                    if op == Op::Mova {
                        self.address = step.address;
                    }
                }
            }
        }
        // The run ended before it came to where two sides meet, so what a vertex on the other side goes on with was not
        // followed. (The C++ takes the registers at the end for what either side leaves.)
        self.known &= meetings.is_empty();
        registers
    }

    /// Goes through the side of a branch that was not run.
    fn untaken_side(&mut self, step: &TraceStep, branch: Instruction, now: &Registers) -> Option<Meeting> {
        let taken = branch.condition(step.condition);
        let (target, after, next) = (branch.target(), branch.target() + branch.count(), step.at + 1);
        let (stretch, meet) = match branch.op() {
            Op::IfC => (if taken { target..after } else { next..target }, after),
            Op::JmpC if target > step.at => (next..if taken { target } else { next }, target),
            Op::CallC => (target..if taken { target } else { after }, next),
            _ => {
                self.known = false;
                return None;
            }
        };
        // At the end of a loop's body or of a call one side goes on behind it, and the other to the next turn or back.
        // (Compilers put a `nop` there. The C++ takes the sides to meet.)
        let bodies = self.loops.iter().map(|(_, body)| body).chain(&self.calls);
        let leaves = bodies.into_iter().any(|body| body.contains(&step.at) && body.end == meet);
        self.known = !leaves && stretch.end as usize <= self.code.len();
        let mut other = now.clone();
        let here = self.address_unknown;
        self.other_side = true;
        for at in stretch {
            if !self.known {
                break;
            }
            let instruction = Instruction(self.code[at as usize]);
            self.at = at;
            if instruction.op() != Op::Nop {
                self.known = instruction.operands().is_some();
                self.apply(instruction, &mut other);
            }
        }
        self.other_side = false;
        // Where the sides meet the registers may hold either side's addresses. One that was set on the other side is unknown
        // for what follows, unless the vertex picks it.
        let address_unknown = std::mem::replace(&mut self.address_unknown, here);
        self.known.then_some(Meeting { at: meet, other, address: self.address, address_unknown })
    }

    fn source(&mut self, registers: &Registers, register: u8, address: usize) -> Source {
        let register = usize::from(register);
        let (mut whole, mut uniform) = (Taint::default(), None);
        match register {
            0..0x10 => whole = Taint::VERTEX,
            0x10..0x20 => return Source { taints: registers.temporary[register - 0x10], uniform },
            _ => {
                let index = register - 0x20;
                // There is nothing behind the last uniform.
                let at = |offset: i32| Some(index.wrapping_add_signed(offset as isize) & 0x7F).filter(|&at| at < 96);
                match address {
                    0 => {
                        uniform = at(0);
                        whole = uniform.map(Taint::uniform).unwrap_or_default();
                    }
                    // By the loop's counter: one of the registers the loop goes through.
                    3 => {
                        let turns = |&([turns, first, step, _], _): &([u8; 4], _), more: i32| {
                            let [turns, first, step] = [turns, first, step].map(i32::from);
                            (0..=turns + more).map(move |turn| first + turn * step)
                        };
                        let offsets: Vec<i32> = match self.loops.last() {
                            Some(last) if last.1.contains(&self.at) => turns(last, 0).collect(),
                            // After a loop the counter is a step behind the last turn, and after an inner one it is the
                            // outer one's again. (The C++ goes by the last loop's turns there.)
                            _ => self.loops.iter().flat_map(|it| turns(it, 1)).chain([0]).collect(),
                        };
                        for offset in offsets {
                            whole |= at(if offset > 127 { 0 } else { offset }).map(Taint::uniform).unwrap_or_default();
                        }
                    }
                    _ if !registers.address[address - 1].is_of_vertex() => {
                        self.known &= !self.address_unknown[address - 1];
                        let offset = i8::try_from(self.address[address - 1]).unwrap_or(0);
                        whole = at(offset.into()).map(Taint::uniform).unwrap_or_default();
                        // Where it reads depends on what the address was worked out from.
                        whole |= registers.address[address - 1];
                        self.control |= registers.address[address - 1];
                    }
                    _ => {}
                }
            }
        }
        Source { taints: [whole; 4], uniform }
    }
    /// Of a component of each.
    fn product(&mut self, factors: [(&Source, usize); 2]) -> Taint {
        let mut product = factors[0].0.taints[factors[0].1] | factors[1].0.taints[factors[1].1];
        for (factor, component) in factors {
            if let Some(index) = factor.uniform
                && self.uniforms.f[index][component].get() == 0.0
            {
                product = Taint::uniform(index);
                self.control |= product;
            }
        }
        product
    }

    /// What an arithmetic instruction makes of what the registers depend on. Others do nothing.
    fn apply(&mut self, instruction: Instruction, on: &mut Registers) {
        let Some(operands) = instruction.operands() else { return };
        let swizzle = Swizzle(self.swizzles[operands.descriptor]);
        let sources: [Source; 3] = from_fn(|n| {
            let address = if n == operands.wide { operands.address } else { 0 };
            self.source(on, operands.sources[n], address)
        });
        let [a, b, c]: [[Taint; 4]; 3] = from_fn(|n| from_fn(|i| sources[n].taints[swizzle.selector(n, i)]));
        let all = |taints: &[Taint]| [taints.iter().fold(Taint::default(), |all, &taint| all | taint); 4];
        let result: [Taint; 4] = match instruction.op() {
            op @ (Op::Mul | Op::Mad | Op::MadI) => from_fn(|i| {
                if op != Op::Mul && !swizzle.writes(i) {
                    // Pins nothing. (For a `mul` it does.)
                    return Taint::default();
                }
                let product =
                    self.product([(&sources[0], swizzle.selector(0, i)), (&sources[1], swizzle.selector(1, i))]);
                if op == Op::Mul { product } else { product | c[i] }
            }),
            Op::Cmp => {
                on.condition = from_fn(|i| a[i] | b[i]);
                return;
            }
            Op::Mova => {
                for i in (0..2).filter(|&i| swizzle.writes(i)) {
                    on.address[i] = a[i];
                    self.address_unknown[i] = self.other_side;
                }
                return;
            }
            Op::Add | Op::Max | Op::Min | Op::Sge | Op::SgeI | Op::Slt | Op::SltI => from_fn(|i| a[i] | b[i]),
            Op::Mov | Op::Flr => a,
            Op::Rcp | Op::Rsq => {
                self.reciprocal |= a[0];
                [a[0]; 4]
            }
            Op::Ex2 | Op::Lg2 => [a[0]; 4],
            Op::Dp3 => all(&[&a[..3], &b[..3]].concat()),
            // By all of both.
            _ => all(&[a, b].concat()),
        };
        let bank = if operands.dest < 0x10 { &mut on.output } else { &mut on.temporary };
        for i in (0..4).filter(|&i| swizzle.writes(i)) {
            bank[operands.dest & 0xF][i] = result[i];
        }
    }
}

/// For whoever asks why two draws did not compare alike: what was told so far.
#[derive(Default)]
pub(super) struct Explained {
    told: u32,
    runs: Vec<u64>,
}
impl Explained {
    #[allow(clippy::too_many_arguments)]
    fn tell(
        &mut self,
        regs: &RegsInternal,
        setup: &mut ShaderSetup,
        trace: &[TraceStep],
        known: bool,
        [control, matter]: [Taint; 2],
        read: UniformSet,
        registers: &Registers,
    ) {
        if self.told >= 40 {
            return;
        }
        self.told += 1;
        let list = |taint: Taint| {
            let uniforms: Vec<_> =
                (0..96).filter(|index| taint.0 >> index & 1 != 0).map(|index| index.to_string()).collect();
            let of_vertex = if taint.is_of_vertex() { " and the vertex" } else { "" };
            if uniforms.is_empty() { format!("none{of_vertex}") } else { uniforms.join(" ") + of_vertex }
        };
        let (program, entry, bools) = (setup.program_hash(), regs.vs.main_offset(), bool_bits(&setup.uniforms));
        // The run itself, once for each program and set of bools: place, instruction and operand pattern of each
        // instruction it came by, to be read with a disassembler.
        let run = hash_combine(hash_combine(program, entry.into()), bools.into());
        if self.runs.len() < 8 && !self.runs.contains(&run) {
            self.runs.push(run);
            let mut words = String::new();
            for step in trace {
                let Some(&word) = setup.program.get(step.at as usize) else { continue };
                let pattern = word & if word >> 26 >= 0x30 { 0x1F } else { 0x7F };
                let _ = write!(words, " {:03X}:{word:08X}:{:08X}", step.at, setup.swizzles[pattern as usize]);
            }
            log::info!(
                target: "HW.GPU",
                "Vertex shader {program:016X} from {entry:X}, bool uniforms {bools:04X}, its run:{words}"
            );
        }
        let mut outputs = String::new();
        for (register, taints) in registers.output.iter().enumerate() {
            if regs.vs.output_mask() >> register & 1 != 0 {
                let all = taints.iter().fold(Taint::default(), |all, &taint| all | taint);
                let _ = write!(outputs, "; o{register} by {}", list(all));
            }
        }
        log::info!(
            target: "HW.GPU",
            "Vertex shader {program:016X} from {entry:X}, bool uniforms {bools:04X}, traced over {} instructions: {}; its \
             way and what it multiplies by nothing go by uniforms {}{outputs}; in all {} of the {} uniforms it reads matter",
            trace.len(),
            if known {
                "followed to its end"
            } else {
                "not followed, it depends on the vertex where that cannot be gone into: nothing told"
            },
            list(control),
            (matter.0 & !Taint::VERTEX.0).count_ones(),
            read[0].count_ones() + read[1].count_ones(),
        );
    }
}
