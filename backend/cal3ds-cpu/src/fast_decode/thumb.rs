// SPDX-License-Identifier: GPL-3.0-or-later
//! Thumb instructions.
//!
//! The ARM11 is an ARMv6K: of the 32-bit encodings it knows only the pairs of `bl` and `blx`. The others are here for
//! homebrew and patched code that was built for more.

use super::{
    ADD_OFFSET, ALWAYS, AddressSpace, CARRY_IS_BIT_31, FastOp, IMM_INVERTED, Mode, NO_REG, Opcode, Shift, arm, half,
};
use Opcode::*;

fn low(i: u16, shift: u32) -> u8 {
    (i >> shift & 7) as u8
}
fn nibble(i: u16, shift: u32) -> u8 {
    (i >> shift & 15) as u8
}
fn bit(i: u16, n: u32) -> bool {
    i >> n & 1 != 0
}
/// The PC as a load of a constant takes it.
fn aligned_pc(pc: u32) -> u32 {
    pc.wrapping_add(4) & !3
}

pub(super) fn decode(space: &AddressSpace, pc: u32) -> FastOp {
    let first = half(space, pc);
    if first >= 0xE800 {
        FastOp { size: 4, ..wide(first, half(space, pc.wrapping_add(2)), pc) }
    } else {
        FastOp { size: 2, ..short(first, pc) }
    }
}

/// Of a conditional branch.
pub(super) fn short_branch_target(i: u16, pc: u32) -> u32 {
    pc.wrapping_add(4).wrapping_add((i32::from(i as i8) * 2) as u32)
}

fn short(i: u16, pc: u32) -> FastOp {
    let words = u32::from(i & 0xFF) * 4;
    let imm5 = u32::from(i >> 6 & 31);
    let at_low = |handler| FastOp { rd: low(i, 0), rn: low(i, 3), ..FastOp::new(handler) };
    match i >> 11 {
        0..=2 => FastOp {
            rd: low(i, 0),
            rm: low(i, 3),
            rs: NO_REG,
            amount: imm5 as u8,
            shift: [Shift::Lsl, Shift::Lsr, Shift::Asr][usize::from(i >> 11)],
            ..FastOp::new([ThumbLslImm, ThumbLsrImm, ThumbAsrImm][usize::from(i >> 11)])
        },
        3 => {
            let handler = [ThumbAddReg3, ThumbSubReg3, ThumbAddImm3, ThumbSubImm3][usize::from(i >> 9 & 3)];
            let op = FastOp { rm: low(i, 6), rs: NO_REG, ..at_low(handler) };
            if bit(i, 10) { op.with_immediate(op.rm.into()) } else { op }
        }
        4..=7 => {
            let rd = low(i, 8);
            let handler = [ThumbMovImm8, ThumbCmpImm8, ThumbAddImm8, ThumbSubImm8][usize::from(i >> 11 & 3)];
            let rn = if handler == ThumbMovImm8 { 0 } else { rd };
            FastOp { rd, rn, ..FastOp::new(handler) }.with_immediate((i & 0xFF).into())
        }
        8 if !bit(i, 10) => alu(i),
        8 => high_registers(i, pc),
        9 => FastOp { rd: low(i, 8), imm: aligned_pc(pc).wrapping_add(words), ..FastOp::new(ThumbLdrPc) },
        10 | 11 => {
            const HANDLERS: [Opcode; 8] = [
                ThumbStrReg,
                ThumbStrhReg,
                ThumbStrbReg,
                ThumbLdrsb,
                ThumbLdrReg,
                ThumbLdrhReg,
                ThumbLdrbReg,
                ThumbLdrsh,
            ];
            FastOp { rm: low(i, 6), ..at_low(HANDLERS[usize::from(i >> 9 & 7)]) }
        }
        12..=17 => {
            let (handler, size) = match i >> 11 {
                12 => (ThumbStrImm5, 4),
                13 => (ThumbLdrImm5, 4),
                14 => (ThumbStrbImm5, 1),
                15 => (ThumbLdrbImm5, 1),
                16 => (ThumbStrhImm5, 2),
                _ => (ThumbLdrhImm5, 2),
            };
            FastOp { imm: imm5 * size, ..at_low(handler) }
        }
        18 => FastOp { rd: low(i, 8), imm: words, ..FastOp::new(ThumbStrSp) },
        19 => FastOp { rd: low(i, 8), imm: words, ..FastOp::new(ThumbLdrSp) },
        20 => FastOp { rd: low(i, 8), imm: aligned_pc(pc).wrapping_add(words), ..FastOp::new(ThumbAddPcImm) },
        21 => FastOp { rd: low(i, 8), imm: words, ..FastOp::new(ThumbAddSpImm) },
        22 | 23 => misc(i),
        24 | 25 => FastOp { rn: low(i, 8), ..FastOp::new(if bit(i, 11) { ThumbLdmia } else { ThumbStmia }) }
            .with_registers(i & 0xFF, true, false),
        26 | 27 => match nibble(i, 8) {
            0xE => FastOp::new(Invalid),
            0xF => FastOp { imm: (i & 0xFF).into(), ..FastOp::new(ThumbSwi) },
            cond => FastOp { imm: short_branch_target(i, pc), cond, ..FastOp::new(ThumbBCond) },
        },
        _ => {
            let offset = i32::from((i << 5) as i16 >> 4);
            FastOp { imm: pc.wrapping_add(4).wrapping_add(offset as u32), ..FastOp::new(ThumbB) }
        }
    }
}

fn alu(i: u16) -> FastOp {
    const HANDLERS: [Opcode; 16] = [
        ThumbAnd,
        ThumbEor,
        ThumbLslReg,
        ThumbLsrReg,
        ThumbAsrReg,
        ThumbAdc,
        ThumbSbc,
        ThumbRor,
        ThumbTst,
        ThumbNeg,
        ThumbCmpReg,
        ThumbCmn,
        ThumbOrr,
        ThumbMul,
        ThumbBic,
        ThumbMvn,
    ];
    let rd = low(i, 0);
    let op = FastOp { rd, rn: rd, rm: low(i, 3), rs: NO_REG, ..FastOp::new(HANDLERS[usize::from(i >> 6 & 15)]) };
    match op.handler {
        ThumbNeg | ThumbMvn | ThumbLslReg => FastOp { rn: 0, ..op },
        ThumbLsrReg => FastOp { rn: 0, shift: Shift::Lsr, ..op },
        ThumbAsrReg => FastOp { rn: 0, shift: Shift::Asr, ..op },
        ThumbRor => FastOp { rn: 0, shift: Shift::Ror, ..op },
        ThumbMul => FastOp { rn: 0, rs: rd, ..op },
        _ => op,
    }
}

/// The PC as an operand is a constant, except where it is the destination as well: an ARM op would leave Thumb then.
fn high_registers(i: u16, pc: u32) -> FastOp {
    let (rd, rm) = (low(i, 0) | nibble(i, 4) & 8, nibble(i, 3));
    let (handler, number) = match i >> 8 & 3 {
        0 => (ThumbAddHi, 4),
        1 => (ThumbCmpHi, 10),
        2 => (ThumbMovHi, 13),
        _ => return FastOp { rm, ..FastOp::new(if bit(i, 7) { ThumbBlxReg } else { ThumbBx }) },
    };
    if rm == 15 && rd != 15 {
        return arm::alu(number, false, rd, rd).with_immediate(pc.wrapping_add(4));
    }
    FastOp { rd, rm, ..FastOp::new(handler) }
}

fn misc(i: u16) -> FastOp {
    let with_registers = |handler| FastOp { rd: low(i, 0), rm: low(i, 3), ..FastOp::new(handler) };
    let which = usize::from(i >> 6 & 3);
    match i >> 8 & 15 {
        0 => {
            let handler = if bit(i, 7) { ThumbSubSpImm7 } else { ThumbAddSpImm7 };
            FastOp { imm: u32::from(i & 0x7F) * 4, ..FastOp::new(handler) }
        }
        2 => with_registers([ThumbSxth, ThumbSxtb, ThumbUxth, ThumbUxtb][which]),
        4 | 5 => FastOp::new(ThumbPush).with_registers(i & 0xFF | (i & 0x100) << 6, false, true),
        10 if which != 2 => with_registers([ThumbRev, ThumbRev16, Invalid, ThumbRevsh][which]),
        12 | 13 => FastOp::new(ThumbPop).with_registers(i & 0xFF | (i & 0x100) << 7, true, false),
        _ => FastOp::new(Invalid),
    }
}

/// `hw1` and `hw2` are the halfwords. Where ARM has the same instruction, its decoder does the work. The order matters.
fn wide(hw1: u16, hw2: u16, pc: u32) -> FastOp {
    if hw1 & 0xF800 == 0xF000
        && hw2 & 0x8000 != 0
        && let Some(op) = wide_branch(hw1, hw2, pc)
    {
        return op;
    }
    if nibble(hw2, 8) & 0xE == 0xA {
        return wide_vfp(hw1, hw2, pc);
    }
    let (h1, h2) = (u32::from(hw1), u32::from(hw2));
    let decode_arm = |i: u32| arm::decode(0xE000_0000 | i, pc);
    let (rn, rm, rd) = (h1 & 15, h2 & 15, h2 >> 8 & 15);

    match hw1 >> 9 {
        // `ldm`, `stm`, pairs
        0x74 if !bit(hw1, 6) => decode_arm(0x0800_0000 | (h1 & 0x3FF) << 16 | h2),
        0x74 => wide_pair(hw1, hw2, pc),
        // Data processing with a shifted register. The number of the operation goes through as it is.
        0x75 => decode_arm(
            (h1 >> 5 & 15) << 21
                | (h1 >> 4 & 1) << 20
                | rn << 16
                | rd << 12
                | (h2 >> 12 & 7) << 9
                | (h2 & 0xC0) << 1
                | (h2 & 0x30) << 1
                | rm,
        ),
        0x7C => wide_load_store(hw1, hw2, pc),
        0x7D if bit(hw1, 8) => {
            let multiply = |i: u32| decode_arm(i | 0x90 | rm << 8 | rn);
            let last = h2 >> 12;
            match (hw1 >> 4 & 15, hw2 >> 4 & 3) {
                // Only the low three bits of the operation are looked at, so this takes `smull` as well.
                (0 | 8, 0) if last == 15 => multiply(rd << 16),
                (0 | 8, 0) => multiply(0x0020_0000 | rd << 16 | last << 12),
                // `mls`
                (0 | 8, 1) => FastOp::new(Invalid),
                (8, _) => multiply(0x00C0_0000 | rd << 16 | last << 12),
                (10, _) => multiply(0x0080_0000 | rd << 16 | last << 12),
                (12, _) => multiply(0x00E0_0000 | rd << 16 | last << 12),
                (14, _) => multiply(0x00A0_0000 | rd << 16 | last << 12),
                _ => FastOp::new(Invalid),
            }
        }
        _ if hw1 & 0xFA00 == 0xF000 && !bit(hw2, 15) => wide_alu_immediate(hw1, hw2),
        _ if hw1 & 0xF800 == 0xF000 => {
            let lowest = h2 >> 12 & 7;
            let bit_field = |i: u32| decode_arm(i | (h2 & 31) << 16 | rd << 12 | (lowest << 2 | h2 >> 6 & 3) << 7 | rn);
            let imm12 = (h1 >> 10 & 1) << 11 | lowest << 8 | h2 & 0xFF;
            let immediate = |number, imm| arm::alu(number, false, rd as u8, rn as u8).with_immediate(imm);
            match hw1 & 0xFBF0 {
                0xF200 => immediate(4, imm12),
                0xF2A0 => immediate(2, imm12),
                0xF240 => immediate(13, rn << 12 | imm12),
                0xF2C0 => FastOp { rd: rd as u8, imm: rn << 12 | imm12, ..FastOp::new(Movt) },
                0xF360 | 0xF370 => bit_field(0x07C0_0010),
                0xF340 | 0xF350 => bit_field(0x07A0_0050),
                0xF3C0 | 0xF3D0 => bit_field(0x07E0_0050),
                _ => match hw1 & 0xFFF0 {
                    0xF3B0 => FastOp::new(if hw2 >> 4 & 15 == 2 { Clrex } else { Nop }),
                    0xF3E0 => decode_arm(0x010F_0000 | rd << 12),
                    0xF380 if hw2 & 0xFF00 == 0x8800 => decode_arm(0x0120_F000 | rd << 16 | rn),
                    _ => FastOp::new(Invalid),
                },
            }
        }
        _ => FastOp::new(Invalid),
    }
}

/// `hw1` is `11110...` and `hw2` has bit 15.
fn wide_branch(hw1: u16, hw2: u16, pc: u32) -> Option<FastOp> {
    let (h1, h2) = (u32::from(hw1), u32::from(hw2));
    let (s, j1, j2) = (h1 >> 10 & 1, h2 >> 13 & 1, h2 >> 11 & 1);
    let low = (h2 & 0x7FF) << 1;
    let (i1, i2) = (!(j1 ^ s) & 1, !(j2 ^ s) & 1);
    let far = if s != 0 { 0xFF00_0000 } else { 0 } | i1 << 23 | i2 << 22 | (h1 & 0x3FF) << 12 | low;
    let next = pc.wrapping_add(4);
    let link = |handler, imm| Some(FastOp { imm, aux: next | 1, ..FastOp::new(handler) });
    let jump = |cond, offset| Some(FastOp { cond, imm: next.wrapping_add(offset), ..FastOp::new(B) });
    match (bit(hw2, 14), bit(hw2, 12)) {
        (true, true) => link(ThumbBl, next.wrapping_add(far)),
        // To ARM code: bit 1 of the offset does not count.
        (true, false) => link(ThumbBlxImm, next.wrapping_add(far & !3) & !3),
        (false, true) => jump(ALWAYS, far),
        (false, false) => match nibble(hw1, 6) {
            // Status registers and barriers.
            0xE | 0xF => None,
            cond => {
                let near = if s != 0 { 0xFFF0_0000 } else { 0 } | j2 << 19 | j1 << 18 | (h1 & 0x3F) << 12 | low;
                jump(cond, near)
            }
        },
    }
}

/// Any encoding whose second half names coprocessor 10 or 11, whatever the first one is.
fn wide_vfp(hw1: u16, hw2: u16, pc: u32) -> FastOp {
    // The bits are those of ARM.
    if !matches!(hw1 >> 8, 0xEC..=0xEE) {
        return FastOp::new(Invalid);
    }
    let op = arm::decode(u32::from(hw1) << 16 | u32::from(hw2), pc);
    match op.handler {
        // The base is aligned, but `PcSetup` puts the plain PC into `r15`.
        VldrS | VldrD if op.rn == 15 => FastOp { imm: op.imm.wrapping_sub(pc.wrapping_add(4) & 3), ..op },
        // Unpredictable.
        VstrS | VstrD | VldmS | VldmD | VstmS | VstmD if op.rn == 15 => FastOp::new(Invalid),
        _ => op,
    }
}

fn wide_pair(hw1: u16, hw2: u16, pc: u32) -> FastOp {
    let (before, add, writeback, load) = (bit(hw1, 8), bit(hw1, 7), bit(hw1, 5), bit(hw1, 4));
    let (rn, rd, second) = (nibble(hw1, 0), nibble(hw2, 12), nibble(hw2, 8));
    // Without both this is the space of the exclusive accesses and table branches, which have no handlers here. The rest
    // is unpredictable, and a handler would reach beyond the registers.
    if !before && !writeback || rd == 15 || second == 15 || load && rd == second || rn == 15 && (!load || writeback) {
        return FastOp::new(Invalid);
    }
    let offset = u32::from(hw2 & 0xFF) * 4;
    let mut imm = if add { offset } else { offset.wrapping_neg() };
    if rn == 15 {
        // As for `vldr`.
        imm = imm.wrapping_sub(pc.wrapping_add(4) & 3);
    }
    let mode = match (before, writeback) {
        (true, false) => Mode::Offset,
        (true, true) => Mode::PreIndex,
        (false, _) => Mode::PostIndex,
    };
    FastOp { rd, rn, rm: NO_REG, rs: second, imm, mode, ..FastOp::new(if load { Ldrd } else { Strd }) }
}

/// Data processing with an immediate that is a pattern of bytes or rotated.
fn wide_alu_immediate(hw1: u16, hw2: u16) -> FastOp {
    let (operation, sets_flags, rn, rd) = (hw1 >> 5 & 15, bit(hw1, 4), nibble(hw1, 0), nibble(hw2, 8));
    let byte = u32::from(hw2 & 0xFF);
    let pattern = u32::from(hw1 >> 10 & 1) << 3 | u32::from(hw2 >> 12 & 7);
    let (mut imm, mut flags) = match pattern {
        0 => (byte, 0),
        1 => (byte << 16 | byte, 0),
        2 => (byte << 24 | byte << 8, 0),
        3 => (byte * 0x0101_0101, 0),
        _ => ((byte | 0x80).rotate_right(pattern << 1 | byte >> 7), CARRY_IS_BIT_31),
    };
    let number = match (operation, rn) {
        (1, _) => 14,
        (2, 15) => 13,
        (2, _) => 12,
        (3, 15) => 15,
        // ARM has no `orn`. The carry is that of the immediate before it is inverted.
        (3, _) => {
            imm = !imm;
            flags |= flags << 1;
            12
        }
        (4, _) => 1,
        (8, _) => 4,
        (10, _) => 5,
        (11, _) => 6,
        (13, _) => 2,
        (14, _) => 3,
        // `and`, and what is undefined.
        _ => 0,
    };
    let mut op = FastOp { flags, ..arm::alu(number, sets_flags, rd, rn) }.with_immediate(imm);
    if rd == 15 {
        op.handler = match op.handler {
            AndS => Tst,
            EorS => Teq,
            SubS => Cmp,
            AddS => Cmn,
            other => other,
        };
    }
    op
}
const _: () = assert!(IMM_INVERTED == CARRY_IS_BIT_31 << 1);

fn wide_load_store(hw1: u16, hw2: u16, pc: u32) -> FastOp {
    let (rn, rd) = (nibble(hw1, 0), nibble(hw2, 12));
    let handler = match (hw1 >> 5 & 3, bit(hw1, 4), bit(hw1, 8)) {
        (0, true, true) => LdrSB,
        (0, true, false) => LdrB,
        (0, false, _) => StrB,
        (1, true, true) => LdrSH,
        (1, true, false) => LdrH,
        (1, false, _) => StrH,
        (_, true, _) => Ldr,
        (_, false, _) => Str,
    };
    let op = FastOp { rd, rn, rm: NO_REG, ..FastOp::new(handler) };
    let signed = |add, offset: u16| if add { u32::from(offset) } else { u32::from(offset).wrapping_neg() };
    if rn == 15 {
        let target = aligned_pc(pc).wrapping_add(signed(bit(hw1, 7), hw2 & 0xFFF));
        return if handler == Ldr {
            FastOp { rd, imm: target, ..FastOp::new(LdrLit) }
        } else {
            // Rare. The offset is from the plain PC, which `PcSetup` puts into `r15`.
            FastOp { imm: target.wrapping_sub(pc.wrapping_add(4)), ..op }
        };
    }
    if bit(hw1, 7) {
        return FastOp { imm: (hw2 & 0xFFF).into(), ..op };
    }
    if bit(hw2, 11) {
        let mode = match (bit(hw2, 10), bit(hw2, 8)) {
            (true, false) => Mode::Offset,
            (true, true) => Mode::PreIndex,
            (false, _) => Mode::PostIndex,
        };
        return FastOp { imm: signed(bit(hw2, 9), hw2 & 0xFF), mode, ..op };
    }
    if hw2 & 0x0FC0 == 0 {
        return FastOp { rm: nibble(hw2, 0), amount: (hw2 >> 4 & 3) as u8, flags: ADD_OFFSET, ..op };
    }
    FastOp::new(Invalid)
}
