// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-ref-interp-decode`: the fields of an instruction (`arm_dyncom_trans.cpp`).
//!
//! The C++ stores them in a structure per instruction. Here the handler asks for the group that it needs.

use super::{DecodedOp, Handler};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Lsl,
    Lsr,
    Asr,
    Ror,
    /// By one, with the carry flag coming in at the top.
    Rrx,
}

/// The second operand of data processing, with what the shifter gives as carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand2 {
    /// Carry is bit 31 of the value if it was rotated, else the flag stays.
    Immediate { value: u32, rotated: bool },
    /// The amount is 1 to 32. It is 0 only for a plain register (`Lsl`), and then the flag stays.
    ShiftByImmediate { rm: usize, shift: Shift, amount: u32 },
    /// The amount is the low byte of `rs`. If that is 0, the flag stays.
    ShiftByRegister { rm: usize, shift: Shift, rs: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataProcessing {
    pub set_flags: bool,
    /// A base of r15 is aligned to words if the operand is an immediate, for the `adr` of Thumb.
    pub rn: usize,
    pub rd: usize,
    pub operand: Operand2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offset {
    Immediate(u32),
    /// The amount is 0 only for a plain register, and up to 32.
    Register {
        rm: usize,
        shift: Shift,
        amount: u32,
    },
}

/// When the offset is added, and whether the base register is written back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Index {
    /// Added before the access. The base stays.
    Offset,
    /// Added before the access and written back.
    Pre,
    /// The access uses the base; the sum is written back.
    Post,
}

/// All loads and stores of one register or, for `ldrd` and `strd`, a pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadStore {
    pub rt: usize,
    /// A base of r15 is aligned to words, which matters in Thumb.
    pub rn: usize,
    pub offset: Offset,
    /// Added to the base, not subtracted.
    pub add: bool,
    pub index: Index,
}

/// `ldm`, `stm`, and the addressing of `srs` and `rfe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockTransfer {
    pub rn: usize,
    /// Bit n is register n.
    pub registers: u16,
    /// The lowest address is one word off the end of the range.
    pub before: bool,
    /// Upwards from the base.
    pub add: bool,
    pub write_back: bool,
    /// `^`: registers of user mode, or a return from an exception if r15 is loaded.
    pub user: bool,
}

/// Registers of all multiplications, by their place. The manual calls them differently from one to the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Multiply {
    /// Bits 16 to 19: the result, or its high word.
    pub rd: usize,
    /// Bits 12 to 15: what is added, or the low word of the result. For `smuad`, `smusd`, `smmul` and `usad8` it is 15,
    /// which means nothing is added.
    pub ra: usize,
    /// Bits 8 to 11: the second factor.
    pub rs: usize,
    /// Bits 0 to 3: the first factor.
    pub rm: usize,
    pub set_flags: bool,
    /// Bit 5: the high half of `rm`. For the `sm..d` family the halves of `rs` are exchanged, for `smm..` the result is
    /// rounded.
    pub x: bool,
    /// Bit 6: the high half of `rs`.
    pub y: bool,
}

/// `mrc` and `mcr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coprocessor {
    pub number: u32,
    pub op1: u32,
    pub crn: u32,
    pub crm: u32,
    pub op2: u32,
    pub rd: usize,
}

/// `cps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangeState {
    /// The A, I and F bits of the CPSR that are set (`Some(true)`, interrupts off) or cleared.
    pub interrupts: Option<bool>,
    pub mask: u32,
    pub mode: Option<u32>,
}

/// `vldr`, `vstr`, `vldm` and `vstm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VfpTransfer {
    pub single: bool,
    /// The first register: S0 to S31 or D0 to D31.
    pub first: usize,
    pub rn: usize,
    pub add: bool,
    pub write_back: bool,
    /// Distance from the base in bytes. For `fldmx` it is one word more than the registers take.
    pub offset: u32,
    /// Registers of `vldm` and `vstm`.
    pub count: usize,
}

const fn shift(kind: u32) -> Shift {
    match kind & 3 {
        0 => Shift::Lsl,
        1 => Shift::Lsr,
        2 => Shift::Asr,
        _ => Shift::Ror,
    }
}

/// An amount of 0 has a meaning of its own for all but `lsl`.
const fn immediate_shift(kind: u32, amount: u32) -> (Shift, u32) {
    match (shift(kind), amount) {
        (Shift::Ror, 0) => (Shift::Rrx, 1),
        (Shift::Lsr, 0) => (Shift::Lsr, 32),
        (Shift::Asr, 0) => (Shift::Asr, 32),
        other => other,
    }
}

const fn sign_extend(value: u32, bits: u32) -> i32 {
    ((value << (32 - bits)) as i32) >> (32 - bits)
}

/// A load or store whose row matches but that has no addressing mode: the media space, where the C++ calls a null pointer
/// or takes the bits for a shift, and the unprivileged halfword transfers (`ldrht`), which came with the ARMv6T2.
pub(super) fn lacks_addressing(raw: u32) -> bool {
    match raw >> 25 & 7 {
        3 => raw & 1 << 4 != 0,
        0 => raw & (1 << 24 | 1 << 21) == 1 << 21,
        _ => false,
    }
}

impl DecodedOp {
    const fn bits(&self, low: u32, count: u32) -> u32 {
        self.raw >> low & ((1 << count) - 1)
    }
    const fn bit(&self, n: u32) -> bool {
        self.raw >> n & 1 != 0
    }

    /// Bits 12 to 15, where most instructions have the register they write.
    pub const fn rd(&self) -> usize {
        self.bits(12, 4) as usize
    }
    /// Bits 16 to 19.
    pub const fn rn(&self) -> usize {
        self.bits(16, 4) as usize
    }
    /// Bits 8 to 11.
    pub const fn rs(&self) -> usize {
        self.bits(8, 4) as usize
    }
    /// Bits 0 to 3.
    pub const fn rm(&self) -> usize {
        self.bits(0, 4) as usize
    }

    pub const fn data_processing(&self) -> DataProcessing {
        let rm = self.rm();
        let operand = if self.bit(25) {
            let rotate = self.bits(8, 4) * 2;
            Operand2::Immediate { value: self.bits(0, 8).rotate_right(rotate), rotated: rotate != 0 }
        } else if self.bit(4) {
            Operand2::ShiftByRegister { rm, shift: shift(self.bits(5, 2)), rs: self.rs() }
        } else {
            let (shift, amount) = immediate_shift(self.bits(5, 2), self.bits(7, 5));
            Operand2::ShiftByImmediate { rm, shift, amount }
        };
        DataProcessing { set_flags: self.bit(20), rn: self.rn(), rd: self.rd(), operand }
    }

    pub const fn load_store(&self) -> LoadStore {
        let plain = Offset::Register { rm: self.rm(), shift: Shift::Lsl, amount: 0 };
        let offset = match self.bits(25, 3) {
            0 if self.bit(22) => Offset::Immediate(self.bits(8, 4) << 4 | self.bits(0, 4)),
            0 => plain,
            2 => Offset::Immediate(self.bits(0, 12)),
            _ => {
                let (shift, amount) = immediate_shift(self.bits(5, 2), self.bits(7, 5));
                Offset::Register { rm: self.rm(), shift, amount }
            }
        };
        let index = match (self.bit(24), self.bit(21)) {
            (true, false) => Index::Offset,
            (true, true) => Index::Pre,
            // With bit 21 it is `ldrt` and its like: an access as if from user mode.
            (false, _) => Index::Post,
        };
        LoadStore { rt: self.rd(), rn: self.rn(), offset, add: self.bit(23), index }
    }

    pub const fn block_transfer(&self) -> BlockTransfer {
        BlockTransfer {
            rn: self.rn(),
            registers: self.raw as u16,
            before: self.bit(24),
            add: self.bit(23),
            write_back: self.bit(21),
            user: self.bit(22),
        }
    }

    pub const fn multiply(&self) -> Multiply {
        Multiply {
            rd: self.rn(),
            ra: self.rd(),
            rs: self.rs(),
            rm: self.rm(),
            set_flags: self.bit(20),
            x: self.bit(5),
            y: self.bit(6),
        }
    }

    /// `sxtb`, `uxtah` and their like: how far `rm` is rotated right.
    pub const fn rotation(&self) -> u32 {
        self.bits(10, 2) * 8
    }

    /// `pkhbt` (left) and `pkhtb` (arithmetically right, where 0 is what the instruction has for 32).
    pub const fn pack_shift(&self) -> u32 {
        self.bits(7, 5)
    }

    /// The field of `ssat`, `usat` and the 16-bit pairs: for the signed ones the width is one more.
    pub const fn saturation(&self) -> u32 {
        // The pairs have four bits. The field above belongs to the opcode.
        if self.bits(4, 4) == 3 { self.bits(16, 4) } else { self.bits(16, 5) }
    }
    /// The shift of the operand of `ssat` and `usat`. An `asr` by 32 has the amount 32; the C++ shifts by 31, which is the
    /// same.
    pub const fn saturation_shift(&self) -> (Shift, u32) {
        immediate_shift((self.bit(6) as u32) << 1, self.bits(7, 5))
    }

    pub const fn coprocessor(&self) -> Coprocessor {
        Coprocessor {
            number: self.bits(8, 4),
            op1: self.bits(21, 3),
            crn: self.bits(16, 4),
            crm: self.bits(0, 4),
            op2: self.bits(5, 3),
            rd: self.rd(),
        }
    }

    /// `mrs` and `msr`: the SPSR of the mode, not the CPSR.
    pub const fn uses_spsr(&self) -> bool {
        self.bit(22)
    }
    /// The bytes of the status register that `msr` writes, as a mask. What of it the mode allows is for the handler.
    pub const fn status_mask(&self) -> u32 {
        // Bit n of the field to byte n.
        (self.bits(16, 4).wrapping_mul(0x0020_4081) & 0x0101_0101) * 0xFF
    }
    /// The value of `msr` if it is in the instruction, and not in `rm`.
    pub const fn status_immediate(&self) -> Option<u32> {
        if self.bit(25) { Some(self.bits(0, 8).rotate_right(self.bits(8, 4) * 2)) } else { None }
    }

    pub const fn change_state(&self) -> ChangeState {
        ChangeState {
            interrupts: if self.bit(19) { Some(self.bit(18)) } else { None },
            mask: self.raw & 0x1C0,
            mode: if self.bit(17) { Some(self.bits(0, 5)) } else { None },
        }
    }
    /// `setend`.
    pub const fn big_endian(&self) -> bool {
        self.bit(9)
    }

    /// The number of the SVC. The kernel sees 16 of its 24 bits.
    pub const fn svc_number(&self) -> u32 {
        self.bits(0, 16)
    }
    pub const fn breakpoint_number(&self) -> u32 {
        self.bits(8, 12) << 4 | self.bits(0, 4)
    }

    /// `b` with a link register to write, `bl`.
    pub const fn links(&self) -> bool {
        self.bit(24)
    }
    /// What a branch adds. For ARM to the address of the instruction and 8. For Thumb to that and 4 (`ThumbB`,
    /// `ThumbBCond`; `ThumbBlPrefix` puts the sum into `lr`), or to `lr` (the two suffixes).
    pub fn branch_offset(&self) -> i32 {
        match self.handler() {
            Handler::B => sign_extend(self.raw, 24) << 2,
            // Bit 24 is the halfword of the target.
            Handler::BlxImmediate => sign_extend(self.raw, 24) << 2 | i32::from(self.bit(24)) << 1,
            Handler::ThumbB => sign_extend(self.raw, 11) << 1,
            Handler::ThumbBCond => sign_extend(self.raw, 8) << 1,
            Handler::ThumbBlPrefix => sign_extend(self.raw, 11) << 12,
            Handler::ThumbBlSuffix | Handler::ThumbBlxSuffix => (self.raw as i32 & 0x7FF) << 1,
            other => panic!("{other:?} is not a branch by an offset"),
        }
    }

    pub const fn vfp_transfer(&self) -> VfpTransfer {
        let single = !self.bit(8);
        VfpTransfer {
            single,
            first: self.vfp_register(single, 12, 22),
            rn: self.rn(),
            add: self.bit(23),
            write_back: self.bit(21),
            offset: self.bits(0, 8) << 2,
            count: (if single { self.bits(0, 8) } else { self.bits(1, 7) }) as usize,
        }
    }
    const fn vfp_register(&self, single: bool, four: u32, one: u32) -> usize {
        let (four, one) = (self.bits(four, 4), self.bits(one, 1));
        (if single { four << 1 | one } else { one << 4 | four }) as usize
    }
    /// Moves between core registers and the VFP go to the core.
    pub const fn to_core(&self) -> bool {
        self.bit(20)
    }
    /// The word of [`ThreadContext::fpr`](cal3ds_api::ThreadContext::fpr) that a move is about. Moves of two registers use
    /// the next one too, which for the last single register is past the ones it can name.
    pub fn vfp_word(&self) -> usize {
        match self.handler() {
            Handler::VmovSingle => self.vfp_register(true, 16, 7),
            Handler::VmovToElement | Handler::VmovFromElement => {
                self.vfp_register(false, 16, 7) * 2 + usize::from(self.bit(21))
            }
            Handler::VmovTwoSingles => self.vfp_register(true, 0, 5),
            Handler::VmovDouble => self.vfp_register(false, 0, 5) * 2,
            other => panic!("{other:?} does not move a register of the VFP"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{decode_arm, decode_thumb};
    use super::*;

    // The words are from `clang -target armv6k-none-eabihf -mfpu=vfpv2`.

    #[test]
    fn second_operands() {
        let operand = |raw| decode_arm(raw).data_processing().operand;
        let by = |shift, amount| Operand2::ShiftByImmediate { rm: 3, shift, amount };
        assert_eq!(operand(0xE282_10FF), Operand2::Immediate { value: 0xFF, rotated: false }); // add r1, r2, #255
        assert_eq!(operand(0xE282_14FF), Operand2::Immediate { value: 0xFF00_0000, rotated: true });
        assert_eq!(operand(0xE082_1003), by(Shift::Lsl, 0)); // add r1, r2, r3
        assert_eq!(operand(0xE082_1283), by(Shift::Lsl, 5));
        assert_eq!(operand(0xE082_1023), by(Shift::Lsr, 32));
        assert_eq!(operand(0xE082_1043), by(Shift::Asr, 32));
        assert_eq!(operand(0xE082_1063), by(Shift::Rrx, 1));
        assert_eq!(operand(0xE082_1FE3), by(Shift::Ror, 31));
        assert_eq!(operand(0xE082_1473), Operand2::ShiftByRegister { rm: 3, shift: Shift::Ror, rs: 4 });
        let add = decode_arm(0xE092_1003).data_processing();
        assert_eq!((add.set_flags, add.rn, add.rd), (true, 2, 1));
    }

    #[test]
    fn addresses() {
        let get = |raw| {
            let LoadStore { rt, rn, offset, add, index } = decode_arm(raw).load_store();
            (rt, rn, offset, add, index)
        };
        let register = |shift, amount| Offset::Register { rm: 3, shift, amount };
        assert_eq!(get(0xE592_1FFF), (1, 2, Offset::Immediate(0xFFF), true, Index::Offset)); // ldr r1, [r2, #4095]
        assert_eq!(get(0xE532_1004), (1, 2, Offset::Immediate(4), false, Index::Pre)); // ldr r1, [r2, #-4]!
        assert_eq!(get(0xE402_1004), (1, 2, Offset::Immediate(4), false, Index::Post)); // str r1, [r2], #-4
        assert_eq!(get(0xE792_1103), (1, 2, register(Shift::Lsl, 2), true, Index::Offset)); // ldr r1, [r2, r3, lsl #2]
        assert_eq!(get(0xE7D2_1063), (1, 2, register(Shift::Rrx, 1), true, Index::Offset)); // ldrb r1, [r2, r3, rrx]
        assert_eq!(get(0xE6B2_1003), (1, 2, register(Shift::Lsl, 0), true, Index::Post)); // ldrt r1, [r2], r3
        assert_eq!(get(0xE1D2_1ABC), (1, 2, Offset::Immediate(0xAC), true, Index::Offset)); // ldrh r1, [r2, #172]
        assert_eq!(get(0xE1A2_40F3), (4, 2, register(Shift::Lsl, 0), true, Index::Pre)); // strd r4, r5, [r2, r3]!
    }

    #[test]
    fn blocks() {
        let push = decode_arm(0xE92D_4010).block_transfer(); // push {r4, lr}
        let expected =
            BlockTransfer { rn: 13, registers: 0x4010, before: true, add: false, write_back: true, user: false };
        assert_eq!(push, expected);
        let ldm = decode_arm(0xE8D0_6000).block_transfer(); // ldm r0, {sp, lr}^
        assert_eq!((ldm.user, ldm.before, ldm.add, ldm.write_back), (true, false, true, false));

        let vpush = decode_arm(0xED2D_8B10); // vpush {d8-d15}
        assert_eq!(vpush.handler(), Handler::Vstm);
        let expected =
            VfpTransfer { single: false, first: 8, rn: 13, add: false, write_back: true, offset: 64, count: 8 };
        assert_eq!(vpush.vfp_transfer(), expected);
        let vldr = decode_arm(0xED5F_0A01).vfp_transfer(); // vldr s1, [pc, #-4]
        assert_eq!((vldr.single, vldr.first, vldr.rn, vldr.add, vldr.offset), (true, 1, 15, false, 4));
        assert_eq!(decode_arm(0xECB1_0A03).vfp_transfer().count, 3); // vldmia r1!, {s0-s2}
        assert_eq!(decode_arm(0xECB1_0B07).vfp_transfer().count, 3); // fldmiax r1!, {d0-d2}
    }

    #[test]
    fn moves_to_and_from_the_vfp() {
        let get = |raw| (decode_arm(raw).to_core(), decode_arm(raw).vfp_word());
        assert_eq!(get(0xEE01_0A90), (false, 3)); // vmov s3, r0
        assert_eq!(get(0xEE11_0A90), (true, 3)); // vmov r0, s3
        assert_eq!(get(0xEE21_0B10), (false, 3)); // vmov.32 d1[1], r0
        assert_eq!(get(0xEE11_0B10), (true, 2)); // vmov.32 r0, d1[0]
        assert_eq!(get(0xEC41_0A31), (false, 3)); // vmov s3, s4, r0, r1
        assert_eq!(get(0xEC51_0B12), (true, 4)); // vmov r0, r1, d2
    }

    #[test]
    fn multiplications_and_media() {
        let smlatb = decode_arm(0xE100_32A1).multiply(); // smlatb r0, r1, r2, r3
        assert_eq!((smlatb.rd, smlatb.rm, smlatb.rs, smlatb.ra), (0, 1, 2, 3));
        assert_eq!((smlatb.x, smlatb.y, smlatb.set_flags), (true, false, false));
        let umull = decode_arm(0xE091_0392).multiply(); // umulls r0, r1, r2, r3
        assert_eq!((umull.ra, umull.rd, umull.rm, umull.rs, umull.set_flags), (0, 1, 2, 3, true));

        assert_eq!(decode_arm(0xE6E1_0872).rotation(), 16); // uxtab r0, r1, r2, ror #16
        assert_eq!(decode_arm(0xE6A7_0011).saturation(), 7); // ssat r0, #8, r1
        assert_eq!(decode_arm(0xE6FF_0051).saturation(), 31); // usat r0, #31, r1, asr #32
        assert_eq!(decode_arm(0xE6FF_0051).saturation_shift(), (Shift::Asr, 32));
        assert_eq!(decode_arm(0xE6A7_0211).saturation_shift(), (Shift::Lsl, 4));
        assert_eq!(decode_arm(0xE6AF_0F31).saturation(), 15); // ssat16 r0, #16, r1
        assert_eq!(decode_arm(0xE681_0412).pack_shift(), 8); // pkhbt r0, r1, r2, lsl #8
    }

    #[test]
    fn system() {
        let get = decode_arm(0xEE1D_0F70); // mrc p15, #0, r0, c13, c0, #3
        assert_eq!(get.handler(), Handler::Mrc);
        assert_eq!(get.coprocessor(), Coprocessor { number: 15, op1: 0, crn: 13, crm: 0, op2: 3, rd: 0 });

        let msr = decode_arm(0xE328_F20F); // msr APSR_nzcvq, #0xf0000000
        assert_eq!(
            (msr.status_mask(), msr.status_immediate(), msr.uses_spsr()),
            (0xFF00_0000, Some(0xF000_0000), false)
        );
        for (field, mask) in [(1, 0xFF), (2, 0xFF00), (4, 0xFF_0000), (15, u32::MAX)] {
            let msr = decode_arm(0xE160_F001 | field << 16);
            assert_eq!((msr.status_mask(), msr.status_immediate(), msr.uses_spsr()), (mask, None, true));
        }

        let cps = |interrupts, mask, mode| ChangeState { interrupts, mask, mode };
        assert_eq!(decode_arm(0xF10C_01D3).change_state(), cps(Some(true), 0x1C0, None)); // cpsid aif, without the mode
        assert_eq!(decode_arm(0xF10A_0093).change_state(), cps(Some(false), 0x80, Some(0x13))); // cpsie i, #19
        assert_eq!(decode_thumb(0xB672, 0).change_state(), cps(Some(true), 0x80, None)); // cpsid i
        assert!(decode_arm(0xF101_0200).big_endian() && decode_thumb(0xB658, 0).big_endian());
        assert_eq!(decode_arm(0xEF00_0032).svc_number(), 0x32);
        assert_eq!(decode_arm(0xE12A_BC7D).breakpoint_number(), 0xABCD);
    }

    #[test]
    fn branches() {
        assert_eq!(decode_arm(0xEAFF_FFFE).branch_offset(), -8);
        assert_eq!(decode_arm(0xEB7F_FFFF).branch_offset(), 0x01FF_FFFC);
        assert!(decode_arm(0xEB00_0000).links() && !decode_arm(0xEA00_0000).links());
        assert_eq!(decode_arm(0xFBFF_FFFE).branch_offset(), -6);
        assert_eq!(decode_arm(0xFA00_0001).branch_offset(), 4);
        assert_eq!(decode_thumb(0xE7FE, 0).branch_offset(), -4);
        assert_eq!(decode_thumb(0xD07F, 0).branch_offset(), 254);
        // bl to 0x1000 bytes behind and 2 before: f7ff fffe is a branch to itself.
        assert_eq!(decode_thumb(0xF7FF, 0).branch_offset() + decode_thumb(0xFFFE, 0).branch_offset(), -4);
        assert_eq!(decode_thumb(0xF3FF, 0).branch_offset(), 0x003F_F000);
        assert_eq!(decode_thumb(0xEFFE, 0).branch_offset(), 0xFFC);
    }
}
