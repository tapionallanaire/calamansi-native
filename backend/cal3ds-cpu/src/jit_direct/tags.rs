// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-direct-translator`: which registers hold host addresses.
//!
//! The guest's r0 to r14 are in their host registers, their upper halves anything: an instruction that takes a word
//! looks at the lower half alone. Where the upper half is known to be that of the host address of the guest's address
//! space (whose lower half is zero), the register is the host address of what it points at in the guest, and an access
//! through it needs nothing but its distance: "tagged". The stack pointer is tagged at every boundary between two
//! pieces of code.

use super::program::{Block, PairKind, Program, Successor, is_plain_register};
use super::{Config, Guest};
use crate::jit_asm::decode::{Alu, Inst, Op, Shift};
use crate::jit_asm::{abi, host_reg};
use cal3ds_api::VAddr;

/// How far from where it was last known to be an address may have been moved and still be one that faults if it has
/// left the guest's address space.
const MOST_DISPLACEMENT: u32 = 0x10000;
const SP: usize = 13;

/// For each of r0 to r14 how far it may have been moved since it was known to be an address, if it is tagged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tags([Option<u32>; 15]);

impl Tags {
    /// What is so at every boundary.
    pub const NONE: Self = {
        let mut tags = [None; 15];
        tags[SP] = Some(0);
        Self(tags)
    };

    pub fn has(&self, register: u8) -> bool {
        self.0[register as usize].is_some()
    }
    pub fn tag(&mut self, register: u8) {
        self.0[register as usize] = Some(0);
    }
    /// The registers that are tagged.
    pub fn registers(&self) -> impl Iterator<Item = u8> + use<> {
        let tags = self.0;
        (0..15).filter(move |register| tags[*register as usize].is_some())
    }
    /// What a register is as an address after it was moved, if it is still one.
    pub fn moved(&self, register: u8, distance: u32) -> Option<u32> {
        self.0[register as usize].map(|from| from + distance).filter(|moved| *moved <= MOST_DISPLACEMENT)
    }

    fn meet(&self, other: &Self) -> Self {
        let mut met = Self(std::array::from_fn(|i| self.0[i].zip(other.0[i]).map(|(a, b)| a.max(b))));
        met.0[SP] = Some(0);
        met
    }

    /// What an instruction does to them. `carried_out`: its condition is known to hold.
    pub fn transfer(&mut self, inst: &Inst, info: &TagInfo, carried_out: bool) {
        let before = *self;
        let rn = inst.rn as usize;
        if let Some((source, distance)) = info.source {
            self.0[inst.rd as usize] = self.moved(source, distance);
        } else {
            for register in 0..15 {
                if info.written >> register & 1 != 0 {
                    self.0[register] = None;
                }
            }
            if info.has_base {
                if info.written >> rn & 1 == 0 {
                    if info.tags_base || info.uses_tag && self.0[rn].is_some() {
                        self.0[rn] = Some(0);
                    }
                } else if inst.writeback && info.tags_base {
                    // Moved on as a host address by what it was moved
                    self.0[rn] = Some(match inst.op {
                        Op::LoadMulti | Op::StoreMulti => inst.list.count_ones() * 4,
                        _ => inst.imm,
                    });
                }
            }
        }
        if info.makes_address {
            self.0[inst.rd as usize] = Some(0);
        }
        self.0[SP] = Some(0);

        if inst.is_conditional() && !carried_out {
            *self = before.meet(self);
        }
    }
}

/// What an instruction has to do with tags. It is looked at again and again.
#[derive(Clone, Copy, Debug)]
pub struct TagInfo {
    written: u16,
    /// The register whose tag the destination takes over, and how far that is from it.
    pub source: Option<(u8, u32)>,
    /// The access is made through the base register as a host address, whatever the register held before.
    pub tags_base: bool,
    /// The access can do without, but makes use of a base register that is a host address.
    uses_tag: bool,
    has_base: bool,
    /// A constant is loaded that is used as an address.
    pub makes_address: bool,
}

impl TagInfo {
    /// The registers that have to be addresses before the instruction for those to be ones after it.
    fn wanted_before(&self, inst: &Inst, after: u16) -> u16 {
        let mut wanted = after;
        if let Some((source, _)) = self.source {
            wanted &= !(1 << inst.rd);
            if after >> inst.rd & 1 != 0 {
                wanted |= 1 << source;
            }
        } else {
            wanted &= !self.written;
            if self.tags_base {
                wanted |= 1 << inst.rn;
            }
        }
        if inst.is_conditional() { wanted | after } else { wanted }
    }
}

impl Config {
    /// The host register for an access at a distance from a register that is no host address.
    pub(super) fn fixed_base(&self, inst: &Inst) -> Option<u8> {
        if inst.rn == 15 || !inst.has_imm || inst.writeback || inst.imm != 0 && !inst.add {
            return None;
        }
        if inst.imm == 0 {
            return Some(host_reg::MEMORY);
        }
        let bases: &[abi::DirectBase] = if self.entry_table { &abi::DIRECT_BASES } else { &[] };
        bases.iter().find(|base| base.distance == inst.imm).map(|base| base.host)
    }

    /// Whether the access is at a register times the size of it, or at a register: that is taken as a signed number
    /// of elements then.
    pub(super) fn is_index_of_elements(&self, inst: &Inst) -> bool {
        if inst.has_imm || inst.shift != Shift::Lsl || !inst.add || inst.rm == 15 {
            return false;
        }
        (inst.shift_amount == 0 || inst.shift_amount == inst.size) && self.guard_size >= 1 << (31 + inst.shift_amount)
    }

    fn access_tags_base(&self, guest: &dyn Guest, inst: &Inst) -> bool {
        match inst.op {
            Op::Load | Op::Store if inst.rn == 15 => false,
            Op::Load | Op::Store if inst.has_imm => inst.imm != 0 && self.fixed_base(inst).is_none(),
            // (With a look at the page the address has to be the guest's own: base and index together may go around
            // the end of the address space, where the host has another page)
            Op::Load | Op::Store => !inst.writeback && self.is_index_of_elements(inst) && !guest.is_checked(inst.pc),
            Op::LoadDual | Op::StoreDual => inst.has_imm && inst.rn != 15,
            Op::VLoad | Op::VStore => inst.rn != 15 && (self.fixed_base(inst).is_none() || inst.count != 1),
            Op::LoadMulti | Op::StoreMulti | Op::VLoadMulti | Op::VStoreMulti => true,
            _ => false,
        }
    }

    fn access_uses_tag(&self, inst: &Inst) -> bool {
        match inst.op {
            Op::Load | Op::Store => self.fixed_base(inst).is_some(),
            Op::VLoad | Op::VStore => self.fixed_base(inst).is_some() && inst.count == 1,
            _ => false,
        }
    }
}

fn tag_source(inst: &Inst) -> Option<(u8, u32)> {
    let Op::DataProc(alu) = inst.op else {
        return None;
    };
    if inst.sets_flags || inst.rd == 15 {
        return None;
    }
    match alu {
        Alu::Mov if is_plain_register(inst) && inst.rm != 15 => Some((inst.rm, 0)),
        Alu::Add | Alu::Sub if inst.has_imm && inst.imm < 4096 && inst.rn != 15 => Some((inst.rn, inst.imm)),
        _ => None,
    }
}

/// Where a load relative to the PC loads from.
pub fn literal_address(inst: &Inst) -> u32 {
    inst.pc.0.wrapping_add(8).wrapping_add_signed(super::program::signed_offset(inst))
}
/// The word the instruction loads, if it is one that nothing writes.
pub fn loaded_constant(guest: &dyn Guest, inst: &Inst) -> Option<u32> {
    if inst.op != Op::Load || inst.rn != 15 || !inst.has_imm || inst.size != 2 {
        return None;
    }
    let address = literal_address(inst);
    if address.is_multiple_of(4) { guest.read_only_word(VAddr(address)) } else { None }
}

impl Program {
    fn tag_info(&self, config: &Config, guest: &dyn Guest, index: usize) -> TagInfo {
        let inst = &self.insts[index];
        let always_pair = |index: usize| self.pairs[index] == Some(PairKind::Always);
        TagInfo {
            written: inst.written_registers(),
            source: tag_source(inst),
            tags_base: always_pair(index)
                || index > 0 && always_pair(index - 1)
                || config.access_tags_base(guest, inst),
            uses_tag: config.access_uses_tag(inst),
            has_base: inst.rn != 15
                && matches!(
                    inst.op,
                    Op::Load
                        | Op::Store
                        | Op::LoadDual
                        | Op::StoreDual
                        | Op::LoadMulti
                        | Op::StoreMulti
                        | Op::VLoad
                        | Op::VStore
                        | Op::VLoadMulti
                        | Op::VStoreMulti
                ),
            makes_address: false,
        }
    }

    pub fn find_tags(&mut self, config: &Config, guest: &dyn Guest) {
        self.infos = (0..self.insts.len()).map(|index| self.tag_info(config, guest, index)).collect();
        let (wanted_in, wanted_out) = self.wanted_as_addresses();
        if config.literal_addresses {
            self.find_constant_addresses(guest, &wanted_out);
        }
        if !self.find_tags_of_blocks(&wanted_in) {
            for block in &mut self.blocks {
                (block.tags_in, block.tags_out) = (Tags::NONE, Tags::NONE);
            }
            return;
        }
        for b in 0..self.blocks.len() {
            let tags_in = self.blocks[b].tags_in;
            for p in self.blocks[b].predecessors.clone() {
                let predecessor = &mut self.blocks[p];
                for register in tags_in.registers().filter(|r| !predecessor.tags_out.has(*r)) {
                    predecessor.tag_at_end |= 1 << register;
                }
            }
        }
    }

    /// The registers that are used as addresses from each block on, where it begins and where it ends.
    fn wanted_as_addresses(&self) -> (Vec<u16>, Vec<u16>) {
        let mut wanted_in = vec![0; self.blocks.len()];
        let mut wanted_out = vec![None; self.blocks.len()];
        let mut changed = true;
        while changed {
            changed = false;
            for (b, block) in self.blocks.iter().enumerate().rev() {
                let mut wanted = block
                    .successors()
                    .filter_map(Successor::block)
                    .filter(|successor| !self.blocks[*successor].entered_from_outside)
                    .fold(0, |wanted, successor| wanted | wanted_in[successor]);
                if wanted_out[b].replace(wanted) == Some(wanted) {
                    continue;
                }
                for i in (block.first..block.last).rev() {
                    wanted = self.infos[i].wanted_before(&self.insts[i], wanted);
                }
                changed |= wanted != wanted_in[b];
                wanted_in[b] = wanted;
            }
        }
        (wanted_in, wanted_out.into_iter().map(Option::unwrap_or_default).collect())
    }

    fn find_constant_addresses(&mut self, guest: &dyn Guest, wanted_out: &[u16]) {
        for (block, wanted_out) in self.blocks.iter().zip(wanted_out) {
            let mut wanted = *wanted_out;
            for i in (block.first..block.last).rev() {
                let inst = &self.insts[i];
                if inst.rd < 13
                    && wanted >> inst.rd & 1 != 0
                    && !inst.is_conditional()
                    && loaded_constant(guest, inst).is_some()
                {
                    self.infos[i].makes_address = true;
                }
                wanted = self.infos[i].wanted_before(inst, wanted);
            }
        }
    }

    /// Which registers hold a host address at the start of each block. At the head of a loop the registers the loop
    /// uses as addresses are taken to hold one if they do at the end of the loop: what comes into the loop sees to it.
    /// False if that comes to no end.
    fn find_tags_of_blocks(&mut self, wanted_in: &[u16]) -> bool {
        const PASSES: u32 = 24;
        /// After so many a register that still changes is given up.
        const PATIENT_PASSES: u32 = 7;
        let mut visited = vec![false; self.blocks.len()];
        let mut given_up = vec![0u16; self.blocks.len()];
        for pass in 0..PASSES {
            let mut changed = false;
            for b in 0..self.blocks.len() {
                let block = &self.blocks[b];
                let Some(mut tags) = self.tags_before(b, wanted_in[b], &visited) else {
                    continue;
                };
                for register in 0..SP {
                    if visited[b] && pass >= PATIENT_PASSES && tags.0[register] != block.tags_in.0[register] {
                        given_up[b] |= 1 << register;
                    }
                    if given_up[b] >> register & 1 != 0 {
                        tags.0[register] = None;
                    }
                }
                if visited[b] && tags == block.tags_in {
                    continue;
                }
                visited[b] = true;
                changed = true;
                let tags_in = tags;
                for i in block.first..block.last {
                    tags.transfer(&self.insts[i], &self.infos[i], false);
                }
                let block = &mut self.blocks[b];
                (block.tags_in, block.tags_out) = (tags_in, tags);
            }
            if !changed {
                for block in self.blocks.iter_mut().zip(visited).filter_map(|(b, visited)| (!visited).then_some(b)) {
                    block.entered_from_outside = true;
                }
                return true;
            }
        }
        false
    }

    /// `None` as long as nothing is known of any block before it.
    fn tags_before(&self, index: usize, wanted: u16, visited: &[bool]) -> Option<Tags> {
        let block: &Block = &self.blocks[index];
        if block.entered_from_outside {
            return Some(Tags::NONE);
        }
        let known = || block.predecessors.iter().copied().filter(|p| visited[*p]);
        let out = |p: usize| self.blocks[p].tags_out;
        let mut tags = known().map(out).reduce(|a, b| a.meet(&b))?;
        if block.loop_header {
            for register in (0..SP).filter(|register| wanted >> register & 1 != 0) {
                if tags.0[register].is_none() {
                    // (With no end of the loop looked at yet it is taken to hold one)
                    tags.0[register] =
                        known().filter(|p| *p >= index).try_fold(0, |most, p| Some(out(p).0[register]?.max(most)));
                }
            }
        }
        Some(tags)
    }
}
