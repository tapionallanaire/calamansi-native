// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-concurrency-host`: how generated arm64 code saves registers and calls host functions.
//!
//! It appends instruction words, so that every emitter can use it. A set of registers is a `u64`: bits 0 to 30
//! are X0 to X30, bits 32 to 63 are Q0 to Q31.

pub const ALL_GPRS: u64 = 0x0000_0000_7FFF_FFFF;
pub const ALL_FPRS: u64 = 0xFFFF_FFFF_0000_0000;
/// X0 to X15, X30 and the vector registers. X16 to X18 are missing: scratch of the linker and the platform's.
/// Q8 to Q15 are in both sets because a call keeps only their lower halves.
pub const CALLER_SAVED: u64 = 0xFFFF_FFFF_4000_FFFF;
/// X19 to X30, Q8 to Q15.
pub const CALLEE_SAVED: u64 = 0x0000_FF00_7FF8_0000;

/// For addresses of host functions; X16 is what linkers use for the same.
const VENEER: u32 = 16;
const SP: u32 = 31;

const SUB: u32 = 0xD100_0000;
const ADD: u32 = 0x9100_0000;
const STORE: u32 = 0;
const LOAD: u32 = 1 << 22; // In all four store instructions used here.

/// Moves SP down and stores the registers, then moves SP down by `frame_size` for the caller's own use.
/// `frame_size` is a multiple of 16.
pub fn push_registers(code: &mut Vec<u32>, regs: u64, frame_size: u32) {
    move_sp(code, SUB, saved_size(regs, frame_size));
    transfer(code, regs, STORE);
    move_sp(code, SUB, frame_size);
}

/// Undoes [`push_registers`] with the same arguments.
pub fn pop_registers(code: &mut Vec<u32>, regs: u64, frame_size: u32) {
    move_sp(code, ADD, frame_size);
    transfer(code, regs, LOAD);
    move_sp(code, ADD, saved_size(regs, frame_size));
}

/// Calls `target` from an instruction that will be at `pc`. Uses X16 if `BL` does not reach that far.
pub fn call_far(code: &mut Vec<u32>, pc: u64, target: u64) {
    if let Some(offset) = bl_offset(pc, target) {
        code.push(0x9400_0000 | ((offset >> 2) as u32 & 0x03FF_FFFF));
        return;
    }
    code.push(0xD280_0000 | (target as u32 & 0xFFFF) << 5 | VENEER); // MOVZ
    for half in 1..4 {
        let bits = (target >> (16 * half)) as u32 & 0xFFFF;
        if bits != 0 {
            code.push(0xF280_0000 | (half as u32) << 21 | bits << 5 | VENEER); // MOVK
        }
    }
    code.push(0xD63F_0000 | VENEER << 5); // BLR
}

/// The distance if `BL` reaches it: 128 MiB either way.
pub fn bl_offset(pc: u64, target: u64) -> Option<i64> {
    let offset = target.wrapping_sub(pc) as i64;
    (-(1 << 27)..1 << 27).contains(&offset).then_some(offset)
}

fn gprs_size(regs: u64) -> u32 {
    (regs & ALL_GPRS).count_ones().next_multiple_of(2) * 8
}

/// Counts the frame although SP moves by it once more, as the C++ does. It costs stack and nothing else, and the
/// saved registers stay where the C++ has them.
fn saved_size(regs: u64, frame_size: u32) -> u32 {
    debug_assert!(frame_size.is_multiple_of(16), "SP must stay aligned");
    gprs_size(regs) + (regs & ALL_FPRS).count_ones() * 16 + frame_size
}

/// `ADD` or `SUB` of SP, in two steps if the value has more than 12 bits.
fn move_sp(code: &mut Vec<u32>, op: u32, bytes: u32) {
    assert!(bytes < 1 << 24);
    let sp = SP << 5 | SP;
    if bytes >> 12 != 0 {
        code.push(op | 1 << 22 | (bytes >> 12) << 10 | sp);
    }
    if bytes & 0xFFF != 0 {
        code.push(op | (bytes & 0xFFF) << 10 | sp);
    }
}

/// Pairs, then the last one alone. General registers are at the bottom.
fn transfer(code: &mut Vec<u32>, regs: u64, direction: u32) {
    let mut transfer = |mask: u32, base: u32, size: u32, pair: u32, single: u32| {
        let list: Vec<u32> = (0..32).filter(|i| mask >> i & 1 != 0).collect();
        for (i, regs) in list.chunks(2).enumerate() {
            let slot = base / size + 2 * i as u32;
            code.push(match *regs {
                [a, b] => pair | direction | slot << 15 | b << 10 | SP << 5 | a,
                [a] => single | direction | slot << 10 | SP << 5 | a,
                _ => unreachable!("chunks of two"),
            });
        }
    };
    transfer((regs & ALL_GPRS) as u32, 0, 8, 0xA900_0000, 0xF900_0000); // STP, STR of X
    transfer((regs >> 32) as u32, gprs_size(regs), 16, 0xAD00_0000, 0x3D80_0000); // STP, STR of Q
}

/// The expected words are from the assembler of the NDK.
#[cfg(test)]
mod tests {
    use super::*;

    fn emitted(emit: impl FnOnce(&mut Vec<u32>)) -> Vec<u32> {
        let mut code = Vec::new();
        emit(&mut code);
        code
    }

    #[test]
    fn registers_are_saved_in_pairs_and_restored() {
        // The frame of a compiled shader.
        assert_eq!(
            emitted(|c| push_registers(c, CALLEE_SAVED, 16)),
            [
                0xD103C3FF, 0xA90053F3, 0xA9015BF5, 0xA90263F7, 0xA9036BF9, 0xA90473FB, 0xA9057BFD, 0xAD0327E8,
                0xAD042FEA, 0xAD0537EC, 0xAD063FEE, 0xD10043FF
            ]
        );
        // X3, X5, X30, Q0, Q7, Q31. X31 is not a register to save.
        let odd = 0x8000_0081_C000_0028;
        assert_eq!(
            emitted(|c| push_registers(c, odd, 0)),
            [0xD10143FF, 0xA90017E3, 0xF9000BFE, 0xAD011FE0, 0x3D8013FF]
        );
        assert_eq!(emitted(|c| pop_registers(c, odd, 0)), [0xA94017E3, 0xF9400BFE, 0xAD411FE0, 0x3DC013FF, 0x910143FF]);
        assert_eq!(
            emitted(|c| push_registers(c, 1, 0x1230)),
            [0xD14007FF, 0xD10903FF, 0xF90003E0, 0xD14007FF, 0xD108C3FF]
        );
        assert!(emitted(|c| push_registers(c, 0, 0)).is_empty());
    }

    #[test]
    fn far_calls_go_through_x16() {
        let call = |pc, target| emitted(|c| call_far(c, pc, target));
        assert_eq!(call(0, 0x7F_DEAD_BEEC), [0xD297DD90, 0xF2BBD5B0, 0xF2C00FF0, 0xD63F0200]);
        assert_eq!(call(0, 0x7F_0000_0010), [0xD2800210, 0xF2C00FF0, 0xD63F0200]);
        const PC: u64 = 0x7F_1000_0000;
        assert_eq!(call(PC, PC + 0x7FF_FFFC), [0x95FFFFFF]);
        assert_eq!(call(PC, PC - 0x800_0000), [0x96000000]);
        assert_eq!(call(PC, PC - 4), [0x97FFFFFF]);
        assert!(call(PC, PC + 0x800_0000).len() > 1);
        assert!(call(PC, PC - 0x800_0004).len() > 1);
    }
}
