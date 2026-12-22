// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `kernel-mii-romfs`: Mii data structures and in-memory RomFS lookup.
//!
//! One file of a RomFS in memory (`core/hle/romfs.cpp`), for services that read shared resources.

/// `path` from the root, by component.
pub fn find<'a>(romfs: &'a [u8], path: &[&str]) -> Option<&'a [u8]> {
    todo!("kernel-mii-romfs")
}
