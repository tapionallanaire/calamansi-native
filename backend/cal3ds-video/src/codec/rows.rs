// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-codec-packs`: conversions of eight pixels in a row, with 128-bit vectors.
//!
//! The steps are those of the C++ for NEON and SSE. Left to itself the compiler makes vectors of some of these loops and
//! not of others: on a PC, ETC1 and the formats of 16 bits took three to eight times as long as with the SSE of the C++.

use bytemuck::cast;
use vector::V128;

/// Eight pixels of `N` bytes.
pub type Row<const N: usize> = [[u8; N]; 8];

#[cfg(target_arch = "aarch64")]
mod vector {
    use std::arch::aarch64::*;
    use std::ops::{BitAnd, BitOr};

    #[derive(Clone, Copy)]
    pub struct V128(uint8x16_t);

    // SAFETY, for all of them: every arm64 processor this is built for has NEON, and the two that take an address get
    // that of an array of 16 bytes.
    impl V128 {
        #[inline(always)]
        fn wide(self, op: impl FnOnce(uint16x8_t) -> uint16x8_t) -> Self {
            Self(unsafe { vreinterpretq_u8_u16(op(vreinterpretq_u16_u8(self.0))) })
        }
        #[inline(always)]
        fn words(self) -> uint16x8_t {
            unsafe { vreinterpretq_u16_u8(self.0) }
        }
        #[inline(always)]
        pub fn new(bytes: [u8; 16]) -> Self {
            Self(unsafe { vld1q_u8(bytes.as_ptr()) })
        }
        #[inline(always)]
        pub fn bytes(self) -> [u8; 16] {
            let mut bytes = [0; 16];
            unsafe { vst1q_u8(bytes.as_mut_ptr(), self.0) };
            bytes
        }
        #[inline(always)]
        pub fn shuffle(self, places: [u8; 16]) -> Self {
            Self(unsafe { vqtbl1q_u8(self.0, Self::new(places).0) })
        }
        #[inline(always)]
        pub fn shr16<const N: i32>(self) -> Self {
            self.wide(|v| unsafe { vshrq_n_u16::<N>(v) })
        }
        #[inline(always)]
        pub fn shl16<const N: i32>(self) -> Self {
            self.wide(|v| unsafe { vshlq_n_u16::<N>(v) })
        }
        #[inline(always)]
        pub fn negate16(self) -> Self {
            self.wide(|v| unsafe { vsubq_u16(vdupq_n_u16(0), v) })
        }
        #[inline(always)]
        pub fn zip8(self, other: Self) -> [Self; 2] {
            unsafe { [Self(vzip1q_u8(self.0, other.0)), Self(vzip2q_u8(self.0, other.0))] }
        }
        #[inline(always)]
        pub fn zip16(self, other: Self) -> [Self; 2] {
            let (a, b) = (self.words(), other.words());
            unsafe { [Self(vreinterpretq_u8_u16(vzip1q_u16(a, b))), Self(vreinterpretq_u8_u16(vzip2q_u16(a, b)))] }
        }
        #[inline(always)]
        pub fn saturating_add(self, other: Self) -> Self {
            Self(unsafe { vqaddq_u8(self.0, other.0) })
        }
        #[inline(always)]
        pub fn saturating_sub(self, other: Self) -> Self {
            Self(unsafe { vqsubq_u8(self.0, other.0) })
        }
    }
    impl BitAnd for V128 {
        type Output = Self;
        #[inline(always)]
        fn bitand(self, other: Self) -> Self {
            Self(unsafe { vandq_u8(self.0, other.0) })
        }
    }
    impl BitOr for V128 {
        type Output = Self;
        #[inline(always)]
        fn bitor(self, other: Self) -> Self {
            Self(unsafe { vorrq_u8(self.0, other.0) })
        }
    }
}

/// The same without NEON, for hosts that only run tests, and what each step means.
#[cfg(any(not(target_arch = "aarch64"), test))]
mod plain {
    use bytemuck::cast;
    use std::array::from_fn;
    use std::ops::{BitAnd, BitOr};

    #[derive(Clone, Copy)]
    pub struct V128([u8; 16]);

    impl V128 {
        fn wide(self, op: impl Fn(u16) -> u16) -> Self {
            Self(cast(cast::<_, [u16; 8]>(self.0).map(op)))
        }
        pub fn new(bytes: [u8; 16]) -> Self {
            Self(bytes)
        }
        pub fn bytes(self) -> [u8; 16] {
            self.0
        }
        /// The bytes at these places, and 0 for a place that does not exist.
        pub fn shuffle(self, places: [u8; 16]) -> Self {
            Self(places.map(|at| self.0.get(at as usize).copied().unwrap_or(0)))
        }
        pub fn shr16<const N: i32>(self) -> Self {
            self.wide(|v| v >> N)
        }
        pub fn shl16<const N: i32>(self) -> Self {
            self.wide(|v| v << N)
        }
        pub fn negate16(self) -> Self {
            self.wide(u16::wrapping_neg)
        }
        /// The first bytes of both take turns, and then the last ones.
        pub fn zip8(self, other: Self) -> [Self; 2] {
            [0, 8].map(|half| Self(from_fn(|at| if at % 2 == 0 { self } else { other }.0[half + at / 2])))
        }
        pub fn zip16(self, other: Self) -> [Self; 2] {
            let (a, b): ([u16; 8], [u16; 8]) = (cast(self.0), cast(other.0));
            [0, 4].map(|half| Self(cast::<[u16; 8], _>(from_fn(|at| if at % 2 == 0 { a } else { b }[half + at / 2]))))
        }
        pub fn saturating_add(self, other: Self) -> Self {
            Self(from_fn(|at| self.0[at].saturating_add(other.0[at])))
        }
        pub fn saturating_sub(self, other: Self) -> Self {
            Self(from_fn(|at| self.0[at].saturating_sub(other.0[at])))
        }
    }
    impl BitAnd for V128 {
        type Output = Self;
        fn bitand(self, other: Self) -> Self {
            Self(from_fn(|at| self.0[at] & other.0[at]))
        }
    }
    impl BitOr for V128 {
        type Output = Self;
        fn bitor(self, other: Self) -> Self {
            Self(from_fn(|at| self.0[at] | other.0[at]))
        }
    }
}
#[cfg(not(target_arch = "aarch64"))]
use plain as vector;

/// Little-endian, in every lane.
#[inline(always)]
fn splat8(value: u8) -> V128 {
    V128::new([value; 16])
}
#[inline(always)]
fn splat16(value: u16) -> V128 {
    V128::new(cast([value; 8]))
}
/// Eight bytes and zeros behind them.
#[inline(always)]
fn low(bytes: [u8; 8]) -> V128 {
    V128::new(cast([bytes, [0; 8]]))
}
#[inline(always)]
fn row(halves: [V128; 2]) -> Row<4> {
    cast(halves.map(V128::bytes))
}
/// Two shuffles of one vector.
#[inline(always)]
fn spread(v: V128, first: [u8; 16], second: [u8; 16]) -> [V128; 2] {
    [v.shuffle(first), v.shuffle(second)]
}
#[inline(always)]
fn opaque(halves: [V128; 2]) -> [V128; 2] {
    let alpha = V128::new(cast([[0, 0, 0, 0xFFu8]; 4]));
    halves.map(|v| v | alpha)
}
/// Each byte, which is 0 to 15, times 17.
#[inline(always)]
fn expand_4(v: V128) -> V128 {
    v | v.shl16::<4>()
}
/// The lower and the upper halves of the bytes, expanded.
#[inline(always)]
fn nibbles(v: V128) -> [V128; 2] {
    [v, v.shr16::<4>()].map(|v| expand_4(v & splat8(0xF)))
}

const NONE: u8 = 0x80;

#[inline(always)]
fn shuffle_words(pixels: Row<4>, places: [u8; 4]) -> Row<4> {
    let places = std::array::from_fn(|at| places[at % 4] + (at / 4 * 4) as u8);
    row(cast::<_, [[u8; 16]; 2]>(pixels).map(|half| V128::new(half).shuffle(places)))
}
/// ABGR to RGBA and back.
#[inline(always)]
pub fn swap_rgba8(pixels: Row<4>) -> Row<4> {
    shuffle_words(pixels, [3, 2, 1, 0])
}
/// The stencil goes to the lowest byte, where the host has it, and back.
#[inline(always)]
pub fn decode_d24s8(pixels: Row<4>) -> Row<4> {
    shuffle_words(pixels, [3, 0, 1, 2])
}
#[inline(always)]
pub fn encode_d24s8(pixels: Row<4>) -> Row<4> {
    shuffle_words(pixels, [1, 2, 3, 0])
}

#[inline(always)]
pub fn decode_rgb8(pixels: Row<3>) -> Row<4> {
    let bytes: [u8; 24] = cast(pixels);
    let first = V128::new(*bytes.first_chunk().unwrap());
    let second = V128::new(*bytes.last_chunk().unwrap());
    row(opaque([
        first.shuffle([2, 1, 0, NONE, 5, 4, 3, NONE, 8, 7, 6, NONE, 11, 10, 9, NONE]),
        second.shuffle([6, 5, 4, NONE, 9, 8, 7, NONE, 12, 11, 10, NONE, 15, 14, 13, NONE]),
    ]))
}
#[inline(always)]
pub fn encode_rgb8(pixels: Row<4>) -> Row<3> {
    const N: u8 = NONE;
    let [first, second] = cast::<_, [[u8; 16]; 2]>(pixels).map(V128::new);
    let start = first.shuffle([2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, N, N, N, N])
        | second.shuffle([N, N, N, N, N, N, N, N, N, N, N, N, 2, 1, 0, 6]);
    let end = second.shuffle([5, 4, 10, 9, 8, 14, 13, 12, N, N, N, N, N, N, N, N]);
    let mut bytes = [0; 24];
    bytes[..16].copy_from_slice(&start.bytes());
    bytes[16..].copy_from_slice(&end.bytes()[..8]);
    cast(bytes)
}

/// Red and green in one vector, blue and alpha in another, each in lanes of 16 bits.
#[inline(always)]
fn from_channels(r: V128, g: V128, b: V128, a: V128) -> Row<4> {
    row((r | g.shl16::<8>()).zip16(b | a))
}
#[inline(always)]
pub fn decode_rgb565(pixels: Row<2>) -> Row<4> {
    let p = V128::new(cast(pixels));
    let r = p.shr16::<8>() & splat16(0xF8) | p.shr16::<13>();
    let g = p.shr16::<3>() & splat16(0xFC) | p.shr16::<9>() & splat16(3);
    let b = p.shl16::<3>() & splat16(0xF8) | p.shr16::<2>() & splat16(7);
    from_channels(r, g, b, splat16(0xFF00))
}
#[inline(always)]
pub fn decode_rgb5a1(pixels: Row<2>) -> Row<4> {
    let p = V128::new(cast(pixels));
    let r = p.shr16::<8>() & splat16(0xF8) | p.shr16::<13>();
    let g = p.shr16::<3>() & splat16(0xF8) | p.shr16::<8>() & splat16(7);
    let b = p.shl16::<2>() & splat16(0xF8) | p.shr16::<3>() & splat16(7);
    let a = (p & splat16(1)).negate16() & splat16(0xFF00);
    from_channels(r, g, b, a)
}
#[inline(always)]
pub fn decode_rgba4(pixels: Row<2>) -> Row<4> {
    let swapped = V128::new(cast(pixels)).shuffle([1, 0, 3, 2, 5, 4, 7, 6, 9, 8, 11, 10, 13, 12, 15, 14]);
    let [low, high] = nibbles(swapped);
    row(high.zip8(low))
}
#[inline(always)]
pub fn decode_ia8(pixels: Row<2>) -> Row<4> {
    row(spread(
        V128::new(cast(pixels)),
        [1, 1, 1, 0, 3, 3, 3, 2, 5, 5, 5, 4, 7, 7, 7, 6],
        [9, 9, 9, 8, 11, 11, 11, 10, 13, 13, 13, 12, 15, 15, 15, 14],
    ))
}
#[inline(always)]
pub fn decode_rg8(pixels: Row<2>) -> Row<4> {
    row(opaque(spread(
        V128::new(cast(pixels)),
        [1, 0, NONE, NONE, 3, 2, NONE, NONE, 5, 4, NONE, NONE, 7, 6, NONE, NONE],
        [9, 8, NONE, NONE, 11, 10, NONE, NONE, 13, 12, NONE, NONE, 15, 14, NONE, NONE],
    )))
}
#[inline(always)]
pub fn decode_i8(pixels: Row<1>) -> Row<4> {
    row(opaque(spread(
        low(cast(pixels)),
        [0, 0, 0, NONE, 1, 1, 1, NONE, 2, 2, 2, NONE, 3, 3, 3, NONE],
        [4, 4, 4, NONE, 5, 5, 5, NONE, 6, 6, 6, NONE, 7, 7, 7, NONE],
    )))
}
#[inline(always)]
pub fn decode_a8(pixels: Row<1>) -> Row<4> {
    const N: u8 = NONE;
    row(spread(
        low(cast(pixels)),
        [N, N, N, 0, N, N, N, 1, N, N, N, 2, N, N, N, 3],
        [N, N, N, 4, N, N, N, 5, N, N, N, 6, N, N, N, 7],
    ))
}
#[inline(always)]
pub fn decode_ia4(pixels: Row<1>) -> Row<4> {
    let [alpha, intensity] = nibbles(low(cast(pixels)));
    // Pairs of intensity and alpha.
    row(spread(
        intensity.zip8(alpha)[0],
        [0, 0, 0, 1, 2, 2, 2, 3, 4, 4, 4, 5, 6, 6, 6, 7],
        [8, 8, 8, 9, 10, 10, 10, 11, 12, 12, 12, 13, 14, 14, 14, 15],
    ))
}

/// A tile of 4 bits a pixel as rows of 8 bits a pixel.
#[inline(always)]
pub fn expand_nibble_tile(tile: &[[u8; 1]; 32]) -> [Row<1>; 8] {
    // The upper four rows are in the first 16 bytes, the lower four in the others.
    const ROWS: [u8; 16] = [0, 2, 8, 10, 1, 3, 9, 11, 4, 6, 12, 14, 5, 7, 13, 15];
    let halves: [[u8; 16]; 2] = cast(*tile);
    cast(halves.map(|half| {
        let [first, second] = nibbles(V128::new(half).shuffle(ROWS));
        first.zip8(second).map(V128::bytes)
    }))
}
/// The 16 alpha values of 4 bits that lie before a block of ETC1A4.
#[inline(always)]
pub fn expand_alpha(alpha: [u8; 8]) -> [u8; 16] {
    let [first, second] = nibbles(low(alpha));
    first.zip8(second)[0].bytes()
}

/// What each of the four indices adds to a colour and what it takes from it, by the table that a half of a block chooses.
const ETC1_STEPS: [([u8; 16], [u8; 16]); 8] = {
    let tables = [[2, 8], [5, 17], [9, 29], [13, 42], [18, 60], [24, 80], [33, 106], [47, 183]];
    let mut steps = [([0; 16], [0; 16]); 8];
    let mut at = 0;
    while at < 8 * 6 {
        let (table, index, channel) = (at / 6, at / 3 % 2, at % 3);
        steps[table].0[index * 4 + channel] = tables[table][index];
        steps[table].1[8 + index * 4 + channel] = tables[table][index];
        at += 1;
    }
    steps
};
/// The four colours of a half of an ETC1 block. The fourth byte stays as it is.
#[inline(always)]
pub fn etc1_palette(base: [u8; 4], table: usize) -> [[u8; 4]; 4] {
    let (more, less) = ETC1_STEPS[table];
    cast(V128::new(cast([base; 4])).saturating_add(V128::new(more)).saturating_sub(V128::new(less)).bytes())
}

/// NEON does what the plain steps do. Runs where the tests run on arm64.
#[cfg(all(test, target_arch = "aarch64"))]
#[test]
fn neon_is_the_same_as_the_plain_steps() {
    use plain::V128 as Plain;
    let mut state = 1u32;
    let mut bytes = || -> [u8; 16] {
        std::array::from_fn(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
    };
    for _ in 0..1000 {
        let (a, b) = (bytes(), bytes());
        let (v, w, p, q) = (V128::new(a), V128::new(b), Plain::new(a), Plain::new(b));
        assert_eq!(v.shuffle(b).bytes(), p.shuffle(b).bytes());
        assert_eq!(v.shuffle(b.map(|at| at % 16)).bytes(), p.shuffle(b.map(|at| at % 16)).bytes());
        assert_eq!(v.shr16::<3>().bytes(), p.shr16::<3>().bytes());
        assert_eq!(v.shl16::<4>().bytes(), p.shl16::<4>().bytes());
        assert_eq!(v.negate16().bytes(), p.negate16().bytes());
        assert_eq!(v.zip8(w).map(V128::bytes), p.zip8(q).map(Plain::bytes));
        assert_eq!(v.zip16(w).map(V128::bytes), p.zip16(q).map(Plain::bytes));
        assert_eq!(v.saturating_add(w).bytes(), p.saturating_add(q).bytes());
        assert_eq!(v.saturating_sub(w).bytes(), p.saturating_sub(q).bytes());
        assert_eq!((v & w).bytes(), (p & q).bytes());
        assert_eq!((v | w).bytes(), (p | q).bytes());
    }
}
