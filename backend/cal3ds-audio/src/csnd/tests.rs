// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-csnd`: tests of the sound chip.

use super::*;
use cal3ds_api::StateMode;
use cal3ds_api::regions::{FCRAM_N3DS_PADDR_END, FCRAM_PADDR};
use cnt::{ENABLE, HOLD, LINEAR, RUN};
use std::sync::Arc;

const BASE: PAddr = PAddr(FCRAM_PADDR + 0x1000);
const LOOP: PAddr = PAddr(FCRAM_PADDR + 0x2000);
const PLAY: u16 = ENABLE | RUN;
/// One step of the channel per output sample.
const ONE_TO_ONE: u16 = timer(TICKS_PER_OUTPUT_SAMPLE);

const fn timer(period: u32) -> u16 {
    (0x10000 - period) as u16
}

struct Bench {
    memory: Arc<GuestMemory>,
    csnd: Csnd,
}
impl Bench {
    /// Channel 0 at full volume on the left and half of it on the right.
    fn new() -> Self {
        let mut bench = Self { memory: GuestMemory::new(false).unwrap(), csnd: Csnd::new() };
        bench.csnd.set_volume(0, 0x8000, 0x4000);
        bench.csnd.set_timer(0, ONE_TO_ONE);
        bench.csnd.set_start(0, BASE);
        bench.csnd.set_loop(0, LOOP);
        bench
    }
    fn write<T: Pod>(&self, address: PAddr, samples: &[T]) {
        assert!(self.memory.write_phys(address, bytemuck::cast_slice(samples)));
    }
    fn play(&mut self, format: Format, mode: LoopMode, flags: u16) {
        self.csnd.set_cnt(0, format.to_cnt() | mode.to_cnt() | flags | PLAY);
    }
    fn stereo<const N: usize>(&mut self) -> [[i16; 2]; N] {
        let mut out = [[0; 2]; N];
        self.csnd.render(&self.memory, &mut out);
        out
    }
    fn left<const N: usize>(&mut self) -> [i16; N] {
        self.stereo::<N>().map(|sample| sample[0])
    }
}

#[test]
fn pcm8_and_pcm16_are_scaled_by_volume_and_master_volume() {
    let mut b = Bench::new();
    b.write(BASE, &[1i8, -128, 127, -1]);
    b.csnd.set_size(0, 4);
    b.play(Format::Pcm8, LoopMode::OneShot, 0);
    // Shifts round down.
    assert_eq!(b.stereo(), [[256, 128], [-32768, -16384], [32512, 16256], [-256, -128], [0, 0]]);
    assert!(!b.csnd.is_busy());

    b.write(BASE, &[0x1234i16, -3, i16::MIN]);
    b.csnd.set_size(0, 6);
    b.csnd.set_master_volume(0x4000);
    b.play(Format::Pcm16, LoopMode::OneShot, 0);
    assert_eq!(b.stereo(), [[0x91A, 0x48D], [-2, -1], [-16384, -8192], [0, 0]]);
}

#[test]
fn volumes_stop_at_one_and_the_mix_saturates() {
    let mut b = Bench::new();
    b.write(BASE, &[i16::MIN, i16::MAX]);
    b.csnd.set_master_volume(0xFFFF);
    for channel in 0..Csnd::CHANNELS {
        b.csnd.set_volume(channel, 0xFFFF, if channel == 0 { 0xFFFF } else { 0 });
        b.csnd.set_timer(channel, ONE_TO_ONE);
        b.csnd.set_start(channel, BASE);
        b.csnd.set_size(channel, 4);
        b.csnd.set_cnt(channel, Format::Pcm16.to_cnt() | LoopMode::OneShot.to_cnt() | PLAY);
    }
    assert_eq!(b.stereo(), [[i16::MIN, i16::MIN], [i16::MAX, i16::MAX]]);
}

/// Worked out by hand: a change is the sum of step / 8, / 4, / 2 and / 1, each cut off by itself.
#[test]
fn ima_adpcm_low_nibble_first() {
    let mut b = Bench::new();
    b.write(BASE, &[0x71u8, 0x8F]);
    b.csnd.set_size(0, 2);
    b.csnd.set_adpcm(0, false, 100 | 10 << 16);
    b.play(Format::ImaAdpcm, LoopMode::OneShot, 0);
    // Index 10, step 19, code 1: 2 + 4. Index 9, step 17, code 7: 2 + 4 + 8 + 17.
    assert_eq!(b.left(), [106, 137]);
    assert_eq!(b.csnd.adpcm(0, false), 137 | 17 << 16);
    // Index 17, step 37, code 15: -(4 + 9 + 18 + 37). Index 25, step 80, code 8: -10.
    assert_eq!(b.left(), [69, 59, 0]);
    // Where it stopped, in the register too.
    assert_eq!(b.csnd.adpcm(0, false), 59 | 24 << 16);
}

#[test]
fn ima_adpcm_stops_at_its_bounds() {
    let mut b = Bench::new();
    b.write(BASE, &[0x7Fu8, 0x77]);
    b.csnd.set_size(0, 2);
    // An index past the table is its last.
    b.csnd.set_adpcm(0, false, 0x7F << 16);
    b.play(Format::ImaAdpcm, LoopMode::OneShot, 0);
    assert_eq!(b.csnd.adpcm(0, false), 88 << 16);
    // Step 32767, code 7: 4095 + 8191 + 16383 + 32767.
    assert_eq!(b.left(), [-0x7FFF, 28669, 0x7FFF, 0x7FFF]);
    assert_eq!(b.csnd.adpcm(0, false), 0x7FFF | 88 << 16);
}

#[test]
fn one_shot_holds_its_last_sample_until_told_not_to() {
    let mut b = Bench::new();
    b.write(BASE, &[10i16, 20]);
    b.csnd.set_size(0, 4);
    b.play(Format::Pcm16, LoopMode::OneShot, HOLD);
    assert_eq!(b.left(), [10, 20, 20, 20]);
    assert!(!b.csnd.is_busy());
    assert_eq!(b.csnd.cnt(0) & (ENABLE | RUN | HOLD), RUN | HOLD);
    b.csnd.set_cnt(0, b.csnd.cnt(0) & !HOLD);
    assert_eq!(b.left(), [0]);
    // Setting it again brings nothing back, and a stop by the game holds nothing either.
    b.csnd.set_cnt(0, b.csnd.cnt(0) | HOLD);
    assert_eq!(b.left(), [0]);
    b.play(Format::Pcm16, LoopMode::OneShot, HOLD);
    assert_eq!(b.left(), [10]);
    b.csnd.set_cnt(0, b.csnd.cnt(0) & !ENABLE);
    assert_eq!(b.left(), [0]);
}

#[test]
fn normal_takes_the_new_size_at_the_loop_and_the_other_keeps_the_old() {
    for (mode, want) in [(LoopMode::Normal, [1, 2, 7, 7, 7, 7]), (LoopMode::NormalNoReload, [1, 2, 7, 8, 7, 8])] {
        let mut b = Bench::new();
        b.write(BASE, &[1i16, 2, 3, 4]);
        b.write(LOOP, &[7i16, 8]);
        b.csnd.set_size(0, 4);
        b.play(Format::Pcm16, mode, 0);
        let first: [i16; 1] = b.left();
        b.csnd.set_size(0, 2);
        let rest: [i16; 5] = b.left();
        assert_eq!([&first[..], &rest].concat(), want, "{mode:?}");
        assert!(b.csnd.is_busy());
    }
}

#[test]
fn manual_plays_past_its_size() {
    let mut b = Bench::new();
    b.write(BASE, &[1i16, 2, 3]);
    b.play(Format::Pcm16, LoopMode::Manual, 0);
    assert_eq!(b.left(), [1, 2, 3, 0]);
    assert!(b.csnd.is_busy());
}

#[test]
fn an_empty_loop_ends_the_channel() {
    let mut b = Bench::new();
    b.write(BASE, &[5i16; 2]);
    b.write(LOOP, &[9i16; 2]);
    b.csnd.set_size(0, 2);
    b.play(Format::Pcm16, LoopMode::Normal, HOLD);
    assert_eq!(b.left(), [5]);
    // Of the 27 bits of the size none is set.
    b.csnd.set_size(0, 0x800_0000);
    assert_eq!(b.left(), [0, 0]);
    assert!(!b.csnd.is_busy());
}

#[test]
fn adpcm_state_is_loaded_again_at_the_loop_if_asked() {
    for (reload, want) in [(0, [106, 100, 98]), (LOOP_ADPCM_RELOAD, [106, 100, -505])] {
        let mut b = Bench::new();
        b.write(BASE, &[0x91u8]);
        b.write(LOOP, &[0x8u8]);
        b.csnd.set_size(0, 1);
        b.csnd.set_adpcm(0, false, 100 | 10 << 16);
        // Index 20, step 50, code 8: -6. Without the reload index 8, step 16: -2.
        b.csnd.set_adpcm(0, true, (-499i16) as u16 as u32 | 20 << 16 | reload);
        b.play(Format::ImaAdpcm, LoopMode::Normal, 0);
        // Index 9, step 17, code 9: -(2 + 4).
        assert_eq!(b.left(), want);
        assert_eq!(b.csnd.adpcm(0, true) & LOOP_ADPCM_RELOAD, reload);
    }
}

#[test]
fn the_period_has_a_minimum() {
    let mut b = Bench::new();
    let samples: Vec<i16> = (1..=100).collect();
    b.write(BASE, &samples);
    for value in [0xFFFF, timer(MIN_PERIOD - 1), timer(MIN_PERIOD)] {
        b.csnd.set_timer(0, value);
        b.play(Format::Pcm16, LoopMode::Manual, 0);
        // 2048 / 66 = 31.03 steps for each output sample.
        assert_eq!(b.left(), [31, 62, 93]);
        b.csnd.set_cnt(0, 0);
    }
}

#[test]
fn slow_channels_repeat_or_interpolate() {
    let mut b = Bench::new();
    b.write(BASE, &[1000i16, -1000, 0]);
    b.csnd.set_timer(0, timer(4 * TICKS_PER_OUTPUT_SAMPLE));
    b.play(Format::Pcm16, LoopMode::Manual, 0);
    assert_eq!(b.left(), [0, 0, 0, 1000, 1000, 1000, 1000, -1000]);
    b.csnd.set_cnt(0, 0);
    b.play(Format::Pcm16, LoopMode::Manual, LINEAR);
    assert_eq!(b.left(), [0, 0, 0, 0, 250, 500, 750, 1000, 500, 0, -500, -1000]);
}

/// Where 32 bits are too few for the product. Timer 0 is the longest period there is.
#[test]
fn interpolation_of_loud_and_slow_channels_does_not_overflow() {
    let mut b = Bench::new();
    b.write(BASE, &[i16::MIN, i16::MAX]);
    b.csnd.set_timer(0, 0);
    b.play(Format::Pcm16, LoopMode::Manual, LINEAR);
    b.left::<63>();
    let ramp: [i16; 33] = b.left();
    assert_eq!((ramp[0], ramp[31], ramp[32]), (i16::MIN, 30719, i16::MAX));
    assert!(ramp.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn a_pause_keeps_the_sample_and_the_place() {
    let mut b = Bench::new();
    b.write(BASE, &[1i16, 2, 3]);
    b.play(Format::Pcm16, LoopMode::Manual, 0);
    assert_eq!(b.left(), [1]);
    b.csnd.set_cnt(0, b.csnd.cnt(0) & !RUN);
    assert_eq!(b.left(), [1, 1]);
    // A write to the start address of a busy channel waits for the next start.
    b.csnd.set_start(0, LOOP);
    b.csnd.set_cnt(0, b.csnd.cnt(0) | RUN);
    assert_eq!(b.left(), [2, 3]);
}

#[test]
fn psg_and_places_without_memory_are_silent() {
    let mut b = Bench::new();
    b.play(Format::PsgNoise, LoopMode::OneShot, 0);
    assert_eq!(b.left(), [0; 4]);
    // Never at an end, although it has no size.
    assert!(b.csnd.is_busy());
    b.csnd.set_cnt(0, 0);

    // Half of the last sample lies past the memory.
    b.write(PAddr(FCRAM_N3DS_PADDR_END - 3), &[1u8, 0, 0x7F]);
    b.csnd.set_start(0, PAddr(FCRAM_N3DS_PADDR_END - 3));
    b.play(Format::Pcm16, LoopMode::Manual, 0);
    assert_eq!(b.left(), [1, 0, 0]);
    for format in [Format::Pcm8, Format::Pcm16] {
        b.csnd.set_cnt(0, 0);
        b.csnd.set_start(0, PAddr(0));
        b.play(format, LoopMode::Manual, 0);
        assert_eq!(b.left(), [0; 3]);
    }
}

fn saved(csnd: &Csnd) -> Vec<u8> {
    let mut out = Vec::new();
    csnd.save(&mut StateWriter::new(&mut out, StateMode::SaveState));
    out
}

#[test]
fn states_with_values_that_do_not_exist_are_refused() {
    let load = |csnd: &Csnd| Csnd::new().load(&mut StateReader::new(&saved(csnd), StateMode::SaveState));
    let mut csnd = Csnd::new();
    assert_eq!(load(&csnd), Ok(()));
    csnd.channels[3].adpcm.index = 89;
    assert!(load(&csnd).is_err());
    csnd.channels[3].adpcm.index = 88;
    csnd.channels[3].counter = u32::MAX;
    assert!(load(&csnd).is_err());
}

struct Random(u32);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}
struct Fnv(u32);
impl Fnv {
    fn add(&mut self, value: u32) {
        self.0 = (self.0 ^ value).wrapping_mul(0x0100_0193);
    }
}

/// 20,000 random register writes with sound between them, on all channels. The hashes, one per 2,500 writes, are those of
/// `csnd.cpp` itself, compiled with clang and driven the same way. Periods stay at or below 0x8000, where its
/// interpolation does not overflow; that is why the timers do not start at 0, the longest period. Now and then the chip is replaced by one loaded from its state.
#[test]
fn random_register_writes_sound_as_in_the_cpp() {
    let memory = GuestMemory::new(false).unwrap();
    let mut random = Random(0x1234_5678);
    let bytes: Vec<u8> = (0..0x10000).map(|_| (random.next() >> 8) as u8).collect();
    assert!(memory.write_phys(PAddr(FCRAM_PADDR), &bytes));

    let mut csnd = Csnd::new();
    for channel in 0..Csnd::CHANNELS {
        csnd.set_timer(channel, 0x8000);
    }
    let mut hash = Fnv(0x811C_9DC5);
    let mut hashes = Vec::new();
    for i in 1..=20_000 {
        let (what, channel, value) = (random.next() >> 8, (random.next() >> 8) as usize % 32, random.next());
        let address = PAddr(if value & 0xF0 == 0 { 0x1000_0000 } else { FCRAM_PADDR + (value >> 16) });
        let size = (value >> 8 & 0x7F) | (value & 1) << 27;
        let state = value & 0x807F_FFFF;
        match what % 12 {
            0..=2 => csnd.set_cnt(channel, value as u16 | ENABLE | RUN),
            3 => csnd.set_cnt(channel, value as u16),
            4 => csnd.set_timer(channel, if value & 0x70000 == 0 { 0xFFFF } else { value as u16 | 0x8000 }),
            5 => csnd.set_volume(channel, value as u16, (value >> 16) as u16),
            6 => csnd.set_start(channel, address),
            7 => csnd.set_size(channel, size),
            8 => csnd.set_loop(channel, address),
            9 => csnd.set_adpcm(channel, false, state),
            10 => csnd.set_adpcm(channel, true, state),
            _ => csnd.set_master_volume(value as u16),
        }
        let mut out = [[0; 2]; 7];
        csnd.render(&memory, &mut out[..(value >> 4) as usize % 8]);
        for sample in out.as_flattened() {
            hash.add(*sample as u16 as u32);
        }
        for value in [csnd.cnt(channel).into(), csnd.adpcm(channel, false), csnd.is_busy().into()] {
            hash.add(value);
        }
        if i % 97 == 0 {
            let state = saved(&csnd);
            csnd = Csnd::new();
            csnd.load(&mut StateReader::new(&state, StateMode::RunAhead)).unwrap();
            assert_eq!(saved(&csnd), state);
        }
        if i % 2_500 == 0 {
            hashes.push(hash.0);
        }
    }
    assert_eq!(
        format!("{hashes:08X?}"),
        "[470739A9, 13D5DE2C, 19B6FA9E, BB486A3D, 46B4A28E, 15BBC106, 25E713E2, B8256994]"
    );
}
