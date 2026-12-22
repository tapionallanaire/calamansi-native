// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-boot-mods-plugins`: Bundled game mods, boot-code restore after state load, 3GX plugin loader.
//!
//! Loads a 3GX plugin into a process that is about to run, for `plgldr`.

use cal3ds_api::ObjId;
use cal3ds_fs::LoadResult;
use cal3ds_kernel::Machine;

use crate::plgldr::PluginContext;

pub const EXE_ADDRESS: u32 = 0x0700_0000;
pub const HEAP_ADDRESS: u32 = 0x0600_0000;

/// Maps the plugin and its bootloader, and sets the entry point of the process.
pub fn load(m: &mut Machine, context: &mut PluginContext, process: ObjId) -> LoadResult<()> {
    todo!("fs-boot-mods-plugins")
}
