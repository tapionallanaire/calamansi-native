// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/audio_core/hle/shared_memory.h. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `audio-dsp-hle-voices`: DSP HLE shared memory layout, codecs, interpolation, filters and the 24 sources.
//!
//! The structures that DSP firmware and game share. 32-bit values have their halves swapped, because the DSP is
//! 16-bit and big endian. Floats and the mix buffers are plain little endian all the same.
//!
//! The DSP reads the region whose frame counter is ahead and writes the other. Filters and effects are given as
//! transfer functions in the z domain.

use bytemuck::{Pod, Zeroable};
use std::mem::offset_of;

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
    pub const fn new(value: u32) -> Self {
        Self([value as u16, (value >> 16) as u16])
    }
    pub const fn from_float(value: f32) -> Self {
        Self::new(value.to_bits())
    }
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
    /// In samples.
    pub length: Dsp32,
    /// Scale (4 bits) and predictor (4 bits) of the first ADPCM frame.
    pub adpcm_ps: u16,
    /// y[n-1] and y[n-2]
    pub adpcm_yn: [u16; 2],
    /// Not 0 if the ADPCM values above are to be used.
    pub adpcm_dirty: u8,
    pub is_looping: u8,
    /// Reported in [`SourceStatus::current_buffer_id`] while this buffer plays.
    pub buffer_id: u16,
    pub padding: u16,
}

/// Bits of [`SourceConfig::dirty`]. The game sets them, the DSP clears them each frame.
pub mod source_dirty {
    pub const FORMAT: u32 = 1 << 0;
    pub const MONO_OR_STEREO: u32 = 1 << 1;
    pub const ADPCM_COEFFICIENTS: u32 = 1 << 2;
    /// Tends to be set when a looped buffer is queued.
    pub const PARTIAL_EMBEDDED_BUFFER: u32 = 1 << 3;
    pub const PARTIAL_RESET: u32 = 1 << 4;
    pub const ENABLE: u32 = 1 << 16;
    pub const INTERPOLATION: u32 = 1 << 17;
    pub const RATE_MULTIPLIER: u32 = 1 << 18;
    pub const BUFFER_QUEUE: u32 = 1 << 19;
    pub const LOOP_RELATED: u32 = 1 << 20;
    /// Tends to be set with `EMBEDDED_BUFFER`.
    pub const PLAY_POSITION: u32 = 1 << 21;
    pub const FILTERS_ENABLED: u32 = 1 << 22;
    pub const SIMPLE_FILTER: u32 = 1 << 23;
    pub const BIQUAD_FILTER: u32 = 1 << 24;
    /// Of the first mix. The other two follow.
    pub const GAIN: u32 = 1 << 25;
    pub const SYNC_COUNT: u32 = 1 << 28;
    pub const RESET: u32 = 1 << 29;
    pub const EMBEDDED_BUFFER: u32 = 1 << 30;
}

#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct SourceConfig {
    /// See [`source_dirty`].
    pub dirty: Word,
    /// By mix and channel: front left, front right, rear left, rear right.
    pub gain: [[Word; 4]; 3],
    pub rate_multiplier: Word,
    /// 0 polyphase, 1 linear, 2 none.
    pub interpolation_mode: u8,
    pub padding0: u8,
    /// Bit 0 the simple filter, bit 1 the biquad.
    pub filters_enabled: u16,
    /// b0, a1.
    pub simple_filter: [i16; 2],
    /// a2, a1, b2, b1, b0.
    pub biquad_filter: [i16; 5],
    /// Bit i: `buffers[i]` is new.
    pub buffers_dirty: u16,
    pub buffers: [SourceBuffer; 4],
    pub loop_related: Dsp32,
    pub enable: u8,
    pub padding1: u8,
    pub sync_count: u16,
    /// In samples, for the embedded buffer.
    pub play_position: Dsp32,
    pub padding2: [u16; 2],
    /// From here on the embedded buffer, often the first one of a sound. The queue follows it.
    pub physical_address: Dsp32,
    pub length: Dsp32,
    /// Bits 0-1: 1 mono, 2 stereo. Bits 2-3: 0 PCM8, 1 PCM16, 2 ADPCM. Bit 5: fade in.
    pub flags1: u16,
    pub adpcm_ps: u16,
    pub adpcm_yn: [u16; 2],
    /// Bit 0: the ADPCM values above are to be used. Bit 1: looping.
    pub flags2: u16,
    pub buffer_id: u16,
}
const _: () = assert!(size_of::<SourceBuffer>() == 20 && size_of::<SourceConfig>() == 192);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct SourceStatus {
    /// It may be on and have nothing to play.
    pub is_enabled: u8,
    /// Not 0 when `current_buffer_id` has changed.
    pub current_buffer_id_dirty: u8,
    pub sync_count: u16,
    /// Samples into the current buffer.
    pub buffer_position: Dsp32,
    pub current_buffer_id: u16,
    /// 0 until all that was queued has been played, then the last id.
    pub last_buffer_id: u16,
}

/// Bits of [`DelayConfig::dirty`].
pub mod delay_dirty {
    pub const ENABLE: u16 = 1 << 0;
    pub const WORK_BUFFER_ADDRESS: u16 = 1 << 1;
    pub const OTHER: u16 = 1 << 2;
}

/// Delay with feedback: H(z) = a z^-N / (1 - b z^-1 + a g z^-N), where N is `frame_count` in samples. `g`, `a` and
/// `b` have 7 fractional bits.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct DelayConfig {
    pub dirty: u16,
    pub enable: u16,
    pub padding: u16,
    pub outputs: u16,
    /// Physical address of memory that the game lends to the DSP.
    pub work_buffer_address: Dsp32,
    pub frame_count: u16,
    pub g: i16,
    pub a: i16,
    pub b: i16,
}

/// Bits of [`DspConfig::dirty`]. Those of a pair are for the first one; the second follows.
pub mod dsp_dirty {
    pub const AUX_FRONT_BYPASS: u32 = 1 << 6;
    pub const AUX_BUS_ENABLE: u32 = 1 << 8;
    pub const DELAY: u32 = 1 << 10;
    pub const REVERB: u32 = 1 << 12;
    pub const OUTPUT_BUFFER_COUNT: u32 = 1 << 15;
    pub const MASTER_VOLUME: u32 = 1 << 16;
    pub const AUX_RETURN_VOLUME: u32 = 1 << 24;
    pub const OUTPUT_FORMAT: u32 = 1 << 26;
    pub const CLIPPING_MODE: u32 = 1 << 27;
    pub const HEADPHONES_CONNECTED: u32 = 1 << 28;
    pub const SURROUND_DEPTH: u32 = 1 << 29;
    pub const SURROUND_SPEAKER_POSITION: u32 = 1 << 30;
    pub const REAR_RATIO: u32 = 1 << 31;
}
/// Bit of [`DspConfig::dirty2`].
pub const SYNC_MODE_DIRTY: u32 = 1 << 16;

#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct DspConfig {
    /// See [`dsp_dirty`].
    pub dirty: Word,
    pub master_volume: Word,
    pub aux_return_volume: [Word; 2],
    pub output_buffer_count: u16,
    pub padding0: [u16; 2],
    /// 0 mono, 1 stereo, 2 surround.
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

const _: () = assert!(size_of::<DelayConfig>() == 20);
const _: () = assert!(offset_of!(DspConfig, sync_mode) == 0xBC && offset_of!(DspConfig, dirty2) == 0xC0);

/// `i32` samples by aux mix, channel and time. The game may change them on their way through the mixer. Values past
/// 16 bits are clipped later.
pub type MixBuffers = [[[Word; 160]; 4]; 2];

/// One region, `REGIONS` in DSP memory.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub struct Region {
    pub unknown0: [u16; 0x400],
    /// The second word counts dropped frames.
    pub dsp_status: [u16; 16],
    pub dsp_debug: [u16; 0x130],
    pub final_samples: [[i16; 2]; 160],
    pub source_status: [SourceStatus; SOURCES],
    pub compressor: [u16; 0xD20],
    pub dsp_config: DspConfig,
    pub mix: MixBuffers,
    pub source_config: [SourceConfig; SOURCES],
    /// 11 fractional bits.
    pub adpcm_coefficients: [[i16; 16]; SOURCES],
    pub unknown1: [u16; 0x100],
    pub unknown2: [u16; 0xC0],
    pub unknown3: [u16; 0x180],
    pub unknown4: [u16; 0xA],
    pub unknown5: [u16; 0x13A3],
    pub frame_counter: u16,
}
const _: () = assert!(size_of::<Region>() == 0x8000 && align_of::<Region>() == 2);
const _: () = assert!(size_of::<MixBuffers>() == 5120);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structures_are_where_the_firmware_has_them() {
        // DSP addresses count 16-bit words, and the first region starts at 0x8000.
        let addresses = [
            (offset_of!(Region, dsp_status), 0x8400),
            (offset_of!(Region, dsp_debug), 0x8410),
            (offset_of!(Region, final_samples), 0x8540),
            (offset_of!(Region, source_status), 0x8680),
            (offset_of!(Region, compressor), 0x8710),
            (offset_of!(Region, dsp_config), 0x9430),
            (offset_of!(Region, mix), 0x9492),
            (offset_of!(Region, source_config), 0x9E92),
            (offset_of!(Region, adpcm_coefficients), 0xA792),
            (offset_of!(Region, unknown1), 0xA912),
            (offset_of!(Region, unknown2), 0xAA12),
            (offset_of!(Region, unknown3), 0xAAD2),
            (offset_of!(Region, unknown4), 0xAC52),
            (offset_of!(Region, unknown5), 0xAC5C),
            (offset_of!(Region, frame_counter), 0xBFFF),
        ];
        for (offset, address) in addresses {
            assert_eq!(0x8000 + offset / 2, address);
        }
        assert_eq!(offset_of!(SourceConfig, buffers), 0x4C);
        assert_eq!(offset_of!(SourceConfig, physical_address), 0xAC);
        assert_eq!(offset_of!(SourceConfig, buffer_id), 0xBE);
    }

    #[test]
    fn words_have_their_halves_in_order() {
        assert_eq!(bytemuck::bytes_of(&Dsp32::new(0x1122_3344)), [0x22, 0x11, 0x44, 0x33]);
        assert_eq!(Dsp32::new(0x1122_3344).get(), 0x1122_3344);
        assert_eq!(bytemuck::bytes_of(&Word::new(0x1122_3344)), [0x44, 0x33, 0x22, 0x11]);
        assert_eq!(Word::from_float(-1.5).float(), -1.5);
    }
}
