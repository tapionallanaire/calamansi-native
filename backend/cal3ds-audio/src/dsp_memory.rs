// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-dsp-hle-voices`: DSP HLE shared memory layout, codecs, interpolation, filters and the 24 sources.
//!
//! The structures that DSP firmware and game share. 32-bit values have their halves swapped.

use bytemuck::{Pod, Zeroable};

pub const SOURCES: usize = 24;
/// Offsets of the two regions in DSP memory. The game writes one while the DSP reads the other.
pub const REGIONS: [usize; 2] = [0x5_0000, 0x7_0000];

/// A `u32` with the high half first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(transparent)]
pub struct Dsp32(pub [u16; 2]);
impl Dsp32 {
    pub const fn new(value: u32) -> Self {
        Self([(value >> 16) as u16, value as u16])
    }
    pub const fn get(self) -> u32 {
        (self.0[0] as u32) << 16 | self.0[1] as u32
    }
}

/// `u32` and `f32` are kept as two halves, low one first, because the structures are 2-byte aligned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(transparent)]
pub struct Word(pub [u16; 2]);
impl Word {
    pub const fn get(self) -> u32 {
        self.0[0] as u32 | (self.0[1] as u32) << 16
    }
    pub const fn float(self) -> f32 {
        f32::from_bits(self.get())
    }
}

#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct SourceBuffer {
    pub physical_address: Dsp32,
    pub length: Dsp32,
    pub adpcm_ps: u16,
    pub adpcm_yn: [u16; 2],
    pub adpcm_dirty: u8,
    pub is_looping: u8,
    pub buffer_id: u16,
    pub padding: u16,
}
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct SourceConfig {
    pub dirty: Word,
    pub gain: [[Word; 4]; 3],
    pub rate_multiplier: Word,
    pub interpolation_mode: u8,
    pub padding0: u8,
    pub filters_enabled: u16,
    /// b0, a1.
    pub simple_filter: [i16; 2],
    /// a2, a1, b2, b1, b0.
    pub biquad_filter: [i16; 5],
    pub buffers_dirty: u16,
    pub buffers: [SourceBuffer; 4],
    pub loop_related: Dsp32,
    pub enable: u8,
    pub padding1: u8,
    pub sync_count: u16,
    pub play_position: Dsp32,
    pub padding2: [u16; 2],
    pub physical_address: Dsp32,
    pub length: Dsp32,
    pub flags1: u16,
    pub adpcm_ps: u16,
    pub adpcm_yn: [u16; 2],
    pub flags2: u16,
    pub buffer_id: u16,
}
const _: () = assert!(size_of::<SourceBuffer>() == 20 && size_of::<SourceConfig>() == 192);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct SourceStatus {
    pub is_enabled: u8,
    pub current_buffer_id_dirty: u8,
    pub sync_count: u16,
    pub buffer_position: Dsp32,
    pub current_buffer_id: u16,
    pub last_buffer_id: u16,
}
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct DelayConfig {
    pub dirty: u16,
    pub enable: u16,
    pub padding: u16,
    pub outputs: u16,
    pub work_buffer_address: Dsp32,
    pub frame_count: u16,
    pub g: i16,
    pub a: i16,
    pub b: i16,
}
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct DspConfig {
    pub dirty: Word,
    pub master_volume: Word,
    pub aux_return_volume: [Word; 2],
    pub output_buffer_count: u16,
    pub padding0: [u16; 2],
    pub output_format: u16,
    pub clipping_mode: u16,
    pub headphones_connected: u16,
    pub surround_depth: u16,
    pub surround_speaker_position: u16,
    pub padding1: u16,
    pub rear_ratio: u16,
    pub aux_front_bypass: [u16; 2],
    pub aux_bus_enable: [u16; 2],
    pub delay: [DelayConfig; 2],
    pub reverb: [[u16; 26]; 2],
    pub sync_mode: u16,
    pub padding2: u16,
    pub dirty2: Word,
}
const _: () = assert!(size_of::<SourceStatus>() == 12 && size_of::<DspConfig>() == 196);

pub type MixBuffers = [[[Word; 160]; 4]; 2];

/// One region, `REGIONS` in DSP memory.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub struct Region {
    pub unknown0: [u16; 0x400],
    pub dsp_status: [u16; 16],
    pub dsp_debug: [u16; 0x130],
    pub final_samples: [[i16; 2]; 160],
    pub source_status: [SourceStatus; SOURCES],
    pub compressor: [u16; 0xD20],
    pub dsp_config: DspConfig,
    pub mix: MixBuffers,
    pub source_config: [SourceConfig; SOURCES],
    pub adpcm_coefficients: [[i16; 16]; SOURCES],
    pub unknown1: [u16; 0x100],
    pub unknown2: [u16; 0xC0],
    pub unknown3: [u16; 0x180],
    pub unknown4: [u16; 0xA],
    pub unknown5: [u16; 0x13A3],
    pub frame_counter: u16,
}
const _: () = assert!(size_of::<Region>() == 0x8000);
