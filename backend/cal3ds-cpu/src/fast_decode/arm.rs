// SPDX-License-Identifier: GPL-3.0-or-later
//! ARM instructions, one function per space of bits 25 to 27.

use super::{ADD_OFFSET, ALWAYS, CARRY_IS_BIT_31, FastOp, Mode, NO_REG, Opcode, Shift};
use Opcode::*;

/// Data processing by bits 21 to 24, without and with the S bit.
const ALU: [[Opcode; 2]; 16] = [
    [And, AndS],
    [Eor, EorS],
    [Sub, SubS],
    [Rsb, RsbS],
    [Add, AddS],
    [Adc, AdcS],
    [Sbc, SbcS],
    [Rsc, RscS],
    [Tst, Tst],
    [Teq, Teq],
    [Cmp, Cmp],
    [Cmn, Cmn],
    [Orr, OrrS],
    [Mov, MovS],
    [Bic, BicS],
    [Mvn, MvnS],
];

fn bit(i: u32, n: u32) -> bool {
    i >> n & 1 != 0
}
fn nibble(i: u32, shift: u32) -> u8 {
    (i >> shift & 15) as u8
}
fn shift_type(bits: u32) -> Shift {
    [Shift::Lsl, Shift::Lsr, Shift::Asr, Shift::Ror][(bits & 3) as usize]
}
fn invalid() -> FastOp {
    FastOp::new(Invalid)
}
/// With the registers where most instructions have them.
fn with_rd_rn_rm(handler: Opcode, i: u32) -> FastOp {
    FastOp { rd: nibble(i, 12), rn: nibble(i, 16), rm: nibble(i, 0), ..FastOp::new(handler) }
}
fn with_rd_rm(handler: Opcode, i: u32) -> FastOp {
    FastOp { rn: 0, ..with_rd_rn_rm(handler, i) }
}

/// Data processing by its number in the ARM encoding. `mov` and `mvn` have no first operand.
pub(super) fn alu(number: u32, sets_flags: bool, rd: u8, rn: u8) -> FastOp {
    let handler = ALU[number as usize][usize::from(sets_flags)];
    let rn = if matches!(handler, Mov | MovS | Mvn | MvnS) { 0 } else { rn };
    FastOp { rd, rn, ..FastOp::new(handler) }
}

pub(super) fn branch_target(i: u32, pc: u32) -> u32 {
    pc.wrapping_add(8).wrapping_add(((i << 8) as i32 >> 6) as u32)
}

pub(super) fn decode(i: u32, pc: u32) -> FastOp {
    let cond = nibble(i, 28);
    let op = match i >> 25 & 7 {
        5 => branch(i, pc),
        // The core takes condition 15 as "always", so nothing of this space may reach the decoders below: `pld` would
        // be a load of the PC.
        _ if cond == 15 => unconditional(i),
        0 => register_or_misc(i),
        1 => alu_immediate(i),
        2 => load_store_immediate(i),
        3 => media_or_load_store(i),
        4 => multiple(i),
        7 if bit(i, 24) => FastOp { imm: i & 0xFF_FFFF, ..FastOp::new(Swi) },
        _ => coprocessor(i),
    };
    FastOp { size: 4, cond: if cond == 15 { ALWAYS } else { cond }, ..op }
}

fn unconditional(i: u32) -> FastOp {
    FastOp::new(if i & 0x0FFF_FF00 == 0x057F_F000 {
        // `dsb`, `dmb` and `isb` have nothing to wait for.
        if i >> 4 & 15 == 1 { Clrex } else { Nop }
    } else if i & 0x0D70_F000 == 0x0550_F000 {
        Nop // `pld` is a hint.
    } else {
        Invalid
    })
}

fn branch(i: u32, pc: u32) -> FastOp {
    let (target, lr) = (branch_target(i, pc), pc.wrapping_add(4));
    if nibble(i, 28) == 15 {
        // Bit 24 is bit 1 of the target.
        return FastOp { imm: target.wrapping_add(i >> 23 & 2), aux: lr, ..FastOp::new(BlxImm) };
    }
    if bit(i, 24) {
        FastOp { imm: target, aux: lr, ..FastOp::new(Bl) }
    } else {
        FastOp { imm: target, ..FastOp::new(B) }
    }
}

/// The order matters: the special encodings lie inside of the general ones.
fn register_or_misc(i: u32) -> FastOp {
    let rm_only = |handler| FastOp { rm: nibble(i, 0), ..FastOp::new(handler) };
    if i & 0x0FFF_FFF0 == 0x012F_FF10 {
        return rm_only(Bx);
    }
    if i & 0x0FFF_FFF0 == 0x012F_FF30 {
        return rm_only(Blx);
    }
    if i & 0x0FFF_0FF0 == 0x016F_0F10 {
        return with_rd_rm(Clz, i);
    }
    if i & 0x0FBF_0FFF == 0x010F_0000 {
        return FastOp { rd: nibble(i, 12), ..FastOp::new(Mrs) };
    }
    if i & 0x0FB0_FFF0 == 0x0120_F000 {
        return FastOp { flags: nibble(i, 16), ..rm_only(Msr) };
    }
    if i & 0x0F90_00F0 == 0x0100_0050 {
        return with_rd_rn_rm([Qadd, Qsub, Qdadd, Qdsub][(i >> 21 & 3) as usize], i);
    }
    if i & 0x0F90_0090 == 0x0100_0080 {
        return multiply_halves(i);
    }
    if i & 0x0F80_00F0 == 0x0180_0090 {
        return exclusive(i);
    }
    match i >> 4 & 15 {
        9 => multiply(i),
        0xB | 0xD | 0xF => load_store_half(i),
        _ => alu_register(i),
    }
}

/// `rd` is where the multiplies have it: above the others.
fn product(handler: Opcode, i: u32) -> FastOp {
    let (rd, rn) = (nibble(i, 16), nibble(i, 12));
    FastOp { rd, rn, rm: nibble(i, 0), rs: nibble(i, 8), ..FastOp::new(handler) }
}
/// The low half of a long result is where the addend of the others is.
fn long_product(handler: Opcode, i: u32) -> FastOp {
    let op = product(handler, i);
    FastOp { rd: op.rn, rn: op.rd, ..op }
}

fn multiply_halves(i: u32) -> FastOp {
    let op = match i >> 21 & 3 {
        0 => product(Smlaxy, i),
        // Here bit 5 does not choose the half of `rm`.
        1 if bit(i, 5) => FastOp { rn: 0, ..product(Smulwy, i) },
        1 => product(Smlawy, i),
        2 => long_product(Smlalxy, i),
        _ => FastOp { rn: 0, ..product(Smulxy, i) },
    };
    FastOp { flags: (i >> 5 & 3) as u8, ..op }
}

fn multiply(i: u32) -> FastOp {
    let pick = |without: Opcode, with: Opcode| if bit(i, 20) { with } else { without };
    match i >> 21 & 15 {
        0 => FastOp { rn: 0, ..product(pick(Mul, MulS), i) },
        1 => product(pick(Mla, MlaS), i),
        4 => long_product(pick(Umull, UmullS), i),
        5 => long_product(pick(Umlal, UmlalS), i),
        6 => long_product(pick(Smull, SmullS), i),
        7 => long_product(pick(Smlal, SmlalS), i),
        _ => invalid(),
    }
}

fn exclusive(i: u32) -> FastOp {
    let handlers = [[Strex, Strexd, Strexb, Strexh], [Ldrex, Ldrexd, Ldrexb, Ldrexh]];
    let op = with_rd_rn_rm(handlers[usize::from(bit(i, 20))][(i >> 21 & 3) as usize], i);
    match op.handler {
        Ldrexd if !is_pair(op.rd) => invalid(),
        Strexd if !is_pair(op.rm) => invalid(),
        _ => op,
    }
}

/// Whether the register can be the first of a pair. Pairs that begin with an odd one or end with the PC are undefined or
/// unpredictable, and a handler would reach beyond the registers.
fn is_pair(register: u8) -> bool {
    register & 1 == 0 && register < 14
}

fn mode(i: u32) -> Mode {
    match (bit(i, 24), bit(i, 21)) {
        (true, false) => Mode::Offset,
        (true, true) => Mode::PreIndex,
        (false, _) => Mode::PostIndex,
    }
}
fn signed_offset(i: u32, offset: u32) -> u32 {
    if bit(i, 23) { offset } else { offset.wrapping_neg() }
}
fn add_offset(i: u32) -> u8 {
    if bit(i, 23) { ADD_OFFSET } else { 0 }
}
/// The handlers for the plain form do not look at the mode, nor for the PC.
fn is_plain(op: &FastOp) -> bool {
    op.rm == NO_REG && op.mode == Mode::Offset && op.rd != 15 && op.rn != 15
}

/// Halfwords, signed bytes and pairs.
fn load_store_half(i: u32) -> FastOp {
    let handler = match (bit(i, 20), i >> 5 & 3) {
        (true, 1) => LdrH,
        (true, 2) => LdrSB,
        (true, _) => LdrSH,
        (false, 1) => StrH,
        (false, 2) => Ldrd,
        (false, _) => Strd,
    };
    let mut op = FastOp { mode: mode(i), ..with_rd_rn_rm(handler, i) };
    if bit(i, 22) {
        op = FastOp { rm: NO_REG, imm: signed_offset(i, i >> 4 & 0xF0 | i & 15), ..op };
    } else {
        op.flags = add_offset(i);
    }
    match handler {
        Ldrd | Strd if !is_pair(op.rd) => return invalid(),
        Ldrd | Strd => op.rs = op.rd + 1,
        LdrH if is_plain(&op) => op.handler = LdrHImm,
        StrH if is_plain(&op) => op.handler = StrHImm,
        _ => {}
    }
    op
}

fn load_store(i: u32) -> FastOp {
    let handler = match (bit(i, 20), bit(i, 22)) {
        (true, false) => Ldr,
        (true, true) => LdrB,
        (false, false) => Str,
        (false, true) => StrB,
    };
    FastOp { mode: mode(i), ..with_rd_rn_rm(handler, i) }
}

fn load_store_immediate(i: u32) -> FastOp {
    let mut op = FastOp { rm: NO_REG, imm: signed_offset(i, i & 0xFFF), ..load_store(i) };
    if is_plain(&op) {
        op.handler = match op.handler {
            Ldr => LdrImm,
            LdrB => LdrBImm,
            Str => StrImm,
            _ => StrBImm,
        };
    }
    op
}

fn multiple(i: u32) -> FastOp {
    let handler = if bit(i, 20) { Ldm } else { Stm };
    FastOp { rn: nibble(i, 16), flags: nibble(i, 21), ..FastOp::new(handler) }.with_registers(
        i as u16,
        bit(i, 23),
        bit(i, 24),
    )
}

fn alu_register(i: u32) -> FastOp {
    let (number, sets_flags) = (i >> 21 & 15, bit(i, 20));
    // Comparisons without S are the space of the miscellaneous instructions. What is left of it is not known here, and
    // as a comparison it would destroy the flags.
    if number >> 2 == 2 && !sets_flags {
        return invalid();
    }
    let (rs, amount) = if bit(i, 4) { (nibble(i, 8), 0) } else { (NO_REG, (i >> 7 & 31) as u8) };
    FastOp {
        rm: nibble(i, 0),
        rs,
        amount,
        shift: shift_type(i >> 5),
        ..alu(number, sets_flags, nibble(i, 12), nibble(i, 16))
    }
}

fn alu_immediate(i: u32) -> FastOp {
    let rotation = (i >> 8 & 15) * 2;
    let imm = (i & 0xFF).rotate_right(rotation);
    // This is `nop` and the other hints too: they change none of the fields.
    if i & 0x0FB0_F000 == 0x0320_F000 {
        return FastOp { rm: NO_REG, imm, flags: nibble(i, 16), ..FastOp::new(Msr) };
    }
    let (number, sets_flags, rd) = (i >> 21 & 15, bit(i, 20), nibble(i, 12));
    let imm16 = i >> 4 & 0xF000 | i & 0xFFF;
    match number {
        // `movw` and `movt`. The ARM11 does not have them.
        8 if !sets_flags => return alu(13, false, rd, 0).with_immediate(imm16),
        10 if !sets_flags => return FastOp { rd, imm: imm16, ..FastOp::new(Movt) },
        // As above for registers.
        9 | 11 if !sets_flags => return invalid(),
        _ => {}
    }
    let flags = if rotation != 0 { CARRY_IS_BIT_31 } else { 0 };
    FastOp { flags, ..alu(number, sets_flags, rd, nibble(i, 16)) }.with_immediate(imm)
}

fn media_or_load_store(i: u32) -> FastOp {
    if !bit(i, 4) {
        let op = load_store(i);
        return FastOp { amount: (i >> 7 & 31) as u8, shift: shift_type(i >> 5), flags: add_offset(i), ..op };
    }
    match i & 0x0FFF_0FF0 {
        0x06BF_0F30 => return with_rd_rm(Rev, i),
        0x06BF_0FB0 => return with_rd_rm(Rev16, i),
        0x06FF_0FB0 => return with_rd_rm(Revsh, i),
        0x06FF_0F30 => return with_rd_rm(Rbit, i),
        _ => {}
    }
    let rotated = |alone, with_add| {
        let handler = if nibble(i, 16) == 15 { alone } else { with_add };
        let op = if handler == with_add { with_rd_rn_rm(handler, i) } else { with_rd_rm(handler, i) };
        FastOp { amount: (i >> 10 & 3) as u8 * 8, ..op }
    };
    match i & 0x0FF0_03F0 {
        0x06A0_0070 => return rotated(Sxtb, Sxtab),
        0x06B0_0070 => return rotated(Sxth, Sxtah),
        0x06E0_0070 => return rotated(Uxtb, Uxtab),
        0x06F0_0070 => return rotated(Uxth, Uxtah),
        // These have no handler of their own without the addition: `rn` stays 15.
        0x0680_0070 => return rotated(Sxtab16, Sxtab16),
        0x06C0_0070 => return rotated(Uxtab16, Uxtab16),
        _ => {}
    }
    if i & 0x0FF0_0FF0 == 0x0680_0FB0 {
        return with_rd_rn_rm(Sel, i);
    }
    let amount = (i >> 7 & 31) as u8;
    let saturate = |handler, imm| {
        let shift = if bit(i, 6) { Shift::Asr } else { Shift::Lsl };
        FastOp { imm, amount, shift, ..with_rd_rm(handler, i) }
    };
    match i & 0x0FE0_0030 {
        0x06A0_0010 => return saturate(Ssat, (i >> 16 & 31) + 1),
        0x06E0_0010 => return saturate(Usat, i >> 16 & 31),
        _ => {}
    }
    match i & 0x0FF0_0070 {
        0x0680_0010 => return FastOp { amount, ..with_rd_rn_rm(Pkhbt, i) },
        0x0680_0050 => return FastOp { amount, ..with_rd_rn_rm(Pkhtb, i) },
        _ => {}
    }
    if i & 0x0F00_0F00 == 0x0600_0F00 {
        return parallel(i).map_or(invalid(), |handler| with_rd_rn_rm(handler, i));
    }

    let bit_field = |handler, rn, width| FastOp {
        rd: nibble(i, 12),
        rn,
        imm: amount.into(),
        amount: width,
        ..FastOp::new(handler)
    };
    let (source, high) = (nibble(i, 0), (i >> 16 & 31) as u8);
    match i & 0x0FE0_0070 {
        0x07C0_0010 => {
            let width = high.wrapping_sub(amount).wrapping_add(1);
            return if source == 15 { bit_field(Bfc, 0, width) } else { bit_field(Bfi, source, width) };
        }
        0x07A0_0050 => return bit_field(Sbfx, source, high + 1),
        0x07E0_0050 => return bit_field(Ubfx, source, high + 1),
        _ => {}
    }
    if i & 0x0FF0_00F0 == 0x0780_0010 {
        let op = FastOp { rd: nibble(i, 16), rn: source, rm: nibble(i, 8), ..FastOp::new(Usad8) };
        return match nibble(i, 12) {
            15 => op,
            sum => FastOp { handler: Usada8, imm: sum.into(), ..op },
        };
    }
    invalid()
}

/// Sums and differences of halfwords and bytes. The forms that cross over (`asx`, `sax`) are missing in this core.
fn parallel(i: u32) -> Option<Opcode> {
    let family = match i >> 20 & 15 {
        1 => [Sadd16, Ssub16, Sadd8, Ssub8],
        2 => [Qadd16, Qsub16, Qadd8, Qsub8],
        3 => [Shadd16, Shsub16, Shadd8, Shsub8],
        5 => [Uadd16, Usub16, Uadd8, Usub8],
        6 => [Uqadd16, Uqsub16, Uqadd8, Uqsub8],
        7 => [Uhadd16, Uhsub16, Uhadd8, Uhsub8],
        _ => return None,
    };
    let operation = match i >> 5 & 7 {
        0 => 0,
        3 => 1,
        4 => 2,
        7 => 3,
        _ => return None,
    };
    Some(family[operation])
}

/// Number of a VFP register from its four bits and the fifth, which is the lowest one for singles.
fn vfp_register(double: bool, four: u8, fifth: bool) -> u8 {
    if double { u8::from(fifth) << 4 | four } else { four << 1 | u8::from(fifth) }
}

fn coprocessor(i: u32) -> FastOp {
    let number = nibble(i, 8);
    let double = number == 11;
    let vd = vfp_register(double, nibble(i, 12), bit(i, 22));
    // This lies inside of the loads and stores, so it comes first. Otherwise it would access memory. The form for two
    // singles is taken for one: games do not use it.
    if i & 0x0FE0_0000 == 0x0C40_0000 && double {
        return FastOp {
            rd: vfp_register(true, nibble(i, 0), bit(i, 5)),
            rs: nibble(i, 12),
            rn: nibble(i, 16),
            ..FastOp::new(if bit(i, 20) { VmovDToArm } else { VmovArmToD })
        };
    }
    if i & 0x0E00_0E00 == 0x0C00_0A00 {
        return vfp_load_store(i, vd, double);
    }
    if i >> 24 & 15 != 14 {
        return invalid();
    }
    match number {
        15 if bit(i, 4) => FastOp {
            amount: (i >> 21 & 7) as u8,
            imm: i >> 5 & 7,
            ..with_rd_rn_rm(if bit(i, 20) { Mrc } else { Mcr }, i)
        },
        10 | 11 => vfp_transfer(i, double).unwrap_or_else(|| vfp_arithmetic(i, vd, double)),
        _ => invalid(),
    }
}

fn vfp_load_store(i: u32, vd: u8, double: bool) -> FastOp {
    let (load, words) = (bit(i, 20), i & 0xFF);
    let op = FastOp { rd: vd, rn: nibble(i, 16), ..FastOp::new(Invalid) };
    if mode(i) == Mode::Offset {
        let handler = [[VstrS, VldrS], [VstrD, VldrD]][usize::from(double)][usize::from(load)];
        return FastOp { handler, imm: signed_offset(i, words * 4), ..op };
    }
    let handler = [[VstmS, VldmS], [VstmD, VldmD]][usize::from(double)][usize::from(load)];
    let imm = if double { words / 2 } else { words };
    FastOp { handler, imm, flags: u8::from(bit(i, 21)) | u8::from(!bit(i, 23)) << 1, ..op }
}

/// Between one core register and the VFP.
fn vfp_transfer(i: u32, double: bool) -> Option<FastOp> {
    if !bit(i, 4) {
        return None;
    }
    let op = FastOp { rs: nibble(i, 12), ..FastOp::new(Invalid) };
    match (i >> 21 & 7, bit(i, 20)) {
        (7, true) => Some(FastOp { handler: Vmrs, ..op }),
        (7, false) => Some(FastOp { handler: Vmsr, ..op }),
        (0, from_vfp) if !double => {
            let handler = if from_vfp { VmovSToArm } else { VmovArmToS };
            Some(FastOp { handler, rd: vfp_register(false, nibble(i, 16), bit(i, 7)), ..op })
        }
        _ => None,
    }
}

fn vfp_arithmetic(i: u32, vd: u8, double: bool) -> FastOp {
    let vm = |double| vfp_register(double, nibble(i, 0), bit(i, 5));
    let vd_as = |double| vfp_register(double, nibble(i, 12), bit(i, 22));
    let rn = vfp_register(double, nibble(i, 16), bit(i, 7));
    let sized = |single, two| FastOp { rd: vd, rn, rm: vm(double), ..FastOp::new(if double { two } else { single }) };
    let (second, op) = (i >> 6 & 3, i >> 6 & 1 != 0);
    // Bit 22 is part of `vd`.
    match (i >> 20 & 0b1011, op) {
        (0, false) => sized(VmlaS, VmlaD),
        (0, true) => sized(VmlsS, VmlsD),
        (1, false) => sized(VnmlsS, VnmlsD),
        (1, true) => sized(VnmlaS, VnmlaD),
        (2, false) => sized(VmulS, VmulD),
        (2, true) => sized(VnmulS, VnmulD),
        (3, false) => sized(VaddS, VaddD),
        (3, true) => sized(VsubS, VsubD),
        (8, _) => sized(VdivS, VdivD),
        (0xB, _) => match (nibble(i, 16), second) {
            (high, 0) => {
                let (imm, aux) = expand_vfp_immediate(high << 4 | nibble(i, 0), double);
                FastOp { imm, aux, rn: 0, rm: 0, ..sized(VmovImmS, VmovImmD) }
            }
            (0, 1) => sized(VmovS, VmovD),
            (0, 3) => sized(VabsS, VabsD),
            (1, 1) => sized(VnegS, VnegD),
            (1, 3) => sized(VsqrtS, VsqrtD),
            (4, 1 | 3) => sized(VcmpS, VcmpD),
            (5, 1 | 3) => sized(VcmpzS, VcmpzD),
            // An integer is in a single register whatever the size of the float is.
            (8, _) => FastOp { rm: vm(false), flags: u8::from(!bit(i, 7)), ..sized(VcvtIntToS, VcvtIntToD) },
            // Here bit 7 chooses the rounding.
            (0xC | 0xD, _) => {
                FastOp { rd: vd_as(false), flags: u8::from(!bit(i, 16)), ..sized(VcvtSToInt, VcvtDToInt) }
            }
            // The size in the encoding is that of the source.
            (7, 3) => FastOp { rd: vd_as(!double), ..sized(VcvtSToD, VcvtDToS) },
            _ => invalid(),
        },
        _ => invalid(),
    }
}

/// The value of `abcdefgh`: sign `a`, exponent `!b` and copies of `b`, then the rest. For a double the low word first.
fn expand_vfp_immediate(imm: u8, double: bool) -> (u32, u32) {
    let (imm, b) = (u32::from(imm), imm & 0x40 != 0);
    let sign_and_b = imm >> 7 << 31 | u32::from(!b) << 30;
    let rest = imm & 0x3F;
    if double {
        (0, sign_and_b | if b { 0xFF << 22 } else { 0 } | rest << 16)
    } else {
        (sign_and_b | if b { 0x1F << 25 } else { 0 } | rest << 19, 0)
    }
}
