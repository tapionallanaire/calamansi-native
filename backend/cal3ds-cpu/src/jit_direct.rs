// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-direct-translator`: arm64 JIT: direct ARM to A64 region translator.
//!
//! Translates a [`Region`] at once: a group of basic blocks that jump to each other, each translated once, with
//! the entries other code reaches them by. Ported from the fork of dynarmic (0BSD) that azahar-rf uses.
//!
//! [`translate`] first finds out everything about the guest's code (`program`: blocks and which flags are needed,
//! `tags`: which registers are host addresses, `charges`: where time is paid) and then writes A64 (`emit`).
//! It touches no host state, so it works on any thread and any host, and what it gives can be kept and placed later.
//!
//! # What the code expects of who runs it
//!
//! - r0 to r14 are in [`abi::GUEST_GPR`], their upper halves anything but for r13: that is the host address of what
//!   it points at, at every boundary between two pieces of code.
//! - S0 up to [`Config::pinned_fp_registers`] are in [`abi::guest_fpr`], the others in the state.
//! - The flags are in the host's NZCV, the ticks left in [`host_reg::TICKS`], the guest's address space at
//!   [`host_reg::MEMORY`], and with [`Config::entry_table`] the table of code by guest address in
//!   [`host_reg::ENTRY_TABLE`] and [`abi::DIRECT_BASES`] in their registers.
//! - With [`Config::entry_table`] the code overwrites [`FLAGS_ASIDE`], which is [`host_reg::HALT`] elsewhere: the
//!   address of the halt word has to be on the stack then.
//! - It overwrites x0 to x6 but for the registers of `DIRECT_BASES` that it was promised, x16, x17 and x30, and V0 to V7.
//! - Each [`Relocation`] and [`BlockLink`] is filled in when the code is placed.
//! - An access that faults is carried out by the runtime, which goes on behind it. x30 and what [`LinkTarget`] says
//!   are all it may change.

mod charges;
mod emit;
mod emit_alu;
mod emit_fp;
mod emit_mem;
mod program;
mod tags;
#[cfg(test)]
mod tests;

use crate::jit_asm::{Location, abi, decode, host_reg};
use cal3ds_api::VAddr;
use program::{Program, VectorMode};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The host register an address is in where it is in none of the guest's.
pub const ACCESS_BASE_SCRATCH: u8 = 4;
/// Where the address goes that an instruction jumps to and that is in no register of the guest.
pub const JUMP_TARGET: u8 = 2;
/// The program's flags as they were, of which C and V still hold (as in NZCV), see [`Config::entry_table`].
pub const FLAGS_ASIDE: u8 = host_reg::HALT;

/// What is put in the place of a [`Relocation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkTarget {
    /// A branch to the dispatcher. The state says where the program goes on.
    ReturnToDispatcher,
    /// A branch to where an access is carried out that must not be made: its address is in x30, where the code goes on
    /// behind it. Every other register stays as it was.
    SlowAccess,
    /// Branches out of the code: the program goes on at the address in w16,
    Exit,
    /// at that and with its C and V from [`FLAGS_ASIDE`],
    ExitFlagsAside,
    /// or where [`JUMP_TARGET`] says, which may be Thumb code.
    ExitToTarget,
    /// A word of data: the upper half of a host address of the guest's address space.
    AddressHalf,
    /// A call: the guest's floating point mode has changed, [`host_reg::ENTRY_TABLE`] becomes the table for the new
    /// one, which is in the state already.
    RefreshEntryTable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Relocation {
    /// In bytes.
    pub offset: u32,
    pub target: LinkTarget,
}

/// A branch to other code, or as long as there is none to another place in the same region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockLink {
    pub target: Location,
    /// Of the branch, in bytes.
    pub offset: u32,
    /// `bl` and not `b`: the host's processor takes note of where it comes back to.
    pub is_call: bool,
    /// Where it goes meanwhile, in bytes.
    pub otherwise: u32,
}

/// What a piece of host code is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Instruction(VAddr),
    /// What a block does at its end, after the instruction at this address.
    BlockEnd(VAddr),
    /// Code out of the way, not any instruction's.
    Cold,
}

/// Translated code that is not placed yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Region {
    pub code: Vec<u32>,
    pub relocations: Vec<Relocation>,
    /// In the order of their targets.
    pub links: Vec<BlockLink>,
    /// Where each block begins, in bytes. The first is the one the translation was asked for.
    pub entries: Vec<(Location, u32)>,
    /// The guest memory this was made from (first and last byte): its code, the constants in it, and what was looked
    /// at to see which flags are needed.
    pub guest_ranges: Vec<(VAddr, VAddr)>,
    /// Those of the constants: words that nothing writes, see [`Guest::read_only_word`].
    pub read_only_words: Vec<VAddr>,
    /// The code itself: first address and the one after the last.
    pub guest_code: Vec<(VAddr, VAddr)>,
    /// Where the code for each thing begins, in bytes and in the order of the code.
    pub origins: Vec<(u32, Origin)>,
    pub num_instructions: usize,
    /// Where the code begins that is seldom run (in bytes), which may be put somewhere else within 1 MiB,
    pub cold_start: Option<u32>,
    /// and the words (by index) that refer from one side of that to the other.
    pub across: Vec<u32>,
}

/// Where things are, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// In the state: the guest's PC, a multiple of 4 up to 252. The upper half of the [`Location`] is right behind it.
    pub pc: u32,
    /// S0 to S31, a multiple of 4. Up to 132 if it is none of 8: that is how far a double at an odd word is reached.
    pub fp_registers: u32,
    /// N, Z, C and V of FPSCR, in bits 31 to 28 of a word.
    pub fpscr_nzcv: u32,
    /// Eight addresses of the words of a thread, see [`Config::thread_words`].
    pub thread_words: u32,
    /// On the stack: the address of the table of blocks, used without [`Config::entry_table`]: 1 << 16 pairs of a
    /// location and the address of its code, at bits 2 to 17 of the guest's address.
    pub dispatch_table: u32,
    /// On the stack: the address of a byte for each page of the guest. Bit 0: may be read, bit 1: may be written.
    pub page_access: u32,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub layout: Layout,
    /// By opcode 2: which of the words of a thread (MRC p15, 0, Rt, c13, c0) the state says the place of.
    pub thread_words: u8,
    /// An ALU operation that writes the program counter changes to Thumb as BX does. Before ARMv7 it does not, and the
    /// instruction is left to the IR path without this. The C++ core never says which processor it is, so it has this:
    /// they differ for odd addresses only, and `mov pc, lr` is a common return.
    pub alu_interworks: bool,
    /// The program's data is little endian whatever CPSR says.
    pub always_little_endian: bool,
    /// NOP, YIELD and the like are for the IR path, which reports them.
    pub hook_hint_instructions: bool,
    pub count_cycles: bool,
    /// Blocks of another region are jumped to (and those of this one found by others).
    pub link_blocks: bool,
    /// How far behind either end of the guest's address space the host has nothing mapped.
    pub guard_size: u64,
    /// S0 up to this one are in host registers.
    pub pinned_fp_registers: u8,
    pub most_instructions: usize,
    /// There is a table of code by guest address in [`host_reg::ENTRY_TABLE`], and code is in the host's first 4 GiB.
    /// With it go:
    ///
    /// - The registers of [`abi::DIRECT_BASES`] hold what they are for.
    /// - Whether its time is up the program looks at where it goes backwards and where it jumps to an address in a
    ///   register, but not where that is a return or a call (of another function): between two looks it can then only
    ///   go forwards, into functions and back behind where they were called. (A program that makes addresses up is for
    ///   the watchdog of the runtime.)
    /// - C and V are put aside where an instruction that leaves them as they are is made with one of the host that
    ///   does not, and brought back where they are looked at.
    pub entry_table: bool,
    /// Calls and returns of the program's are calls and returns of the host's, where there is an entry table.
    pub host_returns: bool,
    /// Constants are loaded from behind the code and not put together in two steps,
    pub literal_constants: bool,
    /// and those that are used as addresses as the host's.
    pub literal_addresses: bool,
    /// What a block costs in time is taken off with a block before it where that comes to the same.
    pub merge_time: bool,
    /// What is seldom run is put apart from the rest.
    pub cold_apart: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            layout: Layout::default(),
            thread_words: 0,
            alu_interworks: true,
            always_little_endian: false,
            hook_hint_instructions: false,
            count_cycles: true,
            link_blocks: true,
            guard_size: 0,
            pinned_fp_registers: abi::GUEST_FPR_COUNT_DIRECT,
            most_instructions: 512,
            entry_table: true,
            host_returns: true,
            literal_constants: true,
            literal_addresses: true,
            merge_time: true,
            cold_apart: true,
        }
    }
}

/// What the translator asks about the program and the code there is.
pub trait Guest {
    /// `None` where nothing is mapped.
    fn read_code(&self, addr: VAddr) -> Option<u32>;
    /// The word there if nothing ever writes it, so that it may become a part of the code. `None` if loads are not
    /// to be folded. The addresses asked for are multiples of 4.
    fn read_only_word(&self, addr: VAddr) -> Option<u32>;
    /// There is code for a location already.
    fn is_known(&self, location: Location) -> bool;
    /// The instruction there is to look at whether the page is open before its (first) access, as its accesses have
    /// faulted often.
    fn is_checked(&self, pc: VAddr) -> bool;
}

/// What has been translated so far, for a test to show that it was.
#[derive(Debug, Default)]
pub struct Statistics {
    pub regions: AtomicU64,
    pub blocks: AtomicU64,
    pub instructions: AtomicU64,
    pub host_instructions: AtomicU64,
    /// Counted by the runtime.
    pub slow_accesses: AtomicU64,
}
pub static STATISTICS: Statistics = Statistics {
    regions: AtomicU64::new(0),
    blocks: AtomicU64::new(0),
    instructions: AtomicU64::new(0),
    host_instructions: AtomicU64::new(0),
    slow_accesses: AtomicU64::new(0),
};

/// Whether the instruction is one the translator has code for, whatever is around it.
pub fn supports(config: &Config, location: Location, word: u32) -> bool {
    config.is_usable(&decode::decode(location.pc(), word), VectorMode::of(location.fpscr()))
}

/// The code from `entry` on. `None` if its first instruction is one that only the IR path handles.
pub fn translate(config: &Config, guest: &dyn Guest, entry: Location) -> Option<Region> {
    if entry.thumb()
        || entry.single_step()
        || entry.big_endian() && !config.always_little_endian
        || entry.it().0 != 0
        || !entry.pc().0.is_multiple_of(4)
    {
        return None;
    }

    let mut limit = config.most_instructions;
    let (program, mut region) = loop {
        let program = Program::find(config, guest, entry, limit)?;
        if let Ok(region) = emit::emit(config, guest, &program) {
            break (program, region);
        }
        // Something does not reach as far as it would have to
        if limit <= 8 {
            return None;
        }
        limit /= 2;
    };

    for run in program.insts.chunk_by(|a, b| b.pc.0 == a.pc.0.wrapping_add(4)) {
        let (first, last) = (run[0].pc, run[run.len() - 1].pc);
        region.guest_ranges.push((first, VAddr(last.0 | 3)));
        region.guest_code.push((first, VAddr(last.0.wrapping_add(4))));
    }
    region.num_instructions = program.insts.len();
    STATISTICS.regions.fetch_add(1, Relaxed);
    STATISTICS.blocks.fetch_add(program.blocks.len() as u64, Relaxed);
    STATISTICS.instructions.fetch_add(program.insts.len() as u64, Relaxed);
    STATISTICS.host_instructions.fetch_add(region.code.len() as u64, Relaxed);
    Some(region)
}
