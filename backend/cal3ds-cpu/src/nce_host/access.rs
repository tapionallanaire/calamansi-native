// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/arm_nce.cpp. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-host`: loads and stores that the emulator makes for the program, because the memory is not there for it
//! as it is for the emulator (what the renderer keeps, mostly).

use cal3ds_api::VAddr;
use cal3ds_api::regions::PAGE_SIZE;
use cal3ds_api::{CpuState, ThreadContext};
use cal3ds_mem::{AddressSpace, GuestSlice};

const THUMB: u32 = 1 << 5;
const CARRY: u32 = 1 << 29;

/// The memory of a page, whoever watches it. Tells nobody.
pub(super) fn page_of(space: &AddressSpace, page: u32) -> Option<GuestSlice<'_>> {
    space.mem.phys(space.to_phys(VAddr(page))?, PAGE_SIZE)
}

/// The register operand of a load's or store's address, shifted as the instruction says.
fn shifted_offset(value: u32, kind: u32, amount: u32, carry: bool) -> u32 {
    match (kind, amount) {
        (0, _) => value << amount,
        // By 32 where it says 0.
        (1, 0) => 0,
        (1, _) => value >> amount,
        (2, 0) => (value as i32 >> 31) as u32,
        (2, _) => (value as i32 >> amount) as u32,
        // RRX
        (_, 0) => u32::from(carry) << 31 | value >> 1,
        _ => value.rotate_right(amount),
    }
}

/// The program stopped at a load or store of memory that is not there for it (`fault_address`): makes the access as the
/// instruction says, through the emulated memory's functions as the JIT would have, and puts the program behind the
/// instruction. Returns whether it was a load. `None` if the instruction is not one of the plain loads and stores of ARM
/// code (LDR and STR of a word, byte or halfword, LDRD, STRD, LDM, STM, and the floating-point ones); nothing has been
/// changed then.
pub(super) fn emulate_access(state: &mut CpuState, space: &AddressSpace, fault_address: u32) -> Option<bool> {
    let ctx = &mut state.ctx;
    let pc = ctx.r[15];
    // Not where the instruction itself could not be read.
    if ctx.cpsr & THUMB != 0 || pc & 3 != 0 || fault_address & !3 == pc {
        return None;
    }
    let word: u32 = page_of(space, pc & !(PAGE_SIZE - 1))?.read((pc % PAGE_SIZE) as usize)?;
    if word >> 28 == 0xF {
        return None;
    }
    // The instruction was being run when the access faulted: its condition holds.
    let access = Access { word, pc, space };
    match word >> 25 & 7 {
        2 | 3 => access.word_or_byte(ctx)?,
        0 => access.halfword_or_two_words(ctx)?,
        4 => access.several(ctx)?,
        6 => access.floating_point(ctx)?,
        _ => return None,
    }
    ctx.r[15] = pc.wrapping_add(4);
    Some(access.bit(20))
}

struct Access<'a> {
    word: u32,
    pc: u32,
    space: &'a AddressSpace,
}

impl Access<'_> {
    fn bit(&self, bit: u32) -> bool {
        self.word >> bit & 1 != 0
    }
    fn rn(&self) -> usize {
        (self.word >> 16 & 0xF) as usize
    }
    fn rt(&self) -> usize {
        (self.word >> 12 & 0xF) as usize
    }
    fn reg(&self, ctx: &ThreadContext, n: usize) -> u32 {
        if n == 15 { self.pc.wrapping_add(8) } else { ctx.r[n] }
    }
    fn read(&self, at: u32) -> u32 {
        self.space.read(VAddr(at))
    }
    fn write(&self, at: u32, value: u32) {
        self.space.write(VAddr(at), value);
    }
    /// Where the access is, and what the base register has afterwards if that changes. `None` where the manual leaves the
    /// result open.
    fn index(&self, ctx: &ThreadContext, offset: u32) -> Option<(u32, Option<u32>)> {
        let (pre, up, write_back) = (self.bit(24), self.bit(23), self.bit(21));
        let (rn, rt) = (self.rn(), self.rt());
        let base = self.reg(ctx, rn);
        let indexed = if up { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
        let changes = !pre || write_back;
        if rt == 15 || (changes && (rn == 15 || rn == rt)) || (!pre && write_back) {
            return None;
        }
        Some((if pre { indexed } else { base }, changes.then_some(indexed)))
    }

    /// LDR, STR, LDRB, STRB: an immediate or a shifted register for the offset.
    fn word_or_byte(&self, ctx: &mut ThreadContext) -> Option<()> {
        let word = self.word;
        let offset = if !self.bit(25) {
            word & 0xFFF
        } else if self.bit(4) {
            return None; // The media instructions are in here.
        } else {
            let value = self.reg(ctx, (word & 0xF) as usize);
            shifted_offset(value, word >> 5 & 3, word >> 7 & 0x1F, ctx.cpsr & CARRY != 0)
        };
        let (at, new_base) = self.index(ctx, offset)?;
        let rt = self.rt();
        match (self.bit(20), self.bit(22)) {
            (true, true) => ctx.r[rt] = self.space.read::<u8>(VAddr(at)).into(),
            (true, false) => ctx.r[rt] = self.read(at),
            (false, true) => self.space.write(VAddr(at), ctx.r[rt] as u8),
            (false, false) => self.write(at, ctx.r[rt]),
        }
        if let Some(base) = new_base {
            ctx.r[self.rn()] = base;
        }
        Some(())
    }

    /// LDRH, STRH, LDRSB, LDRSH, LDRD, STRD
    fn halfword_or_two_words(&self, ctx: &mut ThreadContext) -> Option<()> {
        let word = self.word;
        let kind = word >> 5 & 3;
        if word & 0x90 != 0x90 || kind == 0 {
            return None;
        }
        let low = word & 0xF;
        let offset = if self.bit(22) { word >> 4 & 0xF0 | low } else { self.reg(ctx, low as usize) };
        let (at, new_base) = self.index(ctx, offset)?;
        let (rn, rt) = (self.rn(), self.rt());
        let load = self.bit(20);
        // LDRD (2) and STRD (3) have the load bit clear.
        if !load && kind != 1 && (rt >= 14 || (new_base.is_some() && rn == rt + 1)) {
            return None;
        }
        let second = at.wrapping_add(4);
        match (load, kind) {
            (true, 1) => ctx.r[rt] = self.space.read::<u16>(VAddr(at)).into(),
            (true, 2) => ctx.r[rt] = i32::from(self.space.read::<i8>(VAddr(at))) as u32,
            (true, _) => ctx.r[rt] = i32::from(self.space.read::<i16>(VAddr(at))) as u32,
            (false, 1) => self.space.write(VAddr(at), ctx.r[rt] as u16),
            (false, 2) => {
                ctx.r[rt] = self.read(at);
                ctx.r[rt + 1] = self.read(second);
            }
            (false, _) => {
                self.write(at, ctx.r[rt]);
                self.write(second, ctx.r[rt + 1]);
            }
        }
        if let Some(base) = new_base {
            ctx.r[rn] = base;
        }
        Some(())
    }

    /// LDM, STM
    fn several(&self, ctx: &mut ThreadContext) -> Option<()> {
        let list = self.word & 0xFFFF;
        let rn = self.rn();
        let (pre, up, write_back) = (self.bit(24), self.bit(23), self.bit(21));
        if self.bit(22) || list == 0 || list & 0x8000 != 0 || rn == 15 || (write_back && list >> rn & 1 != 0) {
            return None;
        }
        let size = 4 * list.count_ones();
        let base = ctx.r[rn];
        let end = if up { base.wrapping_add(size) } else { base.wrapping_sub(size) };
        // Before going up, after going down: a word further.
        let mut at = if up { base } else { end }.wrapping_add(if pre == up { 4 } else { 0 });
        for n in (0..15).filter(|n| list >> n & 1 != 0) {
            if self.bit(20) {
                ctx.r[n] = self.read(at);
            } else {
                self.write(at, ctx.r[n]);
            }
            at = at.wrapping_add(4);
        }
        if write_back {
            ctx.r[rn] = end;
        }
        Some(())
    }

    /// VLDR, VSTR, VLDM, VSTM (also as VPOP and VPUSH)
    fn floating_point(&self, ctx: &mut ThreadContext) -> Option<()> {
        let word = self.word;
        // Words for each register: singles (10) or doubles (11).
        let width = match word >> 8 & 0xF {
            10 => 1,
            11 => 2,
            _ => return None,
        };
        let (pre, up, write_back) = (self.bit(24), self.bit(23), self.bit(21));
        let (rn, rt, extra) = (self.rn(), self.rt(), usize::from(self.bit(22)));
        let count = (word & 0xFF) as usize;
        let size = count as u32 * 4;
        // Among the 64 singles that the 32 doubles are made of.
        let first = if width == 2 { 2 * (extra << 4 | rt) } else { rt << 1 | extra };
        let moved = |base: u32| if up { base.wrapping_add(size) } else { base.wrapping_sub(size) };
        let (at, words) = if pre && !write_back {
            // One register.
            let base = if rn == 15 { self.pc.wrapping_add(8) & !3 } else { ctx.r[rn] };
            (moved(base), width)
        } else {
            // Several, going up from the base or from below it.
            if pre == up
                || rn == 15
                || count < width
                || !count.is_multiple_of(width)
                || first + count > 64
                || (!up && !write_back)
            {
                return None;
            }
            (if up { ctx.r[rn] } else { moved(ctx.r[rn]) }, count)
        };
        for (n, single) in ctx.fpr[first..first + words].iter_mut().enumerate() {
            let at = at.wrapping_add(4 * n as u32);
            if self.bit(20) {
                *single = self.read(at);
            } else {
                self.write(at, *single);
            }
        }
        if write_back {
            ctx.r[rn] = moved(ctx.r[rn]);
        }
        Some(())
    }
}
