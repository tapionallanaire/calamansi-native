// SPDX-License-Identifier: GPL-3.0-or-later
// Translated from Teakra (dma, ahbm, shared_memory), Copyright (c) 2018 Weiyi Wang, MIT licence.
//! Unit `audio-dsp-lle`: DSP memory, the bus master that reaches FCRAM (AHBM), and the DMA between the two.

use bytemuck::{Pod, Zeroable};
use cal3ds_api::regions::{DSP_RAM_PADDR, DSP_RAM_SIZE, FCRAM_N3DS_SIZE, FCRAM_PADDR};
use cal3ds_api::{PAddr, StateError, StateReader, StateWriter};
use cal3ds_mem::GuestMemory;
use std::collections::VecDeque;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering::Relaxed};

/// Where data memory is in DSP memory, in words. Program memory is before it.
pub const DATA_WORDS: u32 = 0x2_0000;
const RAM_WORDS: u32 = DSP_RAM_SIZE / 2;
/// Most transfers of one DMA, many times what DSP memory holds. The C++ has no limit, and sizes that make no sense would
/// keep it busy for days.
const MOST_TRANSFERS: u32 = 1 << 24;

/// The 512 KiB of the DSP, in guest memory. The game reads and writes them too while the DSP runs on its own thread, so
/// every word is accessed as an atomic.
pub struct DspRam {
    pub memory: Arc<GuestMemory>,
    words: NonNull<AtomicU16>,
}

// SAFETY: `words` points into `memory`, which is `Sync`, goes away after it, and is only accessed with atomics.
unsafe impl Send for DspRam {}

impl DspRam {
    pub fn new(memory: Arc<GuestMemory>) -> Self {
        let ram = memory.phys(PAddr(DSP_RAM_PADDR), DSP_RAM_SIZE).expect("DSP memory");
        let words = NonNull::new(ram.as_ptr().cast_mut().cast()).expect("DSP memory");
        assert!(words.is_aligned());
        Self { memory, words }
    }
    fn word(&self, address: u32) -> &AtomicU16 {
        // SAFETY: the mask keeps it inside of the range that `new` checked, and `new` checked the alignment.
        unsafe { self.words.add((address & (RAM_WORDS - 1)) as usize).as_ref() }
    }
    /// `address` counts words, and goes around at the end of the memory. The C++ goes past it.
    pub fn read(&self, address: u32) -> u16 {
        u16::from_le(self.word(address).load(Relaxed))
    }
    /// Run-Ahead does not hear of it. See [`Self::announce_writes`].
    pub fn write(&self, address: u32, value: u16) {
        self.word(address).store(value.to_le(), Relaxed);
    }
    /// Tells the log of Run-Ahead that the DSP is about to run. It writes too often to be logged word by word.
    pub fn announce_writes(&self) {
        self.memory.log_write(PAddr(DSP_RAM_PADDR), DSP_RAM_SIZE);
    }

    /// `offset` counts bytes. `false` if the range is not all inside.
    pub fn read_bytes(&self, offset: usize, out: &mut [u8]) -> bool {
        let ram = self.memory.phys(PAddr(DSP_RAM_PADDR), DSP_RAM_SIZE);
        ram.is_some_and(|ram| ram.copy_to(offset, out))
    }
    pub fn write_bytes(&self, offset: usize, data: &[u8]) -> bool {
        // No rasterizer has a surface here, and this may be the thread of the DSP.
        offset <= DSP_RAM_SIZE as usize && self.memory.write_phys_from_gpu(PAddr(DSP_RAM_PADDR + offset as u32), data)
    }
}

/// One of the three channels to the memory of the ARM11.
#[derive(Default)]
pub struct AhbmChannel {
    /// 0 to 2: 8, 16 or 32 bits.
    pub unit_size: u16,
    /// 0 to 2: 1, 4 or 8 units.
    pub burst_size: u16,
    /// 0 reads, 1 writes. Not looked at.
    pub direction: u16,
    /// Bit i: DMA channel i uses this one.
    pub dma_channels: u16,
    burst: VecDeque<u32>,
    write_start: u32,
}

#[derive(Default)]
pub struct Ahbm {
    pub channels: [AhbmChannel; 3],
    complained: bool,
}

impl AhbmChannel {
    fn units(&self) -> usize {
        match self.burst_size {
            1 => 4,
            2 => 8,
            _ => 1,
        }
    }
}

impl Ahbm {
    /// Where in FCRAM an access goes. The C++ takes any address, and accesses host memory with it.
    fn external(&mut self, address: u32, len: usize) -> Option<PAddr> {
        let offset = address.wrapping_sub(FCRAM_PADDR);
        if offset <= FCRAM_N3DS_SIZE - len as u32 {
            return Some(PAddr(address));
        }
        if !std::mem::replace(&mut self.complained, true) {
            log::error!("the DSP accesses {address:#010X}, which is not FCRAM; more of them are not logged");
        }
        None
    }
    fn load<T: Pod>(&mut self, memory: &GuestMemory, address: u32) -> T {
        self.external(address, size_of::<T>())
            .and_then(|at| memory.phys(at, size_of::<T>() as u32)?.read(0))
            .unwrap_or_else(T::zeroed)
    }
    /// No rasterizer is told, as in the C++. It could not be from the thread of the DSP.
    fn store<T: Pod>(&mut self, memory: &GuestMemory, address: u32, value: T) {
        if let Some(at) = self.external(address, size_of::<T>()) {
            memory.write_phys_from_gpu(at, bytemuck::bytes_of(&value));
        }
    }

    pub fn read16(&mut self, memory: &GuestMemory, channel: usize, address: u32) -> u16 {
        let value = self.read32(memory, channel, address);
        if address & 1 == 0 { value as u16 } else { (value >> 16) as u16 }
    }
    pub fn read32(&mut self, memory: &GuestMemory, channel: usize, address: u32) -> u32 {
        if self.channels[channel].burst.is_empty() {
            let mut current = address;
            for _ in 0..self.channels[channel].units() {
                let value = match self.channels[channel].unit_size {
                    0 => {
                        // Odd as it is, hardware does this.
                        let value = u32::from(self.load::<u8>(memory, current)) << (8 * (current & 1));
                        current = current.wrapping_add(1);
                        value
                    }
                    1 => {
                        let value = u16::from_le(self.load(memory, current & !1)).into();
                        current = current.wrapping_add(2);
                        value
                    }
                    2 => {
                        let value = u32::from_le(self.load(memory, current & !3));
                        current = current.wrapping_add(4);
                        value
                    }
                    _ => 0,
                };
                self.channels[channel].burst.push_back(value);
            }
        }
        self.channels[channel].burst.pop_front().unwrap_or(0)
    }

    pub fn write16(&mut self, memory: &GuestMemory, channel: usize, address: u32, value: u16) {
        self.write(memory, channel, address, value.into());
    }
    pub fn write32(&mut self, memory: &GuestMemory, channel: usize, address: u32, value: u32) {
        // Checked on hardware, like the odd cases below
        self.write(memory, channel, address, value >> (16 * (address & 1)));
    }
    fn write(&mut self, memory: &GuestMemory, channel: usize, address: u32, value: u32) {
        let to = &mut self.channels[channel];
        if to.burst.is_empty() {
            to.write_start = address;
        }
        to.burst.push_back(value);
        if to.burst.len() < to.units() {
            return;
        }
        let mut current = to.write_start;
        let unit_size = to.unit_size;
        while let Some(value) = self.channels[channel].burst.pop_front() {
            match unit_size {
                0 => {
                    self.store(memory, current, (value >> (8 * (current & 1))) as u8);
                    current = current.wrapping_add(1);
                }
                1 => {
                    if current & 1 == 0 {
                        self.store(memory, current, (value as u16).to_le());
                    } else {
                        self.store(memory, current, (value >> 8) as u8);
                    }
                    current = current.wrapping_add(2);
                }
                2 => {
                    // The bytes of the unit from `current` on
                    let unit = current & !3;
                    match current & 3 {
                        0 => self.store(memory, unit, value.to_le()),
                        3 => self.store(memory, unit + 3, (value >> 24) as u8),
                        offset => {
                            if offset == 1 {
                                self.store(memory, unit + 1, (value >> 8) as u8);
                            }
                            self.store(memory, unit + 2, ((value >> 16) as u16).to_le());
                        }
                    }
                    current = current.wrapping_add(4);
                }
                _ => {}
            }
        }
    }

    fn channel_for_dma(&self, dma_channel: usize) -> usize {
        self.channels.iter().position(|channel| channel.dma_channels >> dma_channel & 1 != 0).unwrap_or_else(|| {
            log::warn!("no AHBM channel for DMA channel {dma_channel}");
            0
        })
    }

    pub fn save(&self, w: &mut StateWriter<'_>) {
        for c in &self.channels {
            w.pod(&[c.unit_size, c.burst_size, c.direction, c.dma_channels]);
            w.pod(&c.write_start);
            w.slice(&Vec::from_iter(c.burst.iter().copied()));
        }
    }
    pub fn load_state(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        for c in &mut self.channels {
            [c.unit_size, c.burst_size, c.direction, c.dma_channels] = r.pod()?;
            c.write_start = r.pod()?;
            c.burst = r.vec()?.into();
        }
        Ok(())
    }
}

/// The first 13 fields are in the order of their registers, from 0x1C0 on.
#[derive(Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
pub struct DmaChannel {
    /// Low half, high half.
    pub source: [u16; 2],
    pub destination: [u16; 2],
    /// Of the three nested loops, the inner one first.
    pub size: [u16; 3],
    /// Source, destination.
    pub step: [[u16; 2]; 3],
    /// 0 is data memory, 7 the AHBM. 1 would be the registers.
    pub source_space: u16,
    pub destination_space: u16,
    pub dword: u16,
    pub y: u16,
    pub z: u16,
}
pub const DMA_PLAIN_REGISTERS: usize = 13;

#[derive(Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
pub struct Dma {
    pub enabled: u16,
    pub active: u16,
    channels: [DmaChannel; 8],
}

impl Dma {
    fn active_index(&self) -> usize {
        usize::from(self.active % 8)
    }
    pub fn channel(&mut self) -> &mut DmaChannel {
        let index = self.active_index();
        &mut self.channels[index]
    }
    pub fn plain_register(&mut self, index: usize) -> &mut u16 {
        &mut bytemuck::cast_slice_mut::<_, u16>(std::slice::from_mut(self.channel()))[..DMA_PLAIN_REGISTERS][index]
    }

    /// Runs the active channel to its end. On hardware that takes time. The caller raises the interrupt.
    pub fn run(&self, ram: &DspRam, ahbm: &mut Ahbm) {
        let index = self.active_index();
        let DmaChannel { source, destination, size, step, source_space, destination_space, dword, .. } =
            self.channels[index];
        let bus = ahbm.channel_for_dma(index);
        for space in [source_space, destination_space] {
            if space != 0 && space != 7 {
                log::error!("DMA with the unknown space {space}");
            }
        }
        let mut from = u32::from(source[0]) | u32::from(source[1]) << 16;
        let mut to = u32::from(destination[0]) | u32::from(destination[1]) << 16;
        let mut counters = [0u16; 3];
        for _ in 0..MOST_TRANSFERS {
            if dword != 0 {
                let value = match source_space {
                    0 => {
                        let [low, high] = [from & !1, from | 1].map(|at| ram.read(DATA_WORDS.wrapping_add(at)));
                        u32::from(low) | u32::from(high) << 16
                    }
                    7 => ahbm.read32(&ram.memory, bus, from),
                    _ => 0,
                };
                match destination_space {
                    0 => {
                        ram.write(DATA_WORDS.wrapping_add(to & !1), value as u16);
                        ram.write(DATA_WORDS.wrapping_add(to | 1), (value >> 16) as u16);
                    }
                    7 => ahbm.write32(&ram.memory, bus, to, value),
                    _ => {}
                }
            } else {
                let value = match source_space {
                    0 => ram.read(DATA_WORDS.wrapping_add(from)),
                    7 => ahbm.read16(&ram.memory, bus, from),
                    _ => 0,
                };
                match destination_space {
                    0 => ram.write(DATA_WORDS.wrapping_add(to), value),
                    7 => ahbm.write16(&ram.memory, bus, to, value),
                    _ => {}
                }
            }

            // The innermost loop that goes on says how far to step.
            counters[0] = counters[0].wrapping_add(if dword != 0 { 2 } else { 1 });
            let mut level = 0;
            while counters[level] >= size[level] {
                counters[level] = 0;
                level += 1;
                if level == 3 {
                    return;
                }
                counters[level] += 1;
            }
            from = from.wrapping_add(step[level][0].into());
            to = to.wrapping_add(step[level][1].into());
        }
        log::error!("a DMA of {size:?} does not end");
    }
}
