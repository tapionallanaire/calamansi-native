// SPDX-License-Identifier: GPL-3.0-or-later
// The two tests of last_buffer_id and the one of the biquad filter are ported from azahar-rf
// src/tests/audio_core. They talk to a source directly instead of a whole DSP.
//! Unit `audio-dsp-hle-voices`: tests of the sources.

use super::*;
use crate::dsp_memory::SourceBuffer;
use bytemuck::Zeroable;
use cal3ds_api::StateMode;
use cal3ds_api::regions::{FCRAM_N3DS_PADDR_END, FCRAM_PADDR};
use dirty::*;
use std::sync::Arc;

const BASE: u32 = FCRAM_PADDR + 0x10_0000;
const MONO_PCM8: u16 = 1;
const STEREO_PCM8: u16 = 2;
const MONO_PCM16: u16 = 1 | 1 << 2;
const STEREO_PCM16: u16 = 2 | 1 << 2;
const MONO_ADPCM: u16 = 1 | 2 << 2;

/// A source, its configuration in shared memory, and guest memory to play from.
struct Bench {
    memory: Arc<GuestMemory>,
    source: Source,
    config: SourceConfig,
    coefficients: [i16; 16],
}
impl Bench {
    /// Switched on, with gain 1 in front of the first mix and no interpolation.
    fn new() -> Self {
        let mut bench = Self {
            memory: GuestMemory::new(false).unwrap(),
            source: Source::new(0),
            config: SourceConfig::zeroed(),
            coefficients: [0; 16],
        };
        bench.config.enable = 1;
        bench.config.sync_count = 1;
        bench.config.interpolation_mode = 2;
        bench.config.rate_multiplier = Word::from_float(1.0);
        bench.config.gain[0][..2].fill(Word::from_float(1.0));
        bench.mark(RESET | ENABLE | SYNC_COUNT | INTERPOLATION | RATE_MULTIPLIER | GAIN);
        bench
    }
    fn mark(&mut self, bits: u32) {
        self.config.dirty = Word::new(self.config.dirty.get() | bits);
    }
    fn write(&self, address: u32, samples: &[i16]) {
        assert!(self.memory.write_phys(PAddr(address), bytemuck::cast_slice(samples)));
    }
    fn embed(&mut self, id: u16, address: u32, length: u32, flags1: u16, looping: bool) {
        self.config.physical_address = Dsp32::new(address);
        self.config.length = Dsp32::new(length);
        self.config.flags1 = flags1;
        self.config.flags2 = u16::from(looping) << 1;
        self.config.buffer_id = id;
        self.mark(EMBEDDED_BUFFER);
    }
    fn queue(&mut self, slot: usize, id: u16, address: u32, length: u32) {
        self.config.buffers[slot] = SourceBuffer {
            physical_address: Dsp32::new(address),
            length: Dsp32::new(length),
            buffer_id: id,
            ..SourceBuffer::zeroed()
        };
        self.config.buffers_dirty |= 1 << slot;
        self.mark(BUFFER_QUEUE);
    }
    fn tick(&mut self) -> SourceStatus {
        let status = self.source.tick(&self.memory, &mut self.config, &self.coefficients);
        assert_eq!(self.config.dirty.get(), 0);
        status
    }
    fn left(&self) -> Vec<i16> {
        self.source.frame.iter().map(|sample| sample[0]).collect()
    }
}

fn position(status: SourceStatus) -> u32 {
    status.buffer_position.get()
}

/// Results of the C++ for the scenarios of `scenario`, 30 of them each: a program that linked source.cpp, filter.cpp,
/// codec.cpp and interpolate.cpp ran the same steps and printed the hashes.
const HASHES_OF_THE_CPP: [u64; 8] = [
    0xD4830596CE729749,
    0xD0D4721658701356,
    0x6A484DDEEB60F4A3,
    0xC769EC355A46C5D2,
    0x62B593B3C4CBCCD2,
    0xCFD57AD955BBB04C,
    0x017D352BCD6DE98D,
    0x76B9E97EFEC18C32,
];

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u32) -> u32 {
        ((self.next() >> 16) % u64::from(n)) as u32
    }
    fn chance(&mut self, percent: u32) -> bool {
        self.below(100) < percent
    }
}
struct Hash(u64);
impl Hash {
    fn add(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
        }
    }
}

/// 200 steps of a game that sets everything there is to set at random. `reload` moves the source through a state
/// into a new one now and then, which must not change anything.
fn scenario(memory: &GuestMemory, seed: u64, reload: bool, hash: &mut Hash) {
    const SIZE: u32 = 0x1_0000;
    let r = &mut Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let fill = |r: &mut Random, at: u32, len: u32| {
        let data: Vec<u64> = (0..len.min(SIZE - at) / 8).map(|_| r.next()).collect();
        assert!(memory.write_phys(PAddr(BASE + at), bytemuck::cast_slice(&data)));
    };
    fill(r, 0, SIZE);
    // What the C++ program had around its memory was not memory.
    let address = |r: &mut Random| if r.chance(5) { 0x100 } else { BASE + r.below(SIZE / 2) };
    let mut source = Source::new(0);
    let mut c = SourceConfig::zeroed();
    let mut coefficients = [0; 16];
    let (mut slept, mut id) = (false, 0);
    for step in 0..200 {
        if step == 0 || r.chance(30) {
            let mut bits = 0;
            if r.chance(4) {
                bits |= RESET;
            }
            if r.chance(15) {
                bits |= PARTIAL_RESET;
            }
            if step == 0 || r.chance(40) {
                bits |= ENABLE;
                c.enable = r.chance(85).into();
            }
            if r.chance(20) {
                bits |= SYNC_COUNT;
                c.sync_count = r.below(65536) as u16;
            }
            if r.chance(20) {
                bits |= RATE_MULTIPLIER;
                c.rate_multiplier = Word::from_float([0.25, 0.5, 1.0, 1.0, 1.37, 2.9, 7.3, -1.0][r.below(8) as usize]);
            }
            if r.chance(20) {
                bits |= ADPCM_COEFFICIENTS;
                coefficients = [(); 16].map(|_| r.below(4096) as i16 - 2048);
            }
            for mix in 0..3 {
                if r.chance(25) {
                    bits |= GAIN << mix;
                    c.gain[mix] =
                        [(); 4].map(|_| Word::from_float([0.0, 0.0, 1.0, 0.5, -0.3, 1.9][r.below(6) as usize]));
                }
            }
            if r.chance(15) {
                bits |= FILTERS_ENABLED;
                c.filters_enabled = r.below(4) as u16;
            }
            if r.chance(15) {
                bits |= SIMPLE_FILTER;
                c.simple_filter = [(); 2].map(|_| r.below(65536) as i16);
            }
            if r.chance(15) {
                bits |= BIQUAD_FILTER;
                c.biquad_filter = [(); 5].map(|_| r.below(65536) as i16);
            }
            if r.chance(20) {
                bits |= INTERPOLATION;
                c.interpolation_mode = r.below(3) as u8;
            }
            c.flags1 = 1 + r.below(2) as u16;
            c.flags1 |= (r.below(3) as u16) << 2;
            if r.chance(10) {
                bits |= FORMAT;
            }
            if r.chance(10) {
                bits |= MONO_OR_STEREO;
            }
            let length = r.below(700);
            c.length = Dsp32::new(length);
            c.flags2 = r.below(4) as u16;
            if length == 0 {
                c.flags2 = 0;
            }
            c.adpcm_yn = [(); 2].map(|_| r.below(65536) as u16);
            c.physical_address = Dsp32::new(address(r));
            c.play_position = Dsp32::new(r.below(length + 1));
            if seed % 2 == 1 && r.chance(20) {
                bits |= PARTIAL_EMBEDDED_BUFFER;
            }
            if r.chance(25) {
                bits |= EMBEDDED_BUFFER;
                id += 1;
                c.buffer_id = id;
                if r.chance(50) {
                    bits |= PLAY_POSITION;
                }
            }
            if r.chance(50) {
                bits |= BUFFER_QUEUE;
                c.buffers_dirty = r.below(16) as u16;
                for b in &mut c.buffers {
                    b.physical_address = Dsp32::new(address(r));
                    b.length = Dsp32::new(if r.chance(3) { 0x8000_0000 + r.below(9) } else { r.below(500) });
                    b.adpcm_yn = [(); 2].map(|_| r.below(65536) as u16);
                    b.adpcm_dirty = r.below(2) as u8;
                    b.is_looping = (r.chance(10) && b.length.get() != 0).into();
                    id += 1;
                    b.buffer_id = id;
                }
            }
            c.dirty = Word::new(bits);
        }
        if r.chance(20) {
            let at = r.below(SIZE / 8) * 8;
            fill(r, at, 1024);
        }
        if r.chance(1) {
            source.sleep();
            slept = true;
        }
        if slept && r.chance(2) {
            source.wake();
        }
        let kind = r.below(100);
        if kind < 15 {
            source.tick_ahead(memory);
        } else {
            let status = if kind < 25 {
                source.tick_without_frame(memory, &mut c, &coefficients)
            } else {
                source.tick(memory, &mut c, &coefficients)
            };
            hash.add(bytemuck::bytes_of(&status));
            hash.add(bytemuck::bytes_of(&c));
        }
        let left = source.frames_left().map_or(-1, |frames| frames as i32);
        hash.add(bytemuck::bytes_of(&[source.is_waiting() as i32, left, source.take_wait_outcome() as i32]));
        if !(15..25).contains(&kind) {
            for mix in 0..3 {
                let mut out = [[0; 4]; SAMPLES_PER_FRAME];
                source.mix_into(mix, &mut out);
                hash.add(bytemuck::bytes_of(&out));
            }
        }
        if reload && step % 7 == 0 {
            let mode = if seed % 2 == 0 { StateMode::SaveState } else { StateMode::RunAhead };
            let mut state = Vec::new();
            source.save(&mut StateWriter::new(&mut state, mode));
            source = Source::new(0);
            source.tick_ahead(memory);
            source.load(&mut StateReader::new(&state, mode)).unwrap();
        }
    }
}

#[test]
fn random_games_sound_as_in_the_cpp() {
    let memory = GuestMemory::new(false).unwrap();
    for (group, want) in HASHES_OF_THE_CPP.into_iter().enumerate() {
        for reload in [false, true] {
            let mut hash = Hash(0xCBF2_9CE4_8422_2325);
            for seed in 1..=30 {
                scenario(&memory, group as u64 * 30 + seed, reload, &mut hash);
            }
            assert_eq!(hash.0, want, "group {group}, reload {reload}: {:#X}", hash.0);
        }
    }
}

/// The game of both `last_buffer_id` tests: it queues a buffer whenever the last one begins or all are played.
fn verify_last_buffer_id(restarts: usize) {
    const LENGTH: u32 = 160;
    let mut bench = Bench::new();
    let addresses = [BASE, BASE + 0x1000, BASE + 0x2000];
    for (address, period) in addresses.into_iter().zip([160, 80, 40]) {
        let wave: Vec<i16> = (0..LENGTH as i32).flat_map(|n| [(n % period * 256) as i16; 2]).collect();
        bench.write(address, &wave);
    }
    for _ in 0..4 {
        bench.tick();
    }
    let mut id = 1;
    let mut slot = 0;
    let mut enqueue = |bench: &mut Bench, id: &mut u16| {
        let address = addresses[usize::from(*id % 2)];
        *id += 1;
        bench.queue(slot, *id, address, LENGTH);
        slot = (slot + 1) % 4;
    };
    bench.embed(1, addresses[2], LENGTH, STEREO_PCM16, false);
    bench.mark(PARTIAL_RESET | PLAY_POSITION);
    enqueue(&mut bench, &mut id);
    bench.mark(ENABLE);
    let mut status = bench.tick();

    for _ in 0..=restarts {
        for _ in 0..10 {
            if status.is_enabled == 0 {
                bench.mark(ENABLE);
            }
            if status.current_buffer_id_dirty != 0 && [0, id].contains(&status.current_buffer_id) {
                enqueue(&mut bench, &mut id);
            }
            status = bench.tick();
        }
        assert_eq!(status.last_buffer_id, 0, "the queue is not empty");
        // The DSP keeps `current_buffer_id_dirty` for one frame, so remember what it said last.
        let last = status;
        for _ in 0..10 {
            status = bench.tick();
        }
        assert!(last.is_enabled != 0 && status.is_enabled == 0);
        assert_eq!(status.last_buffer_id, id, "the queue is empty");
        // The game sees it stopped with id 0.
        status.current_buffer_id_dirty = 1;
    }
}
#[test]
fn verify_last_buffer_id_1() {
    verify_last_buffer_id(0);
}
#[test]
fn verify_last_buffer_id_2() {
    verify_last_buffer_id(1);
}

#[test]
fn audio_test_biquad_filter() {
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    let mut bench = Bench::new();
    // A square wave at high frequency, played as mono.
    let wave: Vec<i16> = (0..160 * 200).flat_map(|n| [if n % 2 == 0 { 0x1000 } else { 0x2000 }; 2]).collect();
    bench.write(BASE, &wave);
    for _ in 0..50 {
        let config = [(); 5].map(|_| random.next() as i16);
        let [a2, a1, b2, b1, b0] = config.map(i32::from);
        let mut want = Vec::new();
        let [mut x1, mut x2, mut y1, mut y2] = [0i32; 4];
        for n in 0..160 {
            let x0 = if n % 4 < 2 { 0x1000 } else { 0x2000 };
            let sum = [x0 * b0, x1 * b1, x2 * b2, a1 * y1, a2 * y2].into_iter().fold(0, i32::wrapping_add);
            want.push(y2);
            (x2, x1, y2, y1) = (x1, x0, y1, (sum >> 14).clamp(-32768, 32767));
        }

        bench.config.gain[1][0] = Word::from_float(1.0);
        bench.mark(RESET | ENABLE | GAIN << 1);
        bench.tick();
        bench.source.mix_into(1, &mut [[0; 4]; SAMPLES_PER_FRAME]);
        bench.embed(1, BASE, 160 * 200, MONO_PCM16, false);
        bench.config.filters_enabled = 2;
        bench.config.biquad_filter = config;
        bench.mark(ENABLE | FILTERS_ENABLED | BIQUAD_FILTER | SIMPLE_FILTER);
        bench.tick();
        bench.tick();
        let mut mix = [[0; 4]; SAMPLES_PER_FRAME];
        bench.source.mix_into(1, &mut mix);
        assert_eq!(mix.map(|sample| sample[0]).to_vec(), want);
        assert!(mix.iter().all(|sample| sample[1..] == [0; 3]));
    }
}

#[test]
fn a_sound_begins_silent_and_two_samples_late() {
    let mut bench = Bench::new();
    bench.write(BASE, &(1..=400).collect::<Vec<i16>>());
    bench.embed(7, BASE, 400, MONO_PCM16, false);
    let status = bench.tick();
    assert_eq!((status.current_buffer_id, status.current_buffer_id_dirty, status.sync_count), (7, 0, 1));
    assert_eq!((position(status), bench.left()), (0, vec![0; 160]));
    assert_eq!(bench.source.frames_left(), Some(2));
    // The position counts what the interpolation took in.
    assert_eq!(position(bench.tick()), 159);
    assert_eq!(bench.left(), [&[0, 0][..], &(1..=158).collect::<Vec<_>>()].concat());
    assert_eq!(position(bench.tick()), 319);
    assert_eq!(bench.left(), (159..=318).collect::<Vec<_>>());
    bench.tick();
    let status = bench.tick();
    assert_eq!((status.is_enabled, status.current_buffer_id_dirty), (0, 1));
    assert_eq!((status.current_buffer_id, status.last_buffer_id), (0, 7));
    assert_eq!(bench.source.frames_left(), None);
}

#[test]
fn the_play_position_counts_once_and_may_be_past_the_end() {
    for (start, first) in [(3, 13), (900, 10)] {
        let mut bench = Bench::new();
        bench.write(BASE, &[10, 11, 12, 13]);
        bench.embed(1, BASE, 4, MONO_PCM16, true);
        bench.config.play_position = Dsp32::new(start);
        bench.mark(PLAY_POSITION);
        assert_eq!(position(bench.tick()), start.min(4));
        if start > 4 {
            assert_eq!(position(bench.tick()), 0, "the loop goes back to its start");
        }
        bench.tick();
        assert_eq!(bench.left()[2], first);
        let after = bench.left()[3..].iter().take(8).copied().collect::<Vec<_>>();
        let want = if start > 4 { [11, 12, 13, 10, 11, 12, 13, 10] } else { [10, 11, 12, 13, 10, 11, 12, 13] };
        assert_eq!(after, want);
    }
}

#[test]
fn formats_and_the_lowest_id_first() {
    let mut bench = Bench::new();
    bench.write(BASE, &[0x0201, 0x0403]);
    bench.write(BASE + 8, &[0x1200, 0]);
    bench.config.flags1 = MONO_PCM8;
    bench.mark(FORMAT | MONO_OR_STEREO);
    // The low bits of the address do not count.
    bench.queue(0, 5, BASE + 3, 2);
    bench.queue(1, 4, BASE, 1);
    bench.tick();
    bench.config.flags1 = STEREO_PCM8;
    bench.mark(FORMAT | MONO_OR_STEREO);
    bench.queue(2, 6, BASE, 2);
    // The last two samples of a sound stay in the interpolation.
    bench.queue(3, 7, BASE, 2);
    bench.tick();
    assert_eq!(bench.source.frame[2..7], [[0x100; 2], [0x100; 2], [0x200; 2], [0x100, 0x200], [0x300, 0x400]]);

    let mut bench = Bench::new();
    bench.write(BASE, &[0x1200, 0, 0, 0, 0]);
    bench.embed(1, BASE, 1, MONO_ADPCM, false);
    bench.config.adpcm_yn = [5, 0];
    bench.config.flags2 = 1;
    bench.coefficients[0] = 0x800;
    bench.mark(ADPCM_COEFFICIENTS);
    bench.queue(0, 2, BASE + 8, 1);
    bench.tick();
    bench.tick();
    assert_eq!(
        bench.left()[..5],
        [0, 0, 6, 8, 0],
        "an odd length has one sample more, and the next buffer's two are held"
    );
}

#[test]
fn a_looping_pcm16_buffer_follows_what_the_game_writes() {
    let mut bench = Bench::new();
    bench.write(BASE, &[1; 2000]);
    bench.embed(1, BASE, 1000, STEREO_PCM16, true);
    bench.tick();
    bench.tick();
    assert_eq!(bench.left()[2..], [1; 158]);
    bench.write(BASE, &[2; 2000]);
    bench.tick();
    // The interpolation holds two samples already.
    assert_eq!(bench.left(), [vec![1; 1], vec![2; 159]].concat());

    // One that does not loop was decoded when it began.
    bench.embed(2, BASE, 1000, STEREO_PCM16, false);
    bench.mark(PARTIAL_RESET | RESET | ENABLE);
    bench.tick();
    bench.write(BASE, &[3; 2000]);
    bench.tick();
    assert_eq!(bench.left()[2..], [2; 158]);
}

#[test]
fn a_buffer_changes_its_length_while_it_plays() {
    let mut bench = Bench::new();
    bench.write(BASE, &(0..1000).collect::<Vec<i16>>());
    bench.embed(1, BASE, 170, MONO_PCM16, false);
    bench.tick();
    bench.tick();
    // Longer, and the configuration arrives in a tick without a frame.
    bench.config.length = Dsp32::new(400);
    bench.config.physical_address = Dsp32::new(0x100);
    bench.mark(PARTIAL_EMBEDDED_BUFFER);
    let status = bench.source.tick_without_frame(&bench.memory, &mut bench.config, &bench.coefficients);
    assert_eq!(position(status), 159);
    assert_eq!(bench.source.frames_left(), Some(1));
    bench.tick();
    assert_eq!(bench.left(), (158..318).collect::<Vec<_>>());
    // Shorter than what was played: again from the start.
    bench.config.length = Dsp32::new(200);
    bench.mark(PARTIAL_EMBEDDED_BUFFER);
    assert_eq!(position(bench.tick()), 160);
    assert_eq!(bench.left()[..4], [318, 0, 1, 2]);
    // Lengths below 0 change nothing.
    bench.config.length = Dsp32::new(-5i32 as u32);
    bench.mark(PARTIAL_EMBEDDED_BUFFER | EMBEDDED_BUFFER);
    bench.tick();
    assert_eq!(bench.left()[..3], [159, 160, 161]);
}

#[test]
fn a_new_length_is_read_at_once_even_while_off_or_without_a_frame() {
    for with_frame in [true, false] {
        let mut bench = Bench::new();
        bench.write(BASE, &[1; 1000]);
        bench.embed(1, BASE, 170, MONO_PCM16, false);
        bench.tick();
        bench.tick();
        bench.config.length = Dsp32::new(1000);
        bench.config.enable = 0;
        bench.mark(PARTIAL_EMBEDDED_BUFFER | ENABLE);
        if with_frame {
            bench.tick();
        } else {
            bench.source.tick_without_frame(&bench.memory, &mut bench.config, &bench.coefficients);
        }
        bench.write(BASE, &[2; 1000]);
        bench.config.enable = 1;
        bench.mark(ENABLE);
        bench.tick();
        assert_eq!(bench.left(), [1; 160]);
    }
}

#[test]
fn a_new_length_past_the_end_of_memory_ends_the_sound() {
    let mut bench = Bench::new();
    let start = FCRAM_N3DS_PADDR_END - 8;
    bench.write(start, &[4; 4]);
    bench.embed(1, start, 4, MONO_PCM16, false);
    bench.tick();
    bench.tick();
    // All four samples are used up. As stereo the fifth one is well past the end.
    bench.config.length = Dsp32::new(100_000);
    bench.config.flags1 = STEREO_PCM16;
    bench.mark(PARTIAL_EMBEDDED_BUFFER | MONO_OR_STEREO);
    assert_eq!(bench.tick().is_enabled, 0);
}

#[test]
fn what_hangs_or_ends_the_cpp_does_not_here() {
    // A loop without samples, after a sound that ends within a frame.
    let mut bench = Bench::new();
    bench.write(BASE, &[5; 200]);
    bench.embed(1, BASE, 50, MONO_PCM16, false);
    bench.queue(0, 2, BASE, 0);
    bench.config.buffers[0].is_looping = 1;
    bench.tick();
    bench.tick();
    assert_eq!(bench.left()[..53], [vec![0; 2], vec![5; 48], vec![0; 3]].concat());
    assert_eq!(bench.tick().is_enabled, 1);

    // Rates and modes that do not exist.
    for rate in [f32::NAN, 0.0, f32::INFINITY, 1e30, 1e-30] {
        let mut bench = Bench::new();
        bench.config.rate_multiplier = Word::from_float(rate);
        bench.config.interpolation_mode = 9;
        bench.embed(1, BASE, 3, MONO_PCM16, true);
        for _ in 0..3 {
            assert_eq!(bench.tick().is_enabled, 1);
        }
    }

    // The end of memory ends the sound. No memory, no sound.
    let mut bench = Bench::new();
    bench.write(FCRAM_N3DS_PADDR_END - 8, &[4; 4]);
    bench.embed(1, FCRAM_N3DS_PADDR_END - 8, 0x7FFF_FFFF, MONO_PCM16, false);
    bench.queue(0, 2, 0x100, 10);
    bench.tick();
    bench.tick();
    assert_eq!(bench.left()[..5], [0, 0, 4, 4, 0]);
    assert_eq!(bench.tick().is_enabled, 0);
}

#[test]
fn mixed_ahead_a_source_waits_for_the_game() {
    let mut bench = Bench::new();
    bench.write(BASE, &[320; 400]);
    bench.embed(1, BASE, 400, MONO_PCM16, false);
    bench.tick();
    bench.source.tick_ahead(&bench.memory);
    bench.source.tick_ahead(&bench.memory);
    assert!(!bench.source.is_waiting());
    // 81 samples left: silence, reached over 32 samples.
    bench.source.tick_ahead(&bench.memory);
    assert!(bench.source.is_waiting());
    assert_eq!(bench.left()[..4], [320, 310, 300, 290]);
    assert_eq!(bench.left()[31..34], [10, 0, 0]);
    let status = bench.tick();
    assert_eq!((position(status), bench.source.is_waiting()), (319, true));
    assert_eq!(bench.left(), [0; 160]);
    assert_eq!(bench.source.take_wait_outcome(), WaitOutcome::None);
    // More arrives, and it comes back over 32 samples.
    bench.queue(0, 2, BASE, 400);
    bench.tick();
    assert_eq!(bench.source.take_wait_outcome(), WaitOutcome::WentOn);
    assert_eq!(bench.source.take_wait_outcome(), WaitOutcome::None);
    assert_eq!(bench.left()[..4], [0, 10, 20, 30]);
    assert_eq!(bench.left()[31..], [vec![310], vec![320; 128]].concat());

    // Nothing arrives: 8 frames of grace, then the rest is played.
    while !bench.source.is_waiting() {
        bench.source.tick_ahead(&bench.memory);
    }
    for _ in 0..8 {
        bench.tick();
        assert_eq!(bench.left()[32..], [0; 128]);
    }
    bench.tick();
    assert_eq!(bench.source.take_wait_outcome(), WaitOutcome::Ended);
    assert_eq!(bench.left()[31], 310);
}

#[test]
fn gains_ramp_over_a_frame_and_not_while_off() {
    let mut bench = Bench::new();
    bench.write(BASE, &[15900; 2000]);
    bench.embed(1, BASE, 2000, MONO_PCM16, false);
    bench.config.gain[0] = [0.0, 0.0, 1.0, -2.0].map(Word::from_float);
    bench.tick();
    let mix = |bench: &mut Bench| {
        let mut out = [[7; 4]; SAMPLES_PER_FRAME];
        bench.source.mix_into(0, &mut out);
        out
    };
    mix(&mut bench);
    bench.tick();
    // Settled, so the last sample is as loud as the third.
    let out = mix(&mut bench);
    assert_eq!((out[2], out[159]), ([7, 7, 15907, -31793], [7, 7, 15907, -31793]));
    bench.config.gain[0] = [Word::from_float(1.0); 4];
    bench.mark(GAIN);
    bench.tick();
    let out = mix(&mut bench);
    assert_eq!(out[0], [7, 7, 15907, -31793]);
    assert!(out[159].iter().all(|sample| (sample - 15907).abs() <= 1));
    assert!((out[80][0] - 8007).abs() <= 1 && (out[80][2] - 15907).abs() <= 1);

    // A gain that changes while it is off is there at once.
    bench.config.enable = 0;
    bench.config.gain[0] = [Word::from_float(0.5); 4];
    bench.mark(GAIN | ENABLE);
    bench.tick();
    assert_eq!(mix(&mut bench), [[7; 4]; SAMPLES_PER_FRAME]);
    bench.config.enable = 1;
    bench.mark(ENABLE);
    bench.tick();
    assert_eq!(mix(&mut bench)[0], [7957; 4]);
}

#[test]
fn sleep_keeps_the_sound_and_waking_twice_does_not() {
    let mut bench = Bench::new();
    bench.write(BASE, &(0..1000).collect::<Vec<i16>>());
    bench.embed(1, BASE, 1000, MONO_PCM16, false);
    bench.tick();
    bench.tick();
    bench.source.sleep();
    bench.source.reset();
    assert!(!bench.source.is_enabled());
    bench.source.wake();
    assert_eq!(position(bench.tick()), 319);
    assert_eq!(bench.left()[0], 158);
    bench.source.wake();
    assert!(!bench.source.is_enabled());
}

#[test]
fn bad_states_are_errors() {
    let mut bench = Bench::new();
    bench.embed(1, BASE, 50, MONO_PCM16, false);
    bench.queue(0, 2, BASE, 50);
    bench.tick();
    let mut state = Vec::new();
    bench.source.save(&mut StateWriter::new(&mut state, StateMode::SaveState));
    let load = |state: &[u8]| Source::new(0).load(&mut StateReader::new(state, StateMode::SaveState));
    assert_eq!(load(&state), Ok(()));
    assert_eq!(load(&state[..state.len() - 1]), Err(StateError::Truncated));
    // A flag that is neither 0 nor 1, and any other damage, is no reason to panic.
    for at in 0..state.len() {
        let mut damaged = state.clone();
        damaged[at] = 0xFE;
        let _ = load(&damaged);
    }
    state[4] = 2;
    assert_eq!(load(&state), Err(StateError::Version { found: 2, want: 1 }));
}
