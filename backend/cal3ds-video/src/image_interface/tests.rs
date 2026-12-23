// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

fn put(file: &mut [u8], offset: usize, words: &[u32]) {
    for (i, word) in words.iter().enumerate() {
        file[offset + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
    }
}
fn dds(width: u32, height: u32, pixel_format: [u32; 8], data: usize) -> Vec<u8> {
    let mut file = vec![0; 128];
    file[..4].copy_from_slice(b"DDS ");
    put(&mut file, 4, &[124, 0x1007, height, width]);
    put(&mut file, 76, &pixel_format);
    put(&mut file, 108, &[0x1000]);
    file.extend((0..data).map(|i| i as u8));
    file
}
fn four_cc(name: &[u8; 4]) -> [u32; 8] {
    [32, 4, u32::from_le_bytes(*name), 0, 0, 0, 0, 0]
}
fn ktx(width: u32, height: u32, format: u32, metadata: usize, data: usize) -> Vec<u8> {
    let mut file = vec![0; 64 + metadata + 4];
    file[..12].copy_from_slice(b"\xABKTX 11\xBB\r\n\x1A\n");
    put(&mut file, 12, &[0x0403_0201, 0, 1, 0, format, 0, width, height, 0, 0, 1, 1, metadata as u32]);
    file.extend((0..data).map(|i| i as u8));
    file
}
/// Format and bytes of the only level, which is the start of the data.
fn level(file: &[u8]) -> Option<(CustomFormat, usize)> {
    let image = decode_dds(file)?;
    let [level] = &image.levels[..] else { panic!() };
    assert!(level.iter().enumerate().all(|(i, &byte)| byte == i as u8));
    Some((image.format, level.len()))
}

#[test]
fn dds_formats_and_sizes() {
    for (name, format, size) in [
        (b"DXT1", CustomFormat::Bc1, 3 * 2 * 8),
        (b"DXT5", CustomFormat::Bc3, 3 * 2 * 16),
        (b"BC5U", CustomFormat::Bc5, 3 * 2 * 16),
        (b"AS44", CustomFormat::Astc4, 3 * 2 * 16),
        (b"AS66", CustomFormat::Astc6, 2 * 2 * 16),
        (b"AS86", CustomFormat::Astc8, 2 * 2 * 16),
    ] {
        assert_eq!(level(&dds(9, 8, four_cc(name), 200)), Some((format, size)));
        assert_eq!(level(&dds(9, 8, four_cc(name), size)), Some((format, size)));
        assert_eq!(level(&dds(9, 8, four_cc(name), size - 1)), None);
    }
    assert_eq!(level(&dds(9, 8, four_cc(b"DXT3"), 200)), None);
    let rgba = [32, 0x41, 0, 32, 0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000];
    assert_eq!(level(&dds(3, 2, rgba, 24)), Some((CustomFormat::Rgba8, 24)));
    // Blue first: shown, but in wrong colours, as in the C++.
    let bgra = [32, 0x41, 0, 32, 0xFF_0000, 0xFF00, 0xFF, 0xFF00_0000];
    assert_eq!(level(&dds(3, 2, bgra, 24)), Some((CustomFormat::Rgba8, 24)));

    let mut dx10 = dds(4, 4, four_cc(b"DX10"), 0);
    dx10.extend([0; 20]);
    put(&mut dx10, 128, &[98, 3, 0, 1, 0]);
    assert_eq!(level(&dx10), None);
    dx10.extend(0..16);
    assert_eq!(level(&dx10), Some((CustomFormat::Bc7, 16)));
}

#[test]
fn dds_headers_are_checked() {
    let good = dds(4, 4, four_cc(b"DXT1"), 8);
    assert!(decode_dds(&good).is_some());
    // Magic, header size, flags, size of the pixel format, texture flag, one side of a cube map.
    for (offset, word) in [(0, 0), (4, 128), (8, 2), (76, 0), (108, 8), (112, 0x600)] {
        let mut bad = good.clone();
        put(&mut bad, offset, &[word]);
        assert_eq!(decode_dds(&bad), None, "{offset}");
    }
    for (offset, width) in [(16, 0), (16, u32::MAX), (12, 0), (12, u32::MAX)] {
        let mut bad = good.clone();
        put(&mut bad, offset, &[width]);
        assert_eq!(decode_dds(&bad), None);
    }
    for end in 0..good.len() {
        assert_eq!(decode_dds(&good[..end]), None);
    }
}

#[test]
fn ktx_formats_and_headers() {
    assert_eq!(level(&ktx(3, 2, 0x8058, 0, 24)), Some((CustomFormat::Rgba8, 24)));
    assert_eq!(level(&ktx(5, 4, 0x8E8C, 12, 32)), Some((CustomFormat::Bc7, 32)));
    assert_eq!(level(&ktx(12, 12, 0x93B4, 0, 64)), Some((CustomFormat::Astc6, 64)));
    assert_eq!(level(&ktx(5, 4, 0x9274, 0, 32)), None);
    let good = ktx(4, 4, 0x83F1, 8, 8);
    for end in 0..good.len() {
        assert_eq!(decode_dds(&good[..end]), None);
    }
    for (offset, word) in [(4, 0), (12, 0x0102_0304), (52, 3), (60, u32::MAX)] {
        let mut bad = good.clone();
        put(&mut bad, offset, &[word]);
        assert_eq!(decode_dds(&bad), None);
    }
}

#[test]
fn png_there_and_back() {
    let pixels: Vec<u8> = (0..7 * 5 * 4).map(|i| (i * 37) as u8).collect();
    let file = encode_png(7, 5, &pixels).unwrap();
    assert_eq!(decode_png(&file), Some((7, 5, pixels.clone())));
    assert_eq!(decode_png(&file[..file.len() / 2]), None);
    let mut broken = file.clone();
    let middle = file.len() / 2;
    broken[middle] ^= 0x10;
    assert_eq!(decode_png(&broken), None);
    assert_eq!(encode_png(7, 5, &pixels[4..]), None);
    assert_eq!(encode_png(0, 5, &[]), None);
}

#[test]
fn other_kinds_of_png_become_rgba() {
    use png::{BitDepth, ColorType};
    let file = |color, depth, palette: Option<&'static [u8]>, alpha: Option<&'static [u8]>, data: &[u8]| {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, 2, 1);
        encoder.set_color(color);
        encoder.set_depth(depth);
        if let Some(palette) = palette {
            encoder.set_palette(palette);
        }
        if let Some(alpha) = alpha {
            encoder.set_trns(alpha);
        }
        encoder.write_header().unwrap().write_image_data(data).unwrap();
        decode_png(&out).unwrap().2
    };
    assert_eq!(file(ColorType::Grayscale, BitDepth::Eight, None, None, &[7, 200]), [7, 7, 7, 255, 200, 200, 200, 255]);
    assert_eq!(file(ColorType::Grayscale, BitDepth::One, None, None, &[0x40]), [0, 0, 0, 255, 255, 255, 255, 255]);
    assert_eq!(file(ColorType::GrayscaleAlpha, BitDepth::Eight, None, None, &[7, 1, 8, 2]), [7, 7, 7, 1, 8, 8, 8, 2]);
    assert_eq!(file(ColorType::Rgb, BitDepth::Eight, None, None, &[1, 2, 3, 4, 5, 6]), [1, 2, 3, 255, 4, 5, 6, 255]);
    let palette = Some(&[9, 8, 7, 1, 2, 3][..]);
    assert_eq!(file(ColorType::Indexed, BitDepth::Eight, palette, Some(&[5]), &[1, 0]), [1, 2, 3, 255, 9, 8, 7, 5]);
    // The upper byte, not the nearest value.
    let wide = [0x12, 0xFF, 0x34, 0xFF, 0x56, 0xFF, 0x78, 0xFF, 0, 0x80, 1, 0, 2, 0, 3, 0];
    assert_eq!(file(ColorType::Rgba, BitDepth::Sixteen, None, None, &wide), [0x12, 0x34, 0x56, 0x78, 0, 1, 2, 3]);
}
