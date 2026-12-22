// SPDX-License-Identifier: GPL-3.0-or-later
//! What names a translated block.

use super::psr::{Fpscr, ItState, Psr};
use cal3ds_api::VAddr;
use std::fmt;

/// Names a translated block: PC, Thumb, the FPSCR modes and the IT state that the code depends on.
///
/// Every value is a different location. PC is in the lower half. In the upper half are Thumb (bit 0), big
/// endian data (bit 1), single stepping (bit 2), the IT state (bits 8 to 15) and the modes of FPSCR where they
/// are in it (bits 16 to 18 and 20 to 26: vector length and stride, rounding, flush to zero, default NaN,
/// half precision format). Emitted code that looks up a return address builds the same value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Location(pub u64);

const THUMB: u64 = 1 << 32;
const BIG_ENDIAN: u64 = 1 << 33;
const STEP: u64 = 1 << 34;
const IT_SHIFT: u32 = 40;

impl Location {
    /// The bits of CPSR and FPSCR that code depends on.
    pub const CPSR_MODES: u32 = 0x0600_FE20;
    pub const FPSCR_MODES: u32 = 0x07F7_0000;

    /// `cpsr` and `fpscr` are whole registers; what does not matter to code is left out.
    pub const fn new(pc: VAddr, cpsr: u32, fpscr: u32) -> Self {
        let cpsr = Psr::new(cpsr);
        Self(pc.0 as u64 | ((fpscr & Self::FPSCR_MODES) as u64) << 32)
            .with_thumb(cpsr.t())
            .with_big_endian(cpsr.e())
            .with_it(cpsr.it())
    }

    pub const fn pc(self) -> VAddr {
        VAddr(self.0 as u32)
    }
    pub const fn thumb(self) -> bool {
        self.0 & THUMB != 0
    }
    pub const fn big_endian(self) -> bool {
        self.0 & BIG_ENDIAN != 0
    }
    pub const fn single_step(self) -> bool {
        self.0 & STEP != 0
    }
    pub const fn it(self) -> ItState {
        ItState((self.0 >> IT_SHIFT) as u8)
    }
    /// With the bits of [`Self::CPSR_MODES`] only.
    pub const fn cpsr(self) -> Psr {
        let mut cpsr = Psr::new(0);
        cpsr.set_t(self.thumb());
        cpsr.set_e(self.big_endian());
        cpsr.set_it(self.it());
        cpsr
    }
    /// With the bits of [`Self::FPSCR_MODES`] only.
    pub const fn fpscr(self) -> Fpscr {
        Fpscr::new((self.0 >> 32) as u32 & Self::FPSCR_MODES)
    }

    const fn with(self, bit: u64, set: bool) -> Self {
        Self(if set { self.0 | bit } else { self.0 & !bit })
    }
    pub const fn with_pc(self, pc: VAddr) -> Self {
        Self(self.0 & !0xFFFF_FFFF | pc.0 as u64)
    }
    /// Wraps around within the 32 bits of the PC.
    pub const fn advance_pc(self, bytes: i32) -> Self {
        self.with_pc(VAddr(self.pc().0.wrapping_add_signed(bytes)))
    }
    pub const fn with_thumb(self, thumb: bool) -> Self {
        self.with(THUMB, thumb)
    }
    pub const fn with_big_endian(self, big: bool) -> Self {
        self.with(BIG_ENDIAN, big)
    }
    pub const fn with_single_step(self, step: bool) -> Self {
        self.with(STEP, step)
    }
    pub const fn with_it(self, it: ItState) -> Self {
        Self(self.0 & !(0xFF << IT_SHIFT) | (it.0 as u64) << IT_SHIFT)
    }
    pub const fn advance_it(self) -> Self {
        self.with_it(self.it().advance())
    }
    pub const fn with_fpscr(self, fpscr: u32) -> Self {
        let modes = (Self::FPSCR_MODES as u64) << 32;
        Self(self.0 & !modes | (fpscr as u64) << 32 & modes)
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let t = if self.thumb() { "T" } else { "!T" };
        let e = if self.big_endian() { "E" } else { "!E" };
        let step = if self.single_step() { ",step" } else { "" };
        write!(f, "{{{:08x},{t},{e},{:08x}{step}}}", self.pc().0, self.fpscr().value())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_code_depends_on_and_nothing_else() {
        let all = Location::new(VAddr(0x0010_0004), !0, !0);
        assert_eq!(all.0, 0x07F7_FF03_0010_0004);
        assert_eq!(all.cpsr().value(), Location::CPSR_MODES);
        assert_eq!(all.fpscr().value(), Location::FPSCR_MODES);
        assert_eq!(all, Location::new(VAddr(0x0010_0004), all.cpsr().value(), all.fpscr().value()));
        // Flags, interrupt masks, mode and exceptions do not make another block.
        let user = Location::new(VAddr(0x0010_0000), 0xF80F_01DF, 0xF800_9F9F);
        assert_eq!(user, Location(0x0010_0000));
        // Every mode bit does.
        for bit in 0..32 {
            assert_eq!(
                Location::new(VAddr(0), 1 << bit, 0).0 != 0,
                Location::CPSR_MODES >> bit & 1 != 0,
                "CPSR bit {bit}"
            );
            assert_eq!(
                Location::new(VAddr(0), 0, 1 << bit).0 != 0,
                Location::FPSCR_MODES >> bit & 1 != 0,
                "FPSCR bit {bit}"
            );
        }
    }

    #[test]
    fn changes_one_part_at_a_time() {
        let at = Location::new(VAddr(0xFFFF_FFFC), 0x20, 0x03C0_0000).with_it(ItState(0b0000_0110));
        assert_eq!(at.advance_pc(8), at.with_pc(VAddr(4)));
        assert_eq!(at.with_pc(VAddr(4)).advance_pc(-8), at);
        assert_eq!(at.advance_it().it(), ItState(0b0000_1100));
        assert_eq!(at.with_thumb(false).with_thumb(true), at);
        assert_eq!(at.with_fpscr(!0).fpscr().value(), Location::FPSCR_MODES);
        assert_eq!(at.with_fpscr(!0).with_fpscr(0x03C0_0000), at);
        assert_eq!(at.to_string(), "{fffffffc,T,!E,03c00000}");
        let step = at.with_single_step(true).with_big_endian(true).with_thumb(false);
        assert_eq!(step.to_string(), "{fffffffc,!T,E,03c00000,step}");
        assert_ne!(step, step.with_single_step(false));
    }
}
