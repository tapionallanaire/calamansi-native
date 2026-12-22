// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: PicaCore: command processor, draws, GPU timing, list hand-over to a decoder thread, save state.
//!
//! Copies of command lists that the emulation thread makes before the decoder thread runs them.

use crate::regs::RegsInternal;
use cal3ds_api::PAddr;
use cal3ds_mem::GuestMemory;

/// A list may be read this far past its end.
pub const LIST_SLACK: u32 = 260 * 4;

/// A called list in the common copy buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CalledList {
    pub addr: PAddr,
    pub len: u32,
    pub offset: u32,
}
/// Registers that decide which lists are called and what a draw reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListScanState {
    pub regs: [u32; 7],
    pub vertex: [u32; 0x30],
    pub draws_followed: u32,
    pub framebuffer: [u32; 5],
}
impl ListScanState {
    pub fn of(regs: &RegsInternal) -> Self {
        todo!("pica-core")
    }
}
#[derive(Debug, Default)]
pub struct Taken {
    pub lists: Vec<CalledList>,
    pub bytes: Vec<u8>,
    /// Memory that the lists draw to.
    pub targets: Vec<(PAddr, u32)>,
}
/// Follows a list on the emulation thread. `false` if not every called list could be copied.
pub fn take_called_lists(
    memory: &GuestMemory,
    list: &[u8],
    len: u32,
    state: &mut ListScanState,
    follow_draws: bool,
    out: &mut Taken,
) -> bool {
    todo!("pica-core")
}
