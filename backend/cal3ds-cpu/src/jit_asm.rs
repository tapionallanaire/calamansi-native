// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-decode-asm`: arm64 JIT foundation: ARM decoder, assembler, register map, location descriptors.
//!
//! What the JIT units share. Ported from the fork of dynarmic (0BSD) that azahar-rf uses:
//!
//! - [`Location`] names a block; [`Psr`], [`Fpscr`] and [`ItState`] take the registers behind it apart.
//! - [`decode`] says what an ARM instruction is to the direct translator.
//! - [`Assembler`] writes A64.
//! - [`host_reg`] and [`abi`] say what each host register holds in translated code.
//! - [`GuestCodeBuckets`] tells which blocks were made from which guest memory.

pub mod abi;
pub mod assembler;
pub mod buckets;
pub mod decode;
pub mod location;
pub mod psr;

pub use assembler::{Assembler, Label};
pub use buckets::GuestCodeBuckets;
pub use location::Location;
pub use psr::{Fpscr, ItState, Psr};

/// Registers with a fixed meaning in translated code. `jit_runtime` sets them up. Those of the guest's
/// registers are in [`abi`].
pub mod host_reg {
    /// The state that translated code works on. `jit_runtime` keeps it, and copies `CpuState` in and out: behind the PC
    /// is the upper half of the [`Location`](super::Location), where `CpuState` has CPSR.
    pub const STATE: u8 = 28;
    /// Address of the word that asks for a halt. Where there is an entry table that address is on the stack, and this
    /// is `jit_direct::FLAGS_ASIDE`.
    pub const HALT: u8 = 27;
    /// Ticks left.
    pub const TICKS: u8 = 26;
    /// Base of the 4 GiB view.
    pub const MEMORY: u8 = 25;
    /// The entry table, where blocks find each other through one; the page table otherwise.
    pub const ENTRY_TABLE: u8 = 24;
    /// NZCV of the guest, in bits 31 to 28, while code needs the host's flags for something else.
    /// Only between the uses of it as a base: see [`super::abi::DIRECT_BASES`].
    pub const NZCV: u8 = 6;
    /// Free for any emitter within one instruction. The last is the link register.
    pub const SCRATCH: [u8; 3] = [16, 17, 30];
}
