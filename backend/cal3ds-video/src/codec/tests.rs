// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-codec-packs`: tests of the texture codec.

use super::*;
use cal3ds_common::math::city_hash64;

const BASE: PAddr = PAddr(0x1800_0000);

/// xorshift64*, with which the C++ made the bytes for [`CPP`].
struct Bytes(u64);
impl Bytes {
    fn new() -> Self {
        Self(0x243F_6A88_85A3_08D3)
    }
    fn take(&mut self, count: u32) -> Vec<u8> {
        let mut next = || {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
        };
        (0..count).map(|_| next()).collect()
    }
}

fn picture(format: PixelFormat, width: u32, height: u32, is_tiled: bool) -> SurfaceParams {
    let mut params = SurfaceParams { addr: BASE, width, height, is_tiled, format, ..Default::default() };
    params.update();
    params
}
/// Bytes of a linear pixel.
fn host_bytes(params: &SurfaceParams, convert: bool) -> u32 {
    match (convert, params.is_tiled) {
        (true, _) => 4,
        (false, true) => params.format.bytes_per_pixel(),
        (false, false) => params.format.bits() / 8,
    }
}
fn decoded(params: &SurfaceParams, guest: &[u8], convert: bool) -> Vec<u8> {
    let mut out = vec![0; (params.width * params.height * host_bytes(params, convert)) as usize];
    decode(params, params.interval(), guest, &mut out, convert);
    out
}
fn encoded(params: &SurfaceParams, range: Range<u32>, host: &[u8], convert: bool) -> Vec<u8> {
    let mut out = vec![0; range.len()];
    encode(params, BASE.offset(range.start)..BASE.offset(range.end), host, &mut out, convert);
    out
}

const FORMATS: [PixelFormat; 17] = {
    use PixelFormat::*;
    [Rgba8, Rgb8, Rgb5A1, Rgb565, Rgba4, Ia8, Rg8, I8, A8, Ia4, I4, A4, Etc1, Etc1A4, D16, D24, D24S8]
};
fn of_number(number: u32) -> PixelFormat {
    FORMATS.into_iter().find(|&format| format as u32 == number).unwrap()
}

/// Format, tiled, converted, and the CityHash of all that `DecodeTexture` and `EncodeTexture` of the C++ gave for the
/// pictures and ranges of `the_cpp_gives_the_same`. Its SSE variant and its plain one agreed.
const CPP: [(u32, bool, bool, u64, u64); 39] = [
    (0, true, false, 0x3512_356B_C5CF_B5BD, 0xE093_13E5_B823_B5B8),
    (0, true, true, 0xAF15_ABAF_BCC6_F447, 0x7F55_E3BA_28F1_ADBF),
    (0, false, false, 0x18C0_3D3E_82A6_FDA5, 0x8AD5_4DEF_02EE_DB99),
    (0, false, true, 0x1162_DD96_A2A6_4980, 0x23B4_2CFF_6849_E3D7),
    (1, true, false, 0xC684_8A47_8404_A73C, 0x2748_E7DE_572F_5A66),
    (1, true, true, 0xDF85_B6A6_DD31_8E95, 0x3DFF_8D68_1B8E_ED85),
    (1, false, false, 0xFAF5_2B41_03B2_FA5D, 0x1637_A5AF_1FB5_F788),
    (1, false, true, 0xDAAA_F398_EC74_5621, 0x15AB_F9F0_1D07_C2C1),
    (2, true, false, 0xA181_6FBE_BF2D_59AB, 0xDDD1_1C9C_9949_AF57),
    (2, true, true, 0xD543_CE8B_8890_113E, 0x2FE3_CC38_E1B7_F809),
    (2, false, false, 0x5CDC_FA60_B68D_F3F7, 0xE342_AC69_7246_97FC),
    (2, false, true, 0x46F5_2F94_5590_1040, 0x17DA_3515_1BAA_F428),
    (3, true, false, 0xBC78_5D07_E161_FA56, 0x092D_47E5_8EE7_0DDF),
    (3, true, true, 0x1371_4E7B_D729_2AD4, 0x19DC_AF50_8EE9_83ED),
    (3, false, false, 0xA5E6_F9C1_B65D_A1EA, 0xACF8_4D2D_E4FD_4D4D),
    (3, false, true, 0xC5BC_371D_D241_2370, 0xD0B3_BF53_BE72_7285),
    (4, true, false, 0x1BEA_2E42_7BCB_0301, 0x7CBF_E881_5650_BB32),
    (4, true, true, 0x89C4_B793_0582_8396, 0xD382_1581_51EB_A19B),
    (4, false, false, 0xAC52_F886_EF4E_4951, 0x3047_68C9_B9D9_3106),
    (4, false, true, 0x42C3_69EE_A131_66B5, 0x4D7A_F140_1426_23C9),
    (5, true, false, 0xC14C_962A_A668_BA64, 0x3693_C4B3_FF1A_D6CB),
    (6, true, false, 0x2829_531B_5A28_03F0, 0x1981_D399_8F5D_5AE8),
    (7, true, false, 0x99A5_3AA6_0D82_4D77, 0x5982_92BC_BD95_DD23),
    (8, true, false, 0xD5FF_4E92_8D18_5ED5, 0x88EC_7411_1D2D_A129),
    (9, true, false, 0xE201_7CBF_67DF_8047, 0x85CC_F0F5_6C82_C018),
    (10, true, false, 0xDE2E_427E_D5EF_AAC5, 0xF951_D752_37EE_A6E7),
    (11, true, false, 0xD369_6E9F_A256_7BBE, 0x4A21_C6E8_F5F2_98F3),
    (12, true, false, 0xDC89_E7ED_49EB_B658, 0x9AE1_6A3B_2F90_404F),
    (13, true, false, 0x2945_53B5_3C3B_15D5, 0x9AE1_6A3B_2F90_404F),
    (14, true, false, 0xFBE2_7344_69F9_591C, 0xC2F7_D741_CD09_D462),
    (14, true, true, 0xF4C1_BB88_B6BD_DA56, 0x8B6E_4328_BD85_A2BE),
    (14, false, false, 0xCC39_FCC8_CA2C_502D, 0x7751_D165_8A52_9C1C),
    (14, false, true, 0xF397_1A94_813E_1140, 0x6D36_309F_0665_4A07),
    (16, true, false, 0x5E70_6E68_6EB9_24B1, 0x7C40_4F95_2AD7_BEE8),
    (16, true, true, 0x3EC2_68A2_AF24_D719, 0xB86B_8DA7_3413_23F9),
    (16, false, false, 0xAB8F_8066_8C75_2613, 0x133B_160B_55C8_D691),
    (16, false, true, 0x3C52_E57F_A334_962B, 0x29FA_A8FA_B09E_5CA1),
    (17, true, false, 0xF662_D09A_4E0E_DA1B, 0xF9A5_96E3_BAF8_7705),
    (17, false, false, 0x3FBF_AA1D_97BA_EE74, 0xB8C2_83C1_A594_66D8),
];

#[test]
fn the_cpp_gives_the_same() {
    let mut bytes = Bytes::new();
    for (number, tiled, convert, decoded_hash, encoded_hash) in CPP {
        let format = of_number(number);
        let (mut all_decoded, mut all_encoded) = (Vec::new(), Vec::new());
        for (width, height) in [(8, 8), (24, 16), (32, 32), (16, 64)] {
            let params = picture(format, width, height, tiled);
            all_decoded.extend(decoded(&params, &bytes.take(params.size), convert));
            if matches!(format, PixelFormat::Etc1 | PixelFormat::Etc1A4) {
                continue;
            }
            let mut host = bytes.take(width * height * host_bytes(&params, convert));
            if convert && format == PixelFormat::D24 {
                for pixel in host.as_chunks_mut::<4>().0 {
                    *pixel = decode_d24_to_float([pixel[0], pixel[1], pixel[2]]);
                }
            }
            let (size, tile) = (params.size, format.bits() * 8);
            for (start, end) in [
                (0, size),
                (1, size - 1),
                (3, 5),
                (tile - 1, tile + 1),
                (tile + 5, 3 * tile - 7),
                (2 * tile, 2 * tile + 1),
                (tile, size),
            ] {
                if start < size {
                    all_encoded.extend(encoded(&params, start..end.min(size), &host, convert));
                }
            }
        }
        let what = format!("{format:?}, tiled {tiled}, converted {convert}");
        assert_eq!(city_hash64(&all_decoded), decoded_hash, "decoding {what}");
        assert_eq!(city_hash64(&all_encoded), encoded_hash, "encoding {what}");
    }
    let params = picture(PixelFormat::Etc1, 24, 16, true);
    let mut blocks = vec![0; 192];
    transcode_etc1(&params, &bytes.take(192), &mut blocks);
    assert_eq!(city_hash64(&blocks), 0x7CFD_A393_DAB8_1A4F);
}

/// Place of a guest pixel in a tiled picture, `y` from the top, by its definition: the bits of x and y take turns.
fn tiled_index(x: u32, y: u32, width: u32) -> u32 {
    let bit = |value: u32, from: u32, to: u32| (value >> from & 1) << to;
    let in_tile = (0..3).map(|i| bit(x, i, 2 * i) | bit(y, i, 2 * i + 1)).sum::<u32>();
    (y / 8 * width / 8 + x / 8) * 64 + in_tile
}

#[test]
fn pixels_come_from_their_places() {
    let params = picture(PixelFormat::Rgba8, 40, 24, true);
    let guest: Vec<u8> = (0..40 * 24u32).flat_map(u32::to_le_bytes).collect();
    let host = decoded(&params, &guest, false);
    for (at, pixel) in host.as_chunks().0.iter().enumerate() {
        let (x, row) = (at as u32 % 40, at as u32 / 40);
        assert_eq!(u32::from_le_bytes(*pixel), tiled_index(x, 23 - row, 40), "{x} {row}");
    }
}

/// What is decoded and encoded again is what was there, for whole pictures and any part of one.
#[test]
fn round_trips() {
    let mut bytes = Bytes::new();
    for (number, tiled, convert, ..) in CPP {
        let format = of_number(number);
        // Depth as a float may come back as the next lower value, in the C++ as well.
        if matches!(format, PixelFormat::Etc1 | PixelFormat::Etc1A4) || (convert && format == PixelFormat::D24) {
            continue;
        }
        let params = picture(format, 24, 16, tiled);
        let guest = bytes.take(params.size);
        let host = decoded(&params, &guest, convert);
        for start in (0..params.size).step_by(29) {
            for end in (start + 1..=params.size).rev().step_by(31) {
                let part = encoded(&params, start..end, &host, convert);
                assert!(part == guest[start as usize..end as usize], "{params:?} {start}..{end} {convert}");
            }
        }
    }
    for depth in [0, 1, 0x12_3456, 0x80_0000, 0xFF_FFFE, 0xFF_FFFF] {
        let back = encode_d24_from_float(decode_d24_to_float(color::encode_d24(depth)));
        assert!(depth - color::decode_d24(back) <= 1, "{depth:x}");
    }
    assert_eq!(decode_d24_to_float([0xFF; 3]), 1f32.to_le_bytes());
}

/// A part of a texture is decoded into a picture of only that part.
#[test]
fn a_row_of_tiles_is_a_picture_of_its_own() {
    let whole = picture(PixelFormat::Rgb565, 32, 32, true);
    let guest = Bytes::new().take(whole.size);
    let host = decoded(&whole, &guest, true);
    let part = whole.from_interval(BASE.offset(1024)..BASE.offset(1536));
    assert_eq!((part.width, part.height), (32, 8));
    assert_eq!(decoded(&part, &guest[1024..1536], true), host[32 * 4 * 8..][..32 * 4 * 8]);
}

/// The other bytes of the row are not touched, and a source that is too short is no reason to stop the game.
#[test]
fn sizes_that_do_not_fit() {
    let params = picture(PixelFormat::Rgba8, 16, 16, true);
    let guest = Bytes::new().take(params.size);
    let mut half = vec![7; 1024];
    decode(&params, params.interval(), &guest[..256], &mut half[..512], false);
    assert_eq!(half, [7; 1024], "the first tile lies in the upper half");
    decode(&params, params.interval(), &guest[..256], &mut half, false);
    assert!(half[..512] == [7; 512] && half[512 + 32..][..32] == [7; 32] && half[512..][..32] != [7; 32]);

    let mut long = [7; 1024];
    encode(&params, BASE.offset(8)..BASE.offset(20), &guest, &mut long, false);
    assert!(long[..12] != [7; 12] && long[12..] == [7; 1012], "only the range is written");

    for (width, height) in [(0, 0), (4, 8), (8, 4), (12, 16), (20, 20), (u32::MAX, u32::MAX)] {
        let params = SurfaceParams { width, height, ..params.clone() };
        decode(&params, params.interval(), &guest, &mut half, false);
        encode(&params, params.interval(), &guest, &mut half, false);
    }
    for tiled in [false, true] {
        let mut out = [7; 64];
        let params = picture(PixelFormat::Etc1, 8, 8, tiled);
        encode(&params, params.interval(), &[1; 256], &mut out, false);
        decode(&params, params.interval(), &[1; 32], &mut out, true);
        assert_eq!(out, [7; 64], "neither exists");
    }
}

/// The conversions by rows against those of `math::color`, which are pixel by pixel.
#[test]
fn rows_agree_with_single_pixels() {
    fn check<const A: usize, const B: usize>(row: impl Fn(Row<A>) -> Row<B>, pixel: impl Fn([u8; A]) -> [u8; B]) {
        // Every value of two bytes, and as many of the others.
        let bytes: Vec<u8> = (0..=u16::MAX).flat_map(u16::to_le_bytes).chain(Bytes::new().take(24 << 12)).collect();
        for pixels in bytes.as_chunks().0.as_chunks().0 {
            assert_eq!(row(*pixels), pixels.map(&pixel), "{pixels:?}");
        }
    }
    check(rows::swap_rgba8, color::decode_rgba8);
    check(rows::swap_rgba8, color::encode_rgba8);
    check(rows::decode_rgb8, color::decode_rgb8);
    check(rows::encode_rgb8, color::encode_rgb8);
    check(rows::decode_rgb565, |pixel| color::decode_rgb565(u16::from_le_bytes(pixel)));
    check(rows::decode_rgb5a1, |pixel| color::decode_rgb5a1(u16::from_le_bytes(pixel)));
    check(rows::decode_rgba4, |pixel| color::decode_rgba4(u16::from_le_bytes(pixel)));
    check(rows::decode_ia8, color::decode_ia8);
    check(rows::decode_rg8, color::decode_rg8);
    check(rows::decode_i8, |[pixel]| color::decode_i8(pixel));
    check(rows::decode_a8, |[pixel]| color::decode_a8(pixel));
    check(rows::decode_ia4, |[pixel]| color::decode_ia4(pixel));
    check(rows::decode_d24s8, |pixel| u32::from_le_bytes(pixel).rotate_left(8).to_le_bytes());
    check(rows::encode_d24s8, |pixel| u32::from_le_bytes(pixel).rotate_right(8).to_le_bytes());
}

/// One pixel of a block, by the description of the format (`etc1.h` of the C++ does the same).
fn etc1_pixel(block: u64, x: u32, y: u32) -> [u8; 3] {
    let bit = |at: u32| (block >> at & 1) as i32;
    let field = |at: u32, bits: u32| (block >> at) as i32 & ((1 << bits) - 1);
    let second = if bit(32) != 0 { y >= 2 } else { x >= 2 };
    let texel = x * 4 + y;
    let table = [[2, 8], [5, 17], [9, 29], [13, 42], [18, 60], [24, 80], [33, 106], [47, 183]];
    let size = table[field(if second { 34 } else { 37 }, 3) as usize][bit(texel) as usize];
    let modifier = if bit(texel + 16) != 0 { -size } else { size };
    [56, 48, 40].map(|at| {
        let base = if bit(33) != 0 {
            let delta = if second { (field(at, 3) ^ 4) - 4 } else { 0 };
            let value = (field(at + 3, 5) + delta) & 0xFF;
            (value << 3 | value >> 2) & 0xFF
        } else {
            field(if second { at } else { at + 4 }, 4) * 17
        };
        (base + modifier).clamp(0, 255) as u8
    })
}

#[test]
fn etc1_is_what_the_format_says() {
    for tile in Bytes::new().take(64 * 500).as_chunks::<16>().0.as_chunks::<4>().0 {
        let (mut with_alpha, mut without) = ([[0; 4]; 64], [[0; 4]; 64]);
        decode_etc1_tile(tile, AreaMut { area: &mut with_alpha, width: 8 });
        let colours = tile.map(|block| *block.last_chunk::<8>().unwrap());
        decode_etc1_tile(&colours, AreaMut { area: &mut without, width: 8 });
        for at in 0..64u32 {
            let (x, y) = (at % 8, at / 8);
            let block = &tile[(y / 4 * 2 + x / 4) as usize];
            let [alpha, colour] = [0, 8].map(|at| u64::from_le_bytes(*block[at..].first_chunk().unwrap()));
            let [r, g, b] = etc1_pixel(colour, x % 4, y % 4);
            let a = (alpha >> (4 * (x % 4 * 4 + y % 4)) & 0xF) as u8 * 17;
            let at = (at ^ 56) as usize; // The bottom row is first.
            assert_eq!(with_alpha[at], [r, g, b, a]);
            assert_eq!(without[at], [r, g, b, 255]);
        }
    }
}

/// The host decodes the blocks to the picture that `decode` makes, only the other way up.
#[test]
fn transcoded_blocks_show_the_same_picture() {
    let params = picture(PixelFormat::Etc1, 24, 16, true);
    let guest = Bytes::new().take(params.size);
    let host = decoded(&params, &guest, false);
    let mut blocks = vec![0; guest.len() + 8];
    transcode_etc1(&params, &guest, &mut blocks);
    assert_eq!(blocks[guest.len()..], [0; 8]);
    for (at, pixel) in host.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (at as u32 % 24, 15 - at as u32 / 24);
        let block = blocks[((y / 4 * 6 + x / 4) * 8) as usize..].first_chunk().unwrap();
        assert_eq!(pixel[..3], etc1_pixel(u64::from_be_bytes(*block), x % 4, y % 4));
    }
    transcode_etc1(&SurfaceParams { width: 4, ..params }, &guest, &mut []);
}

#[test]
fn levels_and_sizes() {
    assert_eq!([0, 3, 7, u32::MAX].map(|max| mip_levels(128, 128, max)), [1, 4, 5, 5]);
    assert_eq!((mip_levels(128, 16, 7), mip_levels(8, 1024, 7)), (2, 1));

    // Mario Kart 7, 0x181DC280, 128x128 ETC1 with 4 levels: ends exactly at 0x181DED00, where the next one starts.
    assert_eq!(texture_size(128, 128, 4, 0), 0x2000);
    assert_eq!(0x181D_C280 + texture_size(128, 128, 4, 3), 0x181D_ED00);
    // Ends at the level of 8x8, or where one side is 8.
    assert_eq!(texture_size(128, 128, 4, 7), 0x2AA0);
    assert_eq!(texture_size(128, 64, 16, 7), (128 * 64 + 64 * 32 + 32 * 16 + 16 * 8) * 2);
    for max_level in 0..5 {
        let mut params = picture(PixelFormat::Etc1, 128, 128, true);
        params.levels = mip_levels(128, 128, max_level);
        params.update();
        assert_eq!(texture_size(128, 128, 4, max_level), params.size);
    }
}
