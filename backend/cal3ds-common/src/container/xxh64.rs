// SPDX-License-Identifier: GPL-3.0-or-later
//! XXH64 with seed 0, for the checksums that a seek table can have. After the specification of xxHash by Yann Collet.

const P1: u64 = 0x9E37_79B1_85EB_CA87;
const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const P3: u64 = 0x1656_67B1_9E37_79F9;
const P4: u64 = 0x85EB_CA77_C2B2_AE63;
const P5: u64 = 0x27D4_EB2F_1656_67C5;

pub(super) struct Xxh64 {
    lanes: [u64; 4],
    /// The start of a stripe that is not complete: `len % 32` bytes.
    rest: [u8; 32],
    len: u64,
}

fn round(lane: u64, word: u64) -> u64 {
    lane.wrapping_add(word.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
}

impl Xxh64 {
    pub(super) fn new() -> Self {
        Self { lanes: [P1.wrapping_add(P2), P2, 0, P1.wrapping_neg()], rest: [0; 32], len: 0 }
    }
    pub(super) fn update(&mut self, mut data: &[u8]) {
        let held = (self.len % 32) as usize;
        self.len += data.len() as u64;
        if held > 0 {
            let (head, tail) = data.split_at(data.len().min(32 - held));
            self.rest[held..held + head.len()].copy_from_slice(head);
            if held + head.len() < 32 {
                return;
            }
            let stripe = self.rest;
            self.stripe(&stripe);
            data = tail;
        }
        let (stripes, tail) = data.as_chunks();
        for stripe in stripes {
            self.stripe(stripe);
        }
        self.rest[..tail.len()].copy_from_slice(tail);
    }
    fn stripe(&mut self, stripe: &[u8; 32]) {
        for (lane, word) in self.lanes.iter_mut().zip(stripe.as_chunks().0) {
            *lane = round(*lane, u64::from_le_bytes(*word));
        }
    }
    pub(super) fn digest(&self) -> u64 {
        let [a, b, c, d] = self.lanes;
        let mut hash = if self.len >= 32 {
            let sum = a.rotate_left(1).wrapping_add(b.rotate_left(7));
            let sum = sum.wrapping_add(c.rotate_left(12)).wrapping_add(d.rotate_left(18));
            self.lanes.iter().fold(sum, |hash, lane| (hash ^ round(0, *lane)).wrapping_mul(P1).wrapping_add(P4))
        } else {
            P5
        };
        hash = hash.wrapping_add(self.len);
        let (words, mut tail) = self.rest[..(self.len % 32) as usize].as_chunks();
        for word in words {
            hash = (hash ^ round(0, u64::from_le_bytes(*word))).rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        }
        if let Some((word, rest)) = tail.split_first_chunk() {
            let word = u64::from(u32::from_le_bytes(*word));
            hash = (hash ^ word.wrapping_mul(P1)).rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
            tail = rest;
        }
        for byte in tail {
            hash = (hash ^ u64::from(*byte).wrapping_mul(P5)).rotate_left(11).wrapping_mul(P1);
        }
        hash = (hash ^ hash >> 33).wrapping_mul(P2);
        hash = (hash ^ hash >> 29).wrapping_mul(P3);
        hash ^ hash >> 32
    }
}
