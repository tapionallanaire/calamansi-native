// SPDX-License-Identifier: GPL-3.0-or-later
//! Between the Teak core (`teak`) and its peripherals (`dsp_lle`). Contract of wave 0.
//!
//! In the C++ core and peripherals keep references to each other. Here the peripherals are an argument
//! of `Teak::run`. A register write that raises an interrupt leaves it in the bus, and the core takes it
//! before the next instruction, as the pending flags of the C++ do.

/// Interrupts since the last call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TeakInterrupts {
    /// Bits 0 to 2: `int0` to `int2`.
    pub lines: u8,
    /// Vectored interrupt: address, and whether the core switches context.
    pub vectored: Option<(u32, bool)>,
}

pub trait TeakBus {
    /// Addresses count words.
    fn program_read(&self, address: u32) -> u16;
    fn program_write(&mut self, address: u32, value: u16);
    /// Not `&self`: a register may be a FIFO.
    fn data_read(&mut self, address: u16) -> u16;
    fn data_write(&mut self, address: u16, value: u16);
    /// One cycle of timers and audio.
    fn tick(&mut self);
    /// While the core idles: runs the peripherals until one of them does something, at most `max`
    /// cycles, and returns how many.
    fn skip(&mut self, max: u64) -> u64;
    fn take_interrupts(&mut self) -> TeakInterrupts;
}
