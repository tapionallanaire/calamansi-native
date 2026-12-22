// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-fastinterp-decode`: FastInterp decoder and block optimiser.
//!
//! Decoder of FastInterp: packs each instruction, and pairs that often come together, into one record.
//!
//! [`decode`] makes a block of [`FastOp`]s, up to the next branch. On the way it
//! - turns reads of the PC into constants (`pc.rs`), so that the core never has to keep `r15` current,
//! - joins a comparison and the conditional branch behind it (`fuse.rs`),
//! - drops flags that nobody reads (`flags.rs`).

mod arm;
mod flags;
mod fuse;
mod pc;
#[cfg(test)]
mod tests;
mod thumb;

use crate::interface::ticks_of_arm;
use cal3ds_api::VAddr;
use cal3ds_mem::AddressSpace;

/// One slot of a decoded block. `handler` indexes the table that `fast_exec_arm::handlers` builds from
/// both execution units.
///
/// What the other fields mean depends on the handler. A field that is not named here is 0.
///
/// | handlers | fields |
/// |---|---|
/// | data processing | `rd`, `rn`; second operand is `imm` if `rm` is [`NO_REG`], else `rm` shifted by `amount`, or by register `rs` unless that is [`NO_REG`]. `flags`: [`CARRY_IS_BIT_31`], [`IMM_INVERTED`]. `Mov` and `Mvn` have no `rn` |
/// | `Mul`, `Mla` | `rd` = `rm` * `rs` + `rn` |
/// | `Umull` to `Smlal`, `Smlalxy` | `rd` is the low and `rn` the high half of the result |
/// | multiplies of halfwords | as above; `flags`: 1 for the high half of `rm`, 2 for that of `rs` |
/// | load and store | `rd`, base `rn`, `mode`; the offset is `imm` (signed) if `rm` is [`NO_REG`], else `rm` shifted by `amount`, subtracted unless `flags` has [`ADD_OFFSET`]. The second register of `Ldrd` and `Strd` is `rs` |
/// | `Ldm`, `Stm`, `ThumbPush`, `ThumbPop`, `ThumbLdmia`, `ThumbStmia` | base `rn` (not for push and pop), registers `imm`, their number `rs`, [`FastOp::first_offset`], [`FastOp::writeback`]; `flags` is bits 21 to 24 of an ARM instruction: W, S, U, P |
/// | exclusive access | `rd`, address `rn`, stored value `rm` |
/// | branch | target `imm`, or register `rm`; `aux` is the new `lr` (`Bl`, `BlxImm`, `ThumbBl`, `ThumbBlxImm`) |
/// | `Msr` | `rm` or `imm`; `flags` is the field mask |
/// | extend, `Ssat`, `Usat`, `Pkh` | `rm` by `amount` (`shift` for `Ssat` and `Usat`), `rn`; number of bits `imm` |
/// | `Bfc`, `Bfi`, `Sbfx`, `Ubfx` | source `rn`, lowest bit `imm`, width `amount` |
/// | `Usada8` | `rd` = `imm`-th register + difference of `rn` and `rm` |
/// | `Mrc`, `Mcr` | `rd`, CRn `rn`, CRm `rm`, op1 `amount`, op2 `imm` |
/// | `Movt` | `imm` becomes the high half of `rd` |
/// | `Swi`, `ThumbSwi` | number `imm` |
/// | `PcSetup` | `imm` goes into `r15` |
/// | VFP arithmetic | `rd`, `rn`, `rm` are VFP registers: 0 to 31, of the size that the operand has |
/// | `VmovImm` | `imm` is the value, `aux` the high word of a double |
/// | `Vcvt` | `flags` 1: the integer is unsigned |
/// | VFP load and store | VFP register `rd`, base `rn`, offset `imm` (signed) |
/// | `Vldm`, `Vstm` | first register `rd`, base `rn`, number of registers `imm`; `flags`: 1 for writeback, 2 for decrement before |
/// | VFP to and from the core | VFP register `rd`, core registers `rs` and, for doubles, `rn` |
/// | Thumb data processing | as for ARM, but the amount of `ThumbLslReg`, `LsrReg`, `AsrReg` and `Ror` is in `rm`, and `ThumbNeg` negates `rm` |
/// | `ThumbAddHi`, `ThumbCmpHi`, `ThumbMovHi` | `rd` is the first operand, `rm` the second |
/// | Thumb load and store | `rd`, base `rn`, offset `rm` or `imm`; `ThumbLdrPc` has the address in `imm` |
/// | fused | `rn` compared with `imm` if `rm` is [`NO_REG`] or [`IMM_SETS_CARRY`], else with `rm`; branch condition `rs`, target `aux`. `FusedSubs*` put the difference into `rd` |
/// | `FusedAddCmpBcc` | `rd` = `rn` + `imm`, then `rd` compared with `rm`; condition and target as above |
///
/// A handler with `cond` other than [`ALWAYS`] tests it first. The PC moves on by `size`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct FastOp {
    pub handler: Opcode,
    pub rd: u8,
    pub rn: u8,
    pub rm: u8,
    pub rs: u8,
    /// Ticks of this and the ops before it in the block, whether or not their conditions hold. An
    /// `Invalid` op does not run and adds none.
    pub ticks: u16,
    pub imm: u32,
    pub aux: u32,
    pub cond: u8,
    pub amount: u8,
    pub shift: Shift,
    pub mode: Mode,
    pub flags: u8,
    /// Bytes of guest code: 0 for the ops that decoding adds, up to 12 for fused ones.
    pub size: u8,
}
const _: () = assert!(size_of::<FastOp>() == 24);

/// In `cond`.
pub const ALWAYS: u8 = 0xE;
/// In `rm` and `rs`: there is no such register.
pub const NO_REG: u8 = 0xFF;
/// In `rm` of `FusedTstBcc` and `FusedTeqBcc`: an immediate that sets carry to its bit 31. [`NO_REG`] keeps carry.
pub const IMM_SETS_CARRY: u8 = 0xFE;
/// In `flags` of data processing: the immediate was rotated, so the shifter's carry is its bit 31. Otherwise carry stays.
pub const CARRY_IS_BIT_31: u8 = 1;
/// In `flags` of data processing, beside [`CARRY_IS_BIT_31`]: `imm` is inverted (`orn`), and carry is not.
pub const IMM_INVERTED: u8 = 2;
/// In `flags` of loads and stores with an offset register.
pub const ADD_OFFSET: u8 = 1;

/// Immediate amounts are as in the encoding: 0 means 32 for `Lsr` and `Asr`, and `rrx` for `Ror`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Shift {
    #[default]
    Lsl,
    Lsr,
    Asr,
    Ror,
}

/// How a load or store uses its base.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// `[rn, x]`
    #[default]
    Offset,
    /// `[rn, x]!`
    PreIndex,
    /// `[rn], x`
    PostIndex,
}

/// Handler numbers as numbers. [`Opcode`] defines the list; the execution units implement each.
pub mod handler {
    pub const NOT_DECODED: u16 = super::Opcode::NotDecoded as u16;
    pub const UNDEFINED: u16 = super::Opcode::Invalid as u16;
    /// First number of the Thumb and fused handlers (unit arm-fastinterp-exec-thumb).
    pub const THUMB_BASE: u16 = 0x400;
    pub const COUNT: usize = 0x800;
}

/// Which handler runs an op.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u16)]
pub enum Opcode {
    /// A slot that was never filled.
    #[default]
    NotDecoded,
    /// Undefined, or not known to this core. Ends the run of the block before it.
    Invalid,
    Nop,
    /// Behind the last instruction of every block: on to the next one.
    EndBlock,
    /// Puts the PC as the next instruction reads it into `r15`.
    PcSetup,
    // Data processing. `S` sets flags; `Tst` to `Cmn` always do.
    And,
    Eor,
    Sub,
    Rsb,
    Add,
    Adc,
    Sbc,
    Rsc,
    Tst,
    Teq,
    Cmp,
    Cmn,
    Orr,
    Mov,
    Bic,
    Mvn,
    AndS,
    EorS,
    SubS,
    RsbS,
    AddS,
    AdcS,
    SbcS,
    RscS,
    OrrS,
    MovS,
    BicS,
    MvnS,
    // Multiplies.
    Mul,
    MulS,
    Mla,
    MlaS,
    Umull,
    UmullS,
    Umlal,
    UmlalS,
    Smull,
    SmullS,
    Smlal,
    SmlalS,
    // Loads and stores that need the addressing mode.
    Ldr,
    LdrB,
    LdrH,
    LdrSB,
    LdrSH,
    Str,
    StrB,
    StrH,
    Ldm,
    Stm,
    // Branches. `Bx` and `Blx` take a register.
    B,
    Bl,
    Bx,
    Blx,
    // Miscellaneous.
    Clz,
    Swi,
    Mrs,
    Msr,
    Sxtb,
    Sxth,
    Uxtb,
    Uxth,
    Rev,
    Rev16,
    Revsh,
    // Saturation.
    Qadd,
    Qsub,
    Qdadd,
    Qdsub,
    Ssat,
    Usat,
    // Parallel arithmetic.
    Sadd16,
    Ssub16,
    Sadd8,
    Ssub8,
    Uadd16,
    Usub16,
    Uadd8,
    Usub8,
    Uqadd16,
    Uqsub16,
    Uqadd8,
    Uqsub8,
    Qadd16,
    Qsub16,
    Qadd8,
    Qsub8,
    Shadd16,
    Shsub16,
    Shadd8,
    Shsub8,
    Uhadd16,
    Uhsub16,
    Uhadd8,
    Uhsub8,
    // Extend and add.
    Sxtab,
    Sxtab16,
    Sxtah,
    Uxtab,
    Uxtab16,
    Uxtah,
    // Bit fields and packing.
    Bfc,
    Bfi,
    Sbfx,
    Ubfx,
    Rbit,
    Movt,
    Pkhbt,
    Pkhtb,
    Sel,
    Usad8,
    Usada8,
    // VFP. These stay together, see `Opcode::is_vfp`.
    VmovArmToS,
    VmovSToArm,
    VmovArmToD,
    VmovDToArm,
    Vmrs,
    Vmsr,
    VaddS,
    VsubS,
    VmulS,
    VdivS,
    VmlaS,
    VmlsS,
    VnmlaS,
    VnmlsS,
    VnmulS,
    VabsS,
    VnegS,
    VsqrtS,
    VmovS,
    VmovImmS,
    VaddD,
    VsubD,
    VmulD,
    VdivD,
    VmlaD,
    VmlsD,
    VnmlaD,
    VnmlsD,
    VnmulD,
    VabsD,
    VnegD,
    VsqrtD,
    VmovD,
    VmovImmD,
    VcmpS,
    VcmpD,
    VcmpzS,
    VcmpzD,
    VcvtSToInt,
    VcvtIntToS,
    VcvtDToS,
    VcvtSToD,
    VcvtDToInt,
    VcvtIntToD,
    VldrS,
    VstrS,
    VldrD,
    VstrD,
    VldmS,
    VstmS,
    VldmD,
    VstmD,
    // CP15.
    Mrc,
    Mcr,
    // Exclusive access.
    Ldrex,
    Strex,
    Ldrexb,
    Strexb,
    Ldrexh,
    Strexh,
    Ldrexd,
    Strexd,
    Clrex,
    // Pairs of registers.
    Ldrd,
    Strd,
    // Multiplies of halfwords.
    Smulxy,
    Smlaxy,
    Smulwy,
    Smlawy,
    Smlalxy,
    // `[rn, #imm]` without writeback, neither register being the PC.
    LdrImm,
    StrImm,
    LdrBImm,
    StrBImm,
    LdrHImm,
    StrHImm,
    // To Thumb, at an address known here.
    BlxImm,
    // `ldr rd, [pc, #x]`: the address is `imm`.
    LdrLit,
    // Thumb. These number from `handler::THUMB_BASE`.
    ThumbLslImm = handler::THUMB_BASE,
    ThumbLsrImm,
    ThumbAsrImm,
    ThumbAddReg3,
    ThumbSubReg3,
    ThumbAddImm3,
    ThumbSubImm3,
    ThumbMovImm8,
    ThumbCmpImm8,
    ThumbAddImm8,
    ThumbSubImm8,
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
    ThumbAddHi,
    ThumbCmpHi,
    ThumbMovHi,
    ThumbBx,
    ThumbBlxReg,
    ThumbLdrReg,
    ThumbStrReg,
    ThumbLdrImm5,
    ThumbStrImm5,
    ThumbLdrbReg,
    ThumbStrbReg,
    ThumbLdrbImm5,
    ThumbStrbImm5,
    ThumbLdrhReg,
    ThumbStrhReg,
    ThumbLdrhImm5,
    ThumbStrhImm5,
    ThumbLdrsb,
    ThumbLdrsh,
    ThumbLdrSp,
    ThumbStrSp,
    ThumbLdrPc,
    ThumbAddPcImm,
    ThumbAddSpImm,
    ThumbAddSpImm7,
    ThumbSubSpImm7,
    ThumbPush,
    ThumbPop,
    ThumbLdmia,
    ThumbStmia,
    ThumbBCond,
    ThumbB,
    ThumbSwi,
    ThumbSxth,
    ThumbSxtb,
    ThumbUxth,
    ThumbUxtb,
    ThumbRev,
    ThumbRev16,
    ThumbRevsh,
    ThumbBl,
    ThumbBlxImm,
    // A comparison and the conditional branch behind it.
    FusedSubsBcc,
    FusedSubsRegBcc,
    FusedCmpBcc,
    FusedCmpRegBcc,
    FusedTstBcc,
    FusedTstRegBcc,
    FusedTeqBcc,
    FusedTeqRegBcc,
    ThumbFusedSubsBcc,
    ThumbFusedCmpBcc,
    ThumbFusedCmpRegBcc,
    ThumbFusedTstBcc,
    FusedAddCmpBcc,
    // A block that is one fused instruction and branches to itself: see `BasicBlock::reoptimize`.
    ThumbUnrolledSubsLoop,
    ArmUnrolledSubsLoop,
    ThumbUnrolledCmpLoop,
}

impl Opcode {
    fn is_vfp(self) -> bool {
        (Self::VmovArmToS..=Self::VstmD).contains(&self)
    }
    fn is_alu(self) -> bool {
        (Self::And..=Self::MvnS).contains(&self)
    }
}

impl FastOp {
    fn new(handler: Opcode) -> Self {
        Self { handler, cond: ALWAYS, ..Self::default() }
    }

    /// Several registers: where the first word lies, from the base.
    #[inline]
    pub fn first_offset(&self) -> i32 {
        i32::from(self.aux as i16)
    }
    /// Several registers: what a writeback adds to the base.
    #[inline]
    pub fn writeback(&self) -> i32 {
        self.aux as i32 >> 16
    }
    fn with_registers(self, list: u16, increment: bool, before: bool) -> Self {
        let bytes = list.count_ones() as i32 * 4;
        let first = if increment { 0 } else { -bytes } + if increment == before { 4 } else { 0 };
        let writeback = if increment { bytes } else { -bytes };
        Self {
            imm: list.into(),
            rs: list.count_ones() as u8,
            aux: (writeback as u32) << 16 | first as u32 & 0xFFFF,
            ..self
        }
    }
    fn with_immediate(self, imm: u32) -> Self {
        Self { rm: NO_REG, rs: NO_REG, shift: Shift::Lsl, amount: 0, imm, ..self }
    }

    /// Whether the code behind may never run, so that it is not worth decoding.
    fn ends_block(&self) -> bool {
        use Opcode::*;
        match self.handler {
            B | Bl | Bx | Blx | BlxImm | Swi | Invalid => true,
            ThumbB | ThumbBCond | ThumbBx | ThumbBlxReg | ThumbBl | ThumbBlxImm | ThumbSwi => true,
            // `rd` is a VFP register.
            handler => self.rd == 15 && !handler.is_vfp(),
        }
    }
}

/// Slots of the longest block, with the `EndBlock` that each has: the core runs from op to op without looking for the
/// end. Most blocks of games have 5 to 15 instructions.
pub const MAX_BLOCK_SIZE: usize = 32;
/// Runs after which a block is worth [`BasicBlock::reoptimize`].
pub const HOT_BLOCK_THRESHOLD: u32 = 1000;

/// What decoding did, for profiling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FusionStats {
    pub blocks_decoded: u64,
    /// First instructions of a pair that were looked at.
    pub fusions_attempted: u64,
    pub fusions_applied: u64,
    /// Counted by the core, when a block reaches [`HOT_BLOCK_THRESHOLD`].
    pub hot_blocks_detected: u64,
    pub hot_blocks_reoptimized: u64,
    pub dead_flags_eliminated: u64,
    pub subs_bcc_fusions: u64,
    pub cmp_bcc_fusions: u64,
    /// ARM and Thumb.
    pub tst_bcc_fusions: u64,
    pub teq_bcc_fusions: u64,
    pub add_cmp_bcc_fusions: u64,
    /// All Thumb pairs.
    pub thumb_fusions: u64,
}

/// A decoded block and what the block cache knows of it.
#[derive(Clone, Debug, Default)]
pub struct BasicBlock {
    pub start_pc: u32,
    /// Behind the last instruction.
    pub end_pc: u32,
    pub thumb: bool,
    pub exec_count: u32,
    /// `exec_count` reached the threshold. This and `reoptimized` outlive a new decoding of the same address.
    pub hot: bool,
    pub reoptimized: bool,
    /// Slot in the block cache of the block that ran behind this one.
    pub chain: Option<u32>,
    pub ops: Vec<FastOp>,
}

impl BasicBlock {
    /// Decodes anew at `start_pc`.
    pub fn decode(&mut self, space: &AddressSpace, thumb: bool, stats: &mut FusionStats) {
        self.ops.clear();
        self.thumb = thumb;
        self.chain = None;
        self.end_pc = self.start_pc.wrapping_add(build(space, self.start_pc, thumb, Passes::ALL, stats, &mut self.ops));
    }

    /// For a block that runs often: if it is one fused instruction that branches back to itself, takes the handler that
    /// runs the whole loop. That one adds the op's `ticks` for each turn. Other loops stay as they are.
    pub fn reoptimize(&mut self, stats: &mut FusionStats) {
        if std::mem::replace(&mut self.reoptimized, true) {
            return;
        }
        let [op, _end] = &mut self.ops[..] else { return };
        const NOT_EQUAL: u8 = 1;
        if op.rs != NOT_EQUAL || op.aux != self.start_pc {
            return;
        }
        op.handler = match op.handler {
            Opcode::ThumbFusedSubsBcc => Opcode::ThumbUnrolledSubsLoop,
            Opcode::ThumbFusedCmpRegBcc => Opcode::ThumbUnrolledCmpLoop,
            Opcode::FusedSubsBcc => Opcode::ArmUnrolledSubsLoop,
            _ => return,
        };
        stats.hot_blocks_reoptimized += 1;
    }
}

/// Decodes from `pc` to the end of the block into `out` and returns the bytes it covers. Appends up to
/// [`MAX_BLOCK_SIZE`] ops, the last of which is `EndBlock`.
pub fn decode(space: &AddressSpace, pc: u32, thumb: bool, out: &mut Vec<FastOp>) -> u32 {
    build(space, pc, thumb, Passes::ALL, &mut FusionStats::default(), out)
}

/// The same for the one instruction at `pc`, for single steps. It is never fused.
pub fn decode_one(space: &AddressSpace, pc: u32, thumb: bool, out: &mut Vec<FastOp>) -> u32 {
    build(space, pc, thumb, Passes { single: true, fuse: false, ..Passes::ALL }, &mut FusionStats::default(), out)
}

#[derive(Clone, Copy)]
struct Passes {
    single: bool,
    fold_pc: bool,
    fuse: bool,
    drop_flags: bool,
}

impl Passes {
    const ALL: Self = Self { single: false, fold_pc: true, fuse: true, drop_flags: true };
}

fn word(space: &AddressSpace, addr: u32) -> u32 {
    space.read(VAddr(addr))
}
fn half(space: &AddressSpace, addr: u32) -> u16 {
    space.read(VAddr(addr))
}
/// Whether decoding may look at `addr` before the guest gets there. A read of an unmapped page counts as an error of
/// the guest, and can stop the title.
fn can_look_ahead(space: &AddressSpace, addr: u32, len: u32) -> bool {
    space.is_mapped(VAddr(addr), len)
}

fn build(
    space: &AddressSpace,
    start: u32,
    thumb: bool,
    passes: Passes,
    stats: &mut FusionStats,
    out: &mut Vec<FastOp>,
) -> u32 {
    let first = out.len();
    // Without the slot of `EndBlock`.
    let room = |out: &Vec<FastOp>| MAX_BLOCK_SIZE - 1 - (out.len() - first);
    let mut pc = start;
    stats.blocks_decoded += 1;

    // The first instruction is about to run, so an error there is real. The C++ reads on into unmapped pages behind a
    // `pop {pc}` or the like; here the block ends before them.
    while room(out) > 0 && (pc == start || can_look_ahead(space, pc, 4)) {
        let mut op = if thumb { thumb::decode(space, pc) } else { arm::decode(word(space, pc), pc) };
        op.ticks = match op.handler {
            Opcode::Invalid => 0,
            // As in the C++. The table that the JIT counts by has more for some, and less for the branches of fused ops.
            _ if thumb => 1,
            _ => ticks_of_arm(word(space, pc)) as u16,
        };

        let pipeline_pc = pc.wrapping_add(if thumb { 4 } else { 8 });
        if passes.fold_pc && pc::reads_pc(&op) {
            pc::fold(&mut op, pipeline_pc);
        }
        if pc::reads_pc(&op) {
            if room(out) < 2 {
                break;
            }
            out.push(FastOp { imm: pipeline_pc, ..FastOp::new(Opcode::PcSetup) });
        } else if passes.fuse
            && let Some(fused) = fuse::fuse(space, &op, pc, thumb, stats)
        {
            pc = pc.wrapping_add(fused.size.into());
            out.push(fused);
            break;
        }

        pc = pc.wrapping_add(op.size.into());
        out.push(op);
        if passes.single || op.ends_block() {
            break;
        }
    }

    let ops = &mut out[first..];
    if passes.drop_flags {
        stats.dead_flags_eliminated += flags::drop_dead(ops);
    }
    let mut ticks = 0;
    for op in ops {
        ticks += op.ticks;
        op.ticks = ticks;
    }
    // Instructions that end a block may be conditional, so they need it as well.
    out.push(FastOp { ticks, ..FastOp::new(Opcode::EndBlock) });
    pc.wrapping_sub(start)
}
