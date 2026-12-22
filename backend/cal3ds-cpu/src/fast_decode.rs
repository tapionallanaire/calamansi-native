// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-fastinterp-decode`: FastInterp decoder and block optimiser.
//!
//! Decoder of FastInterp: packs each instruction, and pairs that often come together, into one record.

use cal3ds_mem::AddressSpace;

/// One slot of a decoded page. `handler` indexes the table that `fast_exec_arm::handlers` builds from
/// both execution units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct FastOp {
    pub handler: u16,
    pub rd: u8,
    pub rn: u8,
    pub rm: u8,
    pub rs: u8,
    /// Ticks of this and the ops before it in the block.
    pub ticks: u16,
    pub imm: u32,
}

/// Handler numbers. The decode unit defines the list; the execution units implement each.
pub mod handler {
    pub const NOT_DECODED: u16 = 0;
    pub const UNDEFINED: u16 = 1;
    /// First number of the Thumb and fused handlers (unit arm-fastinterp-exec-thumb).
    pub const THUMB_BASE: u16 = 0x400;
    pub const COUNT: usize = 0x800;
}

/// Decodes from `pc` to the end of the block into `out` and returns the bytes it covers.
pub fn decode(space: &AddressSpace, pc: u32, thumb: bool, out: &mut Vec<FastOp>) -> u32 {
    todo!("arm-fastinterp-decode")
}
