// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-ref-interp-decode`: Reference interpreter, decode tables, Thumb translation, decoded-instruction cache and machine state.
//!
//! Decoder of the reference interpreter. The JIT fuzzer and the debugger use it too.

use cal3ds_api::VAddr;
use cal3ds_mem::AddressSpace;

/// Handler number and the operands taken apart. The set of handlers is this unit's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedOp {
    pub handler: u16,
    pub condition: u8,
    /// Instruction length in bytes.
    pub size: u8,
    pub raw: u32,
}

#[derive(Clone, Debug, Default)]
pub struct DecodedBlock {
    pub ops: Vec<DecodedOp>,
}

pub fn decode_arm(instruction: u32) -> DecodedOp {
    todo!("arm-ref-interp-decode")
}
/// Thumb is translated to the ARM instruction that does the same. `second` is the next halfword.
pub fn decode_thumb(instruction: u16, second: u16) -> DecodedOp {
    todo!("arm-ref-interp-decode")
}
/// Up to the next branch or page end.
pub fn decode_block(space: &AddressSpace, pc: VAddr, thumb: bool) -> DecodedBlock {
    todo!("arm-ref-interp-decode")
}
