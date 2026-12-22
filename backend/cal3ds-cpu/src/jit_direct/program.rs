// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-direct-translator`: the blocks of a region, and what each needs from the others.

use super::tags::{TagInfo, Tags};
use super::{Config, Guest};
use crate::jit_asm::decode::{Alu, Inst, Op, Shift, decode, flag};
use crate::jit_asm::{Fpscr, Location, abi};
use cal3ds_api::VAddr;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

pub const FLAGS_CV: u8 = flag::C | flag::V;

/// For addresses of instructions. Translation happens while the game waits, so it is not the usual one.
#[derive(Default)]
pub struct AddressHasher(u64);
impl Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("addresses only")
    }
    fn write_u32(&mut self, address: u32) {
        self.0 = (address as u64 >> 2).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}
type AddressMap<T> = HashMap<u32, T, BuildHasherDefault<AddressHasher>>;

/// The vectors of the old kind: how many registers an arithmetic instruction works on, one after the other, and how
/// far one is from the next (zero: not to be told). One of each as a rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VectorMode {
    pub length: u32,
    pub stride: u32,
}
impl VectorMode {
    pub fn of(fpscr: Fpscr) -> Self {
        Self { length: fpscr.vector_len(), stride: fpscr.stride().unwrap_or(0) }
    }
}

impl Config {
    pub(super) fn is_usable(&self, inst: &Inst, mode: VectorMode) -> bool {
        match inst.op {
            Op::Unsupported | Op::Stop => false,
            Op::Nop => !self.hook_hint_instructions,
            Op::DataProc(_) => !inst.is_branch() || self.alu_interworks,
            Op::MrcWord(word) => self.thread_words >> word & 1 != 0,
            // Vectors that do not fit into a bank of registers are for the IR path to complain about, as is a
            // distance without a length
            Op::VArith(_) | Op::VUnary(_) => {
                mode.stride != 0
                    && mode.length * mode.stride <= if inst.is_double { 4 } else { 8 }
                    && (mode.length != 1 || mode.stride == 1)
            }
            _ => true,
        }
    }

    /// S registers that stay in the state have none.
    pub(super) fn fp_register(&self, s: u8) -> Option<u8> {
        (s < self.pinned_fp_registers).then(|| abi::guest_fpr(s))
    }
}

/// Where the program goes from a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Successor {
    /// Of the region, by index.
    Block(usize),
    Outside(u32),
    /// Only known when it runs.
    Unknown,
}
impl Successor {
    pub fn block(self) -> Option<usize> {
        match self {
            Self::Block(block) => Some(block),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Block {
    /// Its instructions, in [`Program::insts`].
    pub first: usize,
    pub last: usize,
    pub pc: u32,
    pub end_pc: u32,
    /// Code outside of the region comes here with nothing known but what is at every boundary.
    pub entered_from_outside: bool,
    pub loop_header: bool,
    /// Where a branch goes, and what comes after it.
    successors: [Option<Successor>; 2],
    pub predecessors: Vec<usize>,
    pub live_in: u8,
    pub live_out: u8,
    /// Flags something in it needs from before it, and those it sets whatever happens.
    flags_needed: u8,
    flags_made: u8,
    /// Registers that hold host addresses.
    pub tags_in: Tags,
    pub tags_out: Tags,
    /// Registers to tag at the end, for what comes after.
    pub tag_at_end: u16,
    pub ticks: u32,
    /// What was taken off for it before it is entered, and what is taken off in it.
    pub prepaid: u32,
    pub charge: i32,
    /// What of that is for the blocks of the region that come after it.
    pub paid_after: u32,
    /// C and V are in [`super::FLAGS_ASIDE`] where it begins and where it ends.
    pub flags_aside_in: bool,
    pub flags_aside_out: bool,
}
impl Block {
    pub fn successors(&self) -> impl Iterator<Item = Successor> + use<> {
        self.successors.into_iter().flatten()
    }
    pub fn first_successor(&self) -> Successor {
        self.successors[0].expect("every block goes somewhere")
    }
}

/// A group of blocks and all that is found out about them before their code is written.
pub struct Program {
    /// The mode of all of it, at the address it was asked for.
    pub location: Location,
    pub vector_mode: VectorMode,
    /// In the order of their addresses.
    pub insts: Vec<Inst>,
    pub infos: Vec<TagInfo>,
    /// Likewise.
    pub blocks: Vec<Block>,
    /// By instruction: it and the next are made as one access.
    pub pairs: Vec<Option<PairKind>>,
    /// The memory outside that was looked at (first and last byte).
    pub looked_at: Vec<(VAddr, VAddr)>,
    flags_needed_outside: AddressMap<u8>,
}

/// Two accesses that are made as one:
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairKind {
    /// if the base is a host address already,
    IfTagged,
    /// or anyway, and it becomes one.
    Always,
}

// What is known of an address while the code is looked for.
const LEADER: u8 = 1;
/// A leader that code outside of the region comes to.
const FROM_OUTSIDE: u8 = 2;
const DECODED: u8 = 4;

impl Program {
    pub fn find(config: &Config, guest: &dyn Guest, entry: Location, limit: usize) -> Option<Self> {
        let vector_mode = VectorMode::of(entry.fpscr());
        let (mut insts, marks) = discover(config, guest, entry, vector_mode, limit)?;
        insts.sort_unstable_by_key(|inst| inst.pc.0);
        let blocks = make_blocks(&insts, &marks);
        let mut program = Self {
            location: entry,
            vector_mode,
            insts,
            infos: Vec::new(),
            blocks,
            pairs: Vec::new(),
            looked_at: Vec::new(),
            flags_needed_outside: AddressMap::default(),
        };
        program.find_flag_liveness(config, guest);
        program.find_pairs(config, guest);
        program.find_tags(config, guest);
        program.find_charges(config);
        program.find_flags_aside(config);
        Some(program)
    }

    pub fn block_at(&self, pc: u32) -> Option<usize> {
        block_at(&self.blocks, pc)
    }
    pub fn last_inst(&self, block: &Block) -> &Inst {
        &self.insts[block.last - 1]
    }
    /// Whether the code of a block goes on into the one behind it.
    pub fn falls_through(&self, block: &Block) -> bool {
        goes_on(self.last_inst(block))
    }
    /// The block before this one in memory, if it ends where this one begins.
    pub fn block_right_before(&self, index: usize) -> Option<&Block> {
        let before = &self.blocks[index.checked_sub(1)?];
        (before.end_pc == self.blocks[index].pc).then_some(before)
    }

    /// Whether a branch back from a block to another (`None`: out of the region) leaves a loop the block is in: one
    /// whose own way back comes from further on and goes less far back. Such a branch is taken once for all the turns
    /// of that loop, and what lies behind it is what mostly runs.
    pub fn leaves_loop(&self, block: usize, target: Option<usize>) -> bool {
        self.blocks[block + 1..]
            .iter()
            .flat_map(Block::successors)
            .filter_map(Successor::block)
            .any(|to| target.is_none_or(|target| to > target) && to <= block)
    }

    // Which flags are needed

    /// The flags that the code from an address on may look at before it sets them.
    fn flags_needed_at(&mut self, config: &Config, guest: &dyn Guest, pc: u32) -> u8 {
        if let Some(needed) = self.flags_needed_outside.get(&pc) {
            return *needed;
        }
        let mut needed = 0;
        let mut open = flag::ALL;
        let (mut at, mut run_start) = (pc, pc);
        let mut note = |start: u32, end: u32| {
            if end > start {
                self.looked_at.push((VAddr(start), VAddr(end - 1)));
            }
        };
        for _ in 0..10 {
            if open == 0 {
                break;
            }
            let Some(word) = guest.read_code(VAddr(at)) else {
                break;
            };
            let inst = decode(VAddr(at), word);
            at = at.wrapping_add(4);
            if !config.is_usable(&inst, self.vector_mode) {
                break;
            }
            needed |= inst.flags_used & open;
            open &= !inst.flags_set_always;
            if inst.is_branch() {
                if inst.op != Op::B || inst.is_conditional() {
                    break;
                }
                note(run_start, at);
                at = inst.target.0;
                run_start = at;
            }
        }
        note(run_start, at);
        needed |= open;
        self.flags_needed_outside.insert(pc, needed);
        needed
    }

    /// For each instruction of the block, the flags that something after it looks at.
    pub fn live_after(&self, block: &Block) -> Vec<u8> {
        let insts = &self.insts[block.first..block.last];
        let mut live_after = vec![0; insts.len()];
        let mut live = block.live_out;
        for (inst, after) in insts.iter().zip(&mut live_after).rev() {
            *after = live;
            live = live & !inst.flags_set_always | inst.flags_used;
        }
        live_after
    }

    fn find_flag_liveness(&mut self, config: &Config, guest: &dyn Guest) {
        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..self.blocks.len()).rev() {
                let mut live = 0;
                for successor in self.blocks[b].successors() {
                    live |= match successor {
                        Successor::Unknown => flag::ALL,
                        Successor::Block(block) => self.blocks[block].live_in,
                        Successor::Outside(pc) => self.flags_needed_at(config, guest, pc),
                    };
                }
                let block = &mut self.blocks[b];
                let live_in = live & !block.flags_made | block.flags_needed;
                if (live, live_in) != (block.live_out, block.live_in) {
                    (block.live_out, block.live_in) = (live, live_in);
                    changed = true;
                }
            }
        }
    }

    /// Whether something looks at C or V there before it is set.
    pub fn needs_carry_at(&self, successor: Successor) -> bool {
        let live = match successor {
            Successor::Unknown => return true,
            Successor::Block(block) => self.blocks[block].live_in,
            // (The liveness has asked for every way out)
            Successor::Outside(pc) => self.flags_needed_outside[&pc],
        };
        live & FLAGS_CV != 0
    }

    // Which accesses are made two at once

    fn find_pairs(&mut self, config: &Config, guest: &dyn Guest) {
        self.pairs = vec![None; self.insts.len()];
        for block in &self.blocks {
            let mut i = block.first;
            while i + 1 < block.last {
                let [a, b] = [&self.insts[i], &self.insts[i + 1]];
                if is_pairable(config, guest, a, b) {
                    let needs_no_tag = config.fixed_base(a).is_some() && config.fixed_base(b).is_some();
                    self.pairs[i] = Some(if needs_no_tag { PairKind::IfTagged } else { PairKind::Always });
                    i += 1;
                }
                i += 1;
            }
        }
    }

    // Where C and V are put aside

    /// Whether they are aside where the block ends, if they are (or are not) where it begins.
    fn flags_aside_after(&self, block: &Block, mut aside: bool) -> bool {
        let insts = &self.insts[block.first..block.last];
        if insts.iter().all(|inst| inst.flags_set == 0) && block.flags_needed & FLAGS_CV == 0 {
            return aside;
        }
        for (inst, after) in insts.iter().zip(self.live_after(block)) {
            if inst.flags_used & FLAGS_CV != 0 && !is_branch_on_one_of_cv(inst) {
                aside = false;
            }
            let needed = inst.flags_set & after;
            let preserved = after & !inst.flags_set;
            if needed == 0 {
                continue;
            }
            if inst.flags_set == flag::ALL {
                aside = false;
            } else if needed & flag::C != 0 {
                // With a carry of its own, that goes aside unless it is as the host has it
                aside = !inst.is_conditional() && !carry_comes_out(inst, after);
            } else if preserved == 0 {
                aside = false;
            } else if !inst.is_conditional() {
                aside = true;
            }
        }
        aside
    }

    fn find_flags_aside(&mut self, config: &Config) {
        if !config.entry_table {
            return;
        }
        // To begin with everywhere where something comes after that looks at them, and then taken back where a block
        // before does not have them aside
        for block in &mut self.blocks {
            block.flags_aside_in =
                !block.entered_from_outside && block.live_in & FLAGS_CV != 0 && !block.predecessors.is_empty();
        }
        loop {
            for b in 0..self.blocks.len() {
                let block = &self.blocks[b];
                self.blocks[b].flags_aside_out = self.flags_aside_after(block, block.flags_aside_in);
            }
            let mut changed = false;
            for b in 0..self.blocks.len() {
                let block = &self.blocks[b];
                if block.flags_aside_in && block.predecessors.iter().any(|p| !self.blocks[*p].flags_aside_out) {
                    self.blocks[b].flags_aside_in = false;
                    changed = true;
                }
            }
            if !changed {
                return;
            }
        }
    }
}

fn block_at(blocks: &[Block], pc: u32) -> Option<usize> {
    blocks.binary_search_by_key(&pc, |block| block.pc).ok()
}
fn goes_on(last: &Inst) -> bool {
    !last.is_branch() || last.is_conditional() || last.op == Op::VmsrFpscr
}

/// Finds the instructions of a region: from the entry along direct branches, as far as there is no code yet.
fn discover(
    config: &Config,
    guest: &dyn Guest,
    entry: Location,
    mode: VectorMode,
    limit: usize,
) -> Option<(Vec<Inst>, AddressMap<u8>)> {
    const FARTHEST: u32 = 0x20000;
    let entry_pc = entry.pc().0;
    let is_known = |pc: u32| guest.is_known(entry.with_pc(VAddr(pc)));

    let mut insts: Vec<Inst> = Vec::new();
    let mut marks: AddressMap<u8> = AddressMap::default();
    marks.insert(entry_pc, LEADER | FROM_OUTSIDE);
    // What comes right after goes first, the targets of branches in the order they were found
    let mut next = vec![entry_pc];
    let mut later = std::collections::VecDeque::new();

    while let Some(mut pc) = next.pop().or_else(|| later.pop_front()) {
        loop {
            let decoded_already = marks.get(&pc).is_some_and(|mark| mark & DECODED != 0);
            if decoded_already || insts.len() >= limit || pc != entry_pc && is_known(pc) {
                break;
            }
            let Some(word) = guest.read_code(VAddr(pc)) else {
                break;
            };
            let inst = decode(VAddr(pc), word);
            let after = pc.checked_add(4);
            if !config.is_usable(&inst, mode) {
                if pc == entry_pc {
                    return None;
                }
                if let (Some(after), true) = (after, inst.op != Op::Stop) {
                    // The IR path takes this one, and comes back behind it
                    *marks.entry(after).or_default() |= LEADER | FROM_OUTSIDE;
                    next.push(after);
                }
                break;
            }
            *marks.entry(pc).or_default() |= DECODED;
            insts.push(inst);
            if inst.is_branch() {
                let comes_back = matches!(inst.op, Op::Bl | Op::BlxReg | Op::VmsrFpscr);
                if let (Some(after), true) = (after, comes_back || inst.is_conditional()) {
                    *marks.entry(after).or_default() |= if comes_back { LEADER | FROM_OUTSIDE } else { LEADER };
                    next.push(after);
                }
                let distance = inst.target.0.wrapping_sub(entry_pc.wrapping_sub(FARTHEST));
                if inst.op == Op::B && distance <= 2 * FARTHEST && !is_known(inst.target.0) {
                    *marks.entry(inst.target.0).or_default() |= LEADER;
                    later.push_back(inst.target.0);
                }
                break;
            }
            match after {
                Some(after) => pc = after,
                None => break,
            }
        }
    }
    (!insts.is_empty()).then_some((insts, marks))
}

fn make_blocks(insts: &[Inst], marks: &AddressMap<u8>) -> Vec<Block> {
    let mark_of = |inst: &Inst| marks.get(&inst.pc.0).copied().unwrap_or(0);
    let mut blocks: Vec<Block> = Vec::new();
    let mut first = 0;
    let together = |a: &Inst, b: &Inst| !a.is_branch() && b.pc.0 == a.pc.0.wrapping_add(4) && mark_of(b) & LEADER == 0;
    for run in insts.chunk_by(together) {
        let (mut flags_needed, mut flags_made) = (0, 0);
        for inst in run.iter().rev() {
            flags_needed = flags_needed & !inst.flags_set_always | inst.flags_used;
            flags_made |= inst.flags_set_always;
        }
        blocks.push(Block {
            first,
            last: first + run.len(),
            pc: run[0].pc.0,
            end_pc: run[run.len() - 1].pc.0.wrapping_add(4),
            entered_from_outside: mark_of(&run[0]) & FROM_OUTSIDE != 0,
            loop_header: false,
            successors: [None; 2],
            predecessors: Vec::new(),
            live_in: 0,
            live_out: 0,
            flags_needed,
            flags_made,
            tags_in: Tags::NONE,
            tags_out: Tags::NONE,
            tag_at_end: 0,
            ticks: run.iter().map(|inst| crate::interface::ticks::ticks_of_arm(inst.word)).sum(),
            prepaid: 0,
            charge: 0,
            paid_after: 0,
            flags_aside_in: false,
            flags_aside_out: false,
        });
        first += run.len();
    }

    for b in 0..blocks.len() {
        let block = &blocks[b];
        let at = |pc: u32| block_at(&blocks, pc).map_or(Successor::Outside(pc), Successor::Block);
        let last = &insts[block.last - 1];
        let branch = last.is_branch().then(|| match last.op {
            Op::B => at(last.target.0),
            // Always by way of the entry other code has: nothing is known there
            Op::Bl => Successor::Outside(last.target.0),
            _ => Successor::Unknown,
        });
        let after = goes_on(last).then(|| at(block.end_pc));
        let successors = if branch.is_some() { [branch, after] } else { [after, None] };
        for successor in successors.into_iter().flatten().filter_map(Successor::block) {
            blocks[successor].predecessors.push(b);
            blocks[successor].loop_header |= b >= successor;
        }
        blocks[b].successors = successors;
    }
    blocks
}

// What instructions are

/// CS, CC, VS, VC.
pub fn is_branch_on_one_of_cv(inst: &Inst) -> bool {
    inst.op == Op::B && matches!(inst.cond >> 1, 1 | 3)
}
/// Makes use of the carry other than by its condition.
pub fn reads_carry(inst: &Inst) -> bool {
    let through_shifter = !inst.has_imm && inst.shift == Shift::Rrx;
    match inst.op {
        Op::DataProc(alu) => alu.uses_carry() || through_shifter,
        Op::Load | Op::Store => through_shifter,
        _ => false,
    }
}
/// A second operand that is a register as it is.
pub fn is_plain_register(inst: &Inst) -> bool {
    !inst.has_imm && !inst.shift_by_register && inst.shift == Shift::Lsl && inst.shift_amount == 0
}
pub fn is_move_shifted_left(inst: &Inst) -> bool {
    inst.op == Op::DataProc(Alu::Mov)
        && !inst.has_imm
        && !inst.shift_by_register
        && inst.rm != 15
        && inst.shift == Shift::Lsl
        && inst.shift_amount != 0
}
/// Of a logic operation whose carry something looks at: whether the host's flags come out as the program's all the
/// same (and no carry is to be put aside).
pub fn carry_comes_out(inst: &Inst, live_after: u8) -> bool {
    live_after & !inst.flags_set == 0 && (is_move_shifted_left(inst) || inst.has_imm && inst.imm_carry == Some(false))
}
/// The distance of an access at an immediate one.
pub fn signed_offset(inst: &Inst) -> i32 {
    if inst.add { inst.imm as i32 } else { -(inst.imm as i32) }
}

fn is_pairable(config: &Config, guest: &dyn Guest, a: &Inst, b: &Inst) -> bool {
    if a.is_conditional() || b.is_conditional() || a.op != b.op || a.rn != b.rn || a.rn == 15 {
        return false;
    }
    let is_fp = match a.op {
        Op::Load | Op::Store => false,
        Op::VLoad | Op::VStore => true,
        _ => return false,
    };
    if guest.is_checked(a.pc) || guest.is_checked(b.pc) {
        return false;
    }
    let low = signed_offset(a).min(signed_offset(b));
    if signed_offset(a).max(signed_offset(b)) != low + 4 || low % 4 != 0 || !(-256..=252).contains(&low) {
        return false;
    }
    if is_fp {
        [a, b].iter().all(|inst| inst.count == 1 && config.fp_register(inst.vd).is_some())
            && (a.op == Op::VStore || a.vd != b.vd)
    } else {
        [a, b].iter().all(|inst| inst.size == 2 && inst.has_imm && !inst.writeback && inst.rd != 15)
            // (A register loaded twice, or that the second address is made from)
            && (a.op == Op::Store || a.rd != b.rd && a.rd != a.rn)
    }
}
