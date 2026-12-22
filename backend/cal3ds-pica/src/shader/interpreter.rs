// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-exec`: runs a shader program word by word (`shader/shader_interpreter.cpp`).

use super::bytecode::{Instruction, Op, Operands, Swizzle};
use super::{AttributeBuffer, Emitter, PROGRAM_WORDS, ShaderEngine, ShaderSetup, ShaderUnit, Uniforms};
use crate::F24;
use crate::regs::ShaderRegs;
use std::array::from_fn;

/// Needs no preparation: small batches are done before the JIT has compiled their program.
#[derive(Clone, Copy, Debug, Default)]
pub struct Interpreter;

/// One instruction that ran. The integers of a loop are in [`Uniforms::i`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceStep {
    /// Of the instruction in the program. A run that leaves the memory ends with a step behind it.
    pub at: u32,
    /// Condition codes. Only a comparison changes them.
    pub condition: [bool; 2],
    /// Address registers after the instruction.
    pub address: [i32; 2],
}

impl ShaderEngine for Interpreter {
    fn prepare(&mut self, setup: &mut ShaderSetup, entry: u32) {
        assert!((entry as usize) < PROGRAM_WORDS);
        setup.entry = entry;
    }
    fn run(&self, setup: &ShaderSetup, unit: &mut ShaderUnit, emitter: Option<&mut dyn Emitter>) {
        execute(setup, unit, emitter, |_, _| {});
    }
}
impl Interpreter {
    /// Runs one vertex on a unit of its own and tells which instructions it came by (`ProduceDebugInfo`).
    pub fn trace(&self, setup: &ShaderSetup, config: &ShaderRegs, input: &AttributeBuffer) -> Vec<TraceStep> {
        let mut unit = ShaderUnit::default();
        unit.load_input(config, input);
        let mut steps = Vec::new();
        execute(setup, &mut unit, None, |at, unit| {
            steps.push(TraceStep { at, condition: unit.conditions(), address: [unit.address[0], unit.address[1]] });
        });
        steps
    }
}

/// Keeps the last `N` entries, as the hardware does: one more pushes the oldest out.
struct Stack<T, const N: usize> {
    items: [T; N],
    top: usize,
    len: usize,
}
impl<T: Copy + Default, const N: usize> Stack<T, N> {
    fn new() -> Self {
        Self { items: [T::default(); N], top: 0, len: 0 }
    }
    fn push(&mut self, item: T) {
        self.items[self.top % N] = item;
        self.top += 1;
        self.len = N.min(self.len + 1);
    }
    fn last(&mut self) -> Option<&mut T> {
        (self.len > 0).then(|| &mut self.items[(self.top - 1) % N])
    }
    fn pop(&mut self) {
        self.top -= 1;
        self.len -= 1;
    }
}
#[derive(Clone, Copy, Default)]
struct IfScope {
    else_at: u32,
    end: u32,
}
#[derive(Clone, Copy, Default)]
struct CallScope {
    end: u32,
    return_to: u32,
}
#[derive(Clone, Copy, Default)]
struct LoopScope {
    entry: u32,
    end: u32,
    left: u8,
    increment: u8,
    previous: i32,
}

/// `observe` is called after each instruction, with its place.
#[inline(always)]
fn execute(
    setup: &ShaderSetup,
    unit: &mut ShaderUnit,
    mut emitter: Option<&mut dyn Emitter>,
    mut observe: impl FnMut(u32, &ShaderUnit),
) {
    let mut ifs = Stack::<IfScope, 8>::new();
    let mut calls = Stack::<CallScope, 4>::new();
    let mut loops = Stack::<LoopScope, 4>::new();
    let uniforms = &setup.uniforms;
    let mut pc = setup.entry;
    let mut stop = false;
    while !stop {
        let at = pc;
        // The last word always counts as an `end`. Some games, such as Thunder Blade and After Burner II, have malformed
        // geometry shaders without one, and the program counter would grow without end.
        // TODO: how the console reacts to this. Most likely the counter wraps around.
        let instruction = match setup.program[..PROGRAM_WORDS - 1].get(at as usize) {
            Some(&word) => Instruction(word),
            None => Instruction::END,
        };
        pc = at + 1;
        let mut leaves_loop = false;

        if let Some(operands) = instruction.operands() {
            arithmetic(setup, unit, instruction, operands);
        } else {
            let (target, after) = (instruction.target(), instruction.target() + instruction.count());
            let op = instruction.op();
            // Whether a jump, call, branch or break is carried out.
            let taken = match op {
                Op::JmpC | Op::CallC | Op::IfC | Op::BreakC => instruction.condition(unit.conditions()),
                Op::CallU | Op::IfU => uniforms.b[instruction.bool_uniform()] != 0,
                Op::JmpU => (uniforms.b[instruction.bool_uniform()] != 0) != instruction.jumps_if_clear(),
                _ => true,
            };
            match op {
                Op::End => stop = true,
                Op::Nop => {}
                Op::JmpC | Op::JmpU => {
                    if taken {
                        pc = target;
                    }
                }
                Op::Call | Op::CallC | Op::CallU => {
                    if taken {
                        calls.push(CallScope { end: after, return_to: at + 1 });
                        pc = target;
                    }
                }
                Op::IfC | Op::IfU => {
                    if taken {
                        ifs.push(IfScope { else_at: target, end: after });
                    } else {
                        pc = target;
                    }
                }
                Op::Loop => {
                    let [count, start, increment, _] = uniforms.i[instruction.int_uniform()];
                    // Not as in the C++ interpreter, which sets the counter before it keeps the previous one, so that
                    // an inner loop leaves its own start behind. This is what the JIT does. Both can run one program:
                    // the interpreter takes small batches while the JIT compiles.
                    let previous = std::mem::replace(&mut unit.address[2], start.into());
                    loops.push(LoopScope { entry: at + 1, end: target + 1, left: count, increment, previous });
                }
                Op::Break | Op::BreakC => leaves_loop = taken,
                Op::Emit => match &mut emitter {
                    Some(emitter) => {
                        emitter.emit(&unit.output[unit.bank()]);
                        unit.output_bank ^= 1;
                    }
                    None => log::error!("EMIT in a vertex shader"),
                },
                Op::SetEmit => match &mut emitter {
                    Some(emitter) => {
                        emitter.set(instruction.emit_vertex(), instruction.emit_primitive(), instruction.emit_winding())
                    }
                    None => log::error!("SETEMIT in a vertex shader"),
                },
                _ => log::error!("Unhandled shader instruction {:#010x}", instruction.0),
            }
        }

        // The scopes are looked at in the order call, if, loop. One instruction can end several calls. A jump at the
        // end of a scope is never taken, which is why this goes by the place of the instruction, not by `pc`.
        let mut end = at + 1;
        for i in 0..4 {
            let Some(&mut call) = calls.last() else { break };
            if call.end != end {
                break;
            }
            // Bug of the hardware: when four calls end at once, the last one does not set the program counter.
            if i < 3 {
                pc = call.return_to;
                end = pc;
            }
            calls.pop();
        }
        // Of the others only one can end. They go by the place before any call was left, and what they do to the
        // program counter wins.
        if let Some(&mut branch) = ifs.last()
            && branch.else_at == at + 1
        {
            pc = branch.end;
            ifs.pop();
        }
        let nested = loops.len > 1;
        if let Some(innermost) = loops.last()
            && (innermost.end == at + 1 || leaves_loop)
        {
            unit.address[2] = unit.address[2].wrapping_add(innermost.increment.into());
            if !leaves_loop && innermost.left != 0 {
                innermost.left -= 1;
                pc = innermost.entry;
            } else {
                pc = innermost.end;
                // Only a surrounding loop gets its counter back.
                if nested {
                    unit.address[2] = innermost.previous;
                }
                loops.pop();
            }
        }
        observe(at, unit);
    }
}

fn read(unit: &ShaderUnit, uniforms: &Uniforms, register: u8, address: usize) -> [F24; 4] {
    let index = usize::from(register);
    match index {
        0..0x10 => unit.input[index],
        0x10..0x20 => unit.temporary[index - 0x10],
        _ if address == 0 => uniforms.f[index - 0x20],
        _ => {
            // An offset that does not fit a signed byte does nothing.
            let offset = i8::try_from(unit.address[address - 1]).unwrap_or(0);
            let index = (index - 0x20).wrapping_add_signed(offset.into()) & 0x7F;
            // There is nothing behind the last uniform, which reads as ones.
            uniforms.f.get(index).copied().unwrap_or([F24::ONE; 4])
        }
    }
}

/// From the first component on, starting with zero.
fn dot(a: &[F24], b: &[F24]) -> [F24; 4] {
    [a.iter().zip(b).fold(F24::ZERO, |sum, (&a, &b)| sum + a * b); 4]
}

#[inline]
fn arithmetic(setup: &ShaderSetup, unit: &mut ShaderUnit, instruction: Instruction, operands: Operands) {
    let swizzle = Swizzle(setup.swizzles[operands.descriptor]);
    let source = |unit: &ShaderUnit, n: usize| -> [F24; 4] {
        let address = if n == operands.wide { operands.address } else { 0 };
        let value = read(unit, &setup.uniforms, operands.sources[n], address);
        let value = from_fn(|i| value[swizzle.selector(n, i)]);
        if swizzle.negates(n) { value.map(|x| -x) } else { value }
    };
    let (a, b) = (source(unit, 0), source(unit, 1));
    let each = |f: fn(F24, F24) -> F24| from_fn(|i| f(a[i], b[i]));
    let truth = |f: fn(&F24, &F24) -> bool| from_fn(|i| if f(&a[i], &b[i]) { F24::ONE } else { F24::ZERO });
    // These read only the first component.
    let first = |f: fn(f32) -> f32| [F24::new(f(a[0].get())); 4];
    let result = match instruction.op() {
        Op::Add => each(|a, b| a + b),
        Op::Mul => each(|a, b| a * b),
        Op::Mad | Op::MadI => {
            let c = source(unit, 2);
            from_fn(|i| a[i] * b[i] + c[i])
        }
        Op::Flr => a.map(|x| F24::new(x.get().floor())),
        // In exactly this form, for what is not a number: max(0, NaN) is NaN, and max(NaN, 0) is 0. `f32::max` is not so.
        Op::Max => each(|a, b| if a > b { a } else { b }),
        Op::Min => each(|a, b| if a < b { a } else { b }),
        Op::Dp3 => dot(&a[..3], &b[..3]),
        Op::Dp4 => dot(&a, &b),
        Op::Dph | Op::DphI => dot(&[a[0], a[1], a[2], F24::ONE], &b),
        Op::Rcp => first(|x| 1.0 / x),
        Op::Rsq => first(|x| 1.0 / x.sqrt()),
        Op::Ex2 => first(f32::exp2),
        Op::Lg2 => first(f32::log2),
        Op::Mov => a,
        Op::Sge | Op::SgeI => truth(F24::ge),
        Op::Slt | Op::SltI => truth(F24::lt),
        Op::Mova => {
            for i in (0..2).filter(|&i| swizzle.writes(i)) {
                // TODO: how the console rounds.
                unit.address[i] = a[i].get() as i32;
            }
            return;
        }
        Op::Cmp => {
            // TODO: whether the write mask can restrict this to one of them.
            for (i, comparison) in instruction.comparisons().into_iter().enumerate() {
                let (a, b) = (a[i], b[i]);
                unit.condition[i] = u8::from(match comparison {
                    0 => a == b,
                    1 => a != b,
                    2 => a < b,
                    3 => a <= b,
                    4 => a > b,
                    5 => a >= b,
                    _ => {
                        log::error!("Unknown shader comparison {comparison}");
                        continue;
                    }
                });
            }
            return;
        }
        _ => {
            log::error!("Unhandled arithmetic shader instruction {:#010x}", instruction.0);
            return;
        }
    };
    let dest = match operands.dest {
        index @ 0..0x10 => &mut unit.output[unit.output_bank as usize & 1][index],
        index => &mut unit.temporary[index & 0xF],
    };
    for i in (0..4).filter(|&i| swizzle.writes(i)) {
        dest[i] = result[i];
    }
}
