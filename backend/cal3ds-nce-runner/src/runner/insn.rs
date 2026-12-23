// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner.c. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: the program's instructions as far as the runner makes or replaces them. No memory is
//! touched here, so that all of it is tested on any host.

/// Whether an access stores or loads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Form {
    Store = 1,
    Load = 2,
}

/// The program's registers while the runner makes an access for it. (`&self`: they lie in memory the
/// stubs' assembly owns.)
pub trait Registers {
    /// r15 reads as the instruction's address plus eight.
    fn get(&self, n: u32) -> u32;
    /// Not for r13 and r15: no access that would set them is made by the runner.
    fn set(&self, n: u32, value: u32);
    /// The 32 double registers as words, the low one of each first.
    fn vfp(&self) -> [u32; 64];
    fn set_vfp(&self, registers: &[u32; 64]);
}

/// The most an access of the runner's moves, in words
pub const MOST_WORDS: usize = 32;
/// What an access stores or loads
pub type Data = [u32; MOST_WORDS];

const fn bit(insn: u32, n: u32) -> bool {
    (insn >> n) & 1 != 0
}

/// The fields loads and stores have in common.
struct Fields {
    rn: u32,
    rt: u32,
    /// The offset counts before the access (not after it).
    pre: bool,
    up: bool,
    write_bit: bool,
    load: bool,
}

impl Fields {
    fn of(insn: u32) -> Self {
        Self {
            rn: (insn >> 16) & 15,
            rt: (insn >> 12) & 15,
            pre: bit(insn, 24),
            up: bit(insn, 23),
            write_bit: bit(insn, 21),
            load: bit(insn, 20),
        }
    }

    /// Of a load or store of one or two registers: the base gets the address.
    fn writes_back(&self) -> bool {
        !self.pre || self.write_bit
    }

    fn offset(&self, base: u32, offset: u32) -> u32 {
        if self.up { base.wrapping_add(offset) } else { base.wrapping_sub(offset) }
    }
}

/// What a floating-point load or store moves: words from `first` on in [`Registers::vfp`].
struct VfpList {
    first: u32,
    words: u32,
}

impl VfpList {
    fn of(insn: u32) -> Self {
        let f = Fields::of(insn);
        let doubles = (insn >> 8) & 15 == 11;
        let imm8 = insn & 0xFF;
        let d = u32::from(bit(insn, 22));
        let first = if doubles { ((d << 4) | f.rt) * 2 } else { (f.rt << 1) | d };
        let words = match (f.pre && !f.write_bit, doubles) {
            (true, true) => 2,
            (true, false) => 1,
            (false, true) => imm8 & !1,
            (false, false) => imm8,
        };
        Self { first, words }
    }
}

/// Whether `insn` is an access the runner makes. Always executed, not by the program counter, nothing
/// loaded into the stack pointer or the program counter, no write back to the stack pointer or to a
/// register the access itself moves.
pub fn access_form(insn: u32) -> Option<Form> {
    if insn >> 28 != 0xE {
        return None;
    }
    let f = Fields::of(insn);
    let form = |loads: bool| Some(if loads { Form::Load } else { Form::Store });
    // (post-indexed with the write bit: the unprivileged forms)
    let unprivileged = !f.pre && f.write_bit;
    let base_unfit = f.writes_back() && (f.rn == 13 || f.rn == f.rt);
    match (insn >> 25) & 7 {
        // LDR, STR, LDRB, STRB
        kind @ (2 | 3) => {
            let rrx = (insn >> 5) & 3 == 3 && (insn >> 7) & 31 == 0;
            if kind == 3 && (bit(insn, 4) || insn & 15 == 15 || rrx) {
                return None;
            }
            if f.rt == 15 || f.rn == 15 || unprivileged || base_unfit || (f.load && f.rt == 13) {
                return None;
            }
            form(f.load)
        }
        // LDRH, STRH, LDRSB, LDRSH, LDRD, STRD
        0 => {
            let kind = (insn >> 5) & 3;
            if insn & 0x90 != 0x90 || kind == 0 || unprivileged {
                return None;
            }
            if !bit(insn, 22) && (insn & 15 == 15 || insn & 0xF00 != 0) {
                return None;
            }
            // (with the load bit clear, 2 is LDRD and 3 STRD)
            let two = !f.load && kind != 1;
            let loads = f.load || kind == 2;
            if f.rt == 15 || f.rn == 15 || base_unfit || (loads && f.rt == 13) {
                return None;
            }
            if two && (f.rt & 1 != 0 || f.rt >= 12 || (f.writes_back() && f.rn == f.rt + 1)) {
                return None;
            }
            form(loads)
        }
        // LDM, STM
        4 => {
            let list = insn & 0xFFFF;
            if bit(insn, 22)
                || list == 0
                || list & 0x8000 != 0
                || f.rn == 15
                || f.rn == 13
                || (f.write_bit && bit(list, f.rn))
                || (f.load && list & 0x2000 != 0)
            {
                return None;
            }
            form(f.load)
        }
        // VLDR, VSTR, VLDM, VSTM
        6 => {
            let coprocessor = (insn >> 8) & 15;
            if !matches!(coprocessor, 10 | 11) || f.rn == 15 {
                return None;
            }
            if f.pre && !f.write_bit {
                return form(f.load);
            }
            let list = VfpList::of(insn);
            if f.rn == 13
                || f.pre == f.up
                || (!f.up && !f.write_bit)
                || list.words == 0
                || (coprocessor == 11 && bit(insn, 0))
                || list.first + list.words > 64
                || list.words as usize > MOST_WORDS
            {
                return None;
            }
            form(f.load)
        }
        _ => None,
    }
}

/// Where an access goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub address: u32,
    pub bytes: u32,
    /// The register the address is written back to, and what.
    pub write_back: Option<(u32, u32)>,
}

/// Where the access `insn` (one [`access_form`] takes) goes and how many bytes, with the program's
/// registers. For a store, `data` gets what it stores.
pub fn access_where(insn: u32, r: &impl Registers, data: &mut Data) -> Access {
    let f = Fields::of(insn);
    let base = r.get(f.rn);
    let kind = (insn >> 25) & 7;
    let (address, bytes, write_back) = match kind {
        0 | 2 | 3 => {
            let offset = match kind {
                2 => insn & 0xFFF,
                3 => shifted(insn, r.get(insn & 15)),
                _ if bit(insn, 22) => ((insn >> 4) & 0xF0) | (insn & 15),
                _ => r.get(insn & 15),
            };
            let bytes = match (kind, (insn >> 5) & 3) {
                (2 | 3, _) => {
                    if bit(insn, 22) {
                        1
                    } else {
                        4
                    }
                }
                (_, 1) => 2,
                (_, 2) if f.load => 1,
                (_, _) if f.load => 2,
                (_, _) => 8,
            };
            // (of a load, LDRD with its clear load bit too, this is read over)
            if !f.load {
                data[0] = r.get(f.rt);
                if bytes == 8 {
                    data[1] = r.get(f.rt + 1);
                }
            }
            let indexed = f.offset(base, offset);
            (if f.pre { indexed } else { base }, bytes, f.writes_back().then_some(indexed))
        }
        4 => {
            let mut count = 0;
            for n in (0..15).filter(|&n| bit(insn, n)) {
                if !f.load {
                    data[count as usize] = r.get(n);
                }
                count += 1;
            }
            let end = f.offset(base, 4 * count);
            // (before going up, after going down: a word further)
            let lowest = if f.up { base } else { end };
            let address = if f.pre == f.up { lowest.wrapping_add(4) } else { lowest };
            (address, 4 * count, f.write_bit.then_some(end))
        }
        _ => {
            let list = VfpList::of(insn);
            let end = f.offset(base, (insn & 0xFF) * 4);
            if !f.load {
                let words = list.words as usize;
                data[..words].copy_from_slice(&r.vfp()[list.first as usize..][..words]);
            }
            let single = f.pre && !f.write_bit;
            let address = if single || !f.up { end } else { base };
            (address, list.words * 4, (!single && f.write_bit).then_some(end))
        }
    };
    Access { address, bytes, write_back: write_back.map(|value| (f.rn, value)) }
}

/// The offset of a load or store by a register, shifted as the instruction says. (A rotation by zero,
/// which means one through the carry, is not taken by [`access_form`].)
fn shifted(insn: u32, value: u32) -> u32 {
    let amount = (insn >> 7) & 31;
    match (insn >> 5) & 3 {
        0 => value << amount,
        1 if amount == 0 => 0,
        1 => value >> amount,
        2 => ((value as i32) >> if amount == 0 { 31 } else { amount }) as u32,
        _ => value.rotate_right(amount),
    }
}

/// The bytes the load `insn` read go into the registers it loads.
pub fn load_finish(insn: u32, r: &impl Registers, data: &Data) {
    let rt = (insn >> 12) & 15;
    match (insn >> 25) & 7 {
        2 | 3 => r.set(rt, if bit(insn, 22) { data[0] & 0xFF } else { data[0] }),
        0 if !bit(insn, 20) => {
            r.set(rt, data[0]);
            r.set(rt + 1, data[1]);
        }
        0 => r.set(
            rt,
            match (insn >> 5) & 3 {
                1 => data[0] & 0xFFFF,
                2 => data[0] as i8 as u32,
                _ => data[0] as i16 as u32,
            },
        ),
        4 => {
            for (n, &word) in (0..15).filter(|&n| bit(insn, n)).zip(data) {
                r.set(n, word);
            }
        }
        _ => {
            let list = VfpList::of(insn);
            let mut registers = r.vfp();
            let words = list.words as usize;
            registers[list.first as usize..][..words].copy_from_slice(&data[..words]);
            r.set_vfp(&registers);
        }
    }
}

const NOTHING: u32 = 0xE1A0_0000; // mov r0, r0

/// The two instructions that put the address the access `insn` goes to into r0, touching no flag;
/// `None` if there are none for it (several registers at once, or by the stack pointer, which the stub
/// moves).
pub fn address_code(insn: u32) -> Option<[u32; 2]> {
    let f = Fields::of(insn);
    let kind = (insn >> 25) & 7;
    if f.rn == 13 || f.rn == 15 || kind == 4 {
        return None;
    }
    if kind == 6 && (!f.pre || f.write_bit) {
        return None; // (VLDM, VSTM)
    }
    if !f.pre {
        return Some([NOTHING | f.rn, NOTHING]); // mov r0, rn: the offset is applied afterwards
    }
    let rn = f.rn << 16;
    let by_value = if f.up { 0xE280_0000 } else { 0xE240_0000 }; // add / sub r0, rn, #value
    let by_register = if f.up { 0xE080_0000 } else { 0xE040_0000 }; // add / sub r0, rn, rm, shifted
    let register_moved = insn & 15 == 13;
    match kind {
        // twelve bits: the upper four, then the lower eight
        2 => Some([by_value | rn | 0xC00 | ((insn >> 8) & 0xF), by_value | (insn & 0xFF)]),
        3 if register_moved => None,
        3 => Some([by_register | rn | (insn & 0xFFF), NOTHING]),
        0 if bit(insn, 22) => Some([by_value | rn | ((insn >> 4) & 0xF0) | (insn & 15), NOTHING]),
        0 if register_moved => None,
        0 => Some([by_register | rn | (insn & 15), NOTHING]),
        // VLDR, VSTR: eight bits times four
        _ => Some([by_value | rn | 0xF00 | (insn & 0xFF), NOTHING]),
    }
}

/// A branch at `site` to `target`, with the condition of `like`.
pub const fn branch(like: u32, site: u32, target: u32) -> u32 {
    let offset = target.wrapping_sub(site.wrapping_add(8));
    (like & 0xF000_0000) | 0x0A00_0000 | ((offset >> 2) & 0x00FF_FFFF)
}

/// Any instruction that is always executed, for [`branch`]
pub const ALWAYS: u32 = 0xE000_0000;

/// Whether a branch at `site` reaches `target`.
pub const fn in_reach(site: u32, target: u32) -> bool {
    let offset = target.wrapping_sub(site.wrapping_add(8)) as i32;
    offset >= -(32 << 20) && offset < (32 << 20)
}

pub const fn condition_holds(condition: u32, cpsr: u32) -> bool {
    let (n, z, c, v) = (bit(cpsr, 31), bit(cpsr, 30), bit(cpsr, 29), bit(cpsr, 28));
    let holds = match condition >> 1 {
        0 => z,
        1 => c,
        2 => n,
        3 => v,
        4 => c && !z,
        5 => n == v,
        6 => n == v && !z,
        _ => return true,
    };
    holds != bit(condition, 0)
}

/// `vmsr<c> fpscr, Rt`
pub const fn is_fpscr_write(insn: u32) -> bool {
    insn & 0x0FFF_0FFF == 0x0EE1_0A10 && insn >> 28 != 0xF
}

/// `bkpt`, whatever its condition
pub const fn is_breakpoint(insn: u32) -> bool {
    insn & 0x0FF0_00F0 == 0x0120_0070
}
