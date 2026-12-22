// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-romfs-layered-patch`: RomFS reader with page cache, IVFC archive, LayeredFS, IPS and BPS patches.
//!
//! IPS and BPS patches.

/// Applies in place and returns the changed ranges (offset, length). `None` if the patch is damaged.
pub fn apply_ips(patch: &[u8], target: &mut Vec<u8>) -> Option<Vec<(u32, u32)>> {
    todo!("fs-romfs-layered-patch")
}
/// Checks the checksums of source, target and patch.
pub fn apply_bps(patch: &[u8], target: &mut Vec<u8>) -> bool {
    todo!("fs-romfs-layered-patch")
}
