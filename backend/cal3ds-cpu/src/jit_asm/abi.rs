// SPDX-License-Identifier: GPL-3.0-or-later
//! Where the guest's registers are in translated code, and code that saves and loads registers.

use super::assembler::{Access, AddSub, Assembler, Indexing, PairOf, SP};
use super::host_reg;

/// Host registers of values that live within a block, in the order they are given out, where the guest's registers
/// stay in memory.
pub const GPR_ORDER: [u8; 21] = [19, 20, 21, 22, 23, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7, 8];
pub const FPR_ORDER: [u8; 24] =
    [8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31];

/// Where the guest's r0 to r14 are when they stay in host registers: in none of those that arguments and results of
/// calls travel in, so that neither the dispatcher nor a call out has to move them out of its way.
/// [`GPR_ORDER_PINNED`] is left for values that live within a block.
pub const GUEST_GPR: [u8; 15] = [7, 8, 9, 10, 11, 12, 13, 14, 15, 19, 20, 21, 22, 23, 29];
pub const GPR_ORDER_PINNED: [u8; 7] = [0, 1, 2, 3, 4, 5, 6];
/// The same with the guest's flags in the host's: without [`host_reg::NZCV`].
pub const GPR_ORDER_PINNED_FLAGS: [u8; 6] = [0, 1, 2, 3, 4, 5];

/// S registers of the guest that stay in host registers, each in one of its own, so that a result can be made right
/// in it (an operation on single precision clears the rest of its register). A double register of the guest is two
/// of them. The others stay in the state: the games' hot code uses them for one access in twelve.
/// [`FPR_ORDER_PINNED`] is left for values within a block; V0 to V7 stay what they are without it, registers that
/// emitters use by name and that arguments of calls travel in.
pub const GUEST_FPR_COUNT: u8 = 16;
pub const FPR_ORDER_PINNED: [u8; 8] = [8, 9, 10, 11, 12, 13, 14, 15];
/// Where the direct translator is in use, S16 to S23 are pinned as well, in V8 to V15. A call preserves the lower
/// halves of those, which is all there is in them.
pub const GUEST_FPR_COUNT_DIRECT: u8 = 24;
pub const FPR_ORDER_PINNED_DIRECT: [u8; 5] = [3, 4, 5, 6, 7];

/// The host register of a pinned S register of the guest.
pub const fn guest_fpr(s: u8) -> u8 {
    assert!(s < GUEST_FPR_COUNT_DIRECT);
    if s < GUEST_FPR_COUNT { 16 + s } else { s - 8 }
}
/// The S register of the guest that a host register is for.
pub const fn guest_of_fpr(host: u8) -> u8 {
    assert!(host >= 8 && host < 32);
    if host >= 16 { host - 16 } else { host + 8 }
}

/// Where the direct translator is in use: host registers that hold the host address of the guest's address space
/// plus a distance, the distances that most accesses are at whose base register is used for nothing else. An access
/// at one of them is one instruction, whatever the register holds in its upper half. They are none of what the IR
/// path keeps anything in from one block to the next.
pub const DIRECT_BASES: [DirectBase; 5] = [
    DirectBase { distance: 4, host: 0 },
    DirectBase { distance: 8, host: 1 },
    DirectBase { distance: 12, host: 3 },
    DirectBase { distance: 16, host: 5 },
    DirectBase { distance: 20, host: 6 },
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectBase {
    pub distance: u32,
    pub host: u8,
}

pub fn emit_direct_bases(code: &mut Assembler) {
    for base in DIRECT_BASES {
        code.add_sub_imm(AddSub::ADD.x(), base.host, host_reg::MEMORY, base.distance);
    }
}

/// X registers in the lower half, V registers in the upper.
pub type RegisterList = u64;

pub const fn list_x(register: u8) -> RegisterList {
    assert!(register < 31, "the stack pointer and the zero register cannot be saved");
    1 << register
}
pub const fn list_v(register: u8) -> RegisterList {
    assert!(register < 32);
    1 << (register + 32)
}

/// What a function has to give back as it was, and what a call may change. The link register and V8 to V15 are in
/// both: a call preserves the lower halves of those V registers only.
pub const CALLEE_SAVED: RegisterList = 0x0000_FF00_7FF8_0000;
/// Without the scratch registers x16 and x17.
pub const CALLER_SAVED: RegisterList = 0xFFFF_FFFF_4000_FFFF;

/// Bytes that [`emit_push`] needs for the X registers of the list, and for the V registers. The first are padded:
/// the stack pointer is a multiple of 16.
fn saved_sizes(list: RegisterList) -> (u32, u32) {
    ((list as u32).count_ones().next_multiple_of(2) * 8, ((list >> 32) as u32).count_ones() * 16)
}

fn transfer_saved(code: &mut Assembler, load: bool, list: RegisterList) {
    let mut group = |of: PairOf, list: u32, start: u32, size: u32| {
        let registers: Vec<u8> = (0..32).filter(|n| list >> n & 1 != 0).collect();
        for (pair, offset) in registers.chunks(2).zip((start..).step_by(2 * size as usize)) {
            match *pair {
                [a, b] => code.pair(load, of, [a, b], SP, offset as i32, Indexing::Offset),
                [a] if of == PairOf::Q => code.mem_q(load, a, SP, offset),
                [a] => code.mem_unsigned(Access { load, size: 3, sign: false, fp: false }, a, SP, offset / 8),
                _ => unreachable!(),
            }
        }
    };
    group(PairOf::X, list as u32, 0, 8);
    group(PairOf::Q, (list >> 32) as u32, saved_sizes(list).0, 16);
}

/// Saves the registers of `list` on the stack, V registers whole, and makes room for `frame_size` bytes below them.
pub fn emit_push(code: &mut Assembler, list: RegisterList, frame_size: u32) {
    let (x, v) = saved_sizes(list);
    code.add_sub_imm(AddSub::SUB.x(), SP, SP, x + v);
    transfer_saved(code, false, list);
    code.add_sub_imm(AddSub::SUB.x(), SP, SP, frame_size);
}
/// Undoes [`emit_push`] with the same arguments.
pub fn emit_pop(code: &mut Assembler, list: RegisterList, frame_size: u32) {
    let (x, v) = saved_sizes(list);
    code.add_sub_imm(AddSub::ADD.x(), SP, SP, frame_size);
    transfer_saved(code, true, list);
    code.add_sub_imm(AddSub::ADD.x(), SP, SP, x + v);
}

/// The guest's r0 to r14 between their host registers and the state in memory: the array of words `offset` bytes
/// into the state. Uses no other register and leaves the flags.
///
/// A load into the lower half of a register clears its upper half: code that takes a guest register for a 64-bit
/// value (an address) relies on that.
pub fn emit_transfer_guest_registers(code: &mut Assembler, load: bool, offset: u32) {
    for (pair, at) in GUEST_GPR.chunks(2).zip((offset..).step_by(8)) {
        match *pair {
            [a, b] => code.pair(load, PairOf::W, [a, b], host_reg::STATE, at as i32, Indexing::Offset),
            [a] => code.mem_unsigned(Access { load, ..Access::STORE_W }, a, host_reg::STATE, at / 4),
            _ => unreachable!(),
        }
    }
}

/// The guest's S0 up to `count` (even) registers, likewise.
pub fn emit_transfer_guest_fp_registers(code: &mut Assembler, load: bool, offset: u32, count: u8) {
    debug_assert!(count.is_multiple_of(2));
    for s in (0..count).step_by(2) {
        let at = offset as i32 + s as i32 * 4;
        code.pair(load, PairOf::S, [guest_fpr(s), guest_fpr(s + 1)], host_reg::STATE, at, Indexing::Offset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_register_has_two_uses() {
        let fixed = [host_reg::STATE, host_reg::HALT, host_reg::TICKS, host_reg::MEMORY, host_reg::ENTRY_TABLE];
        let mut x: Vec<u8> =
            GUEST_GPR.into_iter().chain(GPR_ORDER_PINNED).chain(fixed).chain(host_reg::SCRATCH).collect();
        x.push(18); // Belongs to the platform.
        x.sort_unstable();
        assert_eq!(x, (0..31).collect::<Vec<_>>());
        for base in DIRECT_BASES {
            assert!(GPR_ORDER_PINNED.contains(&base.host));
        }
        assert!(!GPR_ORDER_PINNED_FLAGS.contains(&host_reg::NZCV));

        let mut v: Vec<u8> = (0..GUEST_FPR_COUNT_DIRECT).map(guest_fpr).chain(FPR_ORDER_PINNED_DIRECT).collect();
        v.sort_unstable();
        assert_eq!(v, (3..32).collect::<Vec<_>>());
        for s in 0..GUEST_FPR_COUNT_DIRECT {
            assert_eq!(guest_of_fpr(guest_fpr(s)), s);
        }
        let v8_to_v15 = (8..16).fold(0, |list, v| list | list_v(v));
        assert_eq!(CALLER_SAVED & CALLEE_SAVED, list_x(30) | v8_to_v15);
        assert_eq!(CALLER_SAVED | CALLEE_SAVED, !(list_x(16) | list_x(17) | list_x(18) | 1 << 31));
    }

    // The words of these tests are what clang makes of the text beside them.
    #[test]
    fn guest_registers_go_to_their_places() {
        let mut a = Assembler::default();
        emit_transfer_guest_registers(&mut a, true, 0);
        #[rustfmt::skip]
        assert_eq!(a.code, [ // ldp w7, w8, [x28] ... ldr w29, [x28, #56]
            0x2940_2387, 0x2941_2B89, 0x2942_338B, 0x2943_3B8D, 0x2944_4F8F, 0x2945_5794, 0x2946_5F96, 0xB940_3B9D,
        ]);
        a.clear();
        emit_transfer_guest_fp_registers(&mut a, false, 68, GUEST_FPR_COUNT_DIRECT);
        #[rustfmt::skip]
        assert_eq!(a.code, [ // stp s16, s17, [x28, #68] ... stp s14, s15, [x28, #156]
            0x2D08_C790, 0x2D09_CF92, 0x2D0A_D794, 0x2D0B_DF96, 0x2D0C_E798, 0x2D0D_EF9A, 0x2D0E_F79C, 0x2D0F_FF9E,
            0x2D10_A788, 0x2D11_AF8A, 0x2D12_B78C, 0x2D13_BF8E,
        ]);
        a.clear();
        emit_direct_bases(&mut a);
        // add x0, x25, #4 ... add x6, x25, #20
        assert_eq!(a.code, [0x9100_1320, 0x9100_2321, 0x9100_3323, 0x9100_4325, 0x9100_5326]);
    }

    #[test]
    fn saves_an_odd_number_of_each_kind() {
        let list = list_x(19) | list_x(20) | list_x(30) | list_v(8) | list_v(9) | list_v(31);
        let mut a = Assembler::default();
        emit_push(&mut a, list, 4096);
        // sub sp, sp, #80; stp x19, x20, [sp]; str x30, [sp, #16]; stp q8, q9, [sp, #32]; str q31, [sp, #64];
        // sub sp, sp, #1, lsl #12
        assert_eq!(a.code, [0xD101_43FF, 0xA900_53F3, 0xF900_0BFE, 0xAD01_27E8, 0x3D80_13FF, 0xD140_07FF]);
        a.clear();
        emit_pop(&mut a, list, 4096);
        assert_eq!(a.code, [0x9140_07FF, 0xA940_53F3, 0xF940_0BFE, 0xAD41_27E8, 0x3DC0_13FF, 0x9101_43FF]);
        // All that a call may change fits as well.
        emit_push(&mut a, CALLER_SAVED, 0);
    }
}
