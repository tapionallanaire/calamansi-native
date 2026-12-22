// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: Shader program analysis and command-list repeat (reuse of unchanged render results).
//!
//! What a shader program reads, and what can make a difference to what it puts out, found by following its code.

mod matter;
mod temporaries;
#[cfg(test)]
mod tests;

use crate::facts::UniformSet;
use crate::regs::RegsInternal;
use crate::shader::bytecode::{Instruction, Op};
use crate::shader::{Interpreter, ShaderSetup, Uniforms};
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::{HashKeyMap, hash_combine};
use matter::Matter;

const ALL: UniformSet = [u64::MAX; 2];
/// Most programs, by entry point and bools, whose reads are kept.
const MOST_READS: usize = 256;
/// Most results of [`matter`] that are kept.
const MOST_MATTERS: usize = 512;
/// Most geometry programs whose temporaries are kept.
const MOST_TEMPORARIES: usize = 64;

/// What a walk over the code of a program came by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Reads {
    /// Float uniforms that are read at their own place.
    floats: UniformSet,
    /// A table is read: a uniform by way of an address register or a loop's counter.
    indexed: bool,
    /// Bit per int uniform that a loop counts by.
    ints: u32,
}

/// Everything here is worked out once per program and kept.
#[derive(Default)]
pub struct ProgramAnalysis {
    reads: HashKeyMap<Reads>,
    /// A program has a result for each set of values of the uniforms its way depends on.
    matter: HashKeyMap<Vec<Matter>>,
    matters: usize,
    temporaries: HashKeyMap<u32>,
    explained: matter::Explained,
}
impl ProgramAnalysis {
    /// Hash of the code that can run from `entry`, whichever way its branches go.
    pub fn runnable_hash(&mut self, setup: &mut ShaderSetup, entry: u32) -> u64 {
        // The setup keeps it for the host's shaders, which are made of the same.
        let reached = setup.reached(entry);
        hash_combine(reached.code_hash, reached.swizzle_hash)
    }
    /// The bools decide which branches run. A game has one program serve many kinds of draw, and switches parts of it on
    /// and off with them. The part that is off may read uniforms that the game does not set for this kind of draw at all,
    /// which hold what another draw left there (New Super Mario Bros. 2: the first draws of each eye's run would read
    /// uniform 14 on a branch they do not take, and it is not the same before the two runs). So this goes by the bools as
    /// they are.
    fn reads(&mut self, setup: &mut ShaderSetup, entry: u32) -> Reads {
        let bools = bool_bits(&setup.uniforms);
        let key = hash_combine(self.runnable_hash(setup, entry), u64::from(entry) | u64::from(bools) << 32);
        if let Some(&known) = self.reads.get(&key) {
            return known;
        }
        let code = &setup.program[..];
        // One that is not gone through to its end may read anything. (The C++ goes on with what it found so far.)
        let reads = walk(code, entry, Some(bools)).or_else(|| walk(code, entry, None)).unwrap_or(Reads {
            floats: ALL,
            indexed: true,
            ints: 0xF,
        });
        if self.reads.len() >= MOST_READS {
            self.reads.clear();
        }
        self.reads.insert(key, reads);
        reads
    }
    /// Float uniforms that the program reads with its bools as they are.
    ///
    /// Without tables (the bones of a skinned model): how far into one it reads is not known here, and what lies beyond a
    /// model's own bones is what other models left there.
    pub fn floats_read(&mut self, setup: &mut ShaderSetup, entry: u32) -> UniformSet {
        self.reads(setup, entry).floats
    }
    /// The same, but all of them if it reads a table.
    pub(crate) fn floats_read_with_tables(&mut self, setup: &mut ShaderSetup, entry: u32) -> UniformSet {
        let reads = self.reads(setup, entry);
        if reads.indexed { ALL } else { reads.floats }
    }
    /// Int uniforms that a loop counts by.
    pub fn ints_read(&mut self, setup: &mut ShaderSetup, entry: u32) -> u32 {
        self.reads(setup, entry).ints
    }
    /// Uniforms whose value can change what the fragments of this draw are made of, and those of which even the sign of a
    /// zero can. If it cannot be told, those that the program reads, and all.
    pub fn floats_that_matter(
        &mut self,
        regs: &RegsInternal,
        setup: &mut ShaderSetup,
        interpreter: &mut Interpreter,
    ) -> (UniformSet, UniformSet) {
        if !Experiment::AllUniformsRead.on()
            && let Some(found) = self.matter(regs, setup, interpreter)
        {
            return found;
        }
        (self.floats_read(setup, regs.vs.main_offset()), ALL)
    }
    fn matter(
        &mut self,
        regs: &RegsInternal,
        setup: &mut ShaderSetup,
        interpreter: &mut Interpreter,
    ) -> Option<(UniformSet, UniformSet)> {
        let program = self.runnable_hash(setup, regs.vs.main_offset());
        let key = matter::key(regs, &setup.uniforms, program);
        if let Some(known) = self.matter.get(&key).and_then(|all| Matter::for_values(all, &setup.uniforms)) {
            return known.found;
        }
        let read = self.floats_read(setup, regs.vs.main_offset());
        let new = Matter::follow(regs, setup, interpreter, read, &mut self.explained);
        let found = new.found;
        if self.matters >= MOST_MATTERS {
            self.matter.clear();
            self.matters = 0;
        }
        self.matters += 1;
        self.matter.entry(key).or_default().push(new);
        found
    }
    /// Temporaries, a bit for each, that the program can read before it has written all four of their components. What the
    /// shader unit held in them before can make a difference to it.
    pub fn temporaries_read_first(&mut self, setup: &mut ShaderSetup, entry: u32) -> u32 {
        let key = hash_combine(self.runnable_hash(setup, entry), entry.into());
        if let Some(&known) = self.temporaries.get(&key) {
            return known;
        }
        let found = temporaries::read_first(&setup.program[..], &setup.swizzles[..], entry);
        log::info!(
            target: "HW.GPU",
            "Geometry program {key:016X} at {entry}: temporaries read before written {found:04X}"
        );
        if self.temporaries.len() >= MOST_TEMPORARIES {
            self.temporaries.clear();
        }
        self.temporaries.insert(key, found);
        found
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

fn bool_bits(uniforms: &Uniforms) -> u32 {
    uniforms.b.iter().enumerate().fold(0, |bits, (index, &on)| bits | u32::from(on != 0) << index)
}

/// Goes through the code from `entry` on. A branch on a bool uniform goes by `bools`, or both ways without them. `None`
/// if that takes too many steps.
fn walk(code: &[u32], entry: u32, bools: Option<u32>) -> Option<Reads> {
    let size = code.len() as u32;
    let mut reads = Reads::default();
    let mut seen = vec![false; code.len()];
    let mut steps = 0;
    // Stretches of the program still to go through: from, up to.
    let mut stretches = vec![(entry, size)];
    while let Some((mut next, mut end)) = stretches.pop() {
        while next < end && next < size {
            let at = next;
            next += 1;
            steps += 1;
            if steps > code.len() * 64 {
                return None;
            }
            let instruction = Instruction(code[at as usize]);
            let op = instruction.op();
            if op == Op::End {
                break;
            }
            let was_seen = std::mem::replace(&mut seen[at as usize], true);
            let (target, after) = (instruction.target(), instruction.target() + instruction.count());
            let on = bools.map(|bools| bools >> instruction.bool_uniform() & 1 != 0);
            // What a call or a jump leads to is gone through as well. What an `if` or a loop covers follows it and is gone
            // through anyway, but for an `if` on a bool, of which only one part runs, and for what is behind a part that
            // ends the program or jumps away. (The C++ misses that here, though not in its hash of the program.)
            match op {
                Op::Call | Op::CallC if !was_seen => stretches.push((target, after)),
                Op::CallU if on != Some(false) && !was_seen => stretches.push((target, after)),
                // From here to the target if the bool is on, the count from there if not.
                Op::IfU if target > at => match on {
                    Some(true) => {
                        stretches.push((after, end));
                        end = target;
                    }
                    Some(false) => next = target,
                    None if !was_seen => stretches.extend([(after, end), (target, after)]),
                    None => {}
                },
                Op::IfC if !was_seen => stretches.extend([(after, end), (target, after)]),
                Op::Loop => {
                    reads.ints |= 1 << instruction.int_uniform();
                    if !was_seen {
                        stretches.push((target + 1, end));
                    }
                }
                Op::JmpC if !was_seen => stretches.push((target, size)),
                Op::JmpU => {
                    let taken = on.map(|on| on != instruction.jumps_if_clear());
                    if taken != Some(false) && !was_seen {
                        stretches.push((target, size));
                    }
                    if taken == Some(true) {
                        break;
                    }
                }
                _ => {}
            }
            if !was_seen && let Some(operands) = instruction.operands() {
                // Only the wide one can be a uniform.
                let Some(uniform) = usize::from(operands.sources[operands.wide]).checked_sub(0x20) else { continue };
                if operands.address != 0 {
                    reads.indexed = true;
                } else {
                    reads.floats[uniform / 64] |= 1 << (uniform % 64);
                }
            }
        }
    }
    Some(reads)
}
