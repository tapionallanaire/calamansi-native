// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-csnd`: CSND sound hardware model (32 channels).
//!
//! The registers of the CSND sound hardware (0x10103000): 32 channels that play PCM8, PCM16 or IMA-ADPCM samples from
//! physical memory, or a PSG square wave or noise, which is silent here as in the C++. The stereo mix comes out at the
//! I2S rate, the same as that of the DSP; on hardware it goes to the codec chip on an I2S line of its own and is mixed
//! with the DSP's output there.
//!
//! `cal3ds_hle::csnd` owns one and calls `render` from its tick. A write to a register takes effect from the next
//! rendered sample.

#[cfg(test)]
mod tests;

use bytemuck::{Pod, Zeroable};
use cal3ds_api::{PAddr, State, StateError, StateReader, StateWriter};
use cal3ds_mem::GuestMemory;

/// Bits of a channel's `cnt`.
pub mod cnt {
    /// Linear interpolation between each two samples.
    pub const LINEAR: u16 = 1 << 6;
    /// Goes on with the last sample after a one-shot sound.
    pub const HOLD: u16 = 1 << 7;
    /// Two bits, a [`LoopMode`](super::LoopMode).
    pub const LOOP_SHIFT: u32 = 10;
    pub const LOOP_MASK: u16 = 3 << LOOP_SHIFT;
    /// Two bits, a [`Format`](super::Format).
    pub const FORMAT_SHIFT: u32 = 12;
    pub const FORMAT_MASK: u16 = 3 << FORMAT_SHIFT;
    /// 0 pauses the channel.
    pub const RUN: u16 = 1 << 14;
    /// Starts and stops the channel. Reads 1 while it is busy.
    pub const ENABLE: u16 = 1 << 15;
}

/// Bits of a capture unit's `cnt`.
pub mod capture_cnt {
    pub const ONE_SHOT: u16 = 1 << 0;
    pub const PCM8: u16 = 1 << 1;
    pub const UNKNOWN2: u16 = 1 << 2;
    pub const ENABLE: u16 = 1 << 15;
}

/// Bit of the ADPCM state of the loop point: the decoder takes that state over when the channel loops.
pub const LOOP_ADPCM_RELOAD: u32 = 1 << 31;

/// Timer ticks per output sample. The channel timers tick at 67027964 Hz (the ARM11 base clock / 4), and the output runs
/// at 67027964 / 2048 Hz, the native sample rate.
const TICKS_PER_OUTPUT_SAMPLE: u32 = 2048;
/// Shortest period the hardware supports. Faster timer values hang it.
const MIN_PERIOD: u32 = 0x42;
const MAX_VOLUME: u16 = 0x8000;
const MAX_ADPCM_INDEX: u8 = IMA_STEPS.len() as u8 - 1;

#[rustfmt::skip]
const IMA_STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31,
    34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143,
    157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658,
    724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024,
    3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899,
    15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const IMA_INDEX_CHANGES: [i8; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Pcm8,
    Pcm16,
    ImaAdpcm,
    /// Not emulated: silent.
    PsgNoise,
}
impl Format {
    pub const fn of_cnt(cnt: u16) -> Self {
        match (cnt & cnt::FORMAT_MASK) >> cnt::FORMAT_SHIFT {
            0 => Self::Pcm8,
            1 => Self::Pcm16,
            2 => Self::ImaAdpcm,
            _ => Self::PsgNoise,
        }
    }
    pub const fn to_cnt(self) -> u16 {
        (self as u16) << cnt::FORMAT_SHIFT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopMode {
    /// Plays on, whatever the size.
    Manual,
    /// Goes on at the loop address, and takes over the size register each time.
    Normal,
    /// Stops at the end.
    OneShot,
    /// Like `Normal`, with the size of the start.
    NormalNoReload,
}
impl LoopMode {
    pub const fn of_cnt(cnt: u16) -> Self {
        match (cnt & cnt::LOOP_MASK) >> cnt::LOOP_SHIFT {
            0 => Self::Manual,
            1 => Self::Normal,
            2 => Self::OneShot,
            _ => Self::NormalNoReload,
        }
    }
    pub const fn to_cnt(self) -> u16 {
        (self as u16) << cnt::LOOP_SHIFT
    }
}

/// The IMA-ADPCM decoder. As a register: the predictor in bits 0 to 15, the index in bits 16 to 22.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Adpcm {
    predictor: i16,
    /// Into `IMA_STEPS`.
    index: u8,
    /// The next nibble is the high one of its byte.
    high_nibble: u8,
}
impl Adpcm {
    fn set(&mut self, register: u32) {
        self.predictor = register as i16;
        self.index = ((register >> 16) as u8 & 0x7F).min(MAX_ADPCM_INDEX);
    }
    fn register(&self) -> u32 {
        u32::from(self.predictor as u16) | u32::from(self.index) << 16
    }
    fn decode(&mut self, nibble: u8) -> i16 {
        let step = IMA_STEPS[usize::from(self.index)];
        let mut change = step >> 3;
        for (bit, part) in [(1, step >> 2), (2, step >> 1), (4, step)] {
            if nibble & bit != 0 {
                change += part;
            }
        }
        // The hardware stops at -0x7FFF, not at -0x8000.
        let predictor = i32::from(self.predictor);
        self.predictor =
            if nibble & 8 != 0 { (predictor - change).max(-0x7FFF) } else { (predictor + change).min(0x7FFF) } as i16;
        self.index = self.index.saturating_add_signed(IMA_INDEX_CHANGES[usize::from(nibble & 7)]).min(MAX_ADPCM_INDEX);
        self.predictor
    }
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Channel {
    // Registers
    start: PAddr,
    size: u32,
    loop_start: PAddr,
    adpcm_state: u32,
    loop_adpcm_state: u32,

    // Playback
    /// Start of the block that plays.
    block: PAddr,
    /// Its size, latched.
    block_size: u32,
    /// Byte offset in the block.
    position: u32,
    /// Timer ticks since the last step.
    counter: u32,
    adpcm: Adpcm,
    previous_sample: i16,
    current_sample: i16,

    // Registers again
    cnt: u16,
    timer: u16,
    volume: [u16; 2],
    capture_volume: [u16; 2],
    /// Not a register: a one-shot sound with `HOLD` is over, and its last sample goes on.
    holding: u16,
    padding: u16,
}

impl Channel {
    fn has(&self, bits: u16) -> bool {
        self.cnt & bits != 0
    }
    fn period(&self) -> u32 {
        (0x10000 - u32::from(self.timer)).max(MIN_PERIOD)
    }

    fn set_cnt(&mut self, value: u16) {
        let was_enabled = self.has(cnt::ENABLE);
        self.cnt = value;
        match (was_enabled, self.has(cnt::ENABLE)) {
            (false, true) => self.start(),
            (true, false) => {
                self.stop();
                self.holding = 0;
            }
            _ => {}
        }
        if !self.has(cnt::HOLD) {
            self.holding = 0;
        }
    }
    fn start(&mut self) {
        self.block = self.start;
        self.block_size = self.size;
        self.position = 0;
        self.holding = 0;
        self.counter = 0;
        self.previous_sample = 0;
        self.current_sample = 0;
        self.adpcm.high_nibble = 0;
        self.adpcm.set(self.adpcm_state);
    }
    fn stop(&mut self) {
        // The register goes on to show where the decoder was.
        self.adpcm_state = self.adpcm.register();
        self.cnt &= !cnt::ENABLE;
    }

    /// Moves on by one output sample, and returns what the channel puts out.
    fn next(&mut self, memory: &GuestMemory) -> i32 {
        if self.has(cnt::ENABLE) && self.has(cnt::RUN) {
            let period = self.period();
            self.counter += TICKS_PER_OUTPUT_SAMPLE;
            while self.counter >= period && self.has(cnt::ENABLE) {
                self.counter -= period;
                self.step(memory);
            }
        }
        if self.has(cnt::ENABLE) {
            self.interpolated().into()
        } else if self.holding != 0 {
            self.current_sample.into()
        } else {
            0
        }
    }
    fn interpolated(&self) -> i16 {
        if !self.has(cnt::LINEAR) {
            return self.current_sample;
        }
        let (previous, current) = (i64::from(self.previous_sample), i64::from(self.current_sample));
        // The product of the C++ has 32 bits, too few for a loud channel with a period above 0x8000.
        (previous + (current - previous) * i64::from(self.counter) / i64::from(self.period())) as i16
    }

    fn step(&mut self, memory: &GuestMemory) {
        if self.reached_end() {
            let mode = LoopMode::of_cnt(self.cnt);
            if mode == LoopMode::OneShot {
                self.stop();
                self.holding = self.has(cnt::HOLD).into();
                return;
            }
            self.block = self.loop_start;
            if mode == LoopMode::Normal {
                self.block_size = self.size;
            }
            self.position = 0;
            self.adpcm.high_nibble = 0;
            if self.loop_adpcm_state & LOOP_ADPCM_RELOAD != 0 {
                self.adpcm.set(self.loop_adpcm_state);
            }
            if self.block_size == 0 {
                // An empty block would loop without ever moving on.
                self.stop();
                return;
            }
        }
        self.previous_sample = self.current_sample;
        self.current_sample = self.fetch(memory);
    }
    fn reached_end(&self) -> bool {
        Format::of_cnt(self.cnt) != Format::PsgNoise
            && LoopMode::of_cnt(self.cnt) != LoopMode::Manual
            && self.position >= self.block_size
    }
    /// Silence where there is no memory.
    fn fetch(&mut self, memory: &GuestMemory) -> i16 {
        let address = self.block.offset(self.position);
        match Format::of_cnt(self.cnt) {
            Format::Pcm8 => {
                self.advance(1);
                i16::from(read::<i8>(memory, address)) << 8
            }
            Format::Pcm16 => {
                // The C++ reads the high byte of a sample at the very end of a memory from past it. Here such a sample
                // is silent.
                self.advance(2);
                read(memory, address)
            }
            Format::ImaAdpcm => {
                let byte: u8 = read(memory, address);
                let high = self.adpcm.high_nibble != 0;
                if high {
                    self.advance(1);
                }
                self.adpcm.high_nibble = (!high).into();
                self.adpcm.decode(if high { byte >> 4 } else { byte & 0xF })
            }
            Format::PsgNoise => 0,
        }
    }
    /// Wraps: a channel without a size plays on for as long as the game lets it.
    fn advance(&mut self, bytes: u32) {
        self.position = self.position.wrapping_add(bytes);
    }
}

fn read<T: Pod>(memory: &GuestMemory, address: PAddr) -> T {
    memory.phys(address, size_of::<T>() as u32).and_then(|bytes| bytes.read(0)).unwrap_or_else(T::zeroed)
}

/// Registers only: capture is not emulated.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct CaptureUnit {
    cnt: u16,
    timer: u16,
    address: PAddr,
    size: u32,
}

pub struct Csnd {
    channels: [Channel; Self::CHANNELS],
    capture_units: [CaptureUnit; Self::CAPTURE_UNITS],
    master_volume: u16,
    channel_mask: u32,
    capture_mask: u8,
}
impl Default for Csnd {
    fn default() -> Self {
        Self::new()
    }
}
impl Csnd {
    pub const CHANNELS: usize = 32;
    pub const CAPTURE_UNITS: usize = 2;

    pub fn new() -> Self {
        Self {
            channels: Zeroable::zeroed(),
            capture_units: Zeroable::zeroed(),
            master_volume: MAX_VOLUME,
            channel_mask: 0,
            capture_mask: 0,
        }
    }
    pub fn cnt(&self, channel: usize) -> u16 {
        self.channels[channel].cnt
    }
    pub fn set_cnt(&mut self, channel: usize, value: u16) {
        self.channels[channel].set_cnt(value);
    }
    pub fn set_timer(&mut self, channel: usize, value: u16) {
        self.channels[channel].timer = value;
    }
    pub fn set_volume(&mut self, channel: usize, left: u16, right: u16) {
        self.channels[channel].volume = [left, right].map(|volume| volume.min(MAX_VOLUME));
    }
    pub fn set_capture_volume(&mut self, channel: usize, left: u16, right: u16) {
        self.channels[channel].capture_volume = [left, right].map(|volume| volume.min(MAX_VOLUME));
    }
    pub fn set_start(&mut self, channel: usize, address: PAddr) {
        self.channels[channel].start = address;
    }
    /// In bytes. The register has 27 bits.
    pub fn set_size(&mut self, channel: usize, size: u32) {
        self.channels[channel].size = size & 0x7FF_FFFF;
    }
    pub fn set_loop(&mut self, channel: usize, address: PAddr) {
        self.channels[channel].loop_start = address;
    }
    /// The state, or that at the loop point. PCM16 value in bits 0 to 15, table index in bits 16 to 22. While the channel
    /// plays, the first is the current state of the decoder.
    pub fn adpcm(&self, channel: usize, at_loop: bool) -> u32 {
        let channel = &self.channels[channel];
        if at_loop {
            channel.loop_adpcm_state
        } else if channel.has(cnt::ENABLE) {
            channel.adpcm.register()
        } else {
            channel.adpcm_state
        }
    }
    /// The state is for the next start. That at the loop point counts with [`LOOP_ADPCM_RELOAD`] only.
    pub fn set_adpcm(&mut self, channel: usize, at_loop: bool, value: u32) {
        let channel = &mut self.channels[channel];
        *(if at_loop { &mut channel.loop_adpcm_state } else { &mut channel.adpcm_state }) = value;
    }
    pub fn capture_cnt(&self, unit: usize) -> u16 {
        self.capture_units[unit].cnt
    }
    pub fn set_capture_cnt(&mut self, unit: usize, value: u16) {
        self.capture_units[unit].cnt = value;
    }
    pub fn set_capture_timer(&mut self, unit: usize, value: u16) {
        self.capture_units[unit].timer = value;
    }
    pub fn set_capture_address(&mut self, unit: usize, address: PAddr, size: u32) {
        let unit = &mut self.capture_units[unit];
        (unit.address, unit.size) = (address, size);
    }
    pub fn set_master_volume(&mut self, value: u16) {
        self.master_volume = value.min(MAX_VOLUME);
    }
    pub fn channel_mask(&self) -> u32 {
        self.channel_mask
    }
    pub fn set_channel_mask(&mut self, value: u32) {
        self.channel_mask = value;
    }
    pub fn set_capture_mask(&mut self, value: u8) {
        self.capture_mask = value;
    }
    /// Whether a channel is enabled. One that only holds its last sample is not.
    pub fn is_busy(&self) -> bool {
        self.channels.iter().any(|channel| channel.has(cnt::ENABLE))
    }
    /// Fills `out` and moves the channels on by as many samples.
    pub fn render(&mut self, memory: &GuestMemory, out: &mut [[i16; 2]]) {
        for frame in out {
            let mut mix = [0i32; 2];
            for channel in &mut self.channels {
                let sample = channel.next(memory);
                for (sum, volume) in mix.iter_mut().zip(channel.volume) {
                    *sum += (sample * i32::from(volume)) >> 15;
                }
            }
            // The sum of 32 loud channels times the volume does not fit in 32 bits.
            *frame = mix.map(|sum| {
                ((i64::from(sum) * i64::from(self.master_volume)) >> 15).clamp(i16::MIN.into(), i16::MAX.into()) as i16
            });
        }
    }
}
impl State for Csnd {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"CSND", 1, |w| {
            w.pod(&self.channels);
            w.pod(&self.capture_units);
            w.pod(&self.master_volume);
            w.pod(&self.channel_mask);
            w.pod(&self.capture_mask);
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self = r.section(*b"CSND", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let channels: [Channel; Self::CHANNELS] = r.pod()?;
            // The one steers a table look-up, the other a loop.
            if channels
                .iter()
                .any(|c| c.adpcm.index > MAX_ADPCM_INDEX || c.counter >= 0x10000 + TICKS_PER_OUTPUT_SAMPLE)
            {
                return Err(StateError::Invalid("a CSND channel has a value that does not exist"));
            }
            Ok(Self {
                channels,
                capture_units: r.pod()?,
                master_volume: r.pod()?,
                channel_mask: r.pod()?,
                capture_mask: r.pod()?,
            })
        })?;
        Ok(())
    }
}
