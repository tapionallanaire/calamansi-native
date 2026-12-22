// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-surface-model`: tests, `surface_scale.cpp` of the C++ among them. Its cases for `ResolutionScale`
//! are in `cal3ds_common::math`, and those for `TextureByteSize` belong to the texture codec.

use super::*;
use crate::custom_textures::{CustomFormat, CustomImage};
use cal3ds_common::math::color;

const BASE: PAddr = PAddr(0x1800_0000);
const FORMATS: [PixelFormat; 17] = [
    PixelFormat::Rgba8,
    PixelFormat::Rgb8,
    PixelFormat::Rgb5A1,
    PixelFormat::Rgb565,
    PixelFormat::Rgba4,
    PixelFormat::Ia8,
    PixelFormat::Rg8,
    PixelFormat::I8,
    PixelFormat::A8,
    PixelFormat::Ia4,
    PixelFormat::I4,
    PixelFormat::A4,
    PixelFormat::Etc1,
    PixelFormat::Etc1A4,
    PixelFormat::D16,
    PixelFormat::D24,
    PixelFormat::D24S8,
];

fn rect<T>(left: T, top: T, right: T, bottom: T) -> Rect<T> {
    Rect { left, top, right, bottom }
}
fn range(start: u32, end: u32) -> Interval {
    BASE.offset(start)..BASE.offset(end)
}
fn surface(format: PixelFormat, width: u32, height: u32, is_tiled: bool) -> SurfaceParams {
    let mut params = SurfaceParams { addr: BASE, width, height, is_tiled, format, ..Default::default() };
    params.update();
    params
}
fn with_levels(format: PixelFormat, width: u32, height: u32, levels: u32) -> SurfaceParams {
    let mut params = SurfaceParams { levels, ..surface(format, width, height, true) };
    params.update();
    params
}
fn with_stride(mut params: SurfaceParams, stride: u32) -> SurfaceParams {
    params.stride = stride;
    params.update();
    params
}
fn fill(size: u32, pattern: [u8; 4], pattern_size: u32) -> SurfaceBase {
    let params = SurfaceParams {
        addr: BASE,
        end: BASE.offset(size),
        size,
        kind: SurfaceType::Fill,
        scale: SurfaceScale { scale: ResolutionScale::from_steps(65535), ..Default::default() },
        ..Default::default()
    };
    SurfaceBase { fill: Some((pattern, pattern_size)), ..SurfaceBase::new(params, 0) }
}

// surface_scale.cpp

/// Every scale a surface can have, half of it only from twice the console's resolution on.
fn scales() -> impl Iterator<Item = SurfaceScale> {
    (4..=18 * 4).flat_map(|steps| {
        let scale = ResolutionScale::from_steps(steps);
        [false, true].into_iter().filter(move |half| !half || steps >= 8).map(move |half| SurfaceScale {
            scale,
            half_x: half,
            half_y: half,
        })
    })
}

#[test]
fn a_host_pixel_belongs_to_the_guest_pixel_its_centre_is_in() {
    for scale in scales() {
        let factor = f64::from(scale.scale.factor()) / if scale.half_x { 2.0 } else { 1.0 };
        assert_eq!(scale.x(0), 0);
        for pixel in 0..1024 {
            let (first, end) = (scale.x(pixel), scale.x(pixel + 1));
            let border = f64::from(pixel) * factor;
            assert!(first < end, "every guest pixel has host pixels of its own");
            assert!(f64::from(first) + 0.5 >= border && f64::from(first) - 0.5 < border);
            assert_eq!(scale.border_x(pixel), border as f32);
            assert_eq!(scale.guest_x(end as u32), pixel as u32 + 1);
            let guest = scale.guest_rect(&rect(first as u32, 1, end as u32, 0));
            assert_eq!((guest.left, guest.right), (pixel as u32, pixel as u32 + 1));
        }
    }
}

#[test]
fn whole_tiles_take_up_whole_host_pixels() {
    for scale in scales() {
        let tile = scale.x(8);
        for pixel in 0..1024 {
            for tiles in [1, 3, 30, 64] {
                assert_eq!(scale.x(pixel + 8 * tiles), scale.x(pixel) + tile * tiles);
            }
        }
        for pixel in -1024..0 {
            assert_eq!(scale.x(pixel), scale.x(pixel + 1024) - 128 * tile);
        }
    }
}

#[test]
fn whole_factors_multiply() {
    for factor in 1..=18 {
        let scale = SurfaceScale { scale: ResolutionScale::whole(factor), ..Default::default() };
        for pixel in 0..1024 {
            assert_eq!(scale.x(pixel as i32) as u32, pixel * factor);
            assert_eq!(scale.guest_x(pixel * factor), pixel);
            assert_eq!(scale.guest_x(pixel), pixel.div_ceil(factor));
            assert_eq!(scale.guest_rect(&rect(pixel, 0, pixel, 0)).left, pixel / factor);
        }
    }
}

/// The shaders that take the bits of one format as another count on the byte order of these codecs.
#[test]
fn reinterpretation_packs_bits_like_the_codecs() {
    let quantized = |value: u32, max: f32| (value as f32 / max * max + 0.5) as u32;
    for d16 in [0, 1, 0xFF, 0x100, 0x1234, 0xABCD, 0xFFFF] {
        let [r, g, ..] = color::decode_rg8(color::encode_d16(d16));
        assert_eq!(u32::from(r) << 8 | u32::from(g), d16);
        assert_eq!(quantized(d16, 65535.0), d16);
    }
    for depth in [0, 1, 0xFF, 0xFF00, 0xFF_0000, 0x12_3456, 0xAB_CDEF, 0xFF_FFFF] {
        for stencil in [0, 1, 0x5A, 0xFF] {
            let [r, g, b, a] = color::decode_rgba8(color::encode_d24s8(depth, stencil));
            assert_eq!(u32::from_be_bytes([0, g, b, a]), depth);
            assert_eq!(r, stencil);
            assert!(quantized(depth, 16777215.0).abs_diff(depth) <= 1);
        }
    }
    for pattern in [0, 1, 0xF, 0xF000, 0x1234, 0xA5A5, 0xFFFF] {
        let [r, g, b, a] = color::decode_rgba4(pattern).map(|channel| channel >> 4);
        let expected = color::decode_rgb5a1(pattern);
        assert_eq!(color::expand_5((r << 1 | g >> 3) & 0x1F), expected[0]);
        assert_eq!(color::expand_5((g << 2 | b >> 2) & 0x1F), expected[1]);
        assert_eq!(color::expand_5((b << 3 | a >> 1) & 0x1F), expected[2]);
        assert_eq!(color::expand_1(a & 1), expected[3]);
    }
}

#[test]
fn split_tiled_copies_take_each_tile_from_its_place() {
    // Mario Kart 7, Neo Bowser City: 256x256 from 10 rows and 31 tiles into a picture of 256x416.
    let mut source = SurfaceParams { addr: PAddr(0x180F_8000), ..surface(PixelFormat::Rgb565, 256, 416, true) };
    source.update();
    let addr = PAddr(0x1810_2F80);
    let split = source.split_tiled_tex_copy(addr, 131072).unwrap();
    assert_eq!(
        split,
        SplitTiledTexCopy {
            level: 0,
            copy_width: 256,
            copy_height: 256,
            src_left_strip: rect(248, 336, 256, 80),
            src_right_strip: rect(0, 328, 248, 72),
            dst_left_width: 8,
        }
    );
    let first_tile = (addr.0 - source.addr.0) / 128;
    for tile in 0..32u32 * 32 {
        let (x, y) = (tile % 32 * 8, tile / 32 * 8);
        let (strip, x) = match x.checked_sub(split.dst_left_width) {
            None => (split.src_left_strip, x),
            Some(x) => (split.src_right_strip, x),
        };
        let (source_x, source_y) = (strip.left + x, source.height - strip.top + y);
        assert_eq!(source_y / 8 * 32 + source_x / 8, first_tile + tile);
    }

    let square = surface(PixelFormat::Rgba8, 256, 256, true);
    let (tile, row) = (256, 32 * 256);
    let split = square.split_tiled_tex_copy(BASE.offset(3 * row + 12 * tile), 8 * row).unwrap();
    assert_eq!(split.dst_left_width, 20 * 8);
    assert_eq!(split.src_left_strip, rect(96, 256 - 24, 256, 256 - 88));
    assert_eq!(split.src_right_strip, rect(0, 256 - 32, 96, 256 - 96));

    // Whole rows, no whole tile, no whole number of rows, past the end.
    assert_eq!(source.split_tiled_tex_copy(PAddr(0x1810_2000), 131072), None);
    assert_eq!(source.split_tiled_tex_copy(PAddr(0x1810_2F90), 131072), None);
    assert_eq!(source.split_tiled_tex_copy(addr, 131072 - 128), None);
    assert_eq!(source.split_tiled_tex_copy(addr, 200000), None);
    assert_eq!(source.split_tiled_tex_copy(addr, 0), None);
    // The rows are there, but not the one more that the right strip needs.
    assert_eq!(square.split_tiled_tex_copy(BASE.offset(tile), 32 * row), None);
    assert!(square.split_tiled_tex_copy(BASE.offset(tile), 31 * row).is_some());
    let linear = SurfaceParams { is_tiled: false, ..source.clone() };
    assert_eq!(linear.split_tiled_tex_copy(addr, 131072), None);
    let fill = SurfaceParams { kind: SurfaceType::Fill, ..source };
    assert_eq!(fill.split_tiled_tex_copy(addr, 131072), None);
}

// Not in the C++ tests.

#[test]
fn formats_of_the_registers() {
    use PixelFormat::*;
    for value in 0..14 {
        assert_eq!(PixelFormat::of_texture(value) as u32, value);
    }
    assert_eq!([14, 15, 16, u32::MAX].map(PixelFormat::of_texture), [Invalid; 4]);
    assert_eq!([0, 1, 2, 3, 4, 5].map(PixelFormat::of_colour_buffer), [Rgba8, Rgb8, Rgb5A1, Rgb565, Rgba4, Invalid]);
    assert_eq!([0, 1, 2, 3, 4, 5].map(PixelFormat::of_gpu), [Rgba8, Rgb8, Rgb565, Rgb5A1, Rgba4, Invalid]);
    assert_eq!([0, 1, 2, 3, 4].map(PixelFormat::of_depth_buffer), [D16, Invalid, D24, D24S8, Invalid]);

    assert_eq!(FORMATS.map(PixelFormat::bits), [32, 24, 16, 16, 16, 16, 16, 8, 8, 8, 4, 4, 4, 8, 16, 24, 32]);
    assert_eq!(FORMATS.map(PixelFormat::bytes_per_pixel), [4, 3, 2, 2, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 4, 4]);
    let groups = FORMATS.map(|format| match format.surface_type() {
        SurfaceType::Colour | SurfaceType::Texture => 0,
        other => other as u32,
    });
    for (from, group) in FORMATS.iter().zip(groups) {
        for (to, other) in FORMATS.iter().zip(groups) {
            assert_eq!(from.is_blittable_to(*to), group == other);
        }
    }
    assert_eq!(D24S8.name(), "D24S8");
    assert_eq!(Invalid.name(), "NotReal");
}

#[test]
fn sizes_and_levels() {
    // 128x128 ETC1 with 4 levels: 0x2000 + 0x800 + 0x200 + 0x80.
    let params = with_levels(PixelFormat::Etc1, 128, 128, 4);
    assert_eq!(params.size, 0x2A80);
    assert_eq!(params.end, BASE.offset(0x2A80));
    assert_eq!(params.level_interval(0), range(0, 0x2000));
    assert_eq!(params.level_interval(3), range(0x2A00, 0x2A80));
    for (offset, level) in [(0, 0), (0x1FFF, 0), (0x2000, 1), (0x2800, 2), (0x2A7F, 3), (0x2A80, 3), (0x2A81, 0)] {
        assert_eq!(params.level_of(BASE.offset(offset)), level, "{offset:#x}");
    }
    assert_eq!(params.level_of(PAddr(BASE.0 - 1)), 0);
    assert_eq!(params.rect(2), rect(0, 32, 32, 0));

    // The last row of a surface with a gap between its rows ends with its last pixel.
    let tiled = with_stride(surface(PixelFormat::Rgba8, 240, 32, true), 256);
    assert_eq!(tiled.size, (256 * 8 * 3 + 240 * 8) * 4);
    let linear = with_stride(surface(PixelFormat::Rgb8, 240, 32, false), 256);
    assert_eq!(linear.size, (256 * 31 + 240) * 3);
}

#[test]
fn the_same_surface_at_another_scale_is_equal() {
    let params = surface(PixelFormat::Rgba8, 64, 64, true);
    let mut other = params.clone();
    other.scale = SurfaceScale { scale: ResolutionScale::whole(3), half_x: true, half_y: false };
    other.samples = 4;
    assert_eq!(params, other);
    assert!(params.matches_exactly(&other));
    assert!(!params.is_scaled() && other.is_scaled());
    assert_eq!(other.scaled_rect(0), rect(0, 192, 96, 0));
    assert_eq!(other.scaled_rect(1), rect(0, 96, 48, 0));
    assert_eq!(other.debug_name(), "Surface: 96x192 RGBA8 4 samples 1 levels from 0x18000000 to 0x18004000 (scaled)");
    other.is_cube = true;
    assert_ne!(params, other);

    let levels = with_levels(PixelFormat::Rgba8, 64, 64, 2);
    assert!(levels.matches_exactly(&params));
    assert!(!params.matches_exactly(&levels));
}

/// Where each pixel lies in memory, worked out one by one: tiles from the top, linear rows from the bottom.
fn pixel_of(params: &SurfaceParams, level: u32, x: u32, y: u32) -> u32 {
    let stride = params.stride >> level;
    if !params.is_tiled {
        return y * stride + x;
    }
    let from_top = (params.height >> level) - 1 - y;
    // The order of pixels in a tile does not matter here: only whole tiles are looked at.
    from_top / 8 * stride * 8 + x / 8 * 64 + from_top % 8 * 8 + x % 8
}

/// Every rectangle of blocks of some surfaces, against the addresses of its pixels.
#[test]
fn rectangles_and_ranges_against_single_pixels() {
    let surfaces = [
        surface(PixelFormat::Rgb8, 32, 24, true),
        surface(PixelFormat::I4, 32, 24, true),
        with_stride(surface(PixelFormat::Rgba8, 24, 24, true), 32),
        surface(PixelFormat::Rgb565, 5, 4, false),
        with_stride(surface(PixelFormat::D24, 5, 4, false), 7),
        with_levels(PixelFormat::Etc1A4, 32, 32, 3),
    ];
    for params in surfaces {
        let block = if params.is_tiled { 8 } else { 1 };
        for level in 0..params.levels {
            let (width, height) = (params.width >> level, params.height >> level);
            let base = params.level_offsets[level as usize];
            let steps = |end: u32| (0..=end).step_by(block as usize);
            for area in steps(width)
                .flat_map(|left| steps(width).map(move |right| (left, right)))
                .flat_map(|(left, right)| steps(height).map(move |bottom| (left, right, bottom)))
                .flat_map(|(left, right, bottom)| steps(height).map(move |top| rect(left, top, right, bottom)))
                .filter(|area| area.left < area.right && area.bottom < area.top)
            {
                let pixels = (area.bottom..area.top)
                    .flat_map(|y| (area.left..area.right).map(move |x| (x, y)))
                    .map(|(x, y)| pixel_of(&params, level, x, y));
                let (first, last) = pixels.fold((u32::MAX, 0), |(low, high), at| (low.min(at), high.max(at)));
                let bits = params.format.bits();
                let interval = PAddr(base + first * bits / 8)..PAddr(base + (last + 1) * bits / 8);

                // The C++ only gets the row right in level 0.
                if level == 0 || !params.is_tiled {
                    assert_eq!(params.interval_of_rect(&area, level), interval);
                }

                let back = params.from_interval(interval.clone());
                assert_eq!(back.levels, 1);
                let found = params.sub_rect(&back);
                let one_row = area.height() == block;
                if one_row || area.width() == params.stride >> level {
                    assert_eq!(found, area);
                    assert_eq!(back.interval(), interval);
                } else {
                    // Whole rows around it.
                    assert_eq!((found.left, found.top, found.bottom), (0, area.top, area.bottom));
                    assert_eq!(found.right, width);
                }
                assert!(contains(&back.interval(), &interval) || width != params.stride >> level);
                if level == 0 {
                    assert!(params.can_sub_rect(&back));
                }
            }
        }
    }
}

#[test]
fn rectangles_inside_of_tiles_take_the_whole_tiles() {
    let params = surface(PixelFormat::Rgba8, 32, 32, true);
    assert_eq!(params.interval_of_rect(&rect(3, 31, 9, 25), 0), params.interval_of_rect(&rect(0, 32, 16, 24), 0));
    assert!(params.interval_of_rect(&rect(3, 8, 3, 0), 0).is_empty());
    assert!(params.interval_of_rect(&rect(0, 8, 8, 8), 0).is_empty());
    // Upside down, from a viewport of negative height: rounded to tiles it has no height left.
    assert!(params.interval_of_rect(&rect(0, 8, 8, 9), 0).is_empty());
    // Half a tile is taken as a whole one.
    let part = params.from_interval(range(100, 300));
    assert_eq!((part.addr, part.width, part.height, part.stride), (BASE, 16, 8, 16));
}

#[test]
#[should_panic = "more than one level"]
fn a_range_over_two_levels_is_no_surface() {
    with_levels(PixelFormat::Rgba8, 32, 32, 3).from_interval(range(0x800, 0x1100));
}

#[test]
fn what_lies_in_a_surface() {
    let params = surface(PixelFormat::Rgba8, 64, 64, true);
    let part = |offset, width, height, stride| {
        let mut part = SurfaceParams { addr: BASE.offset(offset), width, height, ..params.clone() };
        part.stride = stride;
        part.update();
        part
    };
    let row = 64 * 8 * 4;
    assert!(params.can_sub_rect(&params));
    assert!(params.can_sub_rect(&part(row + 256, 16, 16, 64)));
    // Not on a tile; another stride; the same with one row; over the edge; past the end.
    assert!(!params.can_sub_rect(&part(row + 128, 16, 16, 64)));
    assert!(!params.can_sub_rect(&part(row, 16, 16, 32)));
    assert!(params.can_sub_rect(&part(row, 16, 8, 16)));
    assert!(!params.can_sub_rect(&part(row - 256, 16, 8, 16)));
    assert!(!params.can_sub_rect(&part(row * 7, 64, 16, 64)));
    assert!(!params.can_sub_rect(&SurfaceParams { format: PixelFormat::D24S8, ..params.clone() }));
    // A level of a texture.
    let texture = with_levels(PixelFormat::Rgba8, 64, 64, 3);
    assert!(texture.can_sub_rect(&part(64 * 64 * 4, 32, 32, 32)));

    let depth = surface(PixelFormat::D24S8, 64, 64, true);
    assert!(params.can_reinterpret(&depth) && depth.can_reinterpret(&params));
    assert!(!params.can_reinterpret(&params));
    assert!(!params.can_reinterpret(&surface(PixelFormat::Rgb565, 64, 64, true)));
    assert!(!params.can_reinterpret(&surface(PixelFormat::D24S8, 32, 64, true)));

    // Copies of `height` pieces of `width` bytes.
    let copy = |offset, width: u32, height: u32, stride: u32| SurfaceParams {
        addr: BASE.offset(offset),
        end: BASE.offset(offset + stride * (height - 1) + width),
        width,
        height,
        stride,
        ..Default::default()
    };
    assert!(params.can_tex_copy(&copy(row, row * 2, 1, row * 2)));
    assert!(params.can_tex_copy(&copy(256, 512, 1, 512)));
    // Two parts of rows are no rectangle.
    assert!(!params.can_tex_copy(&copy(256, row, 1, row)));
    assert!(params.can_tex_copy(&copy(256, 512, 4, row)));
    assert!(!params.can_tex_copy(&copy(256, 512, 4, row / 2)));
    assert!(!params.can_tex_copy(&copy(128, 512, 4, row)));
    assert!(!params.can_tex_copy(&copy(row - 256, 512, 4, row)));
    assert!(!params.can_tex_copy(&copy(row * 7, row * 2, 1, row * 2)));
}

/// A fill can stand for a clear if all pixels come to the same bytes. Tried out byte by byte.
#[test]
fn fills_that_are_one_colour() {
    let patterns = [[0x12, 0x34, 0x56, 0x78], [0x12, 0x34, 0x12, 0x34], [0x12; 4], [0x11; 4], [0; 4]];
    for format in FORMATS {
        let dest = surface(format, 32, 32, true);
        for pattern in patterns {
            for size in 2..=4 {
                let base = fill(dest.size, pattern, size);
                let nibble = |at: u32| pattern[(at / 2 % size) as usize] >> (at % 2 * 4) & 0xF;
                let step = format.bits() / 4;
                let same = (0..step * 24).all(|at| nibble(at) == nibble(at % step));
                let expected = same && format != PixelFormat::Etc1;
                assert_eq!(base.can_fill(&dest, &dest.interval()), expected, "{format:?} {pattern:x?} {size}");
            }
        }
    }

    let dest = surface(PixelFormat::Rgba8, 32, 32, true);
    let mut base = fill(dest.size / 2, [1, 2, 3, 4], 4);
    let half = range(0, dest.size / 2);
    assert!(base.can_fill(&dest, &half) && base.can_copy(&dest, &half));
    assert!(!base.can_fill(&dest, &dest.interval()), "it ends in the middle");
    assert!(!base.can_fill(&dest, &range(256, 256 + 32 * 8 * 4)), "no rectangle");
    base.mark_invalid(range(16, 20));
    assert!(!base.can_fill(&dest, &half));
    assert!(!SurfaceBase::new(dest.clone(), 0).can_fill(&dest, &half), "no fill");
}

#[test]
fn clear_values() {
    let base = fill(64, [0x11, 0x22, 0x33, 0x44], 3);
    assert_eq!(base.fill_bytes(BASE)[..7], [0x11, 0x22, 0x33, 0x11, 0x22, 0x33, 0x11]);
    assert_eq!(base.fill_bytes(BASE.offset(4))[..4], [0x22, 0x33, 0x11, 0x22]);
    assert_eq!(base.clear_value(BASE, PixelFormat::D16), ClearValue::Depth(0x2211 as f32 / 65535.0, 0));
    assert_eq!(base.clear_value(BASE, PixelFormat::D24), ClearValue::Depth(0x332211 as f32 / 16777215.0, 0));
    let base = fill(64, [0xFF, 0xFF, 0xFF, 0x5A], 4);
    assert_eq!(base.clear_value(BASE, PixelFormat::D24S8), ClearValue::Depth(1.0, 0x5A));
}

#[test]
#[ignore = "needs cal3ds_pica::texture::lookup of pica-software-renderer"]
fn clear_values_of_colours() {
    let colour = |pattern, format| fill(64, pattern, 4).clear_value(BASE, format);
    let expected = ClearValue::Colour([1.0, 0.2, 0.0, 0.6]);
    assert_eq!(colour([0x99, 0x00, 0x33, 0xFF], PixelFormat::Rgba8), expected);
    assert_eq!(colour([0x09, 0xF3, 0x09, 0xF3], PixelFormat::Rgba4), expected);
    assert_eq!(colour([0x33; 4], PixelFormat::I4), ClearValue::Colour([0.2, 0.2, 0.2, 1.0]));
    // Reads 16 bytes.
    assert!(matches!(colour([0; 4], PixelFormat::Etc1A4), ClearValue::Colour([_, _, _, 0.0])));
}

#[test]
fn the_largest_rectangle_that_can_be_copied() {
    let params = surface(PixelFormat::Rgba8, 64, 64, true);
    let row = 64 * 8 * 4;
    let copyable = |valid: &[Interval]| {
        let mut base = SurfaceBase::new(params.clone(), 0);
        base.mark_invalid(params.interval());
        valid.iter().for_each(|range| base.mark_valid(range.clone()));
        base.copyable(&params)
    };
    assert_eq!(copyable(&[]), None);
    assert_eq!(copyable(&[params.interval()]), Some(params.interval()));
    // Less than a tile, and a tile that is there in two halves.
    assert_eq!(copyable(&[range(0, 255)]), None);
    assert_eq!(copyable(&[range(128, 384)]), None);
    // Within a row, rounded to tiles.
    assert_eq!(copyable(&[range(100, 1100)]), Some(range(256, 1024)));
    // Over the end of a row: the longer part. With the same length the second.
    assert_eq!(copyable(&[range(row - 1024, row + 256)]), Some(range(row - 1024, row)));
    assert_eq!(copyable(&[range(row - 256, row + 256)]), Some(range(row, row + 256)));
    // Whole rows, without the parts around them.
    assert_eq!(copyable(&[range(row - 256, row * 3 + 512)]), Some(range(row, row * 3)));
    // The longest of several.
    assert_eq!(
        copyable(&[range(0, 256), range(row, row * 2), range(row * 4, row * 4 + 512)]),
        Some(range(row, row * 2))
    );
}

#[test]
fn validity() {
    let mut base = SurfaceBase::new(surface(PixelFormat::Rgba8, 16, 16, true), flag::PICKED);
    assert_eq!((base.modification_tick, base.sampled_in_summary), (1, u32::MAX));
    let whole = base.params.interval();
    assert!(!base.is_fully_invalid());
    base.mark_invalid(whole.clone());
    assert!(base.is_fully_invalid() && base.given.is_empty());
    base.mark_valid(range(256, 512));
    assert!(!base.is_fully_invalid());
    assert!(base.is_valid(&range(256, 512)) && !base.is_valid(&range(256, 513)));
    base.mark_invalid(range(256, 512));
    assert!(base.is_fully_invalid(), "the parts are one again");
    assert_eq!(base.given, Regions::from(range(256, 512)), "was valid once");
    let rows = Regions::of_rows(BASE, 16, 64, 3);
    base.mark_all_valid(&rows);
    assert!(base.is_valid(&range(64, 80)) && !base.is_valid(&range(16, 64)));
    assert_eq!(base.given.iter().count(), 4);
    base.mark_all_invalid(&rows);
    assert!(base.is_fully_invalid());
    assert_eq!(base.modification_tick, 6);

    assert!(base.overlaps(BASE.offset(1023), 1) && !base.overlaps(BASE.offset(1024), 1));
    assert!(!base.overlaps(PAddr(BASE.0 - 4), 4) && base.overlaps(PAddr(BASE.0 - 4), 5));
}

#[test]
fn a_replaced_texture_has_the_size_of_its_picture() {
    let mut base = SurfaceBase::new(surface(PixelFormat::Rgba8, 16, 8, true), 0);
    base.params.scale.scale = ResolutionScale::whole(2);
    assert_eq!((base.extent(false), base.extent(true)), ((16, 8), (32, 16)));
    let picture = CustomImage { width: 100, height: 50, format: CustomFormat::Bc7, levels: Vec::new() };
    base.material = Some(Arc::new(Material {
        hash: 0,
        colour_file: "a.png".into(),
        normal_file: Some("b.png".into()),
        images: Some((picture, None)).into(),
    }));
    assert!(base.has_normal_map() && !base.is_custom());
    assert_eq!(base.extent(true), (32, 16));
    base.flags |= flag::CUSTOM;
    base.params.custom_format = Some(CustomFormat::Bc7);
    assert!(base.is_custom());
    assert_eq!(base.extent(false), (100, 50));
}

fn target_regs() -> RasterizerRegs {
    let mut regs = RasterizerRegs::default();
    regs.set_viewport_size_x(0x45_E000); // 120.0: the exponent has 7 bits, with a bias of 63.
    regs.set_viewport_size_y(0x46_9000); // 200.0
    regs.scissor_test_mut().set_x1(8);
    regs.scissor_test_mut().set_y1(16);
    regs.scissor_test_mut().set_x2(231);
    regs.scissor_test_mut().set_y2(383);
    regs
}

#[test]
fn areas_of_a_draw() {
    let mut regs = target_regs();
    assert_eq!(regs.viewport_rect(), rect(0, 400, 240, 0));
    let scale = SurfaceScale { scale: ResolutionScale::whole(2), ..Default::default() };
    // The target is the lower part of a surface of 256x512.
    let surfaces = rect(0, 800, 480, 0);
    let areas = DrawAreas::new(&regs, &scale, surfaces, false);
    assert_eq!(areas.viewport, [0.0, 0.0, 480.0, 800.0]);
    assert_eq!(areas.scissor, rect(16, 768, 464, 32));
    assert_eq!(areas.draw, surfaces);

    // A viewport that goes over the edges is cut for the draw rectangle only.
    regs.viewport_corner_mut().set_x(-10);
    regs.viewport_corner_mut().set_y(40);
    let surfaces = rect(20, 820, 500, 20);
    let areas = DrawAreas::new(&regs, &scale, surfaces, false);
    assert_eq!(areas.viewport, [0.0, 100.0, 480.0, 800.0]);
    assert_eq!(areas.draw, rect(20, 820, 480, 100));
    assert_eq!(areas.scissor, rect(36, 788, 484, 52));
    assert_eq!(areas.rect_of(&scale, rect(0, 10, 10, 0)), rect(20, 40, 40, 20));

    // Upside down.
    let areas = DrawAreas::new(&regs, &scale, surfaces, true);
    assert_eq!(areas.viewport, [0.0, 20.0 - 80.0, 480.0, 800.0]);
    assert_eq!(areas.draw, rect(20, 740, 480, 20));
    assert_eq!(areas.scissor, rect(36, 400 - 52, 484, 400 - 788));
    assert_eq!(areas.rect_of(&scale, rect(0, 10, 10, 0)), rect(20, 820, 40, 800));

    // Between host pixels.
    let scale = SurfaceScale { scale: ResolutionScale::from_steps(5), half_x: true, half_y: false };
    regs.viewport_corner_mut().set_x(3);
    regs.viewport_corner_mut().set_y(1);
    let areas = DrawAreas::new(&regs, &scale, rect(0, 500, 150, 0), false);
    assert_eq!(areas.viewport, [1.875, 1.25, 150.0, 500.0]);
    assert_eq!(areas.draw, rect(2, 500, 150, 1));
}

#[test]
fn what_a_draw_has_written() {
    let regs = target_regs();
    let scale = SurfaceScale { scale: ResolutionScale::whole(2), ..Default::default() };
    let target = SurfaceParams { scale, ..surface(PixelFormat::Rgba8, 240, 400, true) };
    let mut areas = DrawAreas::new(&regs, &scale, target.scaled_rect(0), false);
    assert_eq!(areas.written(&scale, &target, 0), target.interval());
    // The upper row of tiles comes first.
    areas.draw = rect(0, 800, 480, 784);
    assert_eq!(areas.written(&scale, &target, 0), range(0, 240 * 8 * 4));
    // Half a guest pixel counts as a whole one: here it is the last row of the first tiles.
    areas.draw = rect(0, 785, 1, 784);
    assert_eq!(areas.written(&scale, &target, 0), range(0, 256));
    areas.draw = rect(5, 7, 5, 0);
    assert_eq!(areas.written(&scale, &target, 0), target.interval_of_rect(&rect(2, 4, 3, 0), 0));
}

#[test]
fn attachments() {
    let kinds = [SurfaceType::Colour, SurfaceType::Depth, SurfaceType::DepthStencil, SurfaceType::Texture];
    assert_eq!(kinds.map(FramebufferParams::attachment_index), [0, 1, 1, 0]);
}
