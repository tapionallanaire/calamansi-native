// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-boot-mods-plugins`: Bundled game mods, boot-code restore after state load, 3GX plugin loader.
//!
//! A state holds the code of the title as it was patched then. After a load this puts the patches of now into it.

use cal3ds_kernel::Machine;

/// Where a segment is in the code file and in the address space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Segment {
    pub offset: usize,
    pub address: u32,
    pub size: u32,
}

/// What the loader kept from the start of the title. An extension of the machine.
pub struct BootCode {
    pub program_id: u64,
    /// Text, read-only data, data.
    pub segments: [Segment; 3],
    pub patched: Vec<u8>,
    pub original: Vec<u8>,
    pub own_data_size: u32,
    pub patch: String,
    /// Offset and length of what the patches wrote.
    pub written: Vec<(u32, u32)>,
}

/// Offset and length of each record of an IPS patch.
pub fn ips_stretches(ips: &[u8]) -> Vec<(u32, u32)> {
    todo!("fs-boot-mods-plugins")
}
/// After a state was loaded: replaces the code, and changes the values that a mod had written at runtime.
pub fn restore(m: &mut Machine) {
    todo!("fs-boot-mods-plugins")
}
