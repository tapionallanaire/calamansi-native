// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: which temporaries a program reads before it writes them.

use crate::shader::bytecode::{Instruction, Op, Swizzle};

/// How deep calls, branches and loops are followed into each other.
const MOST_DEPTH: u32 = 8;

/// A bit for each of r0 to r15. Arithmetic is followed, `if` (both parts), loops (the body runs at least once) and calls.
/// A program that jumps or breaks out of a loop counts as one that reads them all.
pub(super) fn read_first(code: &[u32], swizzles: &[u32], entry: u32) -> u32 {
    let mut walk = Walk { code, swizzles, read_first: 0, steps: 0 };
    match walk.stretch(entry, code.len() as u32, 0, 0) {
        Some(_) => walk.read_first,
        None => 0xFFFF,
    }
}

struct Walk<'a> {
    code: &'a [u32],
    swizzles: &'a [u32],
    read_first: u32,
    /// Calls within calls can take the walk by the same code again and again.
    steps: usize,
}
impl Walk<'_> {
    /// Goes from `at` up to `end` with the temporaries in `written` written in full. Gives those written in full after
    /// it, or `None` if it gives up.
    fn stretch(&mut self, mut at: u32, end: u32, mut written: u32, depth: u32) -> Option<u32> {
        if depth > MOST_DEPTH {
            return None;
        }
        while at < end
            && let Some(&word) = self.code.get(at as usize)
        {
            self.steps += 1;
            if self.steps > self.code.len() * 64 {
                return None;
            }
            let instruction = Instruction(word);
            let op = instruction.op();
            let (target, after) = (instruction.target(), instruction.target() + instruction.count());
            if let Some(operands) = instruction.operands() {
                let sources = match op {
                    Op::Mad | Op::MadI => 3,
                    Op::Ex2 | Op::Lg2 | Op::Lit | Op::Flr | Op::Rcp | Op::Rsq | Op::Mova | Op::Mov => 1,
                    _ => 2,
                };
                for &source in &operands.sources[..sources] {
                    if (0x10..0x20).contains(&source) {
                        self.read_first |= 1 << (source & 0xF) & !written;
                    }
                }
                let swizzle = Swizzle(self.swizzles.get(operands.descriptor).copied().unwrap_or(0));
                if !matches!(op, Op::Cmp | Op::Mova)
                    && (0x10..0x20).contains(&operands.dest)
                    && (0..4).all(|component| swizzle.writes(component))
                {
                    written |= 1 << (operands.dest & 0xF);
                }
                at += 1;
                continue;
            }
            at = match op {
                Op::Nop | Op::Emit | Op::SetEmit => at + 1,
                Op::End => return Some(written),
                Op::Call => {
                    written = self.stretch(target, after, written, depth + 1)?;
                    at + 1
                }
                Op::CallC | Op::CallU => {
                    self.stretch(target, after, written, depth + 1)?;
                    at + 1
                }
                Op::IfU | Op::IfC if target > at => {
                    let taken = self.stretch(at + 1, target, written, depth + 1)?;
                    written = taken & self.stretch(target, after, written, depth + 1)?;
                    after
                }
                Op::Loop if target >= at => {
                    written = self.stretch(at + 1, target + 1, written, depth + 1)?;
                    target + 1
                }
                // A jump, a break, or what is not known.
                _ => return None,
            };
        }
        Some(written)
    }
}
