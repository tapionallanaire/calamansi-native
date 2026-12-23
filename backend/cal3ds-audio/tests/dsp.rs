// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/tests/audio_core/{decoder_tests,hle/hle,hle/source,lle/lle}.cpp and
// merryhime_3ds_audio/audio_test_biquad_filter.cpp. Copyright merryhime and Citra / Azahar Emulator Project contributors.
//! Unit `rf-delta-tests-audio`: Audio tests: AAC decoder, HLE DSP source, LLE comparison, merryhime hardware fixtures.
//!
//! Both kinds of DSP through `DspPort`, as the rest of the backend has them. Tests beside the modules look inside.
//!
//! Tests with the firmware are ignored, as the C++ skips them without it. It comes out of a game, for example
//! `rom:/sound/dspaudio.cdc` of Pokemon X and Y: `DSP_FIRMWARE=<file> cargo test -p cal3ds-audio --test dsp -- --ignored`.

mod merry_audio;

use cal3ds_api::PAddr;
use cal3ds_api::dsp::{DspPipe, DspPort};
use cal3ds_api::regions::FCRAM_PADDR;
use cal3ds_api::settings::AudioEmulation::{self, Hle, Lle, LleMultithreaded};
use cal3ds_audio::dsp_memory::{Dsp32, SourceBuffer, SourceConfig, Word, dsp_dirty, source_dirty::*};
use cal3ds_mem::GuestMemory;
use merry_audio::{Audio, open, wait_for_reply};

const MONO_PCM16: u16 = 1 | 1 << 2;
const STEREO_PCM16: u16 = 2 | 1 << 2;

fn firmware() -> Vec<u8> {
    let file = std::env::var_os("DSP_FIRMWARE").expect("DSP_FIRMWARE names the file with the firmware");
    std::fs::read(file).unwrap()
}

// The binary pipe

const DECODE_AAC: u16 = 1;
const ENCODE_AAC: u16 = 2;
const INIT: u16 = 0;
const DECODE: u16 = 1;

/// `BinaryMessage`
fn message(codec: u16, command: u16, result: u32, data: [u32; 6]) -> [u8; 32] {
    let [a, b, c, d, e, f] = data;
    bytemuck::cast([u32::from(codec) | u32::from(command) << 16, result, a, b, c, d, e, f])
}

/// The C++ only looks whether this ends the program. What it should be is what faad2 2.11.1 makes of it.
#[test]
fn decoder_should_produce_correct_samples() {
    /// One frame of ADTS: 48000 Hz, stereo.
    const FRAME: [u8; 41] = [
        0xff, 0xf1, 0x4c, 0x80, 0x05, 0x3f, 0xfc, 0x21, 0x1a, 0x4e, 0xb0, 0x00, 0x00, 0x00, 0x05, 0xfc, 0x4e, 0x1f,
        0x08, 0x88, 0x00, 0x00, 0x00, 0xc4, 0x1a, 0x03, 0xfc, 0x9c, 0x3e, 0x1d, 0x08, 0x84, 0x03, 0xd8, 0x3f, 0xe4,
        0xe1, 0x20, 0x00, 0x0b, 0x38,
    ];
    const SIZE: u32 = FRAME.len() as u32;
    let targets = [FCRAM_PADDR + 1024, FCRAM_PADDR + 0x10_0000];
    let memory = GuestMemory::new(false).unwrap();
    let mut dsp = open(&memory, Hle);
    let mut ask = |command, data| {
        dsp.pipe_write(DspPipe::Binary, &message(DECODE_AAC, command, 0, data));
        dsp.pipe_read(DspPipe::Binary, 32)
    };
    assert_eq!(ask(INIT, [0; 6]), message(DECODE_AAC, INIT, 0, [0; 6]));

    assert!(memory.write_phys(PAddr(FCRAM_PADDR), &FRAME));
    let request = [FCRAM_PADDR, SIZE, targets[0], targets[1], 0, 0];
    // The first frame has nothing to overlap with.
    assert_eq!(ask(DECODE, request), message(DECODE_AAC, DECODE, 1, [0, 2, SIZE, 0, 0, 0]));
    assert_eq!(ask(DECODE, request), message(DECODE_AAC, DECODE, 1, [0, 2, SIZE, 0, 0, 1024]));

    let known: Vec<i16> = bytemuck::pod_collect_to_vec(include_bytes!("fixtures/one_frame.s16"));
    let channels = targets.map(|target| {
        let samples: [[u8; 2]; 1024] = memory.phys(PAddr(target), 2048).unwrap().read(0).unwrap();
        samples.map(i16::from_le_bytes)
    });
    let differences: Vec<u16> = known
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .flat_map(|(n, pair)| [0, 1].map(|c| channels[c][n].abs_diff(pair[c])))
        .collect();
    assert_eq!(differences.len(), 2048);
    // Both round floats of their own to 16 bits. The sound is between -3 and 4, so one alone would say little.
    assert!(differences.iter().all(|difference| *difference <= 1));
    let different = differences.iter().filter(|difference| **difference != 0).count();
    assert!(different < 60, "{different} samples of 2048 differ");
}

/// An LLE core with the firmware.
fn with_firmware(kind: AudioEmulation) -> Box<dyn DspPort> {
    let mut dsp = open(&GuestMemory::new(false).unwrap(), kind);
    dsp.load_component(&firmware());
    // On a thread of its own the firmware is still in the slice in which it told where its pipes are. It loses what is
    // sent before it is ready, about once in 200 times on a slow host.
    dsp.tick(1.0);
    dsp
}
/// The first 32 bytes of the answer to a message, which is all of it.
fn answer(dsp: &mut dyn DspPort, pipe: DspPipe, message: &[u8]) -> Vec<u8> {
    dsp.pipe_write(pipe, message);
    dsp.set_semaphore(0x4000);
    wait_for_reply(dsp, pipe, 32)
}

/// `DSP LLE vs HLE`. HLE answers at once, and without a firmware.
#[test]
#[ignore = "needs the firmware of a game"]
fn lle_and_hle_answer_the_same() {
    // Values used by Pokemon X
    let init_aac = message(DECODE_AAC, INIT, 3, [1, 0xFFFF_FFFF, 1, 0, 1, 0x20]);
    for kind in [Lle, LleMultithreaded] {
        for (pipe, message) in [(DspPipe::Audio, &[0; 4][..]), (DspPipe::Binary, &init_aac)] {
            let lle = answer(&mut *with_firmware(kind), pipe, message);
            let mut hle = open(&GuestMemory::new(false).unwrap(), Hle);
            hle.pipe_write(pipe, message);
            assert_eq!(lle, hle.pipe_read(pipe, 32));
            if pipe == DspPipe::Binary {
                assert_eq!(lle[4..8], [0; 4], "success");
            }
        }
    }
}

/// `DSP LLE Sanity`
#[test]
#[ignore = "needs the firmware of a game"]
fn lle_sanity() {
    // Values used by the sound application of the console, and two of any kind
    let data = [1, 5, 2, 0, 0x1234_5678, 0x9ABC_DEF0];
    for kind in [Lle, LleMultithreaded] {
        assert_eq!(answer(&mut *with_firmware(kind), DspPipe::Audio, &[0; 4])[..2], [15, 0]);
        let reply = answer(&mut *with_firmware(kind), DspPipe::Binary, &message(ENCODE_AAC, INIT, 0, data));
        assert_eq!(reply[4..], message(ENCODE_AAC, INIT, 0, data)[4..]);
    }
}

// Sources

fn embed(config: &mut SourceConfig, id: u16, address: u32, length: u32, flags1: u16) {
    config.play_position = Dsp32::new(0);
    config.physical_address = Dsp32::new(address);
    config.length = Dsp32::new(length);
    config.flags1 = flags1;
    config.flags2 = 0;
    config.buffer_id = id;
    config.enable = 1;
}

/// `Verify SourceStatus::Status::last_buffer_id`: it is 0 while something is queued, and the id of the last buffer once all
/// is played. `restarts` is how often the game goes on after that.
fn verify_last_buffer_id(kind: AudioEmulation, firmware: &[u8], restarts: usize) {
    const LENGTH: u32 = 160;
    let mut audio = Audio::new(kind, firmware);
    // The world's worst triangle waves
    let waves = [160, 80, 40].map(|period| {
        let wave: Vec<i16> = (0..LENGTH as i32).flat_map(|n| [(n % period * 256) as i16; 2]).collect();
        audio.alloc(&wave)
    });

    audio.wait_for_sync();
    audio.init_shared_memory();
    audio.notify_dsp();
    for _ in 0..4 {
        audio.wait_for_sync();
        audio.notify_dsp();
    }

    let mut id = 1;
    let mut slot = 0;
    let mut enqueue = |audio: &Audio, id: &mut u16| {
        let address = waves[usize::from(*id % 2)];
        *id += 1;
        audio.edit_source(0, BUFFER_QUEUE, |config| {
            config.buffers[slot] = SourceBuffer {
                physical_address: Dsp32::new(address),
                length: Dsp32::new(LENGTH),
                adpcm_dirty: 0,
                is_looping: 0,
                buffer_id: *id,
                ..config.buffers[slot]
            };
            config.buffers_dirty |= 1 << slot;
        });
        slot = (slot + 1) % 4;
    };
    audio.edit_source(0, PARTIAL_RESET | PLAY_POSITION | EMBEDDED_BUFFER | ENABLE, |config| {
        embed(config, 1, waves[2], LENGTH, STEREO_PCM16);
    });
    enqueue(&audio, &mut id);
    audio.notify_dsp();

    for _ in 0..=restarts {
        for _ in 0..10 {
            audio.wait_for_sync();
            let status = audio.status();
            if status.is_enabled == 0 {
                audio.edit_source(0, ENABLE, |config| config.enable = 1);
            }
            if status.current_buffer_id_dirty != 0 && [0, id].contains(&status.current_buffer_id) {
                enqueue(&audio, &mut id);
            }
            audio.notify_dsp();
        }
        assert_eq!(audio.status().last_buffer_id, 0, "the queue is not empty");

        // The queue finishes. The C++ notes that the firmware goes through it in a way that HLE does not quite have: there
        // the last one would be buffer 5.
        for _ in 0..10 {
            audio.wait_for_sync();
            audio.notify_dsp();
        }
        assert_eq!(audio.status().last_buffer_id, id, "the queue is empty");
    }
}
#[test]
fn verify_last_buffer_id_1() {
    verify_last_buffer_id(Hle, &[0], 0);
}
#[test]
fn verify_last_buffer_id_2() {
    verify_last_buffer_id(Hle, &[0], 1);
}
#[test]
#[ignore = "needs the firmware of a game"]
fn verify_last_buffer_id_lle() {
    verify_last_buffer_id(Lle, &firmware(), 0);
    verify_last_buffer_id(Lle, &firmware(), 1);
}

/// The square wave of the next test after a biquad filter. It comes out two samples late.
///
/// HLE keeps the last outputs as they are heard, clamped to 16 bits, and so does the C++ test. The firmware, as run by the
/// LLE core, clamps the sum to 32 bits and feeds that back: 18 bits after the shift. That is only heard with a filter that
/// clips. The C++ test takes its coefficients by chance, and fails on LLE when they give one of those.
fn after_biquad(kind: AudioEmulation, [a2, a1, b2, b1, b0]: [i16; 5]) -> [i32; 160] {
    let mut out = [0; 160];
    let [mut x1, mut x2, mut y1, mut y2] = [0i64; 4];
    for n in 0..out.len() - 2 {
        let x0 = if n % 4 < 2 { 0x1000 } else { 0x2000 };
        let sum: i64 = [(x0, b0), (x1, b1), (x2, b2), (y1, a1), (y2, a2)].map(|(x, k)| x * i64::from(k)).iter().sum();
        let y0 = match kind {
            Hle => i64::from(sum as i32 >> 14).clamp(-32768, 32767),
            _ => sum.clamp(i32::MIN.into(), i32::MAX.into()) >> 14,
        };
        out[n + 2] = y0.clamp(-32768, 32767) as i32;
        (x2, x1, y2, y1) = (x1, x0, y1, y0);
    }
    out
}

/// `AudioTest-BiquadFilter`: a square wave at high frequency, as mono. The C++ compares 60 samples.
fn biquad_filter(kind: AudioEmulation, firmware: &[u8], filter: [i16; 5]) {
    const LENGTH: usize = 160 * 200;
    let mut audio = Audio::new(kind, firmware);
    let wave: Vec<i16> = (0..LENGTH).flat_map(|n| [if n % 2 == 0 { 0x1000 } else { 0x2000 }; 2]).collect();
    let wave = audio.alloc(&wave);
    audio.wait_for_sync();
    audio.init_shared_memory();
    audio.edit_dsp(dsp_dirty::AUX_BUS_ENABLE, |config| config.aux_bus_enable[0] = 1);
    audio.edit_source(0, GAIN << 1, |config| config.gain[1][0] = Word::from_float(1.0));
    audio.notify_dsp();
    audio.wait_for_sync();

    let filters = FILTERS_ENABLED | BIQUAD_FILTER | SIMPLE_FILTER;
    audio.edit_source(0, PARTIAL_RESET | PLAY_POSITION | EMBEDDED_BUFFER | ENABLE | filters, |config| {
        embed(config, 1, wave, LENGTH as u32, MONO_PCM16);
        config.simple_filter = [0; 2];
        config.filters_enabled = 2;
        config.biquad_filter = filter;
    });
    audio.notify_dsp();
    for _ in 0..10 {
        audio.wait_for_sync();
        let mix = audio.mix1_left();
        if mix != [0; 160] {
            assert_eq!(mix, after_biquad(kind, filter), "{filter:?}");
            return;
        }
        audio.notify_dsp();
    }
    panic!("nothing was heard");
}

/// The low pass that the C++ has in a comment, and others by chance.
fn filters() -> impl Iterator<Item = [i16; 5]> {
    let mut state = 0x1234_5678_9ABC_DEF1u64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 24) as i16
    };
    std::iter::once([7334, -19970, 390, 1874, 937]).chain(std::iter::repeat_with(move || [(); 5].map(|_| random())))
}
#[test]
fn audio_test_biquad_filter() {
    filters().take(100).for_each(|filter| biquad_filter(Hle, &[0], filter));
}
#[test]
#[ignore = "needs the firmware of a game"]
fn audio_test_biquad_filter_lle() {
    let firmware = firmware();
    filters().take(100).for_each(|filter| biquad_filter(Lle, &firmware, filter));
}
