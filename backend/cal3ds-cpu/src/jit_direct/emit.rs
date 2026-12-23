// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-direct-translator`: the code of a region: its blocks, the ways between them and the ways out.

use super::program::{
    Block, FLAGS_CV, PairKind, Program, Successor, is_branch_on_one_of_cv, is_plain_register, reads_carry,
    signed_offset,
};
use super::tags::Tags;
use super::{BlockLink, Config, FLAGS_ASIDE, Guest, JUMP_TARGET, LinkTarget, Origin, Region, Relocation};
use crate::jit_asm::assembler::{
    Access, AddSub, HostExtend, HostShift, Indexing, Logic, OutOfReach, PairOf, SP, ZR, bit_imm, is_add_sub_imm,
    is_one_instruction_imm,
};
use crate::jit_asm::decode::{Alu, Inst, Op, flag, flags_of_condition};
use crate::jit_asm::{Assembler, Label, Location, abi, host_reg};
use cal3ds_api::VAddr;

// Scratch. T3 only where no access to memory comes in between: it is where such code goes on by that has faulted.
pub const T0: u8 = 16;
pub const T1: u8 = 17;
pub const T2: u8 = JUMP_TARGET;
pub const T3: u8 = 30;
pub const T4: u8 = super::ACCESS_BASE_SCRATCH;

const NOP: u32 = 0xD503_201F;
/// The sign of the ticks left.
const TICKS_SIGN: u8 = 63;

/// The host register of one of the guest's.
pub fn g(guest: u8) -> u8 {
    abi::GUEST_GPR[guest as usize]
}
/// The encoding of a constant that is known to have one.
pub fn bits(value: u32) -> u32 {
    bit_imm(value).expect("a run of ones")
}

/// Where the program is left, with what was paid for something else given back.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Exit {
    pc: u32,
    flags_aside: bool,
    ticks_back: u32,
}

/// The way to where a conditional branch goes, out of the way.
struct FarJump {
    label: Label,
    /// Seldom taken, back: the time is looked at first, and with none left the program is left there.
    look: Option<Exit>,
    to: FarTarget,
}
#[derive(Clone, Copy)]
enum FarTarget {
    /// Another block, for which this is to be paid.
    Block {
        block: usize,
        pay: u32,
    },
    Outside(Exit),
}

/// Where a jump to an address in a register goes that finds no code.
#[derive(Clone, Copy)]
struct IndirectStub {
    target: u8,
    miss: Label,
    thumb: Label,
}
/// Where an access is made that has been found not to be open, and that access.
struct AccessStub {
    label: Label,
    access: Label,
}
/// Where the program goes on in another floating point mode, after the instruction at `pc`.
struct ModeStub {
    label: Label,
    pc: u32,
    ticks_back: u32,
}

/// To an address in a register, as what the program does there: the host's processor guesses where a return goes by
/// the calls there have been.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Jump {
    Plain,
    Call,
    Return,
}

pub struct Emitter<'a> {
    pub config: &'a Config,
    pub guest: &'a dyn Guest,
    pub program: &'a Program,
    pub code: Assembler,
    region: Region,
    labels: Vec<Label>,
    /// Where code outside comes in and pays first, if that is right before the block.
    entry_offsets: Vec<Option<u32>>,

    // What is so where the code is being written
    pub tags: Tags,
    /// The host's flags are those of the last floating point comparison, which the state has too.
    pub fp_flags_in_host: bool,
    /// The host's C and V are not the program's, which are in FLAGS_ASIDE.
    pub flags_aside: bool,
    /// What is in FLAGS_ASIDE still holds, also where the host's C and V are the program's.
    pub carry_valid: bool,
    pub in_conditional_run: bool,
    /// The instruction is one of those that look (`Guest::is_checked`), and its first access has not been made yet.
    pub check_access: bool,
    /// The instruction has written the stack pointer as a word: it is no host address any more.
    pub sp_written_as_word: bool,

    exits: Vec<(Exit, Label)>,
    far_jumps: Vec<FarJump>,
    indirect_stubs: Vec<IndirectStub>,
    access_stubs: Vec<AccessStub>,
    mode_stubs: Vec<ModeStub>,
    /// Jumps to other code: where they are, where they go, and whether they are calls.
    pending_links: Vec<(u32, u32, bool)>,
}

/// Fails where a branch does not reach.
pub fn emit(config: &Config, guest: &dyn Guest, program: &Program) -> Result<Region, OutOfReach> {
    let mut code = Assembler::default();
    let labels = program.blocks.iter().map(|_| code.new_label()).collect();
    let mut emitter = Emitter {
        config,
        guest,
        program,
        code,
        region: Region { guest_ranges: program.looked_at.clone(), ..Region::default() },
        labels,
        entry_offsets: vec![None; program.blocks.len()],
        tags: Tags::NONE,
        fp_flags_in_host: false,
        flags_aside: false,
        carry_valid: false,
        in_conditional_run: false,
        check_access: false,
        sp_written_as_word: false,
        exits: Vec::new(),
        far_jumps: Vec::new(),
        indirect_stubs: Vec::new(),
        access_stubs: Vec::new(),
        mode_stubs: Vec::new(),
        pending_links: Vec::new(),
    };
    for index in 0..program.blocks.len() {
        emitter.block(index);
    }
    emitter.finish()
}

impl<'a> Emitter<'a> {
    // The small things

    fn origin(&mut self, origin: Origin) {
        self.region.origins.push((self.code.offset(), origin));
    }
    fn relocation(&mut self, target: LinkTarget) {
        self.region.relocations.push(Relocation { offset: self.code.offset(), target });
        self.code.word(NOP);
    }
    pub fn note_read_only_word(&mut self, address: u32) {
        self.region.guest_ranges.push((VAddr(address), VAddr(address + 3)));
        self.region.read_only_words.push(VAddr(address));
    }

    /// The program's flags go aside (all four, of which N and Z are of no more use).
    pub fn put_flags_aside(&mut self) {
        if !self.flags_aside {
            self.code.mrs_nzcv(FLAGS_ASIDE);
            self.flags_aside = true;
            self.carry_valid = true;
        }
    }
    pub fn flags_redefined(&mut self) {
        self.flags_aside = false;
        self.carry_valid = false;
    }
    /// The host's C and V become the program's again.
    pub fn bring_flags_back(&mut self) {
        if self.flags_aside {
            self.write_flags_back();
            self.flags_aside = false;
        }
    }
    fn write_flags_back(&mut self) {
        self.code.mrs_nzcv(T0);
        self.code.bfxil(T0, FLAGS_ASIDE, 0, 30);
        self.code.msr_nzcv(T0);
    }

    pub fn constant(&mut self, host: u8, value: u32) {
        if self.config.literal_constants {
            self.literal_or_mov(host, value);
        } else {
            self.code.mov_imm(host, value);
        }
    }
    fn literal_or_mov(&mut self, host: u8, value: u32) {
        if is_one_instruction_imm(value) {
            self.code.mov_imm(host, value);
        } else {
            self.code.ldr_literal_w(host, value);
        }
    }
    fn return_address(&mut self, inst: &Inst) {
        self.literal_or_mov(g(14), inst.pc.0.wrapping_add(4));
    }

    pub fn is_tagged(&self, guest: u8) -> bool {
        self.tags.has(guest)
    }
    /// The word in a host register as the host address of what is there in the guest.
    pub fn make_host_address(&mut self, host: u8) {
        self.code.add_sub_ext(AddSub::ADD.x(), host, host_reg::MEMORY, host, HostExtend::Uxtw, 0);
    }
    pub fn ensure_tagged(&mut self, guest: u8) {
        if !self.is_tagged(guest) {
            self.make_host_address(g(guest));
            self.tags.tag(guest);
        }
    }

    /// Takes them off what is left, or puts them back.
    fn ticks(&mut self, ticks: i32) {
        if !self.config.count_cycles || ticks == 0 {
            return;
        }
        let op = if ticks > 0 { AddSub::SUB.x() } else { AddSub::ADD.x() };
        let distance = ticks.unsigned_abs();
        if is_add_sub_imm(distance) {
            self.code.add_sub_imm(op, host_reg::TICKS, host_reg::TICKS, distance);
        } else {
            self.code.mov_imm(T0, distance);
            self.code.add_sub_reg(op, host_reg::TICKS, host_reg::TICKS, T0, HostShift::Lsl, 0);
        }
    }
    fn pay(&mut self, ticks: u32) {
        self.ticks(ticks as i32);
    }
    fn give_back(&mut self, ticks: u32) {
        self.ticks(-(ticks as i32));
    }
    /// Goes there if the time is up.
    fn look_at_time(&mut self, up: Label) {
        self.code.tbz(true, host_reg::TICKS, TICKS_SIGN, up);
    }

    // Ways to other code

    fn exit(&mut self, exit: Exit) -> Label {
        if let Some((_, label)) = self.exits.iter().find(|(known, _)| *known == exit) {
            return *label;
        }
        let label = self.code.new_label();
        self.exits.push((exit, label));
        label
    }
    fn plain_exit(&mut self, pc: u32) -> Label {
        self.exit(Exit { pc, flags_aside: false, ticks_back: 0 })
    }

    fn linked_jump(&mut self, pc: u32, is_call: bool) {
        let is_call = is_call && self.config.host_returns && self.config.entry_table;
        if self.config.link_blocks {
            self.pending_links.push((self.code.offset(), pc, is_call));
        }
        let otherwise = self.plain_exit(pc);
        if is_call {
            self.code.bl(otherwise);
        } else {
            self.code.branch(otherwise);
        }
    }

    /// To the code for an address in a register: the table of blocks by address, as in the IR path, but with the
    /// location put together in a register, not stored to the state and read back.
    fn indirect(&mut self, mut target: u8, jump: Jump) {
        let stub = match self.indirect_stubs.iter().find(|stub| stub.target == target) {
            Some(stub) => *stub,
            None => {
                let stub = IndirectStub { target, miss: self.code.new_label(), thumb: self.code.new_label() };
                self.indirect_stubs.push(stub);
                stub
            }
        };
        let entry_table = self.config.entry_table;
        if !entry_table {
            self.code.tbz(true, target, 0, stub.thumb);
        }
        // Not where it is a return or a call and goes by the table, see Config::entry_table
        if self.config.count_cycles && (!entry_table || jump == Jump::Plain) {
            self.look_at_time(stub.miss);
        }
        if entry_table {
            let load_entry = |code: &mut Assembler, entry: u8, target: u8| {
                code.mem_register(Access::LOAD_W, entry, host_reg::ENTRY_TABLE, target, HostExtend::Uxtw, true);
            };
            if !self.config.host_returns {
                // (Noting where it came from, for the code that is there as long as there is none of the guest's: it
                // finds the target's register in the first of these two)
                load_entry(&mut self.code, T0, target);
                self.code.blr(T0);
                return;
            }
            // As long as there is no code of the guest's where it goes, the code that is there instead has to find out
            // which register the target is in. It knows it by which of these it was come by: that is in X30, or looked
            // at by X30.
            if jump == Jump::Call {
                load_entry(&mut self.code, T3, target);
                self.code.blr(T3);
                return;
            }
            let by_link_register = jump == Jump::Return && target == g(14);
            if !by_link_register && target != JUMP_TARGET {
                self.code.mov(JUMP_TARGET, target);
                target = JUMP_TARGET;
            }
            let entry = if by_link_register { T3 } else { T0 };
            load_entry(&mut self.code, entry, target);
            if jump == Jump::Return {
                self.code.ret(entry);
            } else {
                self.code.br(entry);
            }
            return;
        }
        self.code.mov(0, target);
        let upper = self.location_upper();
        if upper != 0 {
            self.code.movk_top(0, (upper >> 16) as u16);
        }
        self.code.ldr_x(T0, SP, self.config.layout.dispatch_table);
        self.code.ubfx(1, 0, 2, 16);
        self.code.add_sub_reg(AddSub::ADD.x(), T0, T0, 1, HostShift::Lsl, 4);
        // (Not T2: the target may be in it, and is still looked at where nothing was found)
        const { assert!(T4 != JUMP_TARGET && T3 != JUMP_TARGET) };
        self.code.pair(true, PairOf::X, [T4, T3], T0, 0, Indexing::Offset);
        self.code.logic_reg_x(Logic::Eor, false, T4, T4, 0);
        self.code.cbz(true, true, T4, stub.miss);
        self.code.br(T3);
    }

    /// The upper half of the location of all of this code.
    pub fn location_upper(&self) -> u32 {
        (self.program.location.0 >> 32) as u32
    }

    // Instructions

    /// The code of an instruction, its condition left aside.
    fn instruction(&mut self, index: usize, live_after: u8) {
        let inst = &self.program.insts[index];
        let info = &self.program.infos[index];
        let before = self.tags;
        self.sp_written_as_word = inst.written_registers() >> 13 & 1 != 0;
        self.check_access = self.guest.is_checked(inst.pc);
        if reads_carry(inst) {
            self.bring_flags_back();
        }
        match inst.op {
            Op::Nop => {}
            Op::DataProc(alu) => self.data_processing(inst, alu, info, live_after),
            Op::Mul
            | Op::Mla
            | Op::Umull
            | Op::Umlal
            | Op::Smull
            | Op::Smlal
            | Op::Smulxy { .. }
            | Op::Smulwy { .. }
            | Op::Smmul { .. } => self.multiply(inst, live_after),
            Op::Extend { .. } | Op::Clz | Op::Rev | Op::Rev16 | Op::Revsh | Op::Pkhbt | Op::Pkhtb | Op::MrcWord(_) => {
                self.media(inst)
            }
            Op::Load | Op::Store => self.load_store(inst, info),
            Op::LoadDual | Op::StoreDual => self.dual(inst),
            Op::LoadMulti | Op::StoreMulti => self.multi_transfer(inst),
            Op::VLoad | Op::VStore | Op::VLoadMulti | Op::VStoreMulti => self.fp_transfer(inst),
            Op::VArith(_)
            | Op::VUnary(_)
            | Op::VCmp { .. }
            | Op::VCvtToInt { .. }
            | Op::VCvtFromInt { .. }
            | Op::VCvtPrecision { .. }
            | Op::VMovToCore
            | Op::VMovFromCore
            | Op::VMovTwoToCore
            | Op::VMovTwoFromCore
            | Op::Vmrs
            | Op::VmrsFpscr => self.fp_operation(inst, live_after),
            Op::Unsupported | Op::Stop | Op::B | Op::Bl | Op::Bx | Op::BlxReg | Op::VmsrFpscr => {
                unreachable!("not within a block: {:?}", inst.op)
            }
        }
        if self.sp_written_as_word {
            self.make_host_address(g(13));
        }
        self.tags = before;
        self.tags.transfer(inst, info, true);
    }

    /// Two accesses next to each other as one.
    fn pair_of(&mut self, index: usize) {
        let [a, b] = [&self.program.insts[index], &self.program.insts[index + 1]];
        let fp = matches!(a.op, Op::VLoad | Op::VStore);
        let load = matches!(a.op, Op::Load | Op::VLoad);
        self.ensure_tagged(a.rn);
        let (low, high) = if signed_offset(a) < signed_offset(b) { (a, b) } else { (b, a) };
        let hosts = [low, high].map(|inst| if fp { abi::guest_fpr(inst.vd) } else { g(inst.rd) });
        let of = if fp { PairOf::S } else { PairOf::W };
        self.code.pair(load, of, hosts, g(a.rn), signed_offset(low), Indexing::Offset);
        self.tags.transfer(a, &self.program.infos[index], true);
        self.tags.transfer(b, &self.program.infos[index + 1], true);
        if load && !fp && (a.rd == 13 || b.rd == 13) {
            self.make_host_address(g(13));
        }
    }

    /// A conditional move made without a branch. False if it is none, and nothing was written.
    fn select(&mut self, inst: &Inst) -> bool {
        let invert = match inst.op {
            Op::DataProc(Alu::Mov) => false,
            Op::DataProc(Alu::Mvn) => true,
            _ => return false,
        };
        if inst.sets_flags || inst.rd >= 13 {
            return false;
        }
        let (cond, otherwise) = (inst.cond, inst.cond ^ 1);
        let rd = g(inst.rd);
        if inst.has_imm {
            match if invert { !inst.imm } else { inst.imm } {
                0 => self.code.csel(rd, ZR, rd, cond),
                1 => self.code.csinc(rd, rd, ZR, otherwise),
                0xFFFF_FFFF => self.code.csinv(rd, rd, ZR, otherwise),
                value if is_one_instruction_imm(value) => {
                    self.code.mov_imm(T0, value);
                    self.code.csel(rd, T0, rd, cond);
                }
                _ => return false,
            }
            return true;
        }
        if !is_plain_register(inst) || inst.rm == 15 {
            return false;
        }
        let rm = g(inst.rm);
        if invert {
            self.code.csinv(rd, rd, rm, otherwise);
        } else if self.is_tagged(inst.rd) && self.is_tagged(inst.rm) {
            // Both are addresses, and the result is one
            self.code.csel_x(rd, rm, rd, cond);
        } else {
            self.code.csel(rd, rm, rd, cond);
        }
        true
    }

    /// Instructions under the same condition, with one branch around them. Gives where it ends.
    fn conditional_run(&mut self, block: &Block, index: usize, end: usize, live_after: &[u8]) -> usize {
        let insts = &self.program.insts;
        let infos = &self.program.infos;
        let cond = insts[index].cond;
        let mut run_end = index + 1;
        while run_end < end && insts[run_end].cond == cond && insts[run_end - 1].flags_set == 0 {
            run_end += 1;
        }

        let mut after = self.tags;
        for i in index..run_end {
            after.transfer(&insts[i], &infos[i], false);
        }
        if flags_of_condition(cond) & FLAGS_CV != 0 {
            self.bring_flags_back();
        }

        if run_end == index + 1 {
            self.origin(Origin::Instruction(insts[index].pc));
            if self.select(&insts[index]) {
                self.tags = after;
                return run_end;
            }
        }

        // Within the run every instruction is carried out: what one sets is not needed before it
        let run = &insts[index..run_end];
        let mut live_in_run = vec![0; run.len()];
        let mut live = live_after[run_end - 1 - block.first];
        for (inst, live_in_run) in run.iter().zip(&mut live_in_run).rev() {
            *live_in_run = live;
            live = live & !inst.flags_set | if reads_carry(inst) { flag::C } else { 0 };
        }

        // Where the run leaves the flags in another place than they are now, they are brought back first: what comes
        // after has to find them in one place
        let stays = run.iter().zip(&live_in_run).all(|(inst, live)| {
            let needed = inst.flags_set & live;
            let sets_n_and_z_only = inst.flags_set != flag::ALL && needed & flag::C == 0 && live & !inst.flags_set != 0;
            (needed == 0 || sets_n_and_z_only) && !reads_carry(inst)
        });
        if !stays {
            self.bring_flags_back();
        }
        let aside = self.flags_aside;
        let valid = self.carry_valid;

        let skip = self.code.new_label();
        self.code.branch_if(cond ^ 1, skip);
        self.in_conditional_run = true;
        for (i, live) in (index..run_end).zip(live_in_run) {
            self.origin(Origin::Instruction(insts[i].pc));
            self.instruction(i, live);
        }
        self.in_conditional_run = false;
        self.flags_aside = aside;
        self.carry_valid &= valid;
        self.code.bind(skip);
        // (What was found out on the way is so on one of the two ways only)
        self.fp_flags_in_host = false;
        self.tags = after;
        run_end
    }

    // Blocks

    fn block(&mut self, index: usize) {
        let program = self.program;
        let block = &program.blocks[index];
        let run_into = program.block_right_before(index).is_some_and(|before| program.falls_through(before));
        if block.entered_from_outside && block.prepaid != 0 && !run_into {
            debug_assert!(block.tags_in == Tags::NONE && !block.flags_aside_in);
            self.origin(Origin::Instruction(VAddr(block.pc)));
            self.entry_offsets[index] = Some(self.code.offset());
            self.pay(block.prepaid);
        }
        self.code.bind(self.labels[index]);
        self.tags = block.tags_in;
        self.fp_flags_in_host = false;
        self.flags_aside = block.flags_aside_in;
        self.carry_valid = block.flags_aside_in;

        let live_after = program.live_after(block);
        let last = program.last_inst(block);
        let terminator = last.is_branch().then_some(last);
        let mut end = if terminator.is_some() { block.last - 1 } else { block.last };

        // A comparison with zero, or of one bit, that only the branch looks at
        let compare = terminator
            .filter(|_| block.live_out == 0 && end > block.first)
            .and_then(|branch| Compare::of(&program.insts[end - 1], branch));
        if compare.is_some() {
            end -= 1;
        }

        let mut i = block.first;
        while i < end {
            let inst = &program.insts[i];
            if inst.is_conditional() {
                i = self.conditional_run(block, i, end, &live_after);
                continue;
            }
            self.origin(Origin::Instruction(inst.pc));
            let as_pair = match program.pairs[i] {
                Some(PairKind::Always) => true,
                Some(PairKind::IfTagged) => self.is_tagged(inst.rn),
                None => false,
            };
            if as_pair && i + 1 < end {
                self.pair_of(i);
                self.origin(Origin::Instruction(program.insts[i + 1].pc));
                i += 2;
            } else {
                self.instruction(i, live_after[i - block.first]);
                i += 1;
            }
        }
        if compare.is_some() {
            self.origin(Origin::Instruction(program.insts[end].pc));
        }
        self.block_end(index, terminator, compare);
    }

    /// The way to the block behind this one in the guest's memory.
    fn go_on(&mut self, index: usize) {
        let block = &self.program.blocks[index];
        if let Some(next) = self.program.block_at(block.end_pc) {
            // (It is elsewhere behind the last instruction of the address space)
            if next != index + 1 {
                self.code.branch(self.labels[next]);
            }
            return;
        }
        if self.program.needs_carry_at(Successor::Outside(block.end_pc)) {
            self.bring_flags_back();
        }
        self.give_back(block.paid_after);
        self.linked_jump(block.end_pc, false);
    }

    fn block_end(&mut self, index: usize, terminator: Option<&Inst>, compare: Option<Compare>) {
        let program = self.program;
        let block = &program.blocks[index];
        self.origin(Origin::BlockEnd(program.last_inst(block).pc));
        for register in 0..15 {
            if block.tag_at_end >> register & 1 != 0 {
                self.ensure_tagged(register);
            }
        }
        // A loop's conditional branch back: the time is looked at once the branch has been taken back (see
        // `conditional_branch`), and the program is left at its target, as the IR path does at the end of a block.
        // Each run then makes a step at least, whatever time it is given. What is paid there for the blocks after the
        // loop is paid only after the look, on both ways: paid before, it would be asked of every return as well, and
        // a return with less time than that (an event soon after) would leave at the same place again without a step
        // on, every time. (Looked at before the branch, with the program left at the branch or the comparison before
        // it, a call with no more time than this block costs did the same.)
        let pays_after_look = self.config.count_cycles
            && terminator.is_some_and(|inst| inst.op == Op::B && inst.is_conditional() && inst.target.0 <= inst.pc.0);
        self.ticks(block.charge - if pays_after_look { block.paid_after as i32 } else { 0 });

        // Where C and V have to be what the program has in them on the way to a block that looks at them, or to a
        // condition that does, they are brought back here for all the ways
        let looks_itself = terminator
            .is_some_and(|inst| flags_of_condition(inst.cond) & FLAGS_CV != 0 && !is_branch_on_one_of_cv(inst));
        let mut in_region = block.successors().filter_map(Successor::block);
        if looks_itself
            || in_region.any(|b| program.needs_carry_at(Successor::Block(b)) && !program.blocks[b].flags_aside_in)
        {
            self.bring_flags_back();
        }
        for next in block.successors().filter_map(Successor::block) {
            assert!(!program.blocks[next].flags_aside_in || self.carry_valid, "C and V are nowhere");
        }

        let Some(inst) = terminator else {
            return self.go_on(index);
        };
        self.origin(Origin::Instruction(inst.pc));
        match inst.op {
            Op::B if inst.is_conditional() => self.conditional_branch(index, inst, compare),
            Op::B => self.unconditional_branch(index, inst),
            _ => self.other_branch(index, inst),
        }
    }

    fn unconditional_branch(&mut self, index: usize, inst: &Inst) {
        let block = &self.program.blocks[index];
        if self.config.count_cycles && inst.target.0 <= inst.pc.0 {
            let up = Exit { pc: inst.target.0, flags_aside: self.flags_aside, ticks_back: block.paid_after };
            let up = self.exit(up);
            self.look_at_time(up);
        }
        match block.first_successor() {
            Successor::Block(next) if next == index + 1 => {}
            Successor::Block(next) => self.code.branch(self.labels[next]),
            taken => {
                if self.program.needs_carry_at(taken) {
                    self.bring_flags_back();
                }
                self.linked_jump(inst.target.0, false);
            }
        }
    }

    /// The program's branch, to where it goes if taken (`turned` round: if not taken).
    fn branch_on(&mut self, inst: &Inst, compare: Option<Compare>, turned: bool, to: Label) {
        match compare {
            Some(Compare::Zero { register, equal }) => self.code.cbz(false, equal == turned, g(register), to),
            Some(Compare::Bit { register, bit, set }) => self.code.tbz(set != turned, g(register), bit, to),
            None if self.flags_aside && is_branch_on_one_of_cv(inst) => {
                let bit = if inst.cond <= 3 { 29 } else { 28 };
                self.code.tbz((inst.cond & 1 == 0) != turned, FLAGS_ASIDE, bit, to);
            }
            None => self.code.branch_if(inst.cond ^ turned as u8, to),
        }
    }

    fn conditional_branch(&mut self, index: usize, inst: &Inst, compare: Option<Compare>) {
        let program = self.program;
        let block = &program.blocks[index];
        let taken = block.first_successor();
        let target = inst.target.0;
        let flags_aside = self.flags_aside;
        let brings_back = flags_aside && taken.block().is_none() && program.needs_carry_at(taken);
        let backward = self.config.count_cycles && target <= inst.pc.0;

        // (`pays_after_look` in `block_end`: what is paid for the blocks after the loop is not paid yet)
        if backward && program.leaves_loop(index, taken.block()) {
            // Seldom taken back (it leaves a loop this block is in): the time is looked at out of the way, then the
            // prepayment is made and the program goes on at the target (in the region or outside, where nothing of it
            // is owed). What mostly runs falls through.
            let label = self.code.new_label();
            self.far_jumps.push(FarJump {
                label,
                look: Some(Exit { pc: target, flags_aside, ticks_back: 0 }),
                to: match taken {
                    Successor::Block(block_index) => FarTarget::Block { block: block_index, pay: block.paid_after },
                    _ => FarTarget::Outside(Exit { pc: target, flags_aside: brings_back, ticks_back: 0 }),
                },
            });
            self.branch_on(inst, compare, false, label);
            self.pay(block.paid_after);
            self.go_on(index);
        } else if backward {
            // Taken back: the time is looked at, then the prepayment is made and the loop goes on (or the program goes
            // on outside, where nothing of it is owed). All of that is here, behind the branch turned round, so that a
            // turn of the loop takes one branch: out of the way it took two, the second from code that lies apart from
            // the loop's.
            let not_taken = self.code.new_label();
            self.branch_on(inst, compare, true, not_taken);
            let out = self.exit(Exit { pc: target, flags_aside, ticks_back: 0 });
            if let Successor::Block(head) = taken {
                // (As far as the shortest branch reaches, with room to spare)
                const NEAR: u32 = 24 * 1024;
                let head = self.labels[head];
                let is_near = self.code.is_bound(head) && self.code.offset() - self.code.offset_of(head) < NEAR;
                if block.paid_after == 0 && is_near {
                    self.code.tbz(false, host_reg::TICKS, TICKS_SIGN, head);
                    self.code.branch(out);
                } else {
                    self.look_at_time(out);
                    self.pay(block.paid_after);
                    self.code.branch(head);
                }
            } else {
                self.look_at_time(out);
                if brings_back {
                    self.write_flags_back();
                }
                self.linked_jump(target, false);
            }
            self.code.bind(not_taken);
            // Not taken: out of the loop, into what was paid ahead for
            self.pay(block.paid_after);
            self.go_on(index);
        } else {
            let to = match taken {
                Successor::Block(next) => self.labels[next],
                _ => {
                    let label = self.code.new_label();
                    let to = Exit { pc: target, flags_aside: brings_back, ticks_back: block.paid_after };
                    self.far_jumps.push(FarJump { label, look: None, to: FarTarget::Outside(to) });
                    label
                }
            };
            self.branch_on(inst, compare, false, to);
            self.go_on(index);
        }
    }

    /// Calls and jumps to an address in a register, and the floating point mode.
    fn other_branch(&mut self, index: usize, inst: &Inst) {
        let program = self.program;
        let block = &program.blocks[index];
        if inst.op == Op::VmsrFpscr {
            // (Never under a condition: the decoder refuses that)
            self.bring_flags_back();
            let other_mode = self.vmsr(inst);
            self.mode_stubs.push(ModeStub { label: other_mode, pc: inst.pc.0, ticks_back: block.paid_after });
            return self.go_on(index);
        }
        let next = self.code.new_label();
        let before = self.tags;
        if inst.is_conditional() {
            self.code.branch_if(inst.cond ^ 1, next);
            self.give_back(block.paid_after);
        }
        let aside = self.flags_aside;
        if program.needs_carry_at(block.first_successor()) {
            self.bring_flags_back();
        }
        let jump = if is_return(inst) { Jump::Return } else { Jump::Plain };
        match inst.op {
            Op::Bl => {
                let target = inst.target.0;
                self.return_address(inst);
                let looks = !self.config.entry_table || program.block_at(target).is_some();
                if target <= inst.pc.0 && self.config.count_cycles && looks {
                    let up = self.plain_exit(target);
                    self.look_at_time(up);
                }
                self.linked_jump(target, true);
            }
            Op::Bx => self.indirect(g(inst.rm), jump),
            Op::BlxReg => {
                let mut target = g(inst.rm);
                if inst.rm == 14 {
                    self.code.mov(JUMP_TARGET, target);
                    target = JUMP_TARGET;
                }
                self.return_address(inst);
                self.indirect(target, Jump::Call);
            }
            Op::DataProc(Alu::Mov) if is_plain_register(inst) && inst.rm != 15 => self.indirect(g(inst.rm), jump),
            _ => {
                self.instruction(block.last - 1, flag::ALL);
                self.indirect(JUMP_TARGET, jump);
            }
        }
        if inst.is_conditional() {
            self.code.bind(next);
            self.tags = before;
            self.flags_aside = aside;
            self.go_on(index);
        }
    }

    pub fn access_stub(&mut self) -> (Label, Label) {
        let (label, access) = (self.code.new_label(), self.code.new_label());
        self.access_stubs.push(AccessStub { label, access });
        (label, access)
    }

    // What is behind the blocks

    fn finish(mut self) -> Result<Region, OutOfReach> {
        self.origin(Origin::Cold);
        if self.config.cold_apart {
            self.code.make_islands();
            self.code.cold_start = Some(self.code.code.len());
        }
        self.write_far_jumps();
        self.write_indirect_stubs();
        for AccessStub { label, access } in std::mem::take(&mut self.access_stubs) {
            self.code.bind(label);
            self.code.adr(T3, access);
            self.relocation(LinkTarget::SlowAccess);
        }
        self.write_mode_stubs();
        self.write_entries();
        self.write_exits();

        let Self { mut code, mut region, .. } = self;
        code.finish()?;
        let halves = code.address_halves.iter();
        region.relocations.extend(halves.map(|offset| Relocation { offset: *offset, target: LinkTarget::AddressHalf }));
        region.cold_start = code.cold_start.map(|word| word as u32 * 4);
        region.across = code.across;
        region.code = code.code;
        Ok(region)
    }

    fn write_far_jumps(&mut self) {
        for jump in std::mem::take(&mut self.far_jumps) {
            self.code.bind(jump.label);
            if let Some(exit) = jump.look {
                let up = self.exit(exit);
                self.look_at_time(up);
            }
            match jump.to {
                FarTarget::Block { block, pay } => {
                    self.pay(pay);
                    self.code.branch(self.labels[block]);
                }
                FarTarget::Outside(exit) => {
                    if exit.flags_aside {
                        self.write_flags_back();
                    }
                    self.give_back(exit.ticks_back);
                    self.linked_jump(exit.pc, false);
                }
            }
        }
    }

    fn write_indirect_stubs(&mut self) {
        let pc = self.config.layout.pc;
        for stub in std::mem::take(&mut self.indirect_stubs) {
            self.code.bind(stub.miss);
            if self.config.entry_table {
                // The time is up
                if stub.target != JUMP_TARGET {
                    self.code.mov(JUMP_TARGET, stub.target);
                }
                self.relocation(LinkTarget::ExitToTarget);
                continue;
            }
            self.code.logic_imm(Logic::And, T0, stub.target, bits(!3));
            self.code.str_w(T0, host_reg::STATE, pc);
            self.relocation(LinkTarget::ReturnToDispatcher);
            self.code.bind(stub.thumb);
            self.code.logic_imm(Logic::And, T0, stub.target, bits(!1));
            self.code.mov_imm(T1, self.location_upper() | 1);
            self.code.pair(false, PairOf::W, [T0, T1], host_reg::STATE, pc as i32, Indexing::Offset);
            self.relocation(LinkTarget::ReturnToDispatcher);
        }
    }

    /// (The new mode is in T0, see `vmsr`)
    fn write_mode_stubs(&mut self) {
        for stub in std::mem::take(&mut self.mode_stubs) {
            self.code.bind(stub.label);
            self.give_back(stub.ticks_back);
            self.code.msr_fpcr(T0);
            let low = self.location_upper() & 0xFFFF;
            if low != 0 {
                self.code.mov_imm(T1, low);
                self.code.logic_reg(Logic::Orr, false, T0, T0, T1, HostShift::Lsl, 0);
            }
            self.code.mov_imm(T1, stub.pc.wrapping_add(4));
            let pc = self.config.layout.pc as i32;
            self.code.pair(false, PairOf::W, [T1, T0], host_reg::STATE, pc, Indexing::Offset);
            if self.config.entry_table {
                self.relocation(LinkTarget::RefreshEntryTable);
            }
            self.relocation(LinkTarget::ReturnToDispatcher);
        }
    }

    fn write_entries(&mut self) {
        let location = self.program.location;
        let asked_for = self.program.block_at(location.pc().0).expect("the region begins at a block");
        let others = (0..self.program.blocks.len()).filter(|b| *b != asked_for);
        for b in std::iter::once(asked_for).chain(others) {
            let at = self.entry(b);
            let pc = VAddr(self.program.blocks[b].pc);
            self.region.entries.push((location.with_pc(pc), at));
        }
    }
    /// Where other code comes in, which knows of nothing that the block takes for granted.
    fn entry(&mut self, index: usize) -> u32 {
        let block = &self.program.blocks[index];
        if let Some(offset) = self.entry_offsets[index] {
            return offset;
        }
        if block.tags_in == Tags::NONE && block.prepaid == 0 && !block.flags_aside_in {
            return self.code.offset_of(self.labels[index]);
        }
        let start = self.code.offset();
        self.pay(block.prepaid);
        if block.flags_aside_in {
            self.code.mrs_nzcv(FLAGS_ASIDE);
        }
        for register in block.tags_in.registers().filter(|register| *register != 13) {
            self.make_host_address(g(register));
        }
        self.code.branch(self.labels[index]);
        start
    }

    /// Where the program is left, and where a jump goes while there is no code at its target.
    fn write_exits(&mut self) {
        for (exit, label) in self.exits.clone() {
            self.code.bind(label);
            self.give_back(exit.ticks_back);
            self.code.mov_imm(T0, exit.pc);
            self.relocation(if exit.flags_aside { LinkTarget::ExitFlagsAside } else { LinkTarget::Exit });
        }
        for (offset, pc, is_call) in std::mem::take(&mut self.pending_links) {
            let exit = self.plain_exit(pc);
            let otherwise = self.code.offset_of(exit);
            let target: Location = self.program.location.with_pc(VAddr(pc));
            self.region.links.push(BlockLink { target, offset, is_call, otherwise });
        }
        self.region.links.sort_by_key(|link| link.target);
    }

    /// The program goes on in this code as long as the mode stays what it is, which is when this sets the flags or
    /// puts back what another function has left as it was. Gives where it goes with another, which is in T0 then.
    fn vmsr(&mut self, inst: &Inst) -> Label {
        const STATUS_BITS: u32 = 0x0800_009F;
        let rm = g(inst.rm);
        let and = |code: &mut Assembler, d, m| code.logic_reg(Logic::And, false, d, rm, m, HostShift::Lsl, 0);
        self.code.logic_imm(Logic::And, T0, rm, bits(0xF000_0000));
        self.code.str_w(T0, host_reg::STATE, self.config.layout.fpscr_nzcv);
        self.code.mov_imm(T1, STATUS_BITS);
        and(&mut self.code, T1, T1);
        self.code.msr_fpsr(T1);
        self.code.mov_imm(T1, Location::FPSCR_MODES);
        and(&mut self.code, T0, T1);
        self.code.mov_imm(T1, self.location_upper() & Location::FPSCR_MODES);
        self.code.logic_reg(Logic::Eor, false, T1, T0, T1, HostShift::Lsl, 0);
        let other_mode = self.code.new_label();
        self.code.cbz(false, true, T1, other_mode);
        self.fp_flags_in_host = false;
        other_mode
    }
}

/// A comparison and the branch on it, as one instruction of the host. All are for "goes there if".
#[derive(Clone, Copy)]
enum Compare {
    Zero { register: u8, equal: bool },
    Bit { register: u8, bit: u8, set: bool },
}
impl Compare {
    fn of(compare: &Inst, branch: &Inst) -> Option<Self> {
        if branch.op != Op::B || !branch.is_conditional() || compare.is_conditional() {
            return None;
        }
        if !compare.has_imm || compare.rn == 15 {
            return None;
        }
        let register = compare.rn;
        match (compare.op, branch.cond) {
            (Op::DataProc(Alu::Cmp), cond) if compare.imm == 0 => match cond {
                0 | 1 => Some(Self::Zero { register, equal: cond == 0 }),
                // MI and LT, PL and GE
                4 | 11 => Some(Self::Bit { register, bit: 31, set: true }),
                5 | 10 => Some(Self::Bit { register, bit: 31, set: false }),
                _ => None,
            },
            (Op::DataProc(Alu::Tst), cond @ (0 | 1)) if compare.imm.is_power_of_two() => {
                Some(Self::Bit { register, bit: compare.imm.trailing_zeros() as u8, set: cond == 1 })
            }
            _ => None,
        }
    }
}

/// Whether the instruction is what a function returns with.
fn is_return(inst: &Inst) -> bool {
    match inst.op {
        Op::Bx => inst.rm == 14,
        Op::DataProc(Alu::Mov) => is_plain_register(inst) && inst.rm == 14 && inst.rd == 15,
        Op::Load => inst.rd == 15 && inst.rn == 13 && inst.writeback,
        Op::LoadMulti => inst.rn == 13 && inst.writeback && inst.list & 0x8000 != 0,
        _ => false,
    }
}
