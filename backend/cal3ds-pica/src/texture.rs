// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: Software renderer, blitter and texture decoding.
//!
//! Texture formats of the PICA, read texel by texel.

use crate::regs::TexturingRegs;
use cal3ds_api::PAddr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureInfo {
    pub addr: PAddr,
    pub width: u32,
    pub height: u32,
    pub stride: i32,
    /// Format as in the register.
    pub format: u32,
    pub is_shadow_source: bool,
}
impl TextureInfo {
    pub fn of_unit(regs: &TexturingRegs, unit: usize) -> Self {
        todo!("pica-software-renderer")
    }
}
/// Bytes of an 8x8 tile.
pub fn tile_size(format: u32) -> usize {
    todo!("pica-software-renderer")
}
pub fn lookup(source: &[u8], x: u32, y: u32, info: &TextureInfo, no_alpha: bool) -> [u8; 4] {
    todo!("pica-software-renderer")
}
pub fn lookup_in_tile(tile: &[u8], x: u32, y: u32, info: &TextureInfo, no_alpha: bool) -> [u8; 4] {
    todo!("pica-software-renderer")
}
/// A 4x4 block of ETC1, x and y in it.
pub fn etc1(block: u64, x: u32, y: u32) -> [u8; 3] {
    todo!("pica-software-renderer")
}
