// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: tests.
//!
//! The random cases were also run through the C++ files, compiled on their own with a memory and a `PicaCore` made of
//! stubs. The numbers here are the hashes that the C++ gave.

use super::*;
use crate::F24;
use crate::core::Luts;
use crate::regs::*;
use cal3ds_api::regions::{VRAM_PADDR, VRAM_PADDR_END};
use cal3ds_common::math::hash_128_to_64;

mod cases;
mod known;

/// SplitMix64.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ z >> 31
    }
    fn below(&mut self, limit: u32) -> u32 {
        (self.next() >> 32) as u32 % limit
    }
    fn chance(&mut self, one_in: u32) -> bool {
        self.below(one_in) == 0
    }
    fn float(&mut self, from: f32, to: f32) -> f32 {
        from + (to - from) * self.below(1 << 16) as f32 / 65536.0
    }
}

const BASE: PAddr = PAddr(VRAM_PADDR);
const SIZE: usize = 0x50000;

fn memory(seed: u64) -> Arc<GuestMemory> {
    let memory = GuestMemory::new(false).unwrap();
    fill_memory(&memory, seed);
    memory
}
fn fill_memory(memory: &GuestMemory, seed: u64) {
    let mut random = Random(seed);
    let bytes: Vec<u8> = (0..SIZE / 8).flat_map(|_| random.next().to_le_bytes()).collect();
    assert!(memory.write_phys_from_gpu(BASE, &bytes));
}
fn dump(memory: &GuestMemory, addr: PAddr, len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    assert!(memory.phys(addr, len as u32).unwrap().copy_to(0, &mut bytes));
    bytes
}
fn hash(bytes: &[u8]) -> u64 {
    bytes.as_chunks().0.iter().fold(0, |hash, word| hash_128_to_64(hash, u64::from_le_bytes(*word)))
}

/// Writes down what it is told.
#[derive(Default)]
struct Recorder(Vec<(char, u32, u32)>);
impl Rasterizer for Recorder {
    fn draw_accelerated(&mut self, _: &mut PicaState, _: bool, _: &DrawHints) -> bool {
        false
    }
    fn draw_triangles(&mut self, _: &mut PicaState, _: &[OutputVertex], _: &DrawHints) {}
    fn fill(&mut self, _: &MemoryFillConfig) -> bool {
        false
    }
    fn display_transfer(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn texture_copy(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn flush(&mut self, addr: PAddr, len: u32) {
        self.0.push(('f', addr.0, len));
    }
    fn invalidate(&mut self, addr: PAddr, len: u32) {
        self.0.push(('i', addr.0, len));
    }
    fn flush_all(&mut self) {}
    fn clear_all(&mut self, _: bool) {}
}

/// Raw float24. Rounds down.
fn raw24(value: f32) -> u32 {
    if value == 0.0 {
        return 0;
    }
    let bits = value.to_bits();
    bits >> 31 << 23 | ((bits >> 23 & 0xFF) - 64) << 16 | bits >> 7 & 0xFFFF
}
