// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-apt-ipc`: APT:A/S/U and NS:C/S commands, shared font, BCFNT.
//!
//! The shared font: finds it in the console's files and moves its pointers to where the guest maps it.

/// Decompresses a shared font of the NAND into the layout of the shared memory block.
pub fn unpack(romfs_file: &[u8]) -> Option<Vec<u8>> {
    todo!("svc-a-apt-ipc")
}
/// Adds `to - from` to every pointer of the font.
pub fn relocate(font: &mut [u8], from: u32, to: u32) {
    todo!("svc-a-apt-ipc")
}
