// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-cheats-movie-y2r`: Gateway cheats, CTM movies and the Y2R converter.
// Ported from azahar-rf src/core/hw/y2r.cpp. Copyright Citra / Azahar Emulator Project contributors.
//!
//! The conversion behind `y2r`: YUV pictures to RGB, line by line, with rotation and tiling.
//!
//! The hardware is used for videos and for the picture of the camera. It seems to hold one strip of 8 lines at a time,
//! which goes through these steps before the next is loaded:
//!
//! - DMA brings the data in, in several transfers if need be, with a gap between them.
//! - It is taken apart into YUV (see `InputFormat`) and converted to RGB in fixed point with the coefficients that are set.
//! - The strip can be turned by 90, 180 or 270 degrees. As each is handled by itself, this turns each *strip* and not the
//!   picture. With 90 and 270 degrees the output is a row of pictures of 8 x height, and with any rotation the game has to
//!   put the strips in order.
//! - It is written in the output format, line by line or in the 8x8 tiles of the GPU, again with gaps.
//!
//! What comes out is what the hardware makes, for all valid settings. It behaves strangely (no interrupt at the end, for
//! example) with tiles and a height that 8 does not divide, and with lines, an odd height and a turn by 90 or 270 degrees.
//! So those are believed not to be valid. The first is refused here, the second gives what one would expect.

use cal3ds_api::VAddr;
use cal3ds_mem::memory::{AddressSpace, GuestMemory};

use crate::y2r::{BlockAlignment, ConversionBuffer, ConversionConfig, InputFormat, OutputFormat, Rotation};

/// Pixels in a row.
const MAX_WIDTH: usize = 1024;
/// 8x8 pixels, `0xRRGGBB00`.
type Tile = [u32; 64];

/// Place in a tile of the GPU for each pixel, line by line.
#[rustfmt::skip]
const MORTON: [u8; 64] = [
     0,  1,  4,  5, 16, 17, 20, 21,
     2,  3,  6,  7, 18, 19, 22, 23,
     8,  9, 12, 13, 24, 25, 28, 29,
    10, 11, 14, 15, 26, 27, 30, 31,
    32, 33, 36, 37, 48, 49, 52, 53,
    34, 35, 38, 39, 50, 51, 54, 55,
    40, 41, 44, 45, 56, 57, 60, 61,
    42, 43, 46, 47, 58, 59, 62, 63,
];

/// Settings that no hardware takes are logged and convert nothing, or not all; the C++ ends the program.
///
/// `space` is the one of the program that the buffers belong to. Its writes tell the GPU's caches and Run-Ahead.
pub fn convert(_memory: &GuestMemory, space: &AddressSpace, config: ConversionConfig) {
    if let Err(problem) = convert_strips(space, config) {
        log::error!("Y2R: {problem} ({config:?})");
    }
}

fn convert_strips(space: &AddressSpace, mut config: ConversionConfig) -> Result<(), &'static str> {
    let (width, lines) = (usize::from(config.input_line_width), usize::from(config.input_lines));
    let tiled = config.alignment == BlockAlignment::Block8x8;
    if width == 0 || !width.is_multiple_of(8) || width > MAX_WIDTH {
        return Err("no such width");
    }
    if tiled && !lines.is_multiple_of(8) {
        return Err("tiles need a height that 8 divides");
    }

    // Input and output of a strip go through the same memory: what a transfer writes beyond a short last strip is left
    // over from before.
    let mut buffer = vec![0u32; width * 8];
    let mut tiles = vec![[0; 64]; width / 8];
    for y in (0..lines).step_by(8) {
        let height = (lines - y).min(8);
        receive_strip(space, &mut config, bytemuck::cast_slice_mut(&mut buffer), &mut tiles, height)?;
        arrange(&tiles, &mut buffer, height, config.rotation, tiled);
        send(space, &buffer, &mut config.destination, width * height, config.output_format, config.alpha as u8)?;
    }
    Ok(())
}

fn receive_strip(
    space: &AddressSpace,
    config: &mut ConversionConfig,
    buffer: &mut [u8],
    tiles: &mut [Tile],
    height: usize,
) -> Result<(), &'static str> {
    use InputFormat::*;
    let width = usize::from(config.input_line_width);
    let pixels = width * height;
    let coefficients = config.coefficients.map(i32::from);

    if config.input_format == Yuyv422Interleaved {
        receive(space, &mut buffer[..pixels * 2], &mut config.source_yuyv, 1)?;
        to_rgb(tiles, height, &coefficients, |line, tile| {
            let four: &[u8; 16] = buffer[line * width * 2 + tile * 16..][..16].try_into().unwrap();
            (
                std::array::from_fn(|x| four[x * 2]),
                std::array::from_fn(|x| four[x * 4 + 1]),
                std::array::from_fn(|x| four[x * 4 + 3]),
            )
        });
        return Ok(());
    }
    // Of 16 bits only the lower half counts.
    let sample = if matches!(config.input_format, Yuv422Indiv16 | Yuv420Indiv16) { 2 } else { 1 };
    let half_height = matches!(config.input_format, Yuv420Indiv8 | Yuv420Indiv16);
    let chroma = if half_height { pixels / 4 } else { pixels / 2 };

    let (luma, rest) = buffer.split_at_mut(width * 8);
    let (u, v) = rest.split_at_mut(width * 8 / 2);
    receive(space, &mut luma[..pixels], &mut config.source_y, sample)?;
    receive(space, &mut u[..chroma], &mut config.source_u, sample)?;
    receive(space, &mut v[..chroma], &mut config.source_v, sample)?;
    to_rgb(tiles, height, &coefficients, |line, tile| {
        let chroma_line = if half_height { line / 2 } else { line };
        let at = (chroma_line * width + tile * 8) / 2;
        (
            luma[line * width + tile * 8..][..8].try_into().unwrap(),
            u[at..][..4].try_into().unwrap(),
            v[at..][..4].try_into().unwrap(),
        )
    });
    Ok(())
}

/// Incoming DMA. `sample` is the size of a sample in memory; the first byte of it is kept.
fn receive(
    space: &AddressSpace,
    out: &mut [u8],
    from: &mut ConversionBuffer,
    sample: usize,
) -> Result<(), &'static str> {
    let unit = usize::from(from.transfer_unit) / sample;
    if unit == 0 || !out.len().is_multiple_of(unit) {
        return Err("transfers of the input do not make up a strip");
    }
    let mut wide = vec![0; if sample == 1 { 0 } else { unit * sample }];
    for out in out.chunks_exact_mut(unit) {
        if sample == 1 {
            space.read_block(VAddr(from.address), out);
        } else {
            space.read_block(VAddr(from.address), &mut wide);
            out.iter_mut().zip(wide.iter().step_by(sample)).for_each(|(out, sample)| *out = *sample);
        }
        advance(from);
    }
    Ok(())
}
fn advance(buffer: &mut ConversionBuffer) {
    let step = u32::from(buffer.transfer_unit) + u32::from(buffer.gap);
    buffer.address = buffer.address.wrapping_add(step);
    buffer.image_size = buffer.image_size.wrapping_sub(buffer.transfer_unit.into());
}

/// `yuv` gives 8 pixels of a line in a tile. As far as could be tested, the result has the same bits as on the console.
fn to_rgb(tiles: &mut [Tile], height: usize, c: &[i32; 8], yuv: impl Fn(usize, usize) -> ([u8; 8], [u8; 4], [u8; 4])) {
    const ROUNDING: i32 = 0x18;
    let channel = |value: i32, offset: i32| (((value >> 3) + offset + ROUNDING) >> 5).clamp(0, 0xFF) as u32;
    for (index, tile) in tiles.iter_mut().enumerate() {
        for (line, out) in tile.as_chunks_mut::<8>().0.iter_mut().enumerate().take(height) {
            let (luma, u, v) = yuv(line, index);
            for (x, out) in out.iter_mut().enumerate() {
                let (y, u, v) = (c[0] * i32::from(luma[x]), i32::from(u[x / 2]), i32::from(v[x / 2]));
                let r = channel(y + c[1] * v, c[5]);
                let g = channel(y - c[2] * v - c[3] * u, c[6]);
                let b = channel(y + c[4] * u, c[7]);
                *out = r << 24 | g << 16 | b << 8;
            }
        }
    }
}

/// Turns the tiles and lays them out as they are sent.
fn arrange(tiles: &[Tile], out: &mut [u32], height: usize, rotation: Rotation, tiled: bool) {
    // Which pixel of a tile comes at each place, line by line.
    let mut source = [0; 64];
    let source = &mut source[..height * 8];
    for (i, source) in source.iter_mut().enumerate() {
        *source = match rotation {
            Rotation::None => i,
            Rotation::Clockwise90 => (height - 1 - i % height) * 8 + i / height,
            Rotation::Clockwise180 => height * 8 - 1 - i,
            Rotation::Clockwise270 => i % height * 8 + 7 - i / height,
        };
    }
    // A strip on its side is one tile wide.
    let (line, step) = match rotation {
        Rotation::None | Rotation::Clockwise180 => (tiles.len() * 8, 8),
        Rotation::Clockwise90 | Rotation::Clockwise270 => (8, 8 * height),
    };
    let backwards = matches!(rotation, Rotation::Clockwise180 | Rotation::Clockwise270);
    for index in 0..tiles.len() {
        let tile = &tiles[if backwards { tiles.len() - 1 - index } else { index }];
        for (i, &source) in source.iter().enumerate() {
            let at = if tiled { index * 64 + usize::from(MORTON[i]) } else { index * step + i / 8 * line + i % 8 };
            out[at] = tile[source];
        }
    }
}

/// Outgoing DMA. Whole transfers are made, also if that is more than `pixels`.
fn send(
    space: &AddressSpace,
    strip: &[u32],
    to: &mut ConversionBuffer,
    pixels: usize,
    format: OutputFormat,
    alpha: u8,
) -> Result<(), &'static str> {
    let size = match format {
        OutputFormat::Rgba8 => 4,
        OutputFormat::Rgb8 => 3,
        OutputFormat::Rgb5A1 | OutputFormat::Rgb565 => 2,
    };
    // A pixel that does not fit is written all the same.
    let unit = usize::from(to.transfer_unit).div_ceil(size);
    if unit == 0 {
        return Err("transfers of the output are empty");
    }
    let mut bytes = Vec::with_capacity(unit * size);
    let mut address = to.address;
    for first in (0..pixels).step_by(unit) {
        bytes.clear();
        let colors = strip.iter().skip(first).copied().chain(std::iter::repeat(0)).take(unit);
        for color in colors {
            let [_, b, g, r] = color.to_le_bytes();
            let five = |channel: u8| u16::from(channel >> 3);
            match format {
                OutputFormat::Rgba8 => bytes.extend([alpha, b, g, r]),
                OutputFormat::Rgb8 => bytes.extend([b, g, r]),
                OutputFormat::Rgb5A1 => {
                    let pixel = five(r) << 11 | five(g) << 6 | five(b) << 1 | u16::from(alpha >> 7);
                    bytes.extend(pixel.to_le_bytes());
                }
                OutputFormat::Rgb565 => {
                    bytes.extend((five(r) << 11 | u16::from(g >> 2) << 5 | five(b)).to_le_bytes());
                }
            }
        }
        space.write_block(VAddr(address), &bytes);
        // The next strip starts where it should, whatever did not fit here.
        address = address.wrapping_add(bytes.len() as u32 + u32::from(to.gap));
        advance(to);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
