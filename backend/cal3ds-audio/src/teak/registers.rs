// SPDX-License-Identifier: GPL-3.0-or-later
// Translated from Teakra, Copyright (c) 2018 Weiyi Wang, MIT licence.
//! Unit `audio-teakra-cpu`: the register file of the TeakLite II.
//!
//! The status and mode registers (`stt*`, `mod*`, `st*`, `ar*`, ...) are views: every bit field has a
//! variable of its own here, and [`Registers::mod0`] and the like put them together. One-bit fields are
//! `u16` holding 0 or 1, because most of them are only moved, shifted and combined.

use bytemuck::{Pod, Zeroable};

/// Sign extension from bit `bits - 1`, for `bits` of 1 to 64.
#[inline(always)]
pub(super) const fn sign_extend(value: u64, bits: u32) -> u64 {
    (((value << (64 - bits)) as i64) >> (64 - bits)) as u64
}

/// The same for 16-bit values.
#[inline(always)]
pub(super) const fn sign_extend16(value: u16, bits: u32) -> u16 {
    sign_extend(value as u64, bits) as u16
}

/// One of the four 40-bit accumulators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Acc(pub u8);

impl Acc {
    pub const A0: Self = Self(0);
    pub const A1: Self = Self(1);
    pub const B0: Self = Self(2);
    pub const B1: Self = Self(3);

    /// The other accumulator of the same pair.
    pub fn counterpart(self) -> Self {
        Self(self.0 ^ 1)
    }
}

/// What a 16-bit move can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reg {
    /// The whole accumulator: reads give the low word without saturation, writes sign-extend.
    Acc(Acc),
    Low(Acc),
    High(Acc),
    R(u8),
    X(u8),
    Y(u8),
    /// The high word of `p0` after its shifter.
    P,
    Pc,
    Sp,
    Sv,
    Lc,
    Ar(u8),
    Arp(u8),
    Ext(u8),
    Stt0,
    Stt1,
    Stt2,
    St0,
    St1,
    St2,
    Cfgi,
    Cfgj,
    Mod0,
    Mod1,
    Mod2,
    Mod3,
    Icr,
    Repc,
    Mixp,
    Stepi0,
    Stepj0,
    Prpage,
    Undefined,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub(super) struct BlockRepeat {
    pub start: u32,
    /// Address of the last word of the block.
    pub end: u32,
    pub lc: u32,
}

/// The flags. A context switch keeps a copy of all of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Flags {
    pub zero: u16,
    pub minus: u16,
    pub normalized: u16,
    pub overflow: u16,
    /// The value needs more than 32 bits.
    pub extension: u16,
    pub carry0: u16,
    pub carry1: u16,
    /// Set by saturation, stays set.
    pub limit: u16,
    /// Set by `overflow`, stays set.
    pub overflow_latch: u16,
    /// An address register became 0.
    pub rn_zero: u16,
}

/// Modes that a context switch exchanges with a second set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Modes {
    /// 2 bits: high part of the program address of `movp` and `movd`.
    pub pcmhi: u16,
    /// Set: moves from an accumulator do not saturate.
    pub sat: u16,
    /// Set: writes to an accumulator do not saturate.
    pub sata: u16,
    /// 2 bits: which half of `y` a multiplication takes.
    pub hwm: u16,
    /// Shifts are 0: arithmetic, 1: logic.
    pub s: u16,
    /// 2 bits each: shift of a product on its way to the bus.
    pub ps: [u16; 2],
    /// 8 bits: high part of an 8-bit data address.
    pub page: u16,
    /// `banke` also exchanges `stepi0` and `stepj0`, and steps use them.
    pub stp16: u16,
    /// Step and modulo as on 0: Teak, 1: TeakLite.
    pub cmd: u16,
    /// Modulo arithmetic for `r[n]`.
    pub m: [u16; 8],
    /// Bit-reversed address from `r[n]`.
    pub br: [u16; 8],
    /// Interrupt enable of `int0` to `int2`, and of the vectored interrupt.
    pub im: [u16; 3],
    pub imv: u16,
    /// Stepping `r3` or `r7` clears it.
    pub epi: u16,
    pub epj: u16,
}

/// Indirect addressing with one register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub(super) struct ArUnit {
    pub rn: u16,
    pub step: u16,
    pub offset: u16,
}

/// Indirect addressing with a pair, `i` from r0 to r3 and `j` from r4 to r7.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub(super) struct ArpUnit {
    pub rni: u16,
    pub rnj: u16,
    pub stepi: u16,
    pub stepj: u16,
    pub offseti: u16,
    pub offsetj: u16,
}

/// Second set for `banke`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Bank {
    pub r0: u16,
    pub r1: u16,
    pub r4: u16,
    pub r7: u16,
    pub stepi: u16,
    pub stepj: u16,
    pub modi: u16,
    pub modj: u16,
    pub stepi0: u16,
    pub stepj0: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Registers {
    /// a0, a1, b0, b1. 40-bit numbers, kept sign-extended to 64 bits.
    pub acc: [u64; 4],
    /// a1 and b1 of the other context, used while `ccnta` is clear.
    pub acc_shadow: [u64; 2],

    /// 18 bits.
    pub pc: u32,
    /// Products, without their 33rd bit.
    pub p: [u32; 2],
    pub block_repeat: [BlockRepeat; 4],

    /// 4 bits: program page.
    pub prpage: u16,
    /// Order of the words of a return address on the stack.
    pub cpc: u16,
    pub repc: u16,
    pub repc_shadow: u16,
    /// Repeating one instruction.
    pub rep: u16,
    /// Clear: a context switch saves `repc`.
    pub crep: u16,
    /// Active block repeats, 0 to 4.
    pub bcn: u16,
    /// In a block repeat.
    pub lp: u16,
    /// Clear: a context switch saves a1 and b1. Set: it exchanges them.
    pub ccnta: u16,
    /// Shift amount, signed.
    pub sv: u16,

    pub flags: Flags,
    pub flags_shadow: Flags,
    pub modes: Modes,
    pub modes_shadow: Modes,

    /// Viterbi path bits.
    pub vtr: [u16; 2],
    pub x: [u16; 2],
    pub y: [u16; 2],
    /// Bit 32 of the products.
    pub pe: [u16; 2],
    /// Hidden state of the codebook search.
    pub p0h_cbs: u16,

    pub r: [u16; 8],
    /// Result of minimum and maximum searches.
    pub mixp: u16,
    pub sp: u16,

    /// 7 bits.
    pub stepi: u16,
    pub stepj: u16,
    /// 9 bits.
    pub modi: u16,
    pub modj: u16,
    pub stepi0: u16,
    pub stepj0: u16,
    pub bank: Bank,

    pub ar: [ArUnit; 4],
    pub ar_shadow: [ArUnit; 4],
    pub arp: [ArpUnit; 4],
    pub arp_shadow: [ArpUnit; 4],

    /// Pending interrupts.
    pub ip: [u16; 3],
    pub ipv: u16,
    /// Interrupts that switch the context.
    pub ic: [u16; 3],
    pub nimc: u16,
    /// Master enable.
    pub ie: u16,

    /// Output pins, input pins, extension registers.
    pub ou: [u16; 5],
    pub iu: [u16; 2],
    pub ext: [u16; 4],

    _pad: [u16; 1],
}

impl Default for Registers {
    /// The state after a reset.
    fn default() -> Self {
        const fn ar(rn: u16, step: u16, offset: u16) -> ArUnit {
            ArUnit { rn, step, offset }
        }
        const fn arp(rn: u16, step: u16, offset: u16) -> ArpUnit {
            ArpUnit { rni: rn, rnj: rn, stepi: step, stepj: step, offseti: offset, offsetj: offset }
        }
        Self {
            cpc: 1,
            crep: 1,
            ccnta: 1,
            modes: Modes { sata: 1, cmd: 1, ..Modes::zeroed() },
            ar: [ar(0, 1, 0), ar(4, 4, 1), ar(2, 5, 2), ar(6, 3, 0)],
            arp: [arp(0, 1, 0), arp(1, 4, 1), arp(2, 5, 2), arp(3, 3, 0)],
            ..Self::zeroed()
        }
    }
}

/// The part of `value` in one slot of a packed register.
fn slot(value: u16, position: u32, length: u32) -> u16 {
    (value >> position) & ((1 << length) - 1)
}

/// Getter and setter of a packed register. A slot is `position, length, access(what)`, and `ro` ignores writes.
macro_rules! packed {
    ($get:ident, $set:ident { $($pos:literal, $len:literal, $access:ident($($what:tt)*);)+ }) => {
        pub fn $get(&self) -> u16 {
            0 $(| (packed!(@get self $access($($what)*)) << $pos))+
        }
        pub fn $set(&mut self, value: u16) {
            $(packed!(@set self slot(value, $pos, $len), $access($($what)*));)+
        }
    };
    (@get $s:ident unknown($value:literal)) => { $value };
    (@get $s:ident extension($n:literal)) => { ($s.acc[$n] >> 32) as u16 & 0xF };
    (@get $s:ident limits()) => { ($s.flags.limit | $s.flags.overflow_latch) };
    (@get $s:ident $access:ident($($what:tt)+)) => { $s.$($what)+ };
    (@set $s:ident $v:expr, rw($($what:tt)+)) => { $s.$($what)+ = $v };
    (@set $s:ident $v:expr, extension($n:literal)) => {
        $s.acc[$n] = ($s.acc[$n] & 0xFFFF_FFFF) | (sign_extend($v as u64, 4) << 32)
    };
    (@set $s:ident $v:expr, limits()) => {{
        $s.flags.limit = $v;
        $s.flags.overflow_latch = $v;
    }};
    // Writing 1 leaves all block repeats.
    (@set $s:ident $v:expr, loops(lp)) => {
        if $v != 0 {
            $s.lp = 0;
            $s.bcn = 0;
        }
    };
    (@set $s:ident $v:expr, $read_only:ident($($what:tt)*)) => {};
}

impl Registers {
    packed! { cfgi, set_cfgi {
        0, 7, rw(stepi);
        7, 9, rw(modi);
    } }
    packed! { cfgj, set_cfgj {
        0, 7, rw(stepj);
        7, 9, rw(modj);
    } }
    packed! { stt0, set_stt0 {
        0, 1, rw(flags.limit);
        1, 1, rw(flags.overflow_latch);
        2, 1, rw(flags.extension);
        3, 1, rw(flags.carry0);
        4, 1, rw(flags.overflow);
        5, 1, rw(flags.normalized);
        6, 1, rw(flags.minus);
        7, 1, rw(flags.zero);
        11, 1, rw(flags.carry1);
    } }
    packed! { stt1, set_stt1 {
        4, 1, rw(flags.rn_zero);
        10, 1, ro(iu[0]);
        11, 1, ro(iu[1]);
        14, 1, rw(pe[0]);
        15, 1, rw(pe[1]);
    } }
    packed! { stt2, set_stt2 {
        0, 1, ro(ip[0]);
        1, 1, ro(ip[1]);
        2, 1, ro(ip[2]);
        3, 1, ro(ipv);
        6, 2, rw(modes.pcmhi);
        12, 3, ro(bcn);
        15, 1, loops(lp);
    } }
    packed! { mod0, set_mod0 {
        0, 1, rw(modes.sat);
        1, 1, rw(modes.sata);
        2, 3, unknown(1);
        5, 2, rw(modes.hwm);
        7, 1, rw(modes.s);
        8, 1, rw(ou[0]);
        9, 1, rw(ou[1]);
        10, 2, rw(modes.ps[0]);
        13, 2, rw(modes.ps[1]);
    } }
    packed! { mod1, set_mod1 {
        0, 8, rw(modes.page);
        12, 1, rw(modes.stp16);
        13, 1, rw(modes.cmd);
        14, 1, rw(modes.epi);
        15, 1, rw(modes.epj);
    } }
    packed! { mod2, set_mod2 {
        0, 1, rw(modes.m[0]);
        1, 1, rw(modes.m[1]);
        2, 1, rw(modes.m[2]);
        3, 1, rw(modes.m[3]);
        4, 1, rw(modes.m[4]);
        5, 1, rw(modes.m[5]);
        6, 1, rw(modes.m[6]);
        7, 1, rw(modes.m[7]);
        8, 1, rw(modes.br[0]);
        9, 1, rw(modes.br[1]);
        10, 1, rw(modes.br[2]);
        11, 1, rw(modes.br[3]);
        12, 1, rw(modes.br[4]);
        13, 1, rw(modes.br[5]);
        14, 1, rw(modes.br[6]);
        15, 1, rw(modes.br[7]);
    } }
    packed! { mod3, set_mod3 {
        0, 1, rw(nimc);
        1, 1, rw(ic[0]);
        2, 1, rw(ic[1]);
        3, 1, rw(ic[2]);
        4, 1, rw(ou[2]);
        5, 1, rw(ou[3]);
        6, 1, rw(ou[4]);
        7, 1, rw(ie);
        8, 1, rw(modes.im[0]);
        9, 1, rw(modes.im[1]);
        10, 1, rw(modes.im[2]);
        11, 1, rw(modes.imv);
        13, 1, rw(ccnta);
        14, 1, rw(cpc);
        15, 1, rw(crep);
    } }
    packed! { st0, set_st0 {
        0, 1, rw(modes.sat);
        1, 1, rw(ie);
        2, 1, rw(modes.im[0]);
        3, 1, rw(modes.im[1]);
        4, 1, rw(flags.rn_zero);
        5, 1, limits();
        6, 1, rw(flags.extension);
        7, 1, rw(flags.carry0);
        8, 1, rw(flags.overflow);
        9, 1, rw(flags.normalized);
        10, 1, rw(flags.minus);
        11, 1, rw(flags.zero);
        12, 4, extension(0);
    } }
    packed! { st1, set_st1 {
        0, 8, rw(modes.page);
        10, 2, rw(modes.ps[0]);
        12, 4, extension(1);
    } }
    packed! { st2, set_st2 {
        0, 1, rw(modes.m[0]);
        1, 1, rw(modes.m[1]);
        2, 1, rw(modes.m[2]);
        3, 1, rw(modes.m[3]);
        4, 1, rw(modes.m[4]);
        5, 1, rw(modes.m[5]);
        6, 1, rw(modes.im[2]);
        7, 1, rw(modes.s);
        8, 1, rw(ou[0]);
        9, 1, rw(ou[1]);
        10, 1, ro(iu[0]);
        11, 1, ro(iu[1]);
        13, 1, ro(ip[2]);
        14, 1, ro(ip[0]);
        15, 1, ro(ip[1]);
    } }
    packed! { icr, set_icr {
        0, 1, rw(nimc);
        1, 1, rw(ic[0]);
        2, 1, rw(ic[1]);
        3, 1, rw(ic[2]);
        4, 1, loops(lp);
        5, 3, ro(bcn);
    } }

    pub fn ar(&self, index: usize) -> u16 {
        let (i, j) = (self.ar[index * 2], self.ar[index * 2 + 1]);
        j.step | (j.offset << 3) | (i.step << 5) | (i.offset << 8) | (j.rn << 10) | (i.rn << 13)
    }
    pub fn set_ar(&mut self, index: usize, value: u16) {
        self.ar[index * 2] = ArUnit { rn: slot(value, 13, 3), step: slot(value, 5, 3), offset: slot(value, 8, 2) };
        self.ar[index * 2 + 1] = ArUnit { rn: slot(value, 10, 3), step: slot(value, 0, 3), offset: slot(value, 3, 2) };
    }
    pub fn arp(&self, index: usize) -> u16 {
        let u = self.arp[index];
        u.stepi | (u.offseti << 3) | (u.stepj << 5) | (u.offsetj << 8) | (u.rni << 10) | (u.rnj << 13)
    }
    pub fn set_arp(&mut self, index: usize, value: u16) {
        self.arp[index] = ArpUnit {
            rni: slot(value, 10, 2),
            rnj: slot(value, 13, 2),
            stepi: slot(value, 0, 3),
            stepj: slot(value, 5, 3),
            offseti: slot(value, 3, 2),
            offsetj: slot(value, 8, 2),
        };
    }

    pub fn swap_ar(&mut self, index: usize) {
        self.ar[index * 2..][..2].swap_with_slice(&mut self.ar_shadow[index * 2..][..2]);
    }
    pub fn swap_arp(&mut self, index: usize) {
        std::mem::swap(&mut self.arp[index], &mut self.arp_shadow[index]);
    }
    pub fn swap_all_ar_arp(&mut self) {
        std::mem::swap(&mut self.ar, &mut self.ar_shadow);
        std::mem::swap(&mut self.arp, &mut self.arp_shadow);
    }
    pub fn swap_modes(&mut self) {
        std::mem::swap(&mut self.modes, &mut self.modes_shadow);
        self.swap_all_ar_arp();
    }

    /// The innermost block repeat, or the place of the outermost one if there is none.
    pub fn innermost(&mut self) -> &mut BlockRepeat {
        let index = if self.lp != 0 { self.bcn.wrapping_sub(1) } else { 0 };
        &mut self.block_repeat[index as usize & 3]
    }

    /// For values from a file. Everything else that is used as an index is masked.
    pub fn is_valid(&self) -> bool {
        self.bcn as usize <= self.block_repeat.len()
            && self.lp == (self.bcn != 0) as u16
            && self.block_repeat.iter().all(|block| block.end < 0x4_0000 && block.lc <= 0xFFFF)
    }
}
