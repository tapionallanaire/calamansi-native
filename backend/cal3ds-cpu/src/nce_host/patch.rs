// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/arm_nce.cpp. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-host`: instructions in the program's code that must not run as they are.

use super::access::page_of;
use super::shared::FPSCR_VECTOR_BITS;
use cal3ds_api::regions::PAGE_SIZE;
use cal3ds_mem::{AddressSpace, GuestSlice};
use std::ops::Range;

const PAGE: u64 = PAGE_SIZE as u64;

/// What is to be done about an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Patch {
    /// This word does the same and runs as it is.
    Replace(u32),
    /// It writes the floating-point status and control register: the host makes the write, but leaves out what asks for
    /// short vectors, and nothing says so. The runner has it stop the program in front of the write where it asks for them.
    CatchFpscrWrite,
}

/// The floating-point status register asks for short vectors, which the host does not have.
pub(super) fn is_vector_mode(fpscr: u32) -> bool {
    fpscr & FPSCR_VECTOR_BITS != 0
}

/// A write of that register from a core register (`vmsr<c> fpscr, Rt`) is the one way a program has to ask for them.
///
/// The others are instructions of the console's processor that an ARMv8 processor has, but that the host's kernel may be
/// set not to let it run: the three memory barriers written the ARMv6 way, as a write to coprocessor 15 (`mcr p15, 0, Rt,
/// c7, c10, 5`, `c7, c10, 4` and `c7, c5, 4`, always executed). Android's kernels trap each one and do the barrier
/// themselves (/proc/sys/abi/cp15_barrier at 1), which takes about a microsecond where the instruction takes a few cycles,
/// and games' libraries run them by the tens of thousands a second (every lock taken and given back): on a Snapdragon 865 a
/// game's code ran at a third of the processor's speed for them.
fn patch_of(word: u32) -> Option<Patch> {
    // The runner's stubs have no use for the stack pointer or the program counter there, and no compiler writes them.
    if matches!(word >> 12 & 0xF, 13 | 15) {
        return None;
    }
    match word & 0xFFFF_0FFF {
        0xEE07_0FBA => Some(Patch::Replace(0xF57F_F05F)), // dmb sy
        0xEE07_0F9A => Some(Patch::Replace(0xF57F_F04F)), // dsb sy
        0xEE07_0F95 => Some(Patch::Replace(0xF57F_F06F)), // isb sy
        _ if word & 0x0FFF_0FFF == 0x0EE1_0A10 && word >> 28 != 0xF => Some(Patch::CatchFpscrWrite),
        _ => None,
    }
}

/// Looks at the pages of `range`, by the page table of the process that runs, and says of each instruction found where it
/// is, and which word.
pub(super) fn find_patches(space: &AddressSpace, range: Range<u32>, mut found: impl FnMut(u32, u32, Patch)) {
    let mut words = Words { space, page: u64::MAX, memory: None };
    for page in (range.start & !(PAGE_SIZE - 1)..range.end).step_by(PAGE as usize) {
        let Some(memory) = page_of(space, page) else { continue };
        for offset in (0..PAGE_SIZE).step_by(4) {
            let word = memory.read(offset as usize).unwrap_or(0);
            if let Some(patch) = patch_of(word)
                && !words.is_constant((page + offset).into())
            {
                found(page + offset, word, patch);
            }
        }
    }
}

/// The guest's memory a word at a time.
struct Words<'a> {
    space: &'a AddressSpace,
    page: u64,
    memory: Option<GuestSlice<'a>>,
}

impl Words<'_> {
    fn at(&mut self, address: u64) -> Option<u32> {
        let page = address & !(PAGE - 1);
        if page != self.page {
            self.page = page;
            self.memory = u32::try_from(page).ok().and_then(|page| page_of(self.space, page));
        }
        self.memory?.read((address - page) as usize)
    }

    /// Whether code near it loads the word at `address` as a constant: then it is one, however much it looks like an
    /// instruction.
    fn is_constant(&mut self, address: u64) -> bool {
        const REACH: u64 = 0x1000 + 8;
        let mut at = address.saturating_sub(REACH);
        while at <= address + REACH {
            let Some(word) = self.at(at) else {
                at = (at | (PAGE - 1)) + 1;
                continue;
            };
            let load = match word {
                // ldr(b) Rt, [pc, #imm12]
                _ if word & 0x0F3F_0000 == 0x051F_0000 => Some((word & 0xFFF, 4)),
                // vldr Dd/Sd, [pc, #imm8 * 4]
                _ if word & 0x0F3F_0E00 == 0x0D1F_0A00 => Some(((word & 0xFF) * 4, 8)),
                // ldrd Rt, [pc, #imm8]
                _ if word & 0x0F7F_00F0 == 0x014F_00D0 => Some((word >> 4 & 0xF0 | word & 0xF, 8)),
                _ => None,
            };
            if let Some((offset, bytes)) = load {
                let offset = u64::from(offset);
                let up = word & 0x0080_0000 != 0;
                let target = if up { at + 8 + offset } else { (at + 8).wrapping_sub(offset) };
                if (target..target.saturating_add(bytes)).contains(&address) {
                    return true;
                }
            }
            at += 4;
        }
        // Thumb code before it: ldr Rt, [pc, #imm8 * 4]
        let mut at = address.saturating_sub(1024);
        while at < address {
            let Some(word) = self.at(at & !3) else {
                at = (at | (PAGE - 1)) + 1;
                continue;
            };
            let half = if at & 2 != 0 { word >> 16 } else { word & 0xFFFF };
            if half & 0xF800 == 0x4800 && ((at + 4) & !3) + u64::from(half & 0xFF) * 4 == address {
                return true;
            }
            at += 2;
        }
        false
    }
}
