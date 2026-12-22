// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: PicaCore: command processor, draws, GPU timing, list hand-over to a decoder thread, save state.
//!
//! Texture and shader dumps for the debugger (`pica_debug`).

use crate::core::PicaState;
use cal3ds_mem::GuestMemory;
use std::path::Path;

/// The shader binary (SHBIN) of the running program.
pub fn dump_shader(path: &Path, pica: &PicaState) -> std::io::Result<()> {
    todo!("pica-core")
}
/// The textures of the current draw as RGBA.
pub fn dump_textures(memory: &GuestMemory, pica: &PicaState) -> Vec<(u32, u32, Vec<u8>)> {
    todo!("pica-core")
}
