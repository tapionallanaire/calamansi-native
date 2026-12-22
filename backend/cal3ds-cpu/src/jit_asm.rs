// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-decode-asm`: arm64 JIT foundation: ARM decoder, assembler, register map, location descriptors.
//!
//! A64 encoder, ARM and Thumb operand decoding for the direct translator, and the location descriptor
//! that names a block. Start from `jit_a64.rs` and `aot_arm.rs` of calamansi-3ds-rs (encoders and tests).

use cal3ds_api::VAddr;

/// Names a translated block: PC, Thumb, the FPSCR modes and the IT state that the code depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Location(pub u64);

impl Location {
    pub fn new(pc: VAddr, cpsr: u32, fpscr: u32) -> Self {
        todo!("arm-jit-decode-asm")
    }
    pub fn pc(self) -> VAddr {
        todo!("arm-jit-decode-asm")
    }
    pub fn thumb(self) -> bool {
        todo!("arm-jit-decode-asm")
    }
}

/// Registers with a fixed meaning in translated code. `jit_runtime` sets them up.
pub mod host_reg {
    /// `*mut CpuState`.
    pub const STATE: u8 = 28;
    /// Base of the 4 GiB view, or the page table without one.
    pub const MEMORY: u8 = 27;
    /// Ticks left.
    pub const TICKS: u8 = 26;
    /// NZCV of the guest while host code needs the flags.
    pub const NZCV: u8 = 25;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(pub u32);

/// Writes A64 words. Branches to labels are fixed up when the label is bound.
#[derive(Default)]
pub struct Assembler {
    pub code: Vec<u32>,
}

impl Assembler {
    pub fn new_label(&mut self) -> Label {
        todo!("arm-jit-decode-asm")
    }
    pub fn bind(&mut self, label: Label) {
        todo!("arm-jit-decode-asm")
    }
    pub fn branch(&mut self, label: Label) {
        todo!("arm-jit-decode-asm")
    }
    pub fn load_constant(&mut self, register: u8, value: u64) {
        todo!("arm-jit-decode-asm")
    }
    pub fn word(&mut self, instruction: u32) {
        self.code.push(instruction);
    }
}
