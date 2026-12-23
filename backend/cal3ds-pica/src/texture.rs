// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: Software renderer, blitter and texture decoding.
//!
//! Texture formats of the PICA, read texel by texel (`texture_decode.cpp`, `etc1.cpp`).
//!
//! What lies past the end of the data is 0: a game chooses sizes and addresses.

use crate::accelerated::morton;
use crate::regs::{PixelFormat, TextureFormat, TextureType, TexturingRegs};
use cal3ds_api::PAddr;
use cal3ds_common::math::color;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureInfo {
    pub addr: PAddr,
    pub width: u32,
    pub height: u32,
    /// Bytes from one row of tiles to the next.
    pub stride: i32,
    /// Format as in the register.
    pub format: u32,
    pub is_shadow_source: bool,
}
impl TextureInfo {
    pub fn of_unit(regs: &TexturingRegs, unit: usize) -> Self {
        let texture = regs.textures()[unit];
        let format = texture.format.0;
        let width = texture.config.width();
        Self {
            addr: texture.config.physical_address(),
            width,
            height: texture.config.height(),
            stride: tile_size(format) as i32 * (width / 8) as i32,
            format,
            is_shadow_source: matches!(
                texture.config.texture_type(),
                TextureType::SHADOW_2D | TextureType::SHADOW_CUBE
            ),
        }
    }
}

/// Bytes of an 8x8 tile. 0 for a format that is not known.
pub fn tile_size(format: u32) -> usize {
    match TextureFormat(format) {
        // Four subtiles of 4x4.
        TextureFormat::ETC1 => 4 * 8,
        TextureFormat::ETC1A4 => 4 * 16,
        TextureFormat(..14) => TextureFormat(format).nibbles_per_pixel() as usize * 64 / 2,
        _ => 0,
    }
}

/// `x` and `y` in the texture, counted from the start of the data: textures are upside down in memory.
///
/// `no_alpha` is for debuggers, to see the colour of what is transparent: alpha is 255 then, and formats of alpha only
/// show it as colour.
pub fn lookup(source: &[u8], x: u32, y: u32, info: &TextureInfo, no_alpha: bool) -> [u8; 4] {
    lookup_in(source, x, y, info, no_alpha)
}
/// `x` and `y` below 8.
pub fn lookup_in_tile(tile: &[u8], x: u32, y: u32, info: &TextureInfo, no_alpha: bool) -> [u8; 4] {
    texel(tile, 0, x, y, info.format, no_alpha)
}

/// Memory that textures are read from.
pub(crate) trait Source {
    /// 0 where there is nothing.
    fn bytes<const N: usize>(&self, at: usize) -> [u8; N];
}
impl Source for [u8] {
    fn bytes<const N: usize>(&self, at: usize) -> [u8; N] {
        self.get(at..).and_then(|rest| rest.first_chunk()).copied().unwrap_or([0; N])
    }
}

pub(crate) fn lookup_in(
    source: &(impl Source + ?Sized),
    x: u32,
    y: u32,
    info: &TextureInfo,
    no_alpha: bool,
) -> [u8; 4] {
    let row = i64::from(y / 8) * i64::from(info.stride);
    let tile = row + i64::from(x / 8) * tile_size(info.format) as i64;
    texel(source, tile as usize, x % 8, y % 8, info.format, no_alpha)
}

/// Pixel of a screen, transfer or render target.
pub(crate) fn load_pixel(source: &(impl Source + ?Sized), at: usize, format: PixelFormat) -> [u8; 4] {
    match format {
        PixelFormat::RGBA8 => color::decode_rgba8(source.bytes(at)),
        PixelFormat::RGB8 => color::decode_rgb8(source.bytes(at)),
        PixelFormat::RGB565 => color::decode_rgb565(u16::from_le_bytes(source.bytes(at))),
        PixelFormat::RGB5A1 => color::decode_rgb5a1(u16::from_le_bytes(source.bytes(at))),
        PixelFormat::RGBA4 => color::decode_rgba4(u16::from_le_bytes(source.bytes(at))),
        _ => [0; 4],
    }
}

fn texel(source: &(impl Source + ?Sized), tile: usize, x: u32, y: u32, format: u32, no_alpha: bool) -> [u8; 4] {
    debug_assert!(x < 8 && y < 8);
    let index = morton(x, y) as usize;
    let at = |bytes: usize| tile.wrapping_add(index * bytes);
    let pixel = |bytes, format| load_pixel(source, at(bytes), format);
    let nibble = || {
        let [pair] = source.bytes(tile.wrapping_add(index / 2));
        color::expand_4(if index.is_multiple_of(2) { pair & 0xF } else { pair >> 4 })
    };
    let rgba = match TextureFormat(format) {
        TextureFormat::RGBA8 => pixel(4, PixelFormat::RGBA8),
        TextureFormat::RGB8 => pixel(3, PixelFormat::RGB8),
        TextureFormat::RGB5A1 => pixel(2, PixelFormat::RGB5A1),
        TextureFormat::RGB565 => pixel(2, PixelFormat::RGB565),
        TextureFormat::RGBA4 => pixel(2, PixelFormat::RGBA4),
        TextureFormat::RG8 => color::decode_rg8(source.bytes(at(2))),
        TextureFormat::I8 => color::decode_i8(source.bytes::<1>(at(1))[0]),
        TextureFormat::I4 => color::decode_i8(nibble()),
        // Without alpha: intensity as red, alpha as green.
        TextureFormat::IA8 => match color::decode_ia8(source.bytes(at(2))) {
            [i, .., a] if no_alpha => [i, a, 0, 255],
            rgba => rgba,
        },
        TextureFormat::IA4 => match color::decode_ia4(source.bytes::<1>(at(1))[0]) {
            [i, .., a] if no_alpha => [i, a, 0, 255],
            rgba => rgba,
        },
        TextureFormat::A8 | TextureFormat::A4 => {
            let a = if format == TextureFormat::A8.0 { source.bytes::<1>(at(1))[0] } else { nibble() };
            if no_alpha { [a, a, a, 255] } else { [0, 0, 0, a] }
        }
        TextureFormat::ETC1 | TextureFormat::ETC1A4 => {
            let subtile = (x / 4 + y / 4 * 2) as usize;
            let (x, y) = (x % 4, y % 4);
            let (block, alpha) = if format == TextureFormat::ETC1A4.0 {
                let at = tile.wrapping_add(subtile * 16);
                let alpha = u64::from_le_bytes(source.bytes(at)) >> (4 * (x * 4 + y)) & 0xF;
                (at.wrapping_add(8), color::expand_4(alpha as u8))
            } else {
                (tile.wrapping_add(subtile * 8), 255)
            };
            let [r, g, b] = etc1(u64::from_le_bytes(source.bytes(block)), x, y);
            [r, g, b, alpha]
        }
        _ => {
            crate::software::error_once!("Unknown texture format: {format:#x}");
            return [0; 4];
        }
    };
    let [r, g, b, a] = rgba;
    [r, g, b, if no_alpha { 255 } else { a }]
}

/// A 4x4 block of ETC1, x and y in it.
pub fn etc1(block: u64, x: u32, y: u32) -> [u8; 3] {
    const MODIFIERS: [[i32; 2]; 8] = [[2, 8], [5, 17], [9, 29], [13, 42], [18, 60], [24, 80], [33, 106], [47, 183]];
    let bits = |from: u32, len: u32| (block >> from) as u32 & ((1 << len) - 1);

    let texel = 4 * x + y;
    let flip = bits(32, 1) != 0;
    // Each half of the block has a base colour and a table.
    let second = if flip { y } else { x } >= 2;
    // Fields of red, green and blue.
    let base = [56, 48, 40].map(|component| {
        if bits(33, 1) != 0 {
            let delta = (bits(component, 3) as i32) << 29 >> 29;
            // A sum out of range gives what the shifts make of its low 8 bits, as in the C++.
            color::expand_5((bits(component + 3, 5) as i32 + if second { delta } else { 0 }) as u8)
        } else {
            color::expand_4(bits(if second { component } else { component + 4 }, 4) as u8)
        }
    });
    let table = MODIFIERS[bits(if second { 34 } else { 37 }, 3) as usize];
    let modifier = table[bits(texel, 1) as usize];
    let modifier = if bits(16 + texel, 1) != 0 { -modifier } else { modifier };
    base.map(|c| (i32::from(c) + modifier).clamp(0, 255) as u8)
}

#[cfg(test)]
mod tests;
