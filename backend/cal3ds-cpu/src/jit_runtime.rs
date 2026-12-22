// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-runtime`: arm64 JIT runtime: code memory, dispatcher, entry tables, invalidation, fault handling, watchdog.
//!
//! Code memory, block lookup and linking, entry and exit stubs, fastmem faults.

use crate::RunContext;
use crate::jit_asm::Location;
use crate::jit_direct::{self, Guest, Region};
use cal3ds_api::{CpuState, Halt, VAddr};
use cal3ds_mem::AddressSpace;

/// What a translator may assume about the run.
pub struct TranslateContext<'a> {
    /// For the direct translator. The IR path goes by the same layout, pinned registers and entry table.
    pub config: &'a jit_direct::Config,
    /// The guest's code, words that nothing writes (loads of them may be folded into the code), and what the runtime
    /// knows: which code there is, and which accesses look before they are made because they faulted often.
    pub guest: &'a dyn Guest,
    pub space: &'a AddressSpace,
    /// Loads and stores go through the 4 GiB view; faults end in the slow path.
    pub fastmem: bool,
}

/// A branch out of a block to one that may be linked later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    /// Byte offset of the branch in the block.
    pub offset: u32,
    pub target: Location,
}

/// Code that is not placed yet.
#[derive(Clone, Debug)]
pub enum Translated {
    /// Of `jit_direct::translate`, or kept from an earlier translation. It has several entries.
    Direct(Region),
    /// What the direct translator gives `None` for: Thumb, and instructions it leaves out.
    Ir(Block),
}

/// Code of one block from `jit_ops`. `arm-jit-runtime` adds how it calls out (the `LinkTarget`s of `emit_arm64.h` for SVCs,
/// exceptions and slow accesses), as it writes what is called.
#[derive(Clone, Debug, Default)]
pub struct Block {
    pub code: Vec<u32>,
    pub links: Vec<Link>,
    /// Byte offsets of fastmem accesses and of the slow path for each.
    pub fastmem: Vec<(u32, u32)>,
    /// Guest ranges the block was made from.
    pub guest: Vec<(VAddr, u32)>,
}

/// One code cache. Several cores may share it.
pub struct JitRuntime {
    _private: (),
}

impl JitRuntime {
    /// `None` if the host is not arm64 or gives no executable memory.
    pub fn new(code_bytes: usize) -> Option<Self> {
        todo!("arm-jit-runtime")
    }
    /// All entries of a region that have no code yet get it. Its `read_only_words` are watched like code: a write to one of
    /// them drops the region.
    pub fn insert(&mut self, location: Location, code: Translated) {
        todo!("arm-jit-runtime")
    }
    pub fn contains(&self, location: Location) -> bool {
        todo!("arm-jit-runtime")
    }
    pub fn invalidate(&mut self, addr: VAddr, len: u32) {
        todo!("arm-jit-runtime")
    }
    pub fn clear(&mut self) {
        todo!("arm-jit-runtime")
    }
    /// Runs until a halt. `translate` is called for a block that is missing.
    pub fn run(
        &mut self,
        state: &mut CpuState,
        cx: &mut RunContext<'_>,
        translate: &mut dyn FnMut(&TranslateContext<'_>, Location) -> Translated,
    ) -> Halt {
        todo!("arm-jit-runtime")
    }
}
