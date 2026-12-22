// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-math-strings`: hashes (`common/hash.h`, `common/cityhash.cpp`).
//!
//! CityHash is a port of Google's CityHash 1.1, Copyright (c) 2011 Google, Inc., by Geoff Pike and Jyrki Alakuijala,
//! under the MIT licence. XXH3 follows the specification of xxHash by Yann Collet.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(*data[at..].first_chunk().unwrap())
}
fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(*data[at..].first_chunk().unwrap())
}

// Some primes between 2^63 and 2^64.
const K0: u64 = 0xc3a5_c85c_97cb_3127;
const K1: u64 = 0xb492_b66f_be98_f273;
const K2: u64 = 0x9ae1_6a3b_2f90_404f;

fn shift_mix(value: u64) -> u64 {
    value ^ value >> 47
}
/// Murmur-inspired.
fn mix16(u: u64, v: u64, mul: u64) -> u64 {
    let a = shift_mix((u ^ v).wrapping_mul(mul));
    shift_mix((v ^ a).wrapping_mul(mul)).wrapping_mul(mul)
}
/// Hashes 128 bits down to 64.
pub fn hash_128_to_64(low: u64, high: u64) -> u64 {
    mix16(low, high, 0x9ddf_ea08_eb38_2d69)
}

fn city_0_to_16(s: &[u8]) -> u64 {
    let len = s.len();
    let mul = K2.wrapping_add(len as u64 * 2);
    match len {
        8.. => {
            let a = u64_at(s, 0).wrapping_add(K2);
            let b = u64_at(s, len - 8);
            let c = b.rotate_right(37).wrapping_mul(mul).wrapping_add(a);
            let d = a.rotate_right(25).wrapping_add(b).wrapping_mul(mul);
            mix16(c, d, mul)
        }
        4.. => mix16(len as u64 + (u64::from(u32_at(s, 0)) << 3), u32_at(s, len - 4).into(), mul),
        1.. => {
            let y = u64::from(s[0]) + (u64::from(s[len >> 1]) << 8);
            let z = len as u64 + (u64::from(s[len - 1]) << 2);
            shift_mix(y.wrapping_mul(K2) ^ z.wrapping_mul(K0)).wrapping_mul(K2)
        }
        0 => K2,
    }
}
fn city_17_to_32(s: &[u8]) -> u64 {
    let len = s.len();
    let mul = K2.wrapping_add(len as u64 * 2);
    let a = u64_at(s, 0).wrapping_mul(K1);
    let b = u64_at(s, 8);
    let c = u64_at(s, len - 8).wrapping_mul(mul);
    let d = u64_at(s, len - 16).wrapping_mul(K2);
    mix16(
        a.wrapping_add(b).rotate_right(43).wrapping_add(c.rotate_right(30)).wrapping_add(d),
        a.wrapping_add(b.wrapping_add(K2).rotate_right(18)).wrapping_add(c),
        mul,
    )
}
fn city_33_to_64(s: &[u8]) -> u64 {
    let len = s.len();
    let mul = K2.wrapping_add(len as u64 * 2);
    let a = u64_at(s, 0).wrapping_mul(K2);
    let b = u64_at(s, 8);
    let c = u64_at(s, len - 24);
    let d = u64_at(s, len - 32);
    let e = u64_at(s, 16).wrapping_mul(K2);
    let f = u64_at(s, 24).wrapping_mul(9);
    let g = u64_at(s, len - 8);
    let h = u64_at(s, len - 16).wrapping_mul(mul);
    let ag = a.wrapping_add(g);
    let ef = e.wrapping_add(f);
    let u = ag.rotate_right(43).wrapping_add(b.rotate_right(30).wrapping_add(c).wrapping_mul(9));
    let v = (ag ^ d).wrapping_add(f).wrapping_add(1);
    let w = u.wrapping_add(v).wrapping_mul(mul).swap_bytes().wrapping_add(h);
    let x = ef.rotate_right(42).wrapping_add(c);
    let y = v.wrapping_add(w).wrapping_mul(mul).swap_bytes().wrapping_add(g).wrapping_mul(mul);
    let z = ef.wrapping_add(c);
    let a = x.wrapping_add(z).wrapping_mul(mul).wrapping_add(y).swap_bytes().wrapping_add(b);
    let b = shift_mix(z.wrapping_add(a).wrapping_mul(mul).wrapping_add(d).wrapping_add(h)).wrapping_mul(mul);
    b.wrapping_add(x)
}

/// 16 bytes for the 32 at `at`. Quick and dirty: callers do best to use "random-looking" values for `a` and `b`.
fn weak_hash_32(s: &[u8], at: usize, a: u64, b: u64) -> (u64, u64) {
    let [w, x, y, z] = std::array::from_fn(|i| u64_at(s, at + 8 * i));
    let a = a.wrapping_add(w);
    let b = b.wrapping_add(a).wrapping_add(z).rotate_right(21);
    let sum = a.wrapping_add(x).wrapping_add(y);
    (sum.wrapping_add(z), b.wrapping_add(sum.rotate_right(44)).wrapping_add(a))
}

/// 56 bytes of state for long texts.
struct CityState {
    v: (u64, u64),
    w: (u64, u64),
    x: u64,
    y: u64,
    z: u64,
}
impl CityState {
    fn chunk(&mut self, s: &[u8; 64]) {
        let Self { v, w, x, y, z } = self;
        *x = x.wrapping_add(*y).wrapping_add(v.0).wrapping_add(u64_at(s, 8)).rotate_right(37).wrapping_mul(K1);
        *y = y.wrapping_add(v.1).wrapping_add(u64_at(s, 48)).rotate_right(42).wrapping_mul(K1);
        *x ^= w.1;
        *y = y.wrapping_add(v.0).wrapping_add(u64_at(s, 40));
        *z = z.wrapping_add(w.0).rotate_right(33).wrapping_mul(K1);
        *v = weak_hash_32(s, 0, v.1.wrapping_mul(K1), x.wrapping_add(w.0));
        *w = weak_hash_32(s, 32, z.wrapping_add(w.1), y.wrapping_add(u64_at(s, 16)));
        std::mem::swap(z, x);
    }
}

/// CityHash64 1.1. Texture packs name pictures by it, so the result must match the C++ bit for bit.
pub fn city_hash64(data: &[u8]) -> u64 {
    let len = data.len();
    match len {
        0..=16 => return city_0_to_16(data),
        17..=32 => return city_17_to_32(data),
        33..=64 => return city_33_to_64(data),
        _ => {}
    }
    // The end first; then the whole chunks before it.
    let x = u64_at(data, len - 40);
    let y = u64_at(data, len - 16).wrapping_add(u64_at(data, len - 56));
    let z = hash_128_to_64(u64_at(data, len - 48).wrapping_add(len as u64), u64_at(data, len - 24));
    let mut state = CityState {
        v: weak_hash_32(data, len - 64, len as u64, z),
        w: weak_hash_32(data, len - 32, y.wrapping_add(K1), x),
        x: x.wrapping_mul(K1).wrapping_add(u64_at(data, 0)),
        y,
        z,
    };
    for chunk in data[..(len - 1) & !63].as_chunks().0 {
        state.chunk(chunk);
    }
    let CityState { v, w, x, y, z } = state;
    hash_128_to_64(
        hash_128_to_64(v.0, w.0).wrapping_add(shift_mix(y).wrapping_mul(K1)).wrapping_add(z),
        hash_128_to_64(v.1, w.1).wrapping_add(x),
    )
}
pub fn city_hash64_with_seed(data: &[u8], seed: u64) -> u64 {
    city_hash64_with_seeds(data, K2, seed)
}
pub fn city_hash64_with_seeds(data: &[u8], seed0: u64, seed1: u64) -> u64 {
    hash_128_to_64(city_hash64(data).wrapping_sub(seed0), seed1)
}

/// For less than 128 bytes. Based on City and Murmur.
fn city_murmur(s: &[u8], [mut a, mut b]: [u64; 2]) -> [u64; 2] {
    let len = s.len();
    let (mut c, mut d);
    if len <= 16 {
        a = shift_mix(a.wrapping_mul(K1)).wrapping_mul(K1);
        c = b.wrapping_mul(K1).wrapping_add(city_0_to_16(s));
        d = shift_mix(a.wrapping_add(if len >= 8 { u64_at(s, 0) } else { c }));
    } else {
        c = hash_128_to_64(u64_at(s, len - 8).wrapping_add(K1), a);
        d = hash_128_to_64(b.wrapping_add(len as u64), c.wrapping_add(u64_at(s, len - 16)));
        a = a.wrapping_add(d);
        // The last 16 bytes are in already.
        for at in (0..len - 16).step_by(16) {
            a = (a ^ shift_mix(u64_at(s, at).wrapping_mul(K1)).wrapping_mul(K1)).wrapping_mul(K1);
            b ^= a;
            c = (c ^ shift_mix(u64_at(s, at + 8).wrapping_mul(K1)).wrapping_mul(K1)).wrapping_mul(K1);
            d ^= c;
        }
    }
    a = hash_128_to_64(a, c);
    b = hash_128_to_64(d, b);
    [a ^ b, hash_128_to_64(b, a)]
}

pub fn city_hash128(data: &[u8]) -> [u64; 2] {
    if data.len() >= 16 {
        city_hash128_with_seed(&data[16..], [u64_at(data, 0), u64_at(data, 8).wrapping_add(K0)])
    } else {
        city_hash128_with_seed(data, [K0, K1])
    }
}
pub fn city_hash128_with_seed(s: &[u8], seed: [u64; 2]) -> [u64; 2] {
    let len = s.len();
    if len < 128 {
        return city_murmur(s, seed);
    }
    let [x, y] = seed;
    let z = (len as u64).wrapping_mul(K1);
    let v0 = (y ^ K1).rotate_right(49).wrapping_mul(K1).wrapping_add(u64_at(s, 0));
    let mut state = CityState {
        v: (v0, v0.rotate_right(42).wrapping_mul(K1).wrapping_add(u64_at(s, 8))),
        w: (
            y.wrapping_add(z).rotate_right(35).wrapping_mul(K1).wrapping_add(x),
            x.wrapping_add(u64_at(s, 88)).rotate_right(53).wrapping_mul(K1),
        ),
        x,
        y,
        z,
    };
    for chunk in s[..len & !127].as_chunks().0 {
        state.chunk(chunk);
    }
    let CityState { mut v, mut w, mut x, mut y, mut z } = state;
    x = x.wrapping_add(v.0.wrapping_add(z).rotate_right(49).wrapping_mul(K0));
    y = y.wrapping_mul(K0).wrapping_add(w.1.rotate_right(37));
    z = z.wrapping_mul(K0).wrapping_add(w.0.rotate_right(27));
    w.0 = w.0.wrapping_mul(9);
    v.0 = v.0.wrapping_mul(K0);
    // Up to four pieces of 32 bytes from the end of `s`; the last may reach back into bytes that were hashed already.
    let mut done = 0;
    while done < len & 127 {
        done += 32;
        let at = len - done;
        y = x.wrapping_add(y).rotate_right(42).wrapping_mul(K0).wrapping_add(v.1);
        w.0 = w.0.wrapping_add(u64_at(s, at + 16));
        x = x.wrapping_mul(K0).wrapping_add(w.0);
        z = z.wrapping_add(w.1).wrapping_add(u64_at(s, at));
        w.1 = w.1.wrapping_add(v.0);
        v = weak_hash_32(s, at, v.0.wrapping_add(z), v.1);
        v.0 = v.0.wrapping_mul(K0);
    }
    // Two different ways from 56 bytes to 8 give the 16.
    let x = hash_128_to_64(x, v.0);
    let y = hash_128_to_64(y.wrapping_add(z), w.0);
    [hash_128_to_64(x.wrapping_add(v.1), w.1).wrapping_add(y), hash_128_to_64(x.wrapping_add(w.1), y.wrapping_add(v.1))]
}

const P32_1: u64 = 0x9E37_79B1;
const P32_2: u64 = 0x85EB_CA77;
const P32_3: u64 = 0xC2B2_AE3D;
const P64_1: u64 = 0x9E37_79B1_85EB_CA87;
const P64_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const P64_3: u64 = 0x1656_67B1_9E37_79F9;
const P64_4: u64 = 0x85EB_CA77_C2B2_AE63;
const P64_5: u64 = 0x27D4_EB2F_1656_67C5;

/// The default secret of XXH3.
#[rustfmt::skip]
const SECRET: [u8; 192] = [
    0xb8, 0xfe, 0x6c, 0x39, 0x23, 0xa4, 0x4b, 0xbe, 0x7c, 0x01, 0x81, 0x2c, 0xf7, 0x21, 0xad, 0x1c,
    0xde, 0xd4, 0x6d, 0xe9, 0x83, 0x90, 0x97, 0xdb, 0x72, 0x40, 0xa4, 0xa4, 0xb7, 0xb3, 0x67, 0x1f,
    0xcb, 0x79, 0xe6, 0x4e, 0xcc, 0xc0, 0xe5, 0x78, 0x82, 0x5a, 0xd0, 0x7d, 0xcc, 0xff, 0x72, 0x21,
    0xb8, 0x08, 0x46, 0x74, 0xf7, 0x43, 0x24, 0x8e, 0xe0, 0x35, 0x90, 0xe6, 0x81, 0x3a, 0x26, 0x4c,
    0x3c, 0x28, 0x52, 0xbb, 0x91, 0xc3, 0x00, 0xcb, 0x88, 0xd0, 0x65, 0x8b, 0x1b, 0x53, 0x2e, 0xa3,
    0x71, 0x64, 0x48, 0x97, 0xa2, 0x0d, 0xf9, 0x4e, 0x38, 0x19, 0xef, 0x46, 0xa9, 0xde, 0xac, 0xd8,
    0xa8, 0xfa, 0x76, 0x3f, 0xe3, 0x9c, 0x34, 0x3f, 0xf9, 0xdc, 0xbb, 0xc7, 0xc7, 0x0b, 0x4f, 0x1d,
    0x8a, 0x51, 0xe0, 0x4b, 0xcd, 0xb4, 0x59, 0x31, 0xc8, 0x9f, 0x7e, 0xc9, 0xd9, 0x78, 0x73, 0x64,
    0xea, 0xc5, 0xac, 0x83, 0x34, 0xd3, 0xeb, 0xc3, 0xc5, 0x81, 0xa0, 0xff, 0xfa, 0x13, 0x63, 0xeb,
    0x17, 0x0d, 0xdd, 0x51, 0xb7, 0xf0, 0xda, 0x49, 0xd3, 0x16, 0x55, 0x26, 0x29, 0xd4, 0x68, 0x9e,
    0x2b, 0x16, 0xbe, 0x58, 0x7d, 0x47, 0xa1, 0xfc, 0x8f, 0xf8, 0xb8, 0xd1, 0x7a, 0xd0, 0x31, 0xce,
    0x45, 0xcb, 0x3a, 0x8f, 0x95, 0x16, 0x04, 0x28, 0xaf, 0xd7, 0xfb, 0xca, 0xbb, 0x4b, 0x40, 0x7e,
];

fn avalanche(hash: u64) -> u64 {
    let hash = (hash ^ hash >> 37).wrapping_mul(0x1656_6791_9E37_79F9);
    hash ^ hash >> 32
}
fn avalanche_xxh64(hash: u64) -> u64 {
    let hash = (hash ^ hash >> 33).wrapping_mul(P64_2);
    let hash = (hash ^ hash >> 29).wrapping_mul(P64_3);
    hash ^ hash >> 32
}
/// Both halves of the 128-bit product.
fn fold_mul(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    product as u64 ^ (product >> 64) as u64
}
/// 16 bytes with 16 of the secret.
#[inline(always)]
fn fold_16(data: &[u8], at: usize, secret: usize) -> u64 {
    let data = u128::from_le_bytes(*data[at..].first_chunk().unwrap());
    let mixed = data ^ u128::from_le_bytes(*SECRET[secret..].first_chunk().unwrap());
    fold_mul(mixed as u64, (mixed >> 64) as u64)
}

fn sum(start: u64, parts: impl Iterator<Item = u64>) -> u64 {
    parts.fold(start, u64::wrapping_add)
}

/// `Common::ComputeHash64`, XXH3 with 64 bits: for keys that never leave the process or its disk caches.
///
/// `cal3ds-common` has no xxHash crate. The loops are written so that the compiler makes vectors of them.
#[inline]
pub fn hash64(data: &[u8]) -> u64 {
    let len = data.len();
    let start = (len as u64).wrapping_mul(P64_1);
    match len {
        0 => avalanche_xxh64(u64_at(&SECRET, 56) ^ u64_at(&SECRET, 64)),
        1..=3 => {
            let mixed = u32::from_le_bytes([data[len - 1], len as u8, data[0], data[len >> 1]]);
            avalanche_xxh64((mixed ^ u32_at(&SECRET, 0) ^ u32_at(&SECRET, 4)).into())
        }
        4..=8 => {
            let both = u64::from(u32_at(data, len - 4)) | u64::from(u32_at(data, 0)) << 32;
            let hash = both ^ u64_at(&SECRET, 8) ^ u64_at(&SECRET, 16);
            let hash = (hash ^ hash.rotate_left(49) ^ hash.rotate_left(24)).wrapping_mul(0x9FB2_1C65_1E98_DF25);
            let hash = (hash ^ (hash >> 35).wrapping_add(len as u64)).wrapping_mul(0x9FB2_1C65_1E98_DF25);
            hash ^ hash >> 28
        }
        9..=16 => {
            let low = u64_at(data, 0) ^ u64_at(&SECRET, 24) ^ u64_at(&SECRET, 32);
            let high = u64_at(data, len - 8) ^ u64_at(&SECRET, 40) ^ u64_at(&SECRET, 48);
            avalanche(sum(len as u64, [low.swap_bytes(), high, fold_mul(low, high)].into_iter()))
        }
        17..=128 => {
            // Pairs from both ends towards the middle.
            let pairs = (len - 1) / 32 + 1;
            let parts = (0..pairs)
                .map(|i| fold_16(data, 16 * i, 32 * i).wrapping_add(fold_16(data, len - 16 * (i + 1), 32 * i + 16)));
            avalanche(sum(start, parts))
        }
        129..=240 => {
            let first = avalanche(sum(start, (0..8).map(|i| fold_16(data, 16 * i, 16 * i))));
            let more = sum(first, (8..len / 16).map(|i| fold_16(data, 16 * i, 16 * (i - 8) + 3)));
            avalanche(more.wrapping_add(fold_16(data, len - 16, 136 - 17)))
        }
        _ => hash_long(data),
    }
}

// Always inline: `acc` then stays in registers from stripe to stripe.
#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn accumulate(acc: &mut [u64; 8], stripe: &[u8; 64], secret: &[u8; 64]) {
    for i in 0..8 {
        let data = u64::from_le_bytes(stripe.as_chunks().0[i]);
        let key = data ^ u64::from_le_bytes(secret.as_chunks().0[i]);
        acc[i ^ 1] = acc[i ^ 1].wrapping_add(data);
        acc[i] = acc[i].wrapping_add((key & 0xFFFF_FFFF).wrapping_mul(key >> 32));
    }
}
/// By hand, because the compiler does not find the vectors in the loop above on ARM.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn accumulate(acc: &mut [u64; 8], stripe: &[u8; 64], secret: &[u8; 64]) {
    use std::arch::aarch64::*;
    let (data, secret) = (stripe.as_chunks::<16>().0, secret.as_chunks::<16>().0);
    for (i, acc) in acc.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        // SAFETY: NEON is part of aarch64, and each load and store is of 16 bytes behind a reference.
        unsafe {
            let data = vreinterpretq_u64_u8(vld1q_u8(data[i].as_ptr()));
            let key = veorq_u64(data, vreinterpretq_u64_u8(vld1q_u8(secret[i].as_ptr())));
            let sum = vaddq_u64(vld1q_u64(acc.as_ptr()), vextq_u64::<1>(data, data));
            vst1q_u64(acc.as_mut_ptr(), vmlal_u32(sum, vmovn_u64(key), vshrn_n_u64::<32>(key)));
        }
    }
}
/// The part of the secret for a stripe.
#[inline(always)]
fn secret_64(at: usize) -> &'static [u8; 64] {
    SECRET[at..].first_chunk().unwrap()
}

fn hash_long(data: &[u8]) -> u64 {
    let len = data.len();
    let mut acc = [P32_3, P64_1, P64_2, P64_3, P64_4, P32_2, P64_5, P32_1];
    // The last stripe is never part of a block, even if it would complete one.
    let (blocks, rest) = data[..len - 1].as_chunks::<1024>();
    for block in blocks {
        for (i, stripe) in block.as_chunks().0.iter().enumerate() {
            accumulate(&mut acc, stripe, secret_64(8 * i));
        }
        for (i, acc) in acc.iter_mut().enumerate() {
            *acc = (shift_mix(*acc) ^ u64_at(&SECRET, 128 + 8 * i)).wrapping_mul(P32_1);
        }
    }
    for (i, stripe) in rest.as_chunks().0.iter().enumerate() {
        accumulate(&mut acc, stripe, secret_64(8 * i));
    }
    accumulate(&mut acc, data.last_chunk().unwrap(), secret_64(192 - 64 - 7));

    let start = (len as u64).wrapping_mul(P64_1);
    avalanche((0..4).fold(start, |sum, i| {
        let at = 11 + 16 * i;
        sum.wrapping_add(fold_mul(acc[2 * i] ^ u64_at(&SECRET, at), acc[2 * i + 1] ^ u64_at(&SECRET, at + 8)))
    }))
}

/// `Common::ComputeStructHash64` and `HashableStruct`. `NoUninit` rules out the padding that the C++ clears by hand;
/// compare such keys with `bytes_of` where the C++ compares bytes.
pub fn hash_struct<T: bytemuck::NoUninit>(value: &T) -> u64 {
    hash64(bytemuck::bytes_of(value))
}

/// Adds one more hash to `seed`; fold over it for several.
pub const fn hash_combine(seed: u64, value: u64) -> u64 {
    seed ^ value.wrapping_add(0x9e37_79b9).wrapping_add(seed << 6).wrapping_add(seed >> 2)
}

/// `IdentityHash`, for keys that are hashes already.
#[derive(Clone, Copy, Debug, Default)]
pub struct IdentityHasher(u64);
impl Hasher for IdentityHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0 << 8 | u64::from(byte);
        }
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = value;
    }
    fn finish(&self) -> u64 {
        self.0
    }
}
/// Map with hashes as keys. Not for small numbers like page indices: `HashMap` tells entries apart by the upper bits.
pub type HashKeyMap<V> = HashMap<u64, V, BuildHasherDefault<IdentityHasher>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        (0..5000usize).map(|i| (i.wrapping_mul(167) + 13) as u8 ^ ((i >> 8) * 31) as u8).collect()
    }

    /// From `common/cityhash.cpp` of the C++, on the bytes of `sample`.
    #[test]
    fn city_hash_matches_the_cpp() {
        const EXPECTED: [(usize, u64, [u64; 2]); 17] = [
            (0, 0x9ae16a3b2f90404f, [0x3df09dfc64c09a2b, 0x3cb540c392e51e29]),
            (1, 0x8aa334f91c5bc106, [0x55d9c21abd0c5819, 0x3f2e30a909767a95]),
            (3, 0xf9b7aa01c03550ea, [0xd17c30bf191e9e63, 0xf5b36d1c23f9290f]),
            (4, 0xd8d503003c461469, [0x24dc094071ed2b50, 0x352be5938058e24b]),
            (7, 0x09152394440cacf1, [0xf4d8d110b71c0a63, 0xcde19133c2f3463e]),
            (8, 0xddbab18b55be8b4c, [0x0e5628ae689794d3, 0x4d701b4b176fa23d]),
            (9, 0xfe326ef139382fc3, [0x1bcec4006df3a5cb, 0x8b06b8592e74c677]),
            (16, 0x4324066fc066958a, [0x355696c0b8ec0a4c, 0x49a02fc3f7474d7e]),
            (17, 0x420fcc07532fff82, [0x409e308d43078d03, 0x37baa157b8794a4a]),
            (32, 0xdbed531991fec30f, [0xa7dad984383720c5, 0xa4583d621c2066d8]),
            (33, 0xef6681fd6db64305, [0xc63763c7e65e997a, 0x3ec402553baab13e]),
            (64, 0xc1668251ccfeb6ad, [0x7a7c25f131a22fb3, 0x6e917e5b17e90e33]),
            (65, 0x95fa9a515aa626a0, [0x1e3c3e06532c7a93, 0xd47731b2ceede07a]),
            (128, 0x7bd923949706f676, [0x36f7468efc3a55a8, 0xe97ff6de2bd257f7]),
            (129, 0xad38bff700f26c4d, [0xbdc68bfbad50e45f, 0x7cbf5a35f203e8bc]),
            (200, 0x3a3b2f252f004bcf, [0xedcad90bfbcd40e1, 0x9d03c21d850ddd19]),
            (1000, 0xa11acac6f1cf3483, [0xdf5b704d675b011f, 0xdabc4c20931f821e]),
        ];
        let data = sample();
        for (len, city64, city128) in EXPECTED {
            assert_eq!(city_hash64(&data[..len]), city64, "{len} bytes");
            assert_eq!(city_hash128(&data[..len]), city128, "{len} bytes");
        }
        assert_eq!(city_hash64_with_seeds(&data[..100], 7, 9), 0x2c55ca2f06b410ba);
        assert_eq!(city_hash64_with_seed(b"", 9), hash_128_to_64(0, 9));
    }

    #[test]
    fn city_hash_matches_the_cpp_at_every_length() {
        let data = sample();
        let (mut city64, mut city128) = (0, 0);
        for len in 0..=2200 {
            city64 = hash_combine(city64, city_hash64(&data[..len]));
            city128 = city_hash128(&data[..len]).into_iter().fold(city128, hash_combine);
        }
        assert_eq!((city64, city128), (0xe2678016939b6332, 0x89169f1dd8d8e4e6));
    }

    #[test]
    fn combine_matches_the_cpp() {
        assert_eq!(hash_combine(0x0123456789abcdef, 0xfedcba9876543210), 0x46d5a0b2e841d6eb);
    }

    /// From two crates, xxhash-rust 0.8.21 and twox-hash 2.1.5, on the bytes of `sample`.
    #[test]
    fn xxh3_matches_the_reference() {
        const EXPECTED: [(usize, u64); 21] = [
            (0, 0x2d06800538d394c2),
            (1, 0x8a21d78b1538b1c0),
            (3, 0x5f1fa6d2a3aa5a3b),
            (4, 0xa8a9b82c81542a43),
            (8, 0x67b8f67a80d308a6),
            (9, 0x7df166798fe37670),
            (16, 0xc0967fee676a5837),
            (17, 0xbc307578d06e9d93),
            (32, 0xffdae7523dd0daec),
            (33, 0x27b514591ef37d2d),
            (64, 0x2c6e0b294abfc3f0),
            (65, 0x31d8db1918167d5c),
            (96, 0x1ebab520f4c1e5af),
            (97, 0x4a2cfee5178bde3c),
            (128, 0xa45617bfe9bb88d6),
            (129, 0x4ca31f6b2cfd9a3e),
            (240, 0x2817ed3cdf9547e7),
            (241, 0x02f838dd48200ee8),
            (1024, 0xcc1c85f0b6ee7769),
            (1025, 0x5443cf5a2693847f),
            (4096, 0x00c52fc1b8480f06),
        ];
        let data = sample();
        for (len, hash) in EXPECTED {
            assert_eq!(hash64(&data[..len]), hash, "{len} bytes");
        }
        let all = (0..=5000).fold(0, |all, len| hash_combine(all, hash64(&data[..len])));
        assert_eq!(all, 0xfd1cc671a5d333c1);
    }

    #[test]
    fn structs_and_maps() {
        assert_eq!(hash_struct(&[1u32, 2]), hash64(&[1, 0, 0, 0, 2, 0, 0, 0]));
        let mut map = HashKeyMap::default();
        map.insert(hash64(b"a"), 'a');
        assert_eq!(map.get(&hash64(b"a")), Some(&'a'));
        let mut hasher = IdentityHasher::default();
        hasher.write_u64(42);
        assert_eq!(hasher.finish(), 42);
    }
}
