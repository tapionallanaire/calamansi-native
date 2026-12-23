// SPDX-License-Identifier: GPL-3.0-or-later
//! The status registers of the guest, taken apart.

/// A getter for each bit, and a setter where a name is given for one.
macro_rules! bits {
    ($($(#[$doc:meta])* $get:ident $($set:ident)? = $bit:literal;)*) => {$(
        $(#[$doc])*
        pub const fn $get(self) -> bool {
            self.0 >> $bit & 1 != 0
        }
        $(pub const fn $set(&mut self, set: bool) {
            self.0 = self.0 & !(1 << $bit) | (set as u32) << $bit;
        })?
    )*};
}

/// State of an If-Then block: the condition of the next instruction in the upper half, what is left of the
/// block in the lower.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ItState(pub u8);

impl ItState {
    /// Condition code of the next instruction; 14 (always) outside of a block.
    pub const fn condition(self) -> u8 {
        if self.0 == 0 { 14 } else { self.0 >> 4 }
    }
    pub const fn in_block(self) -> bool {
        self.0 & 0xF != 0
    }
    pub const fn last_in_block(self) -> bool {
        self.0 & 0xF == 0b1000
    }
    /// After one more instruction.
    pub const fn advance(self) -> Self {
        if self.0 & 0b111 == 0 { Self(0) } else { Self(self.0 & 0xE0 | self.0 << 1 & 0x1F) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstructionSet {
    Arm,
    Jazelle,
    Thumb,
    ThumbEe,
}

/// Program status register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Psr(u32);

impl Psr {
    /// Bits 20 to 23 are reserved and read as zero.
    pub const fn new(value: u32) -> Self {
        Self(value & 0xFF0F_FFFF)
    }
    pub const fn value(self) -> u32 {
        self.0
    }

    bits! {
        n set_n = 31;
        z set_z = 30;
        c set_c = 29;
        v set_v = 28;
        /// Sticky overflow of the DSP instructions.
        q set_q = 27;
        j set_j = 24;
        /// Big endian data.
        e set_e = 9;
        a set_a = 8;
        i set_i = 7;
        f set_f = 6;
        t set_t = 5;
    }

    /// Greater-than-or-equal flags of the packed operations.
    pub const fn ge(self) -> u32 {
        self.0 >> 16 & 0xF
    }
    pub const fn set_ge(&mut self, ge: u32) {
        self.0 = self.0 & !0x000F_0000 | (ge & 0xF) << 16;
    }

    pub const fn it(self) -> ItState {
        ItState(((self.0 & 0x0600_0000) >> 25 | (self.0 & 0xFC00) >> 8) as u8)
    }
    pub const fn set_it(&mut self, it: ItState) {
        let it = it.0 as u32;
        self.0 = self.0 & !0x0600_FC00 | (it & 0b1111_1100) << 8 | (it & 0b11) << 25;
    }

    /// Processor mode: 0x10 user, 0x11 FIQ, 0x12 IRQ, 0x13 supervisor, 0x17 abort, 0x1B undefined, 0x1F system.
    pub const fn mode(self) -> u32 {
        self.0 & 0x1F
    }
    pub const fn set_mode(&mut self, mode: u32) {
        self.0 = self.0 & !0x1F | mode & 0x1F;
    }

    pub const fn instruction_set(self) -> InstructionSet {
        match (self.j(), self.t()) {
            (false, false) => InstructionSet::Arm,
            (true, false) => InstructionSet::Jazelle,
            (false, true) => InstructionSet::Thumb,
            (true, true) => InstructionSet::ThumbEe,
        }
    }
    pub const fn set_instruction_set(&mut self, set: InstructionSet) {
        self.set_j(matches!(set, InstructionSet::Jazelle | InstructionSet::ThumbEe));
        self.set_t(matches!(set, InstructionSet::Thumb | InstructionSet::ThumbEe));
    }
}

/// In the order of the two bits in FPSCR and FPCR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    NearestEven,
    Up,
    Down,
    Zero,
}

/// Floating point status and control register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fpscr(u32);

impl Fpscr {
    /// Bits 5, 6, 13, 14 and 19 are reserved and read as zero.
    pub const fn new(value: u32) -> Self {
        Self(value & 0xFFF7_9F9F)
    }
    pub const fn value(self) -> u32 {
        self.0
    }

    bits! {
        n = 31;
        z = 30;
        c = 29;
        v = 28;
        /// Cumulative saturation.
        qc = 27;
        /// Alternate half precision.
        ahp = 26;
        default_nan = 25;
        flush_to_zero = 24;
        /// Trap enables: input denormal, inexact, underflow, overflow, division by zero, invalid operation.
        ide = 15;
        ixe = 12;
        ufe = 11;
        ofe = 10;
        dze = 9;
        ioe = 8;
        /// Cumulative exceptions, in the same order.
        idc = 7;
        ixc = 4;
        ufc = 3;
        ofc = 2;
        dzc = 1;
        ioc = 0;
    }

    pub const fn rounding(self) -> Rounding {
        match self.0 >> 22 & 3 {
            0 => Rounding::NearestEven,
            1 => Rounding::Up,
            2 => Rounding::Down,
            _ => Rounding::Zero,
        }
    }
    /// Distance between the registers of a vector. `None` for the two values that mean nothing.
    pub const fn stride(self) -> Option<u32> {
        match self.0 >> 20 & 3 {
            0b00 => Some(1),
            0b11 => Some(2),
            _ => None,
        }
    }
    /// Registers in a vector, 1 to 8.
    pub const fn vector_len(self) -> u32 {
        (self.0 >> 16 & 7) + 1
    }
    /// Flush to zero, default NaNs and no exception trapped.
    pub const fn run_fast(self) -> bool {
        self.0 & 0x0300_1F00 == 0x0300_0000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_block_runs_out() {
        // ITTE EQ: two instructions with EQ, one with NE.
        let mut it = ItState(0b0000_0110);
        let mut seen = vec![];
        while it.in_block() {
            seen.push((it.condition(), it.last_in_block()));
            it = it.advance();
        }
        assert_eq!(seen, [(0, false), (0, false), (1, true)]);
        assert_eq!((it, it.condition()), (ItState(0), 14));
    }

    #[test]
    fn psr_fields_are_where_the_manual_has_them() {
        let mut psr = Psr::new(0xFFFF_FFFF);
        assert_eq!(psr.value(), 0xFF0F_FFFF);
        psr = Psr::new(0);
        for it in 0..=255 {
            psr.set_it(ItState(it));
            assert_eq!(psr.it(), ItState(it));
        }
        assert_eq!(psr.value(), 0x0600_FC00);
        psr.set_it(ItState(0));
        psr.set_ge(0x1A);
        psr.set_mode(0x10);
        psr.set_n(true);
        psr.set_e(true);
        psr.set_instruction_set(InstructionSet::Thumb);
        assert_eq!(psr.value(), 0x800A_0230);
        for set in [InstructionSet::ThumbEe, InstructionSet::Jazelle, InstructionSet::Thumb, InstructionSet::Arm] {
            psr.set_instruction_set(set);
            assert_eq!(psr.instruction_set(), set);
        }
        assert_eq!(psr.value(), 0x800A_0210);
    }

    #[test]
    fn fpscr_modes() {
        assert_eq!(Fpscr::new(!0).value(), 0xFFF7_9F9F);
        // What the 3DS starts threads with.
        let fpscr = Fpscr::new(0x03C0_0000);
        assert!(fpscr.default_nan() && fpscr.flush_to_zero() && fpscr.run_fast() && !fpscr.ahp());
        assert_eq!((fpscr.rounding(), fpscr.vector_len(), fpscr.stride()), (Rounding::Zero, 1, Some(1)));
        assert!(!Fpscr::new(0x03C0_0100).run_fast());
        let vectors = Fpscr::new(0x0037_0000);
        assert_eq!((vectors.vector_len(), vectors.stride()), (8, Some(2)));
        assert_eq!(Fpscr::new(0x0010_0000).stride(), None);
        assert_eq!(Fpscr::new(0x0040_0000).rounding(), Rounding::Up);
    }
}
