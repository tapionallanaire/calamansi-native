// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/audio_core/lle/lle.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `audio-dsp-lle`: the pipes that the firmware keeps in data memory, and the file it comes in.

use super::dma::{DATA_WORDS, DspRam};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::regions::DSP_RAM_SIZE;

const DATA_BYTES: usize = DATA_WORDS as usize * 2;
/// The highest bit of a pointer changes each time it goes around. The others are an offset in bytes.
const WRAP_BIT: u16 = 0x8000;
const POINTER_MASK: u16 = 0x7FFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Direction {
    DspToCpu = 0,
    CpuToDsp = 1,
}

/// Each pipe has a slot for each direction.
pub const fn slot(pipe: u8, direction: Direction) -> u8 {
    pipe * 2 + direction as u8
}

#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct PipeStatus {
    /// In words.
    pub address: u16,
    /// In bytes.
    pub size: u16,
    pub read: u16,
    pub write: u16,
    pub slot: u8,
    pub flags: u8,
}

impl PipeStatus {
    /// `base` is where the firmware said that its table is, in words.
    pub fn load(ram: &DspRam, base: u16, slot: u8) -> Option<Self> {
        let mut status = Self::zeroed();
        ram.read_bytes(Self::offset(base, slot), bytemuck::bytes_of_mut(&mut status));
        if status.slot != slot {
            log::error!("no pipe of the DSP at slot {slot}: {status:?}");
            return None;
        }
        Some(status)
    }
    fn offset(base: u16, slot: u8) -> usize {
        DATA_BYTES + usize::from(base) * 2 + usize::from(slot) * size_of::<Self>()
    }
    /// Only the pointer of the side of the CPU. The DSP moves the other one.
    fn store(&self, ram: &DspRam, base: u16) {
        let at = Self::offset(base, self.slot);
        if self.slot % 2 == Direction::DspToCpu as u8 {
            ram.write_bytes(at + 4, &self.read.to_le_bytes());
        } else {
            ram.write_bytes(at + 6, &self.write.to_le_bytes());
        }
    }

    fn is_full(&self) -> bool {
        self.read ^ self.write == WRAP_BIT
    }
    fn is_empty(&self) -> bool {
        self.read == self.write
    }
    /// The data goes around the end of the buffer.
    fn is_wrapped(&self) -> bool {
        self.read ^ self.write >= WRAP_BIT
    }
    pub fn readable(&self) -> u16 {
        let used = self.write.wrapping_sub(self.read);
        used.wrapping_add(if self.is_wrapped() { self.size } else { 0 }) & POINTER_MASK
    }
    fn advance(&self, pointer: u16, by: u16) -> u16 {
        let next = pointer + by;
        if next & POINTER_MASK == self.size { (next & WRAP_BIT) ^ WRAP_BIT } else { next }
    }

    /// Takes up to `len` bytes out. The caller tells the DSP, unless it was nothing.
    pub fn take(mut self, ram: &DspRam, base: u16, len: u16) -> Vec<u8> {
        let mut out = Vec::new();
        while out.len() < len.into() {
            if self.is_empty() {
                log::error!("{len} bytes were asked for from slot {}, which had {}", self.slot, out.len());
                break;
            }
            let begin = self.read & POINTER_MASK;
            let end = if self.is_wrapped() { self.size } else { self.write & POINTER_MASK };
            if end <= begin || end > self.size.min(POINTER_MASK) {
                log::error!("a pipe of the DSP is in an inconsistent state: {self:?}");
                break;
            }
            let at = out.len();
            let part = (end - begin).min(len - at as u16);
            out.resize(at + usize::from(part), 0);
            ram.read_bytes(self.data(begin), &mut out[at..]);
            self.read = self.advance(self.read, part);
        }
        if !out.is_empty() {
            self.store(ram, base);
        }
        out
    }
    /// Puts data in and returns how much went in. The caller tells the DSP, unless it was nothing.
    pub fn put(mut self, ram: &DspRam, base: u16, data: &[u8]) -> usize {
        let mut left = data;
        while !left.is_empty() {
            if self.is_full() {
                log::error!("slot {} is full, {} of {} bytes are lost", self.slot, left.len(), data.len());
                break;
            }
            let begin = self.write & POINTER_MASK;
            let end = if self.is_wrapped() { self.read & POINTER_MASK } else { self.size };
            if end <= begin || end > self.size.min(POINTER_MASK) {
                log::error!("a pipe of the DSP is in an inconsistent state: {self:?}");
                break;
            }
            let (part, rest) = left.split_at(left.len().min((end - begin).into()));
            ram.write_bytes(self.data(begin), part);
            self.write = self.advance(self.write, part.len() as u16);
            left = rest;
        }
        let done = data.len() - left.len();
        if done != 0 {
            self.store(ram, base);
        }
        done
    }
    fn data(&self, offset: u16) -> usize {
        DATA_BYTES + usize::from(self.address) * 2 + usize::from(offset)
    }
}

const HEADER: usize = 0x300;
const SEGMENT_TABLE: usize = 0x120;
const SEGMENT_ENTRY: usize = 0x30;
const MOST_SEGMENTS: usize = 10;

/// `DSP1`: what a game hands over as the component. The signature and the hashes are not checked.
pub struct Firmware<'a> {
    /// Offset in DSP memory, in bytes, and what goes there.
    pub segments: Vec<(usize, &'a [u8])>,
    /// It says 1 in all three registers once it has started.
    pub replies_on_start: bool,
}

impl<'a> Firmware<'a> {
    /// Everything in it comes from the game, so everything is checked. The C++ checks nothing.
    pub fn parse(file: &'a [u8]) -> Result<Self, &'static str> {
        let header = file.get(..HEADER).ok_or("the header is cut off")?;
        let count = usize::from(header[0x10E]);
        if count > MOST_SEGMENTS {
            return Err("too many segments");
        }
        let flags = header[0x10F];
        if flags & 2 != 0 {
            // Nor does the C++. No firmware is known that needs it.
            log::warn!("the special segment of the firmware is not loaded");
        }
        let mut segments = Vec::with_capacity(count);
        for entry in header[SEGMENT_TABLE..].as_chunks::<SEGMENT_ENTRY>().0.iter().take(count) {
            let word = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
            let [offset, target, size] = [word(0), word(4), word(8)];
            let data = file.get(offset..).and_then(|rest| rest.get(..size)).ok_or("a segment is cut off")?;
            let start = match entry[15] {
                0 | 1 => 0,
                2 => DATA_BYTES,
                other => {
                    log::warn!("a segment for the unknown memory {other} is left out");
                    continue;
                }
            };
            let target = target.checked_mul(2).and_then(|target| target.checked_add(start));
            let target = target.ok_or("a segment is outside of DSP memory")?;
            if target > DSP_RAM_SIZE as usize || size > DSP_RAM_SIZE as usize - target {
                return Err("a segment is outside of DSP memory");
            }
            segments.push((target, data));
        }
        Ok(Self { segments, replies_on_start: flags & 1 != 0 })
    }
}
