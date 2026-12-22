// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-frontend-surface`: pictures of texture packs (`Frontend::ImageInterface`).
//!
//! PNG with the `png` crate. DDS and KTX as `dds-ktx` reads them for the C++: only the first level of the first layer
//! and face is used, and formats are known by the same numbers. What it does not know stays unknown here.

use crate::custom_textures::{CustomFormat, CustomImage};
use log::error;
use std::io::Cursor;

/// PNG of any kind as RGBA of eight bits: width, height and pixels. Of 16 bits the upper eight are kept.
pub fn decode_png(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let decode = || -> Result<_, png::DecodingError> {
        // The files are the user's own, and large textures are what they are for: no limit, as in the C++.
        let mut decoder = png::Decoder::new_with_limits(Cursor::new(data), png::Limits { bytes: usize::MAX });
        decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
        let mut reader = decoder.read_info()?;
        let size = reader.output_buffer_size().ok_or(png::DecodingError::LimitsExceeded)?;
        let mut pixels = vec![0; size];
        let info = reader.next_frame(&mut pixels)?;
        // Checks what follows the image, too.
        reader.finish()?;
        if info.color_type == png::ColorType::GrayscaleAlpha {
            pixels = pixels.as_chunks().0.iter().flat_map(|&[grey, alpha]| [grey, grey, grey, alpha]).collect();
        }
        Ok((info.width, info.height, pixels))
    };
    decode().inspect_err(|error| error!("Failed to decode because {error}")).ok()
}

/// `None` for an empty picture, or if `rgba` has not the size of one.
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encode = || -> Result<(), png::EncodingError> {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(rgba)?;
        writer.finish()
    };
    encode().inspect_err(|error| error!("Failed to encode because {error}")).ok()?;
    Some(out)
}

/// The first level of a DDS or KTX file. Which of the two it is, the file itself says.
pub fn decode_dds(data: &[u8]) -> Option<CustomImage> {
    let parsed = match data.get(..4) {
        Some(b"DDS ") => parse_dds(data),
        Some(b"\xABKTX") => parse_ktx(data),
        _ => Err("it is neither DDS nor KTX"),
    };
    parsed.inspect_err(|error| error!("Failed to decode because {error}")).ok()
}

type Parsed = Result<CustomImage, &'static str>;

fn word(data: &[u8], offset: usize) -> Result<u32, &'static str> {
    let bytes = data.get(offset..offset + 4).ok_or("the header is cut off")?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn parse_dds(data: &[u8]) -> Parsed {
    // Offsets from the start of the file, magic included.
    let word = |offset| word(data, offset);
    if data.len() < 128 || word(4)? != 124 {
        return Err("the header size does not match");
    }
    const HEIGHT_AND_WIDTH: u32 = 6;
    if word(8)? & HEIGHT_AND_WIDTH != HEIGHT_AND_WIDTH {
        return Err("it has invalid flags");
    }
    if word(76)? != 32 {
        return Err("the header of the pixel format is invalid");
    }
    let (flags, four_cc) = (word(80)?, word(84)?);
    let is_dx10 = four_cc == u32::from_le_bytes(*b"DX10");
    if word(108)? & 0x1000 == 0 {
        return Err("it is not a texture");
    }
    const CUBE_MAP: u32 = 0x200;
    const ALL_SIDES: u32 = 0xFC00;
    let caps = word(112)?;
    if caps & CUBE_MAP != 0 && caps & ALL_SIDES != ALL_SIDES {
        return Err("it is an incomplete cube map");
    }

    let dxgi = if is_dx10 { word(128)? } else { 0 };
    let format = if dxgi != 0 {
        match dxgi {
            71 | 72 => Format::Known(CustomFormat::Bc1),
            77 | 78 => Format::Known(CustomFormat::Bc3),
            83 => Format::Known(CustomFormat::Bc5),
            98 | 99 => Format::Known(CustomFormat::Bc7),
            28 | 29 => Format::Known(CustomFormat::Rgba8),
            // RGB10A2, RG11B10F, RG16F, RG16, R32F, BGRA8.
            24 | 26 | 34 | 35 | 41 | 87 | 91 => Format::Other32,
            _ => Format::Unknown,
        }
    } else if flags & 4 != 0 {
        match &four_cc.to_le_bytes() {
            b"DXT1" => Format::Known(CustomFormat::Bc1),
            b"DXT4" | b"DXT5" => Format::Known(CustomFormat::Bc3),
            b"ATI2" | b"BC5U" => Format::Known(CustomFormat::Bc5),
            b"AS44" => Format::Known(CustomFormat::Astc4),
            b"AS66" => Format::Known(CustomFormat::Astc6),
            b"AS86" => Format::Known(CustomFormat::Astc8),
            // Numbers of Direct3D 9: BGRA8 (twice), RGB10A2, RG16, RG16F, R32F.
            [21 | 31 | 34 | 65 | 112 | 114, 0, 0, 0] => Format::Other32,
            _ => Format::Unknown,
        }
    } else {
        match (flags, word(88)?, [word(92)?, word(96)?, word(100)?, word(104)?]) {
            (0x41, 32, [0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000]) => Format::Known(CustomFormat::Rgba8),
            (0x40 | 0x41, 32, [0xFF_0000, 0xFF00, 0xFF, 0 | 0xFF00_0000]) // BGRA8
            | (0x41, 32, [0x3FF, 0xF_FC00, 0x3FF0_0000, 0xC000_0000]) // RGB10A2
            | (0x80000, 32, [0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000]) // RGBA8, signed
            | (0x40 | 0x80000, 32, [0xFFFF, 0xFFFF_0000, 0, 0]) => Format::Other32, // RG16
            _ => Format::Unknown,
        }
    };
    first_level(data, if is_dx10 { 148 } else { 128 }, word(16)?, word(12)?, format)
}

fn parse_ktx(data: &[u8]) -> Parsed {
    let word = |offset| word(data, offset);
    if data.len() < 64 {
        return Err("the header size does not match");
    }
    if data[4..12] != *b" 11\xBB\r\n\x1A\n" {
        return Err("the file header is invalid");
    }
    if word(12)? != 0x0403_0201 {
        return Err("big-endian files are not supported");
    }
    let format = match word(28)? {
        0x83F0 | 0x83F1 => Format::Known(CustomFormat::Bc1),
        0x83F3 => Format::Known(CustomFormat::Bc3),
        0x8C72 => Format::Known(CustomFormat::Bc5),
        0x8E8C => Format::Known(CustomFormat::Bc7),
        0x93B0 => Format::Known(CustomFormat::Astc4),
        0x93B4 => Format::Known(CustomFormat::Astc6),
        0x93B6 => Format::Known(CustomFormat::Astc8),
        0x8058 | 0x1908 => Format::Known(CustomFormat::Rgba8),
        // RGBA8 signed, RG16, RG16 signed, R32F, RG16F, BGRA8, RGB10A2, RG11B10F.
        0x8F97 | 0x822C | 0x8F99 | 0x822E | 0x822F | 0x80E1 | 0x8059 | 0x8C3A => Format::Other32,
        _ => Format::Unknown,
    };
    let faces = word(52)?;
    if faces > 1 && faces != 6 {
        return Err("it is an incomplete cube map");
    }
    // Behind the metadata and the size of the level.
    let offset = 64usize.checked_add(word(60)? as usize).and_then(|end| end.checked_add(4));
    first_level(data, offset.ok_or("the metadata is too large")?, word(36)?, word(40)?, format)
}

enum Format {
    Known(CustomFormat),
    /// Another one with four bytes per pixel.
    Other32,
    Unknown,
}

fn first_level(data: &[u8], offset: usize, width: u32, height: u32, format: Format) -> Parsed {
    let format = match format {
        Format::Known(format) => format,
        // The C++ says this as well and goes on, so such a picture shows, in wrong colours.
        Format::Other32 => {
            error!("Unknown dds/ktx pixel format of 32 bits, taken for RGBA8");
            CustomFormat::Rgba8
        }
        Format::Unknown => return Err("the pixel format is not supported"),
    };
    // Width, height and bytes of a block. dds-ktx counts blocks of 4x4 for every format, and so reads behind the end
    // of the larger ones of ASTC.
    let (block_width, block_height, bytes) = match format {
        CustomFormat::Rgba8 => (1, 1, 4),
        CustomFormat::Bc1 => (4, 4, 8),
        CustomFormat::Bc3 | CustomFormat::Bc5 | CustomFormat::Bc7 | CustomFormat::Astc4 => (4, 4, 16),
        CustomFormat::Astc6 => (6, 6, 16),
        CustomFormat::Astc8 => (8, 6, 16),
    };
    if width == 0 || height == 0 {
        return Err("it is empty");
    }
    let blocks = u64::from(width.div_ceil(block_width)) * u64::from(height.div_ceil(block_height));
    let level = blocks
        .checked_mul(bytes)
        .and_then(|size| usize::try_from(size).ok())
        .and_then(|size| data.get(offset..offset.checked_add(size)?))
        .ok_or("the picture is cut off")?;
    Ok(CustomImage { width, height, format, levels: vec![level.to_vec()] })
}

#[cfg(test)]
mod tests;
