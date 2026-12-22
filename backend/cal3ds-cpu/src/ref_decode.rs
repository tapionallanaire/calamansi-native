// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-ref-interp-decode`: Reference interpreter, decode tables, Thumb translation, decoded-instruction cache and machine state.
//!
//! Decoder of the reference interpreter. The JIT fuzzer and the debugger use it too.

mod operands;
pub mod state;
mod table;
mod thumb;

pub use operands::{
    BlockTransfer, ChangeState, Coprocessor, DataProcessing, Index, LoadStore, Multiply, Offset, Operand2, Shift,
    VfpTransfer,
};
pub use table::Handler;
pub use thumb::{Thumb, translate as translate_thumb};

use crate::interface::{ticks_of_arm, ticks_of_thumb};
use cal3ds_api::VAddr;
use cal3ds_api::regions::PAGE_MASK;
use cal3ds_mem::AddressSpace;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

/// The condition "always".
pub const ALWAYS: u8 = 14;

/// Handler number and the operands taken apart. The set of handlers is this unit's.
///
/// The operands stay in `raw`; the methods take out the group that a handler needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedOp {
    /// Number of a [`Handler`], which `handler()` gives.
    pub handler: u16,
    /// 0 to 14. The instructions without a condition have [`ALWAYS`]. An undefined instruction has one as well: if it
    /// does not hold, nothing happens.
    pub condition: u8,
    /// Instruction length in bytes.
    pub size: u8,
    /// What it costs on the console, from the table that all cores share. 0 for the first half of a Thumb `bl`.
    pub ticks: u8,
    /// The ARM instruction. For Thumb the ARM instruction that does the same; for a Thumb branch and an undefined
    /// instruction the halfword.
    pub raw: u32,
}

#[derive(Clone, Debug, Default)]
pub struct DecodedBlock {
    pub ops: Vec<DecodedOp>,
}

impl DecodedOp {
    pub fn handler(&self) -> Handler {
        Handler::ALL[usize::from(self.handler)]
    }

    /// Whether a block ends here. An instruction for which writing the PC is unpredictable, such as `ldrb pc`, does not
    /// end one, as in the C++, so whoever runs it has to notice.
    pub fn ends_block(&self) -> bool {
        use Handler::*;
        match self.handler() {
            Undefined | B | Bx | Bxj | BlxImmediate | BlxRegister | Rfe => true,
            ThumbB | ThumbBCond | ThumbBlSuffix | ThumbBlxSuffix => true,
            Adc | Add | And | Bic | Eor | Mov | Mvn | Orr | Rsb | Rsc | Sbc | Sub => self.rd() == 15,
            Ldr | Ldrt | Ldrex | Ldrexb | Ldrexh | Ldrexd => self.rd() == 15,
            Ldm => self.block_transfer().registers & 1 << 15 != 0,
            _ => false,
        }
    }
}

pub fn decode_arm(instruction: u32) -> DecodedOp {
    use Handler::*;
    let handler = match table::find(instruction) {
        Ldr | Ldrb | Ldrbt | Ldrd | Ldrh | Ldrsb | Ldrsh | Ldrt | Str | Strb | Strbt | Strd | Strh | Strt
            if operands::lacks_addressing(instruction) =>
        {
            Undefined
        }
        handler => handler,
    };
    DecodedOp {
        handler: handler as u16,
        condition: ALWAYS.min((instruction >> 28) as u8),
        size: 4,
        ticks: ticks_of_arm(instruction) as u8,
        raw: instruction,
    }
}

/// Thumb is translated to the ARM instruction that does the same. `second` is the next halfword.
///
/// It is not needed: the halves of `bl` are decoded one by one, and the ARMv6 has no other instruction of 32 bits.
pub fn decode_thumb(instruction: u16, _second: u16) -> DecodedOp {
    let halfword = u32::from(instruction);
    let (size, ticks) = (2, ticks_of_thumb(halfword) as u8);
    let branch = |handler, condition| DecodedOp { handler: handler as u16, condition, size, ticks, raw: halfword };
    match thumb::translate(instruction) {
        Thumb::Arm(arm) => DecodedOp { size, ticks, ..decode_arm(arm) },
        Thumb::Branch(Handler::ThumbBCond) => branch(Handler::ThumbBCond, (halfword >> 8 & 15) as u8),
        // The table counts a `bl` once. The suffix has the tick, so that a loop through one on its own costs something.
        Thumb::Branch(Handler::ThumbBlPrefix) => DecodedOp { ticks: 0, ..branch(Handler::ThumbBlPrefix, ALWAYS) },
        Thumb::Branch(handler) => branch(handler, ALWAYS),
        Thumb::Undefined => branch(Handler::Undefined, ALWAYS),
    }
}

/// Up to the next branch or page end.
///
/// Empty if nothing is mapped at `pc`, which is a fault, as in the recompiler. The interpreter of the C++ runs the zeroes
/// it reads there.
pub fn decode_block(space: &AddressSpace, pc: VAddr, thumb: bool) -> DecodedBlock {
    let size = if thumb { 2 } else { 4 };
    let mut at = VAddr(pc.0 & !(size - 1));
    let mut ops = Vec::new();
    loop {
        let op = if thumb {
            space.try_read(at).map(|halfword| decode_thumb(halfword, 0))
        } else {
            space.try_read(at).map(decode_arm)
        };
        let Some(op) = op else { break };
        ops.push(op);
        at = at.offset(size);
        if op.ends_block() || at.0 & PAGE_MASK == 0 {
            break;
        }
    }
    DecodedBlock { ops }
}

/// Decoded blocks by the address of their first instruction. They are those of one address space: clear it when another
/// process runs.
///
/// The C++ has the address alone as its key, and drops everything when any code changes.
#[derive(Debug, Default)]
pub struct BlockCache {
    blocks: HashMap<(u32, bool), DecodedBlock>,
}

impl BlockCache {
    /// `None` if nothing is mapped at `pc`. A block has at least one instruction.
    pub fn get(&mut self, space: &AddressSpace, pc: VAddr, thumb: bool) -> Option<&DecodedBlock> {
        match self.blocks.entry((pc.0 & if thumb { !1 } else { !3 }, thumb)) {
            Entry::Occupied(entry) => Some(entry.into_mut()),
            Entry::Vacant(entry) => {
                let block = decode_block(space, pc, thumb);
                if block.ops.is_empty() { None } else { Some(entry.insert(block)) }
            }
        }
    }
    /// Drops the blocks with an instruction in the range.
    pub fn invalidate(&mut self, addr: VAddr, len: u32) {
        let (from, to) = (u64::from(addr.0), u64::from(addr.0) + u64::from(len));
        self.blocks.retain(|&(start, thumb), block| {
            let end = u64::from(start) + block.ops.len() as u64 * if thumb { 2 } else { 4 };
            end <= from || to <= u64::from(start)
        });
    }
    pub fn clear(&mut self) {
        self.blocks.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::{PAddr, regions::*};
    use cal3ds_mem::{GuestMemory, PageTable};

    /// The name the test program gives an instruction: the handler, and the function of the C++ that makes its operand
    /// or address.
    fn describe(op: &DecodedOp) -> String {
        use Handler::*;
        let extra = match op.handler() {
            Adc | Add | And | Bic | Cmn | Cmp | Eor | Mov | Mvn | Orr | Rsb | Rsc | Sbc | Sub | Teq | Tst => {
                let shift = |shift| match shift {
                    Shift::Lsl => "LogicalShiftLeft",
                    Shift::Lsr => "LogicalShiftRight",
                    Shift::Asr => "ArithmeticShiftRight",
                    Shift::Ror | Shift::Rrx => "RotateRight",
                };
                match op.data_processing().operand {
                    Operand2::Immediate { .. } => "Immediate".into(),
                    Operand2::ShiftByImmediate { amount: 0, .. } => "Register".into(),
                    Operand2::ShiftByImmediate { shift: s, .. } => format!("{}ByImmediate", shift(s)),
                    Operand2::ShiftByRegister { shift: s, .. } => format!("{}ByRegister", shift(s)),
                }
            }
            Ldr | Ldrb | Ldrbt | Ldrd | Ldrh | Ldrsb | Ldrsh | Ldrt | Str | Strb | Strbt | Strd | Strh | Strt => {
                let LoadStore { offset, index, .. } = op.load_store();
                // The C++ takes the scaled form for `ldrt` even if the amount is 0.
                let unprivileged = matches!(op.handler(), Ldrt | Ldrbt | Strt | Strbt);
                let offset = match offset {
                    Offset::Immediate(_) => "Immediate",
                    Offset::Register { shift: Shift::Lsl, amount: 0, .. } if !unprivileged => "Register",
                    Offset::Register { .. } => "ScaledRegister",
                };
                let index = match index {
                    Index::Offset => "Offset",
                    Index::Pre => "PreIndexed",
                    Index::Post => "PostIndexed",
                };
                format!("{}{offset}{index}", if op.raw >> 26 & 3 == 0 { 'm' } else { 'w' })
            }
            Ldm | Stm | Srs | Rfe => {
                let BlockTransfer { before, add, .. } = op.block_transfer();
                let (add, before) =
                    (if add { "Increment" } else { "Decrement" }, if before { "Before" } else { "After" });
                format!("b{add}{before}")
            }
            Undefined => return "Undefined".into(),
            _ => String::new(),
        };
        format!("{:?} {extra}", op.handler())
    }

    fn digest(texts: impl Iterator<Item = String>) -> u64 {
        texts.fold(0xCBF2_9CE4_8422_2325, |hash, text| {
            text.bytes().chain(*b"\n").fold(hash, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3))
        })
    }

    fn grid() -> impl Iterator<Item = u32> {
        // Bits 20 to 27 and 4 to 11 decide what an instruction is; every value of them, with four fillings of the rest.
        [0xE000_0000u32, 0xE00F_F00F, 0xE00D_000E, 0xF00F_0000]
            .into_iter()
            .flat_map(|rest| (0..1 << 16).map(move |i: u32| rest | (i >> 8) << 20 | (i & 0xFF) << 4))
    }
    fn random() -> impl Iterator<Item = u32> {
        std::iter::successors(Some(1u32), |&x| {
            let x = x ^ x << 13;
            let x = x ^ x >> 17;
            Some(x ^ x << 5)
        })
        .skip(1)
    }

    /// The digests are what `DecodeARMInstruction`, `GetShifterOp` and `GetAddressingOp` of the C++ returned, compiled and
    /// run on the PC.
    #[test]
    fn arm_instructions_match_the_cpp() {
        assert_eq!(digest(grid().map(|i| describe(&decode_arm(i)))), 0xB1CD_A3D0_F163_D309);
        assert_eq!(digest(random().take(1 << 20).map(|i| describe(&decode_arm(i)))), 0xE90B_508C_16ED_58C0);
    }

    /// The digests are of `br` and `cond` of `arm_instruction_trans` in the C++, and of the immediates of its Thumb branches.
    #[test]
    fn conditions_ends_of_blocks_and_thumb_branches_match_the_cpp() {
        let step = |hash: u64, byte: u8| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
        let start = 0xCBF2_9CE4_8422_2325;
        let hash = grid().chain(random().take(1 << 20)).fold(start, |hash, i| {
            let op = decode_arm(i);
            step(hash, op.condition | u8::from(op.ends_block()) << 4)
        });
        assert_eq!(hash, 0x77F7_8715_9CF0_B552);

        let branches = (0xD000..=u16::MAX).map(|t| decode_thumb(t, 0)).filter(|op| op.raw >> 28 == 0);
        let hash = branches.filter(|op| op.handler() != Handler::Undefined).fold(start, |hash, op| {
            let hash = op.branch_offset().to_le_bytes().into_iter().fold(hash, step);
            step(hash, op.ends_block().into())
        });
        assert_eq!(hash, 0xC527_5D6E_D71E_DA25);
    }

    #[test]
    fn instructions_have_their_handlers() {
        use Handler::*;
        // From `clang -target armv6k-none-eabihf -mfpu=vfpv2`.
        #[rustfmt::skip]
        let vectors = [
            (0xE0A1_0002, Adc), (0xE291_0001, Add), (0xE001_0002, And), (0xEAFF_FFFE, B), (0xE1C1_0002, Bic),
            (0xE120_0071, Bkpt), (0xFAFF_FFFE, BlxImmediate), (0xE12F_FF33, BlxRegister), (0xE12F_FF1E, Bx),
            (0xE12F_FF21, Bxj), (0xF57F_F01F, Clrex), (0xE16F_0F11, Clz), (0xE170_0001, Cmn), (0xE350_0001, Cmp),
            (0xF10C_0080, Cps), (0xE021_0002, Eor), (0xE890_0006, Ldm), (0xE8BD_8010, Ldm), (0xE591_0000, Ldr),
            (0xE5D1_0000, Ldrb), (0xE4F1_0001, Ldrbt), (0xE1C2_00D0, Ldrd), (0xE191_0F9F, Ldrex),
            (0xE1D1_0F9F, Ldrexb), (0xE1B2_0F9F, Ldrexd), (0xE1F1_0F9F, Ldrexh), (0xE1D1_00B0, Ldrh),
            (0xE1D1_00D0, Ldrsb), (0xE1D1_00F0, Ldrsh), (0xE4B1_0004, Ldrt), (0xEE07_0FBA, Mcr), (0xEC41_0F02, Mcrr),
            (0xE020_3291, Mla), (0xE1A0_0001, Mov), (0xE1B0_0211, Mov), (0xEE1D_0F70, Mrc), (0xEC51_0F02, Mrrc),
            (0xE10F_0000, Mrs), (0xE128_F000, Msr), (0xE328_F20F, Msr), (0xE000_0291, Mul), (0xE1E0_0001, Mvn),
            (0xE320_F000, Nop), (0xE181_0002, Orr), (0xE681_0012, Pkhbt), (0xE681_00D2, Pkhtb), (0xF5D0_F000, Pld),
            (0xE102_0051, Qadd), (0xE621_0F12, Qadd16), (0xE621_0F92, Qadd8), (0xE621_0F32, Qaddsubx),
            (0xE142_0051, Qdadd), (0xE162_0051, Qdsub), (0xE122_0051, Qsub), (0xE621_0F72, Qsub16),
            (0xE621_0FF2, Qsub8), (0xE621_0F52, Qsubaddx), (0xE6BF_0F31, Rev), (0xE6BF_0FB1, Rev16),
            (0xE6FF_0FB1, Revsh), (0xF890_0A00, Rfe), (0xE061_0002, Rsb), (0xE0E1_0002, Rsc), (0xE611_0F12, Sadd16),
            (0xE611_0F92, Sadd8), (0xE611_0F32, Saddsubx), (0xE0C1_0002, Sbc), (0xE681_0FB2, Sel),
            (0xF101_0200, Setend), (0xE320_F004, Sev), (0xE631_0F12, Shadd16), (0xE631_0F92, Shadd8),
            (0xE631_0F32, Shaddsubx), (0xE631_0F72, Shsub16), (0xE631_0FF2, Shsub8), (0xE631_0F52, Shsubaddx),
            (0xE100_3281, Smla), (0xE700_3211, Smlad), (0xE0E1_0392, Smlal), (0xE741_0312, Smlald),
            (0xE141_03C2, Smlalxy), (0xE120_3281, Smlaw), (0xE700_3251, Smlsd), (0xE741_0352, Smlsld),
            (0xE750_3211, Smmla), (0xE750_32D1, Smmls), (0xE750_F211, Smmul), (0xE700_F211, Smuad),
            (0xE160_02E1, Smul), (0xE0C1_0392, Smull), (0xE120_02E1, Smulw), (0xE700_F251, Smusd), (0xF96D_0513, Srs),
            (0xE6A7_0011, Ssat), (0xE6A7_0F31, Ssat16), (0xE611_0F72, Ssub16), (0xE611_0FF2, Ssub8),
            (0xE611_0F52, Ssubaddx), (0xE880_0006, Stm), (0xE581_0000, Str), (0xE5C1_0000, Strb),
            (0xE4E1_0001, Strbt), (0xE1C2_00F0, Strd), (0xE182_0F91, Strex), (0xE1C2_0F91, Strexb),
            (0xE1A4_0F92, Strexd), (0xE1E2_0F91, Strexh), (0xE1C1_00B0, Strh), (0xE4A1_0004, Strt),
            (0xE041_0002, Sub), (0xEF00_0032, Svc), (0xE102_0091, Swp), (0xE142_0091, Swpb), (0xE6A1_0072, Sxtab),
            (0xE681_0072, Sxtab16), (0xE6B1_0072, Sxtah), (0xE6AF_0071, Sxtb), (0xE68F_0071, Sxtb16),
            (0xE6BF_0071, Sxth), (0xE130_0001, Teq), (0xE110_0001, Tst), (0xE651_0F12, Uadd16), (0xE651_0F92, Uadd8),
            (0xE651_0F32, Uaddsubx), (0xE671_0F12, Uhadd16), (0xE671_0F92, Uhadd8), (0xE671_0F32, Uhaddsubx),
            (0xE671_0F72, Uhsub16), (0xE671_0FF2, Uhsub8), (0xE671_0F52, Uhsubaddx), (0xE041_0392, Umaal),
            (0xE0A1_0392, Umlal), (0xE081_0392, Umull), (0xE661_0F12, Uqadd16), (0xE661_0F92, Uqadd8),
            (0xE661_0F32, Uqaddsubx), (0xE661_0F72, Uqsub16), (0xE661_0FF2, Uqsub8), (0xE661_0F52, Uqsubaddx),
            (0xE780_F211, Usad8), (0xE780_3211, Usada8), (0xE6E8_0011, Usat), (0xE6E8_0F31, Usat16),
            (0xE651_0F72, Usub16), (0xE651_0FF2, Usub8), (0xE651_0F52, Usubaddx), (0xE6E1_0072, Uxtab),
            (0xE6C1_0072, Uxtab16), (0xE6F1_0072, Uxtah), (0xE6EF_0071, Uxtb), (0xE6CF_0071, Uxtb16),
            (0xE6FF_0071, Uxth), (0xEE00_0A81, VfpData), (0xEE01_0B42, VfpData), (0xEE10_0AC1, VfpData),
            (0xEE10_0A81, VfpData), (0xEE20_0AC1, VfpData), (0xEE20_0A81, VfpData), (0xEE30_0A81, VfpData),
            (0xEE31_0B42, VfpData), (0xEE80_0A81, VfpData), (0xEEB0_0AE0, VfpData), (0xEEB1_0A60, VfpData),
            (0xEEB0_0A60, VfpData), (0xEEB0_0B41, VfpData), (0xEEB1_0AE0, VfpData), (0xEEB4_0A60, VfpData),
            (0xEEB5_0AC0, VfpData), (0xEEB7_0AE0, VfpData), (0xEEBD_0AE0, VfpData), (0xEEB8_0A60, VfpData),
            (0xECB0_0A04, Vldm), (0xED91_0A00, Vldr), (0xEC51_0B12, VmovDouble), (0xEE11_0B10, VmovFromElement),
            (0xEE01_0A90, VmovSingle), (0xEE21_0B10, VmovToElement), (0xEC41_0A31, VmovTwoSingles),
            (0xEEF1_FA10, Vmrs), (0xEEE1_0A10, Vmsr), (0xED2D_8B10, Vstm), (0xEC80_0A04, Vstm), (0xED81_0B00, Vstr),
            (0xE320_F002, Wfe), (0xE320_F003, Wfi), (0xE320_F001, Yield), (0xED81_0500, Stc), (0xED91_0500, Ldc),
        ];
        for (raw, handler) in vectors {
            assert_eq!(decode_arm(raw).handler(), handler, "{raw:08X}");
        }
        // Of later architectures: movw, movt, mls, sdiv, ubfx, bfi, ldrht, rbit; and udf, vmov.f32 with an immediate.
        for raw in [
            0xE300_0001,
            0xE340_0001,
            0xE060_3291,
            0xE710_F211,
            0xE7E7_0051,
            0xE7C7_0011,
            0xE0F1_00B2,
            0xE6FF_0F31,
            0xE7F0_00F0,
            0xEEB7_0A00,
        ] {
            assert_eq!(decode_arm(raw).handler(), Undefined, "{raw:08X}");
        }
    }

    #[test]
    fn conditions_and_ticks() {
        assert_eq!(decode_arm(0x0282_1001).condition, 0);
        assert_eq!(decode_arm(0xF57F_F01F).condition, ALWAYS);
        assert_eq!(decode_thumb(0xDDFE, 0).condition, 13);
        // The ticks are those of the halfword: `pop {r4, pc}` and a branch.
        assert_eq!((decode_thumb(0xBD10, 0).ticks, decode_thumb(0xBD10, 0).size), (2, 2));
        assert_eq!(decode_arm(0xE1A0_F000).ticks, 7);
        // The two halves of `bl` and `blx` cost together what the other cores count for the pair.
        for (prefix, suffix) in [(0xF000, 0xF801), (0xF7FF, 0xEFFE)] {
            let pair = ticks_of_thumb(u32::from(prefix) << 16 | u32::from(suffix));
            assert_eq!(u32::from(decode_thumb(prefix, 0).ticks + decode_thumb(suffix, 0).ticks), pair);
        }
    }

    fn space() -> AddressSpace {
        let memory = GuestMemory::new(true).unwrap();
        let space = memory.space(&PageTable::new());
        space.map(VAddr(HEAP_VADDR), 2 * PAGE_SIZE, PAddr(FCRAM_PADDR));
        space
    }
    fn handlers(block: &DecodedBlock) -> Vec<Handler> {
        block.ops.iter().map(DecodedOp::handler).collect()
    }

    #[test]
    fn a_block_ends_at_a_branch_or_the_page() {
        let space = space();
        let base = VAddr(HEAP_VADDR);
        for (i, word) in [0xE282_1001u32, 0xEF00_0032, 0x012F_FF1E, 0xE1A0_0000].into_iter().enumerate() {
            space.write(base.offset(i as u32 * 4), word);
        }
        assert_eq!(handlers(&decode_block(&space, base, false)), [Handler::Add, Handler::Svc, Handler::Bx]);

        // The halves of a `bl` on two pages, and the suffix on its own.
        let end = base.offset(PAGE_SIZE);
        space.write(VAddr(end.0 - 4), [0x2001u16, 0xF000, 0xF801, 0x4770]);
        assert_eq!(handlers(&decode_block(&space, VAddr(end.0 - 4), true)), [Handler::Mov, Handler::ThumbBlPrefix]);
        assert_eq!(handlers(&decode_block(&space, end, true)), [Handler::ThumbBlSuffix]);
        // Not at the end of the page they go together.
        space.write(end.offset(8), [0xF000u16, 0xE802, 0x4770]);
        let both = [Handler::ThumbBlPrefix, Handler::ThumbBlxSuffix];
        assert_eq!(handlers(&decode_block(&space, end.offset(8), true)), both);

        assert!(decode_block(&space, base.offset(2 * PAGE_SIZE), false).ops.is_empty());
    }

    #[test]
    fn the_cache_drops_what_changed() {
        let space = space();
        let (a, b) = (VAddr(HEAP_VADDR), VAddr(HEAP_VADDR + 8));
        // Two blocks, `mov r0, r0; bx lr`.
        for at in [a, b] {
            space.write(at, [0xE1A0_0000u32, 0xE12F_FF1E]);
        }
        let mut cache = BlockCache::default();
        let first = |cache: &mut BlockCache, at, thumb| cache.get(&space, at, thumb).unwrap().ops[0].raw;
        assert_eq!((first(&mut cache, a, false), first(&mut cache, b, false)), (0xE1A0_0000, 0xE1A0_0000));
        // The same bytes as Thumb are other instructions.
        assert_eq!(first(&mut cache, a, true), 0xE1B0_0000);

        for at in [a, b] {
            space.write(at, 0xE3A0_0001u32);
        }
        assert_eq!(first(&mut cache, a, false), 0xE1A0_0000, "still the old one");
        cache.invalidate(a.offset(4), 4);
        assert_eq!((first(&mut cache, a, false), first(&mut cache, b, false)), (0xE3A0_0001, 0xE1A0_0000));
        cache.invalidate(VAddr(0), u32::MAX);
        assert_eq!(first(&mut cache, b, false), 0xE3A0_0001);

        assert!(cache.get(&space, VAddr(0x10), false).is_none());
        space.write(b, 0xE1A0_0000u32);
        cache.clear();
        assert_eq!(first(&mut cache, b, false), 0xE1A0_0000);
    }
}
