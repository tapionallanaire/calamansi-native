// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-ref-interp-decode`: which instruction a word is (`arm_dyncom_dec.cpp`).
//!
//! The rows were converted by a script. The first one that matches wins, and many overlap, so their order matters: `sxtb`
//! is `sxtab` with r15. They test less than the manual says. Bits that should be zero or one are not looked at, and the
//! condition "never" counts as "always" where the word fits no row of its own. The three rows for VFPv3 are left out,
//! because the C++ skips them: the console has VFPv2.

macro_rules! handlers {
    ($($name:ident,)*) => {
        /// What the execution half has to do for an instruction. See [`DecodedOp`](super::DecodedOp) for the operands.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u16)]
        pub enum Handler { $($name,)* }
        impl Handler {
            /// In the order of their numbers.
            pub const ALL: &[Handler] = &[$(Handler::$name,)*];
        }
    };
}

handlers! {
    // Not an instruction of the ARMv6K. Coprocessor data processing (`cdp`) is one of these.
    Undefined,
    // Thumb branches. Every other Thumb instruction is translated to ARM.
    ThumbB, ThumbBCond, ThumbBlPrefix, ThumbBlSuffix, ThumbBlxSuffix,
    // `VfpData` is all that `vfp::data_processing` does. VPUSH and VPOP are `Vstm` and `Vldm` with r13.
    Adc, Add, And, B, Bic, Bkpt, BlxImmediate, BlxRegister, Bx, Bxj, Clrex, Clz, Cmn, Cmp, Cps, Eor, Ldc, Ldm,
    Ldr, Ldrb, Ldrbt, Ldrd, Ldrex, Ldrexb, Ldrexd, Ldrexh, Ldrh, Ldrsb, Ldrsh, Ldrt, Mcr, Mcrr, Mla, Mov, Mrc,
    Mrrc, Mrs, Msr, Mul, Mvn, Nop, Orr, Pkhbt, Pkhtb, Pld, Qadd, Qadd16, Qadd8, Qaddsubx, Qdadd, Qdsub, Qsub,
    Qsub16, Qsub8, Qsubaddx, Rev, Rev16, Revsh, Rfe, Rsb, Rsc, Sadd16, Sadd8, Saddsubx, Sbc, Sel, Setend, Sev,
    Shadd16, Shadd8, Shaddsubx, Shsub16, Shsub8, Shsubaddx, Smla, Smlad, Smlal, Smlald, Smlalxy, Smlaw, Smlsd,
    Smlsld, Smmla, Smmls, Smmul, Smuad, Smul, Smull, Smulw, Smusd, Srs, Ssat, Ssat16, Ssub16, Ssub8, Ssubaddx,
    Stc, Stm, Str, Strb, Strbt, Strd, Strex, Strexb, Strexd, Strexh, Strh, Strt, Sub, Svc, Swp, Swpb, Sxtab,
    Sxtab16, Sxtah, Sxtb, Sxtb16, Sxth, Teq, Tst, Uadd16, Uadd8, Uaddsubx, Uhadd16, Uhadd8, Uhaddsubx, Uhsub16,
    Uhsub8, Uhsubaddx, Umaal, Umlal, Umull, Uqadd16, Uqadd8, Uqaddsubx, Uqsub16, Uqsub8, Uqsubaddx, Usad8,
    Usada8, Usat, Usat16, Usub16, Usub8, Usubaddx, Uxtab, Uxtab16, Uxtah, Uxtb, Uxtb16, Uxth, VfpData, Vldm,
    Vldr, VmovDouble, VmovFromElement, VmovSingle, VmovToElement, VmovTwoSingles, Vmrs, Vmsr, Vstm, Vstr, Wfe,
    Wfi, Yield,
}

struct Row {
    mask: u32,
    expect: u32,
    /// Data processing: with bits 4 and 7 set and no immediate it is a multiplication or a load after all.
    alu: bool,
    handler: Handler,
}

/// `pattern` is the encoding from the highest bit down. `.` matches both.
const fn row(pattern: &str, handler: Handler) -> Row {
    let bits = pattern.as_bytes();
    assert!(bits.len() == 32);
    let (mut mask, mut expect, mut i) = (0, 0, 0);
    while i < 32 {
        mask = mask << 1 | (bits[i] != b'.') as u32;
        expect = expect << 1 | (bits[i] == b'1') as u32;
        i += 1;
    }
    Row { mask, expect, alu: false, handler }
}

const fn alu(pattern: &str, handler: Handler) -> Row {
    Row { alu: true, ..row(pattern, handler) }
}

pub(super) fn find(i: u32) -> Handler {
    let not_alu = i & 0x0200_0090 == 0x90;
    let row = ARM.iter().find(|row| i & row.mask == row.expect && !(row.alu && not_alu));
    row.map_or(Handler::Undefined, |row| row.handler)
}

use Handler::*;

#[rustfmt::skip]
static ARM: [Row; 193] = [
    row("....11100.00........101..0.0....", VfpData),
    row("....11100.00........101..1.0....", VfpData),
    row("....11100.01........101..1.0....", VfpData),
    row("....11100.01........101..0.0....", VfpData),
    row("....11100.10........101..1.0....", VfpData),
    row("....11100.10........101..0.0....", VfpData),
    row("....11100.11........101..0.0....", VfpData),
    row("....11100.11........101..1.0....", VfpData),
    row("....11101.00........101..0.0....", VfpData),
    row("....11101.110000....101.11.0....", VfpData),
    // VNEG, and VMOV between registers: bit 16 tells them apart.
    row("....11101.11000.....101.01.0....", VfpData),
    row("....11101.110001....101.11.0....", VfpData),
    row("....11101.110100....101..1.0....", VfpData),
    row("....11101.110101....101..1000000", VfpData),
    row("....11101.110111....101.11.0....", VfpData),
    row("....11101.111.......101..1.0....", VfpData),
    row("....1110000.........1010.0010000", VmovSingle),
    row("....11101110........101000010000", Vmsr),
    row("....11100..0........1011...10000", VmovToElement),
    row("....11101111........101000010000", Vmrs),
    row("....1110...1........1011...10000", VmovFromElement),
    row("....1100010.........1010...1....", VmovTwoSingles),
    row("....1100010.........101100.1....", VmovDouble),
    row("....1101..00........101.........", Vstr),
    row("....11010.101101....101.........", Vstm),
    row("....110....0........101.........", Vstm),
    row("....11001.111101....101.........", Vldm),
    row("....1101..01........101.........", Vldr),
    row("....110....1........101.........", Vldm),

    row("1111100..1.01101....0101........", Srs),
    row("1111100..0.1........1010........", Rfe),
    row("....00010010............0111....", Bkpt),
    row("1111101.........................", BlxImmediate),
    row("111100010000...0..........0.....", Cps),
    row("111101.1.101....1111............", Pld),
    row("1111000100000001........0000....", Setend),
    row("11110101011111111111000000011111", Clrex),
    row("....011010111111....11111011....", Rev16),
    row("....01111000....1111....0001....", Usad8),
    row("....011010101111........0111....", Sxtb),
    row("....011011101111........0111....", Uxtb),
    row("....011010111111........0111....", Sxth),
    row("....011010001111........0111....", Sxtb16),
    row("....011011111111........0111....", Uxth),
    row("....011011001111........0111....", Uxtb16),
    row("....00011010........00000000....", Mov),
    row("....01101110..........000111....", Uxtab),
    row("....01100001............1111....", Ssub8),
    row("....01100011............1111....", Shsub8),
    row("....01100001............0101....", Ssubaddx),
    row("....00011000............1001....", Strex),
    row("....00011100............1001....", Strexb),
    row("....00010000............1001....", Swp),
    row("....00010100............1001....", Swpb),
    row("....01100001............0111....", Ssub16),
    row("....01101010............0011....", Ssat16),
    row("....01100011............0101....", Shsubaddx),
    row("....01100010............0101....", Qsubaddx),
    row("....01100011............0011....", Shaddsubx),
    row("....01100011............1001....", Shadd8),
    row("....01100011............0001....", Shadd16),
    row("....01101000............1011....", Sel),
    row("....01100001............0011....", Saddsubx),
    row("....01100001............1001....", Sadd8),
    row("....01100001............0001....", Sadd16),
    row("....01100011............0111....", Shsub16),
    row("....00000100............1001....", Umaal),
    row("....01101100............0111....", Uxtab16),
    row("....01100101............0101....", Usubaddx),
    row("....01100101............1111....", Usub8),
    row("....01100101............0111....", Usub16),
    row("....01101110............0011....", Usat16),
    row("....01111000............0001....", Usada8),
    row("....01100110............0101....", Uqsubaddx),
    row("....01100110............1111....", Uqsub8),
    row("....01100110............0111....", Uqsub16),
    row("....01100110............0011....", Uqaddsubx),
    row("....01100110............1001....", Uqadd8),
    row("....01100110............0001....", Uqadd16),
    row("....01101010............0111....", Sxtab),
    row("....01100111............0101....", Uhsubaddx),
    row("....01100111............1111....", Uhsub8),
    row("....01100111............0111....", Uhsub16),
    row("....01100111............0011....", Uhaddsubx),
    row("....01100111............1001....", Uhadd8),
    row("....01100111............0001....", Uhadd16),
    row("....01100101............0011....", Uaddsubx),
    row("....01100101............1001....", Uadd8),
    row("....01100101............0001....", Uadd16),
    row("....01101011............0111....", Sxtah),
    row("....01101000............0111....", Sxtab16),
    row("....01100010............1001....", Qadd8),
    row("....00010010............0010....", Bxj),
    row("....00010110............0001....", Clz),
    row("....01101111............0111....", Uxtah),
    row("....00010010............0001....", Bx),
    row("....01101011............0011....", Rev),
    row("....00010010............0011....", BlxRegister),
    row("....01101111............1011....", Revsh),
    row("....00010000............0101....", Qadd),
    row("....01100010............0001....", Qadd16),
    row("....01100010............0011....", Qaddsubx),
    row("....00011001............1001....", Ldrex),
    row("....00010100............0101....", Qdadd),
    row("....00010110............0101....", Qdsub),
    row("....00010010............0101....", Qsub),
    row("....00011101............1001....", Ldrexb),
    row("....01100010............1111....", Qsub8),
    row("....01100010............0111....", Qsub16),
    row("....01110000....1111....00.1....", Smuad),
    row("....01110101....1111....00.1....", Smmul),
    row("....01110000....1111....01.1....", Smusd),
    row("....01110000............01.1....", Smlsd),
    row("....01110100............01.1....", Smlsld),
    row("....01110101............00.1....", Smmla),
    row("....01110101............11.1....", Smmls),
    row("....01110100............00.1....", Smlald),
    row("....01110000............00.1....", Smlad),
    row("....00010010............1.00....", Smlaw),
    row("....00010010............1.10....", Smulw),
    row("....01101000.............101....", Pkhtb),
    row("....01101000.............001....", Pkhbt),
    row("....00010110............1..0....", Smul),
    row("....00010100............1..0....", Smlalxy),
    row("....00010000............1..0....", Smla),
    row("....11000100....................", Mcrr),
    row("....11000101....................", Mrrc),
    alu("....00.10101....................", Cmp),
    alu("....00.10001....................", Tst),
    alu("....00.10011....................", Teq),
    alu("....00.10111....................", Cmn),
    row("....0000110.............1001....", Smull),
    row("....0000100.............1001....", Umull),
    row("....0000101.............1001....", Umlal),
    row("....0000111.............1001....", Smlal),
    row("....0000000.............1001....", Mul),
    row("....0000001.............1001....", Mla),
    row("....0110101...............01....", Ssat),
    row("....0110111...............01....", Usat),
    row("....00010.001111....000000000000", Mrs),
    row("....00010.10............0000....", Msr),
    alu("....00.0000.....................", And),
    alu("....00.1110.....................", Bic),
    row("....100..101....0...............", Ldm),
    alu("....00.0001.....................", Eor),
    alu("....00.0100.....................", Add),
    alu("....00.0011.....................", Rsb),
    alu("....00.0111.....................", Rsc),
    alu("....00.0110.....................", Sbc),
    alu("....00.0101.....................", Adc),
    alu("....00.0010.....................", Sub),
    alu("....00.1100.....................", Orr),
    alu("....00.1111.....................", Mvn),
    alu("....00.1101.....................", Mov),
    row("....100..100....................", Stm),
    row("....100..1.1....1...............", Ldm),
    row("....000....1............1111....", Ldrsh),
    row("....100..0.0....................", Stm),
    row("....100..0.1....................", Ldm),
    row("....000....1............1101....", Ldrsb),
    row("....000....0............1111....", Strd),
    row("....000....1............1011....", Ldrh),
    row("....000....0............1011....", Strh),
    row("....000....0............1101....", Ldrd),
    row("....01.0.010....................", Strt),
    row("....01.0.110....................", Strbt),
    row("....01.0.111....................", Ldrbt),
    row("....01.0.011....................", Ldrt),
    row("....1110...1...............1....", Mrc),
    row("....1110...0...............1....", Mcr),
    row("....00110110....................", Msr),
    row("....001100100100................", Msr),
    row("....001100101.00................", Msr),
    row("....00110010..01................", Msr),
    row("....00110010..1.................", Msr),
    row("....01...1.1....................", Ldrb),
    row("....01...1.0....................", Strb),
    row("....01...0.1....................", Ldr),
    row("....01...0.0....................", Str),
    row("....1110...................0....", Undefined),
    row("....110....0....................", Stc),
    row("....110....1....................", Ldc),
    row("....00011011............1001....", Ldrexd),
    row("....00011010............1001....", Strexd),
    row("....00011111............1001....", Ldrexh),
    row("....00011110............1001....", Strexh),
    row("....001100100000........00000000", Nop),
    row("....001100100000........00000001", Yield),
    row("....001100100000........00000010", Wfe),
    row("....001100100000........00000011", Wfi),
    row("....001100100000........00000100", Sev),
    row("....1111........................", Svc),
    row("....101.........................", B),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every row is the first match of some word.
    #[test]
    fn no_row_is_dead() {
        let mut x = 1u32;
        for (n, row) in ARM.iter().enumerate() {
            let hit = (0..100_000).any(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let i = x & !row.mask | row.expect;
                ARM.iter().position(|r| i & r.mask == r.expect && !(r.alu && i & 0x0200_0090 == 0x90)) == Some(n)
            });
            assert!(hit, "row {n}, {:?}", row.handler);
        }
    }

    #[test]
    fn numbers_and_names_agree() {
        for (number, &handler) in Handler::ALL.iter().enumerate() {
            assert_eq!(handler as usize, number);
        }
    }
}
