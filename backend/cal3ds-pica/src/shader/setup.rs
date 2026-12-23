// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-exec`: program, operand descriptors and uniforms of a shader (`pica/shader_setup.cpp`).

use super::bytecode::{Instruction, Op};
use super::{PROGRAM_WORDS, Uniforms};
use crate::regs::{PackedAttribute, ShaderRegs};
use bytemuck::Zeroable;
use cal3ds_api::{State, StateError, StateReader, StateWriter};
use cal3ds_common::math::{HashKeyMap, hash_combine, hash64};
use std::any::Any;
use std::sync::Arc;

type Words = Box<[u32; PROGRAM_WORDS]>;

/// One shader unit's program, uniforms and entry point. The geometry shader has one of its own.
pub struct ShaderSetup {
    pub uniforms: Uniforms,
    pub uniform_queue: PackedAttribute,
    /// Set by [`super::ShaderEngine::prepare`].
    pub entry: u32,
    /// Changed only by the functions here, which keep the hashes right.
    pub program: Words,
    pub swizzles: Words,
    /// Up to the last word that was ever changed: a shorter program over a longer one does not lower it.
    pub program_len: u32,
    pub swizzle_len: u32,
    pub uniforms_dirty: bool,
    /// Goes up when a float uniform changes, for what is worked out from their values.
    pub uniforms_epoch: u32,
    /// The compiled program, for the engine that prepared it.
    pub cached_shader: Option<Arc<dyn Any + Send + Sync>>,

    program_hash: Option<u64>,
    swizzle_hash: Option<u64>,
    // Worked out from the program, so not part of a state.
    /// By the state of the memory and the entry point.
    reached: HashKeyMap<Reached>,
    /// Values of the bools that host shaders are made for, by what is reachable.
    specialized: HashKeyMap<Vec<u16>>,
}

/// Most sets of bool values that host shaders are made for, per program.
const MAX_BOOL_SPECIALIZATIONS: usize = 32;
/// Most entries of `reached` and `specialized`.
const MAX_KEPT: usize = 1024;

/// What a run from one entry point can come to: the instructions on every path from there, both ways at each test,
/// the operand descriptors they name and the bool uniforms they test. A host shader is made of that, so it tells two
/// such shaders apart.
///
/// The whole memory does not: it keeps what earlier programs left behind a shorter one loaded over them, and a game
/// that loads a program for each material ends up with the same program in memory that differs from draw to draw past
/// its end (Fire Emblem Echoes: Shadows of Valentia: 185 states of the memory in ten seconds of a battle for 25
/// programs as far as they are run).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reached {
    /// Of the instructions, each with where it lies.
    pub code_hash: u64,
    /// Of the descriptors, in the instructions' order.
    pub swizzle_hash: u64,
    /// Bool uniforms that a branch tests.
    pub tested_bools: u16,
}

impl ShaderSetup {
    pub fn new() -> Self {
        Self {
            uniforms: Uniforms::zeroed(),
            uniform_queue: PackedAttribute::default(),
            entry: 0,
            program: bytemuck::zeroed_box(),
            swizzles: bytemuck::zeroed_box(),
            program_len: 0,
            swizzle_len: 0,
            uniforms_dirty: true,
            uniforms_epoch: 1,
            cached_shader: None,
            program_hash: None,
            swizzle_hash: None,
            reached: HashKeyMap::default(),
            specialized: HashKeyMap::default(),
        }
    }
    /// Bit per uniform.
    pub fn write_bools(&mut self, value: u32) {
        let bools = std::array::from_fn(|i| (value >> i & 1) as u8);
        self.uniforms_dirty |= self.uniforms.b != bools;
        self.uniforms.b = bools;
    }
    pub fn write_int(&mut self, index: u32, value: [u8; 4]) {
        let uniform = &mut self.uniforms.i[index as usize];
        self.uniforms_dirty |= *uniform != value;
        *uniform = value;
    }
    /// A run of words to the float uniform port. Returns the first uniform and the count that were written, whether
    /// their value changed or not.
    pub fn write_floats(&mut self, config: &mut ShaderRegs, words: &[u32]) -> Option<(u32, u32)> {
        let port = config.uniform_setup_mut();
        let float32 = port.is_float32();
        let mut written = None;
        for &word in words {
            if !self.uniform_queue.push(word, float32) {
                continue;
            }
            let value = self.uniform_queue.take(float32);
            let index = port.index();
            // Some games submit indices that do not exist, mainly 0x7F. The console ignores them.
            let Some(uniform) = self.uniforms.f.get_mut(index as usize) else { break };
            // As floats: the sign of a zero is no change, and what is not a number always is.
            let changed = *uniform != value;
            *uniform = value;
            self.uniforms_dirty |= changed;
            self.uniforms_epoch = self.uniforms_epoch.wrapping_add(changed as u32);
            port.set_index(index + 1);
            written.get_or_insert((index, 0)).1 += 1;
        }
        written
    }

    /// The range has to be inside of the memory. The command processor checks that.
    pub fn write_program(&mut self, offset: usize, words: &[u32]) {
        if let Some(end) = store_changed(&mut self.program[offset..][..words.len()], words) {
            self.program_len = self.program_len.max((offset + end) as u32);
            self.program_hash = None;
        }
    }
    /// The same for operand descriptors.
    pub fn write_swizzles(&mut self, offset: usize, words: &[u32]) {
        if let Some(end) = store_changed(&mut self.swizzles[offset..][..words.len()], words) {
            self.swizzle_len = self.swizzle_len.max((offset + end) as u32);
            self.swizzle_hash = None;
        }
    }
    /// The whole memory, with `len` as it was in the setup that this comes from. The hashes depend on it.
    pub fn replace_program(&mut self, program: &[u32; PROGRAM_WORDS], len: u32) {
        assert!(len as usize <= PROGRAM_WORDS);
        *self.program = *program;
        self.program_len = self.program_len.max(len);
        self.program_hash = None;
    }
    pub fn replace_swizzles(&mut self, swizzles: &[u32; PROGRAM_WORDS], len: u32) {
        assert!(len as usize <= PROGRAM_WORDS);
        *self.swizzles = *swizzles;
        self.swizzle_len = self.swizzle_len.max(len);
        self.swizzle_hash = None;
    }

    pub fn program_hash(&mut self) -> u64 {
        *self
            .program_hash
            .get_or_insert_with(|| hash64(bytemuck::cast_slice(&self.program[..self.program_len as usize])))
    }
    pub fn swizzle_hash(&mut self) -> u64 {
        *self
            .swizzle_hash
            .get_or_insert_with(|| hash64(bytemuck::cast_slice(&self.swizzles[..self.swizzle_len as usize])))
    }

    pub fn reached(&mut self, entry: u32) -> Reached {
        let key = [self.swizzle_hash(), entry.into()].into_iter().fold(self.program_hash(), hash_combine);
        if let Some(&known) = self.reached.get(&key) {
            return known;
        }
        let reached = follow(&self.program, &self.swizzles, entry);
        if self.reached.len() >= MAX_KEPT {
            self.reached.clear();
        }
        self.reached.insert(key, reached);
        reached
    }
    /// Bools that a host shader for a run from `entry` should have compiled in, as a mask, and their values out of
    /// `bools`.
    ///
    /// Programs test bools to select code paths, mostly with one set of values per material. A host shader that knows
    /// the values has only the paths taken, which host compilers deal with far better than with every path in the
    /// program. The price is a host shader per set, so a program gets a limited number of them. Draws with other
    /// values get an empty mask.
    pub fn bool_specialization(&mut self, bools: u16, entry: u32) -> (u16, u16) {
        let reached = self.reached(entry);
        if reached.tested_bools == 0 {
            return (0, 0);
        }
        let values = bools & reached.tested_bools;
        if self.specialized.len() >= MAX_KEPT {
            self.specialized.clear();
        }
        let sets = self.specialized.entry(hash_combine(reached.code_hash, reached.swizzle_hash)).or_default();
        if !sets.contains(&values) {
            if sets.len() == MAX_BOOL_SPECIALIZATIONS {
                return (0, 0);
            }
            sets.push(values);
        }
        (reached.tested_bools, values)
    }
}
impl Default for ShaderSetup {
    fn default() -> Self {
        Self::new()
    }
}

/// Copies and returns the end of what changed. Most uploads change nothing, or a few words.
fn store_changed(to: &mut [u32], from: &[u32]) -> Option<usize> {
    if to == from {
        return None;
    }
    let last = to.iter().zip(from).rposition(|(old, new)| old != new)?;
    to.copy_from_slice(from);
    Some(last + 1)
}

/// Follows every stretch of code the program can run: from where it begins to the instruction that ends the program,
/// or to where the stretch ends (the return of a call, the end of a loop's body or of a branch).
///
/// The translation to a host shader follows the same stretches, those of both outcomes of a test among them unless it
/// knows the outcome, so it reads nothing that is not followed here.
fn follow(program: &[u32; PROGRAM_WORDS], swizzles: &[u32; PROGRAM_WORDS], entry: u32) -> Reached {
    const END: u32 = PROGRAM_WORDS as u32;
    // For each instruction come to, the farthest end it was followed to.
    let mut ends = [0u32; PROGRAM_WORDS];
    let mut stretches = Vec::with_capacity(64);
    let add = |stretches: &mut Vec<(u32, u32)>, begin: u32, end: u32| {
        if begin < END && begin != end {
            // One that begins past its end runs to the end of the memory, as the translation takes it.
            stretches.push((begin, if begin < end { end.min(END) } else { END }));
        }
    };
    add(&mut stretches, entry, END);

    let mut reached = Reached::default();
    while let Some((begin, end)) = stretches.pop() {
        for at in begin..end {
            if ends[at as usize] >= end {
                // Followed from here before, as far or farther.
                break;
            }
            ends[at as usize] = end;
            let instruction = Instruction(program[at as usize]);
            let (target, after) = (instruction.target(), instruction.target() + instruction.count());
            let op = instruction.op();
            if matches!(op, Op::CallU | Op::IfU | Op::JmpU) {
                reached.tested_bools |= 1 << instruction.bool_uniform();
            }
            match op {
                Op::End => break,
                Op::JmpC | Op::JmpU => add(&mut stretches, target, end),
                Op::Call | Op::CallC | Op::CallU => add(&mut stretches, target, after),
                Op::IfC | Op::IfU => {
                    // The first branch, the second, and what comes after both.
                    add(&mut stretches, at + 1, target);
                    add(&mut stretches, target, after);
                    add(&mut stretches, after, end);
                }
                Op::Loop => {
                    // The body, and what comes after it.
                    add(&mut stretches, at + 1, target + 1);
                    add(&mut stretches, target + 1, end);
                }
                _ => {}
            }
        }
    }

    let mut code = Vec::with_capacity(1024);
    let mut descriptors = Vec::with_capacity(512);
    for (at, _) in ends.iter().enumerate().filter(|(_, end)| **end != 0) {
        code.extend([at as u32, program[at]]);
        if let Some(operands) = Instruction(program[at]).operands() {
            descriptors.push(swizzles[operands.descriptor]);
        }
    }
    reached.code_hash = hash64(bytemuck::cast_slice(&code));
    reached.swizzle_hash = hash64(bytemuck::cast_slice(&descriptors));
    reached
}

impl State for ShaderSetup {
    /// Without the hashes, which are made again. The memory behind the lengths is zero.
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.uniforms);
        w.pod(&self.uniform_queue);
        w.slice(&self.program[..self.program_len as usize]);
        w.slice(&self.swizzles[..self.swizzle_len as usize]);
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let uniforms: Uniforms = r.pod()?;
        let queue: PackedAttribute = r.pod()?;
        let program: Vec<u32> = r.vec()?;
        let swizzles: Vec<u32> = r.vec()?;
        if queue.index >= 4 || uniforms.b.iter().any(|&b| b > 1) {
            return Err(StateError::Invalid("shader uniforms"));
        }
        if program.len() > PROGRAM_WORDS || swizzles.len() > PROGRAM_WORDS {
            return Err(StateError::Invalid("size of a shader program"));
        }
        self.uniforms = uniforms;
        self.uniform_queue = queue;
        for (to, from) in [(&mut self.program, &program), (&mut self.swizzles, &swizzles)] {
            to[..from.len()].copy_from_slice(from);
            to[from.len()..].fill(0);
        }
        self.program_len = program.len() as u32;
        self.swizzle_len = swizzles.len() as u32;
        self.program_hash = None;
        self.swizzle_hash = None;
        self.uniforms_dirty = true;
        self.uniforms_epoch = self.uniforms_epoch.wrapping_add(1);
        Ok(())
    }
}
