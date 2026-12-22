// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-codec-packs`: Texture codec (tiled/linear encode and decode) and custom texture packs.
//!
//! Guest texture data to linear pixels and back, by tiles.
//!
//! A guest texture is made of tiles of 8x8 pixels, which come row by row from the top of the picture. In the host's
//! pictures the bottom row is first, so that texture coordinates need not be turned over in the shaders: row `y` of a
//! tile lands on row `7 - y` of its place.
//!
//! Everything is converted in rows of eight pixels, by the vectors of `rows` where the C++ has them and pixel by pixel
//! elsewhere.

mod rows;

use crate::surface::{PixelFormat, SurfaceParams};
use cal3ds_api::PAddr;
use cal3ds_common::math::color;
use rows::Row;
use std::ops::Range;

/// Where the pairs of a tile's pixels, row by row, are in its memory. Two pixels beside each other, the first of them at
/// an even x, are always neighbours there.
const PAIRS: [u8; 32] = {
    let (rows, columns) = ([0, 1, 4, 5, 16, 17, 20, 21], [0, 2, 8, 10]);
    let mut pairs = [0; 32];
    let mut at = 0;
    while at < 32 {
        pairs[at] = rows[at / 4] + columns[at % 4];
        at += 1;
    }
    pairs
};

/// The part of a tiled picture that is worked on. Offsets are bytes from its first tile.
struct Tiles {
    width: u32,
    height: u32,
    start: u32,
    end: u32,
}
impl Tiles {
    fn new(params: &SurfaceParams, range: &Range<PAddr>) -> Self {
        let offset = |addr: PAddr| addr.0.wrapping_sub(params.addr.0);
        Self { width: params.width, height: params.height, start: offset(range.start), end: offset(range.end) }
    }

    /// Calls `visit` for each tile that the range touches, with the offset of the tile and the pixels it takes in the
    /// linear picture: from the first of its bottom row to the last of its top row.
    ///
    /// Sizes can come from registers of the game. Those that make no sense give a range that lies outside of the picture.
    fn each(&self, tile_bytes: u32, mut visit: impl FnMut(u32, Range<usize>)) {
        let Self { width, height, start, end } = *self;
        if width < 8 || height < 8 {
            return;
        }
        let first = start / tile_bytes;
        let mut x = first.wrapping_mul(64) % width.wrapping_mul(8).max(1) / 8;
        let mut y = first.wrapping_mul(64) / width.wrapping_mul(8).max(1) * 8;
        let mut pixel = (height - 8).wrapping_sub(y).wrapping_mul(width).wrapping_add(x);
        for offset in (first * tile_bytes..end).step_by(tile_bytes as usize) {
            visit(offset, pixel as usize..pixel as usize + 7 * width as usize + 8);
            pixel = pixel.wrapping_add(8);
            x = (x + 8) % width;
            if x == 0 {
                y = (y + 8) % height;
                if y == 0 {
                    return;
                }
                pixel = pixel.wrapping_sub(width.wrapping_mul(9));
            }
        }
    }

    /// `source` begins with the first tile. `G` and `N` split a tile into what `decode` reads it by: pixels, bytes of two
    /// pixels, or blocks.
    fn decode<const G: usize, const N: usize, const H: usize>(
        &self,
        source: &[u8],
        dest: &mut [u8],
        decode: impl Fn(&[[u8; G]; N], AreaMut<'_, H>),
    ) {
        let tile_bytes = (G * N) as u32;
        assert!(
            self.start.is_multiple_of(tile_bytes) && self.end.is_multiple_of(tile_bytes),
            "only whole tiles can be decoded"
        );
        let mut tiles = source.as_chunks::<G>().0.as_chunks::<N>().0.iter();
        let dest = dest.as_chunks_mut::<H>().0;
        self.each(tile_bytes, |_, pixels| {
            if let (Some(tile), Some(area)) = (tiles.next(), dest.get_mut(pixels)) {
                decode(tile, AreaMut { area, width: self.width as usize });
            }
        });
    }

    /// `source` is the whole picture, `dest` only the range, which may begin and end inside of a tile.
    fn encode<const H: usize, const G: usize, const N: usize>(
        &self,
        source: &[u8],
        dest: &mut [u8],
        encode: impl Fn(Area<'_, H>, &mut [[u8; G]; N]),
    ) {
        let source = source.as_chunks::<H>().0;
        // What lies behind the range is not of this picture, or not to be written back.
        let len = dest.len().min(self.end.saturating_sub(self.start) as usize);
        let dest = &mut dest[..len];
        self.each((G * N) as u32, |offset, pixels| {
            let Some(area) = source.get(pixels) else { return };
            let rows = Area { area, width: self.width as usize };
            let skipped = self.start.saturating_sub(offset) as usize;
            let dest = dest.get_mut((offset + skipped as u32 - self.start) as usize..).unwrap_or_default();
            if skipped == 0
                && let [tile, ..] = dest.as_chunks_mut().0.as_chunks_mut().0
            {
                return encode(rows, tile);
            }
            let mut tile = [[0; G]; N];
            encode(rows, &mut tile);
            copy_what_fits(&tile.as_flattened()[skipped..], dest);
        });
    }
}

/// Where the pixels of a tile are in a linear picture. Row 0 is the top row of the tile, the last one in memory.
struct Area<'a, const H: usize> {
    area: &'a [[u8; H]],
    width: usize,
}
impl<const H: usize> Area<'_, H> {
    #[inline(always)]
    fn row(&self, y: usize) -> &Row<H> {
        self.area[(7 - y) * self.width..].first_chunk().expect("the area ends with the top row")
    }
}
struct AreaMut<'a, const H: usize> {
    area: &'a mut [[u8; H]],
    width: usize,
}
impl<const H: usize> AreaMut<'_, H> {
    #[inline(always)]
    fn row(&mut self, y: usize) -> &mut Row<H> {
        self.area[(7 - y) * self.width..].first_chunk_mut().expect("the area ends with the top row")
    }
}

fn copy_what_fits(source: &[u8], dest: &mut [u8]) {
    let len = source.len().min(dest.len());
    dest[..len].copy_from_slice(&source[..len]);
}
/// A linear run of pixels. What does not fill eight of them is converted with zeros behind it.
fn convert_all<const A: usize, const B: usize>(source: &[u8], dest: &mut [u8], convert: impl Fn(Row<A>) -> Row<B>) {
    let (source, _) = source.as_chunks::<A>();
    let (dest, _) = dest.as_chunks_mut::<B>();
    let count = source.len().min(dest.len());
    let (rows, rest) = source[..count].as_chunks::<8>();
    let (to_rows, to_rest) = dest[..count].as_chunks_mut::<8>();
    for (to, from) in to_rows.iter_mut().zip(rows) {
        *to = convert(*from);
    }
    let mut last = [[0; A]; 8];
    last[..rest.len()].copy_from_slice(rest);
    to_rest.copy_from_slice(&convert(last)[..rest.len()]);
}

/// Row `y` of a tile.
#[inline(always)]
fn gather<const G: usize>(tile: &[[u8; G]; 64], y: usize) -> Row<G> {
    let pairs = tile.as_chunks::<2>().0;
    let mut row = [[0; G]; 8];
    for (k, to) in row.as_chunks_mut().0.iter_mut().enumerate() {
        *to = pairs[PAIRS[y * 4 + k] as usize];
    }
    row
}
#[inline(always)]
fn scatter<const G: usize>(row: &Row<G>, tile: &mut [[u8; G]; 64], y: usize) {
    let pairs = tile.as_chunks_mut::<2>().0;
    for (k, from) in row.as_chunks().0.iter().enumerate() {
        pairs[PAIRS[y * 4 + k] as usize] = *from;
    }
}
/// Decodes and encodes a tile by its rows.
fn decode_tile<const G: usize, const H: usize>(
    convert: impl Fn(Row<G>) -> Row<H>,
) -> impl Fn(&[[u8; G]; 64], AreaMut<'_, H>) {
    move |tile, mut area| {
        for y in 0..8 {
            *area.row(y) = convert(gather(tile, y));
        }
    }
}
fn encode_tile<const H: usize, const G: usize>(
    convert: impl Fn(Row<H>) -> Row<G>,
) -> impl Fn(Area<'_, H>, &mut [[u8; G]; 64]) {
    move |area, tile| {
        for y in 0..8 {
            scatter(&convert(*area.row(y)), tile, y);
        }
    }
}

/// The same with two pixels in a byte, the first one in its lower half.
fn decode_nibbles(convert: impl Fn(Row<1>) -> Row<4>) -> impl Fn(&[[u8; 1]; 32], AreaMut<'_, 4>) {
    move |tile, mut area| {
        for (y, row) in rows::expand_nibble_tile(tile).into_iter().enumerate() {
            *area.row(y) = convert(row);
        }
    }
}
fn encode_nibbles(convert: impl Fn([u8; 4]) -> u8) -> impl Fn(Area<'_, 4>, &mut [[u8; 1]; 32]) {
    move |area, tile| {
        for (y, places) in PAIRS.as_chunks::<4>().0.iter().enumerate() {
            for (&[first, second], &at) in area.row(y).as_chunks().0.iter().zip(places) {
                tile[at as usize] = [convert(second) & 0xF0 | convert(first) >> 4];
            }
        }
    }
}

/// Four blocks of 4x4 pixels: top left, top right, bottom left, bottom right. With `G` of 16 each has its alpha in front.
fn decode_etc1_tile<const G: usize>(tile: &[[u8; G]; 4], mut area: AreaMut<'_, 4>) {
    for (i, block) in tile.iter().enumerate() {
        let words = block.as_chunks::<8>().0;
        let alpha = (G == 16).then(|| words[0]);
        decode_etc1_block(u64::from_le_bytes(words[G / 8 - 1]), alpha, |y, pixels| {
            area.row(i / 2 * 4 + y).as_chunks_mut().0[i % 2] = pixels;
        });
    }
}

/// Gives the rows of the block from its top. The header is read once for all 16 pixels.
#[inline(always)]
fn decode_etc1_block(block: u64, alpha: Option<[u8; 8]>, mut put: impl FnMut(usize, [[u8; 4]; 4])) {
    let bits = |shift: u32, count: u32| (block >> shift) as u32 & ((1 << count) - 1);
    let flip = bits(32, 1) != 0;
    let differential = bits(33, 1) != 0;

    let opaque = if alpha.is_some() { 0 } else { 0xFF };
    let mut halves = [[0, 0, 0, opaque]; 2];
    for (channel, shift) in [56, 48, 40].into_iter().enumerate() {
        let (first, second) = if differential {
            let value = bits(shift + 3, 5) as u8;
            let delta = (bits(shift, 3) as u8) << 5;
            // A sum outside of the five bits is not defined by ETC1, and is taken as it comes.
            (color::expand_5(value), color::expand_5(value.wrapping_add_signed(delta as i8 >> 5)))
        } else {
            (color::expand_4(bits(shift + 4, 4) as u8), color::expand_4(bits(shift, 4) as u8))
        };
        halves[0][channel] = first;
        halves[1][channel] = second;
    }
    let palette =
        [rows::etc1_palette(halves[0], bits(37, 3) as usize), rows::etc1_palette(halves[1], bits(34, 3) as usize)];
    let palette = palette.as_flattened();
    let alpha = alpha.map(rows::expand_alpha);

    // The pixels go down the columns, so a row has every fourth bit. Three bits for each pixel: index and half.
    let (low, high) = (bits(0, 16), bits(16, 16));
    for y in 0..4 {
        let half = match flip {
            true if y >= 2 => 0x4444,
            true => 0,
            false => 0x4400,
        };
        let indices = (low >> y & 0x1111) | (high >> y & 0x1111) << 1 | half;
        put(
            y,
            std::array::from_fn(|x| {
                let mut pixel = palette[(indices >> (4 * x)) as usize & 7];
                if let Some(alpha) = &alpha {
                    pixel[3] = alpha[4 * x + y];
                }
                pixel
            }),
        );
    }
}

/// A conversion of one pixel for a row of them.
#[inline(always)]
fn each<const A: usize, const B: usize>(convert: impl Fn([u8; A]) -> [u8; B]) -> impl Fn(Row<A>) -> Row<B> {
    move |row| row.map(&convert)
}

fn encode_rgb565(pixel: [u8; 4]) -> [u8; 2] {
    color::encode_rgb565(pixel).to_le_bytes()
}
fn encode_rgb5a1(pixel: [u8; 4]) -> [u8; 2] {
    color::encode_rgb5a1(pixel).to_le_bytes()
}
fn encode_rgba4(pixel: [u8; 4]) -> [u8; 2] {
    color::encode_rgba4(pixel).to_le_bytes()
}
fn decode_d24_to_float(depth: [u8; 3]) -> [u8; 4] {
    (color::decode_d24(depth) as f32 / 16_777_215.0).to_le_bytes()
}
fn encode_d24_from_float(depth: [u8; 4]) -> [u8; 3] {
    color::encode_d24((f32::from_le_bytes(depth) * 16_777_215.0) as u32)
}

/// `run` with its arguments and the function that converts a pixel of a format to RGBA8 or to depth as a float.
macro_rules! with_converting_decoder {
    ($format:expr, |$convert:ident| $run:expr, $otherwise:expr) => {
        match $format {
            PixelFormat::Rgba8 => {
                let $convert = rows::swap_rgba8;
                $run
            }
            PixelFormat::Rgb8 => {
                let $convert = rows::decode_rgb8;
                $run
            }
            PixelFormat::Rgb5A1 => {
                let $convert = rows::decode_rgb5a1;
                $run
            }
            PixelFormat::Rgb565 => {
                let $convert = rows::decode_rgb565;
                $run
            }
            PixelFormat::Rgba4 => {
                let $convert = rows::decode_rgba4;
                $run
            }
            PixelFormat::D16 => {
                let $convert = each(|[low, high]: [u8; 2]| [low, high, 0, 0]);
                $run
            }
            PixelFormat::D24 => {
                let $convert = each(decode_d24_to_float);
                $run
            }
            _ => $otherwise,
        }
    };
}
macro_rules! with_converting_encoder {
    ($format:expr, |$convert:ident| $run:expr, $otherwise:expr) => {
        match $format {
            PixelFormat::Rgba8 => {
                let $convert = rows::swap_rgba8;
                $run
            }
            PixelFormat::Rgb8 => {
                let $convert = rows::encode_rgb8;
                $run
            }
            PixelFormat::Rgb5A1 => {
                let $convert = each(encode_rgb5a1);
                $run
            }
            PixelFormat::Rgb565 => {
                let $convert = each(encode_rgb565);
                $run
            }
            PixelFormat::Rgba4 => {
                let $convert = each(encode_rgba4);
                $run
            }
            PixelFormat::D16 => {
                let $convert = each(|[low, high, ..]: [u8; 4]| [low, high]);
                $run
            }
            PixelFormat::D24 => {
                let $convert = each(encode_d24_from_float);
                $run
            }
            _ => $otherwise,
        }
    };
}

/// Formats that render targets and screens have. The others are only textures, and those are always tiled.
fn may_be_linear(format: PixelFormat) -> bool {
    use PixelFormat::*;
    matches!(format, Rgba8 | Rgb8 | Rgb5A1 | Rgb565 | Rgba4 | D16 | D24 | D24S8)
}
fn unsupported(what: &str, params: &SurfaceParams, convert: bool) {
    log::error!(
        "Unimplemented texture {what} for pixel format = {:?}, tiled = {}, converted = {convert}",
        params.format,
        params.is_tiled
    );
}

/// Guest data to linear pixels. `source` begins at `range.start`; a tiled range is of whole tiles.
///
/// `convert` decodes to RGBA8 (or depth to a float) instead of the native bytes. Formats that are only textures come out
/// as RGBA8 without it and are not decoded with it, nor is D24S8: that is taken apart on the GPU. What a format leaves
/// of the 4 bytes of its host pixel (D24, converted D16) becomes 0.
pub fn decode(params: &SurfaceParams, range: Range<PAddr>, source: &[u8], dest: &mut [u8], convert: bool) {
    if !params.is_tiled {
        if !may_be_linear(params.format) {
            return unsupported("decode", params, convert);
        }
        if !convert {
            return copy_what_fits(source, dest);
        }
        return with_converting_decoder!(
            params.format,
            |pixel| convert_all(source, dest, pixel),
            unsupported("decode", params, convert)
        );
    }

    let tiles = Tiles::new(params, &range);
    if convert {
        return with_converting_decoder!(
            params.format,
            |pixel| tiles.decode(source, dest, decode_tile(pixel)),
            unsupported("decode", params, convert)
        );
    }
    match params.format {
        PixelFormat::Rgba8 => tiles.decode(source, dest, decode_tile(|row: Row<4>| row)),
        PixelFormat::Rgb8 => tiles.decode(source, dest, decode_tile(|row: Row<3>| row)),
        PixelFormat::Rgb5A1 | PixelFormat::Rgb565 | PixelFormat::Rgba4 | PixelFormat::D16 => {
            tiles.decode(source, dest, decode_tile(|row: Row<2>| row))
        }
        PixelFormat::Ia8 => tiles.decode(source, dest, decode_tile(rows::decode_ia8)),
        PixelFormat::Rg8 => tiles.decode(source, dest, decode_tile(rows::decode_rg8)),
        PixelFormat::I8 => tiles.decode(source, dest, decode_tile(rows::decode_i8)),
        PixelFormat::A8 => tiles.decode(source, dest, decode_tile(rows::decode_a8)),
        PixelFormat::Ia4 => tiles.decode(source, dest, decode_tile(rows::decode_ia4)),
        PixelFormat::I4 => tiles.decode(source, dest, decode_nibbles(rows::decode_i8)),
        PixelFormat::A4 => tiles.decode(source, dest, decode_nibbles(rows::decode_a8)),
        PixelFormat::Etc1 => tiles.decode(source, dest, decode_etc1_tile::<8>),
        PixelFormat::Etc1A4 => tiles.decode(source, dest, decode_etc1_tile::<16>),
        PixelFormat::D24 => tiles.decode(source, dest, decode_tile(each(|[l, m, h]| [l, m, h, 0]))),
        PixelFormat::D24S8 => tiles.decode(source, dest, decode_tile(rows::decode_d24s8)),
        PixelFormat::Invalid => unsupported("decode", params, convert),
    }
}

/// Linear pixels to guest data: the reverse of [`decode`], except for ETC1, which cannot be encoded.
///
/// `source` is the picture of `params` from its first pixel on, `dest` only what `range` is. The range may begin and end
/// anywhere, also inside of a tile or a pixel.
pub fn encode(params: &SurfaceParams, range: Range<PAddr>, source: &[u8], dest: &mut [u8], convert: bool) {
    if !params.is_tiled {
        if !may_be_linear(params.format) {
            return unsupported("encode", params, convert);
        }
        // The picture handed over begins with the row that the range starts in, not with the range itself. (Luigi's
        // Mansion 2 puts its picture together out of columns, and after a save state was loaded one that began in the
        // middle of a row was an image of its own: what was read back from it came to lie that far beside its place in
        // every row, and the picture was shown wrapped round.)
        let offset = range.start.0.wrapping_sub(params.addr.0) as usize;
        if !convert {
            return copy_what_fits(source.get(offset..).unwrap_or_default(), dest);
        }
        let pixel_bytes = params.format.bits() as usize / 8;
        let Some(source) = source.get(offset / pixel_bytes * 4..) else { return };
        let encode = |dest: &mut [u8]| {
            with_converting_encoder!(
                params.format,
                |pixel| convert_all(source, dest, pixel),
                unsupported("encode", params, convert)
            )
        };
        let lead = offset % pixel_bytes;
        if lead == 0 && dest.len().is_multiple_of(pixel_bytes) {
            return encode(dest);
        }
        // Begins or ends inside a pixel.
        let mut pixels = vec![0; (lead + dest.len()).next_multiple_of(pixel_bytes)];
        encode(&mut pixels);
        return dest.copy_from_slice(&pixels[lead..][..dest.len()]);
    }

    let tiles = Tiles::new(params, &range);
    if convert {
        return with_converting_encoder!(
            params.format,
            |pixel| tiles.encode(source, dest, encode_tile(pixel)),
            unsupported("encode", params, convert)
        );
    }
    match params.format {
        PixelFormat::Rgba8 => tiles.encode(source, dest, encode_tile(|row: Row<4>| row)),
        PixelFormat::Rgb8 => tiles.encode(source, dest, encode_tile(|row: Row<3>| row)),
        PixelFormat::Rgb5A1 | PixelFormat::Rgb565 | PixelFormat::Rgba4 | PixelFormat::D16 => {
            tiles.encode(source, dest, encode_tile(|row: Row<2>| row))
        }
        PixelFormat::Ia8 => tiles.encode(source, dest, encode_tile(each(color::encode_ia8))),
        PixelFormat::Rg8 => tiles.encode(source, dest, encode_tile(each(color::encode_rg8))),
        PixelFormat::I8 => tiles.encode(source, dest, encode_tile(each(|rgba| [color::encode_i8(rgba)]))),
        PixelFormat::A8 => tiles.encode(source, dest, encode_tile(each(|rgba| [color::encode_a8(rgba)]))),
        PixelFormat::Ia4 => tiles.encode(source, dest, encode_tile(each(|rgba| [color::encode_ia4(rgba)]))),
        PixelFormat::I4 => tiles.encode(source, dest, encode_nibbles(color::encode_i8)),
        PixelFormat::A4 => tiles.encode(source, dest, encode_nibbles(color::encode_a8)),
        PixelFormat::D24 => tiles.encode(source, dest, encode_tile(each(|[l, m, h, _]: [u8; 4]| [l, m, h]))),
        PixelFormat::D24S8 => tiles.encode(source, dest, encode_tile(rows::encode_d24s8)),
        PixelFormat::Etc1 | PixelFormat::Etc1A4 | PixelFormat::Invalid => unsupported("encode", params, convert),
    }
}

/// Tiled ETC1 to the blocks that a GPU decodes itself (ETC2 RGB8, of which ETC1 is a part), in rows from the top of the
/// picture. Half a byte a pixel.
///
/// A block read as a little-endian number is the ETC1 block, whose bytes are in the other order, the most significant
/// first. Panics if `dest` has no room for the tiles of `source`.
pub fn transcode_etc1(params: &SurfaceParams, source: &[u8], dest: &mut [u8]) {
    let tiles_x = params.width as usize / 8;
    if tiles_x == 0 {
        return;
    }
    let tiles = source.as_chunks::<8>().0.as_chunks::<4>().0;
    let tiles = &tiles[..tiles.len().min(tiles_x * (params.height as usize / 8))];
    let blocks_x = params.width as usize / 4;
    let dest = dest.as_chunks_mut::<8>().0;
    for (at, tile) in tiles.iter().enumerate() {
        let (tile_x, tile_y) = (at % tiles_x, at / tiles_x);
        for (i, block) in tile.iter().enumerate() {
            let mut block = *block;
            block.reverse();
            dest[(2 * tile_y + i / 2) * blocks_x + 2 * tile_x + i % 2] = block;
        }
    }
}

/// Levels that a texture of this size may have.
pub fn mip_levels(mut width: u32, mut height: u32, max_level: u32) -> u32 {
    let mut levels = 1;
    while width > 8 && height > 8 {
        levels += 1;
        width >>= 1;
        height >>= 1;
    }
    levels.min(max_level.saturating_add(1))
}
/// Bytes of a tiled texture with all levels up to `max_level`. As in the console and in `SurfaceParams::update`, the
/// levels end at tiles of 8x8.
pub fn texture_size(mut width: u32, mut height: u32, bits: u32, max_level: u32) -> u32 {
    let mut total = 0u32;
    for _ in 0..=max_level {
        total = total.wrapping_add(width.wrapping_mul(height).wrapping_mul(bits) / 8);
        if width <= 8 || height <= 8 {
            break;
        }
        width >>= 1;
        height >>= 1;
    }
    total
}

#[cfg(test)]
mod tests;
