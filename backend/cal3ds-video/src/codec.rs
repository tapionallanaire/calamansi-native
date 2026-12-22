// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-codec-packs`: Texture codec (tiled/linear encode and decode) and custom texture packs.
//!
//! Guest texture data to linear pixels and back, by tiles.

use crate::surface::SurfaceParams;
use cal3ds_api::PAddr;

/// `convert` decodes to RGBA8 (or the internal depth layout) instead of the native bytes.
pub fn decode(params: &SurfaceParams, range: std::ops::Range<PAddr>, source: &[u8], dest: &mut [u8], convert: bool) {
    todo!("raster-cache-codec-packs")
}
pub fn encode(params: &SurfaceParams, range: std::ops::Range<PAddr>, source: &[u8], dest: &mut [u8], convert: bool) {
    todo!("raster-cache-codec-packs")
}
/// To ETC2/EAC blocks that the host samples itself.
pub fn transcode_etc1(params: &SurfaceParams, source: &[u8], dest: &mut [u8]) {
    todo!("raster-cache-codec-packs")
}
/// Levels that a texture of this size may have.
pub fn mip_levels(width: u32, height: u32, max_level: u32) -> u32 {
    todo!("raster-cache-codec-packs")
}
pub fn texture_size(width: u32, height: u32, bits: u32, max_level: u32) -> u32 {
    todo!("raster-cache-codec-packs")
}
