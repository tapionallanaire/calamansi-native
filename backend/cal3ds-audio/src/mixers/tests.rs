// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-dsp-hle-core`: tests of the mixers and the delay effect.

use super::*;
use crate::dsp_memory::DelayConfig;
use bytemuck::Zeroable;
use cal3ds_api::StateMode;

const FRAME: usize = SAMPLES_PER_FRAME;

struct Bench {
    mixers: Mixers,
    config: DspConfig,
    sent: Box<MixBuffers>,
    returned: Box<MixBuffers>,
}
impl Bench {
    /// Stereo, with the master volume at 1 and the busses at 0.
    fn new() -> Self {
        let mut bench = Self {
            mixers: Mixers::new(),
            config: DspConfig::zeroed(),
            sent: Box::new(MixBuffers::zeroed()),
            returned: Box::new(MixBuffers::zeroed()),
        };
        bench.config.master_volume = Word::from_float(1.0);
        bench.config.output_format = 1;
        bench.mark(dirty::MASTER_VOLUME | dirty::OUTPUT_FORMAT);
        bench
    }
    fn mark(&mut self, bits: u32) {
        self.config.dirty = Word::new(self.config.dirty.get() | bits);
    }
    fn bus(&mut self, bus: usize, volume: f32, by_application: bool) {
        self.config.aux_return_volume[bus] = Word::from_float(volume);
        self.config.aux_bus_enable[bus] = by_application.into();
        self.mark((dirty::AUX_RETURN_VOLUME | dirty::AUX_BUS_ENABLE) << bus);
    }
    fn delay(&mut self, bus: usize, frames: u16, [g, a, b]: [i16; 3]) {
        self.config.delay[bus] =
            DelayConfig { dirty: 1, enable: 1, frame_count: frames, g, a, b, ..DelayConfig::zeroed() };
        self.mark(dirty::DELAY << bus);
    }
    fn tick(&mut self, input: &[QuadFrame; 3]) -> StereoFrame {
        self.mixers.tick(&mut self.config, &self.sent, &mut self.returned, input);
        *self.mixers.output()
    }
    fn ahead(&mut self, input: &[QuadFrame; 3]) -> StereoFrame {
        self.mixers.tick_ahead(input);
        *self.mixers.output()
    }
}

fn level(values: [[i32; 4]; 3]) -> [QuadFrame; 3] {
    values.map(|value| [value; FRAME])
}

#[test]
fn volumes_start_at_zero() {
    let mut bench = Bench::new();
    bench.config.dirty = Word::new(0);
    assert_eq!(bench.tick(&level([[1000; 4]; 3])), SILENCE);
    // Nothing is dirty, so nothing was read.
    bench.mark(dirty::MASTER_VOLUME);
    assert_eq!(bench.tick(&level([[1000; 4]; 3])), [[2000; 2]; FRAME]);
    assert_eq!(bench.config.dirty, Word::new(0));
}

#[test]
fn four_channels_come_down_to_two_or_one() {
    let mut bench = Bench::new();
    bench.config.master_volume = Word::from_float(0.5);
    let input = level([[1000, 2000, 300, 401], [0; 4], [0; 4]]);
    assert_eq!(bench.tick(&input)[159], [650, 1200]);
    for (format, expected) in [(0, [925; 2]), (2, [650, 1200]), (9, [650, 1200])] {
        bench.config.output_format = format;
        bench.mark(dirty::OUTPUT_FORMAT);
        assert_eq!(bench.tick(&input)[0], expected);
    }
}

#[test]
fn each_mix_is_clipped_before_it_is_added() {
    let mut bench = Bench::new();
    bench.bus(0, 1.0, false);
    bench.bus(1, 1.0, false);
    let input = level([[100_000, -100_000, 0, 0], [-10_000, 10_000, 0, 0], [1, 1, 0, 0]]);
    assert_eq!(bench.tick(&input)[0], [32767 - 10_000 + 1, -32768 + 10_000 + 1]);
    bench.config.master_volume = Word::from_float(f32::INFINITY);
    bench.mark(dirty::MASTER_VOLUME);
    assert_eq!(bench.tick(&level([[5, -5, 5, -5], [0; 4], [0; 4]]))[0], [32767, -32768]);
}

#[test]
fn a_bus_goes_by_way_of_the_application() {
    let mut bench = Bench::new();
    bench.bus(0, 1.0, true);
    bench.bus(1, 1.0, false);
    let mut input = level([[1, 0, 0, 0], [0; 4], [10, 0, 0, 0]]);
    input[1][7] = [1, 2, 3, -4];
    bench.sent[0][0][5] = Word::new(100);
    bench.sent[0][3][5] = Word::new(-200i32 as u32);
    bench.sent[1][0][5] = Word::new(9999);
    let frame = bench.tick(&input);
    assert_eq!(bench.mixers.aux_enabled(), [true, false]);
    assert_eq!((frame[5], frame[7]), ([111, -200], [11, 0]));
    assert_eq!([0, 1, 2, 3].map(|channel| bench.returned[0][channel][7].get() as i32), [1, 2, 3, -4]);
    assert_eq!(bench.returned[1], MixBuffers::zeroed()[1]);
}

/// Written from the difference equation in the C++, with the histories of input and output kept apart.
fn reference(input: &[f64], n: usize, [g, a, b]: [f64; 3]) -> Vec<f64> {
    let mut y = Vec::new();
    for t in 0..input.len() {
        let before = |values: &[f64], by: usize| t.checked_sub(by).map_or(0.0, |t| values[t]);
        y.push(b * before(&y, 1) - a * g * before(&y, n) + a * before(input, n));
    }
    y
}

#[test]
fn the_delay_follows_its_equation() {
    let mut bench = Bench::new();
    bench.config.master_volume = Word::from_float(0.0);
    bench.bus(1, 1.0, false);
    bench.delay(1, 3, [-64, 96, 32]);
    let input: Vec<i32> =
        (0..20 * FRAME).map(|t| if t == 5 { 20000 } else { (t as i32 * 7919) % 4001 - 2000 }).collect();
    let as_float: Vec<_> = input.iter().map(|&x| f64::from(x)).collect();
    let expected = reference(&as_float, 3 * FRAME, [-0.5, 0.75, 0.25]);
    for (frame, (input, expected)) in input.chunks(FRAME).zip(expected.chunks(FRAME)).enumerate() {
        let mut mixes = level([[0; 4]; 3]);
        for (sample, &x) in mixes[2].iter_mut().zip(input) {
            // Channels do not touch each other.
            *sample = [x, 0, 0, -x];
        }
        // The settings are sent again halfway, and the echo goes on.
        if frame == 10 {
            bench.config.delay[1].dirty = 4;
            bench.mark(dirty::DELAY << 1);
        }
        for (out, y) in bench.tick(&mixes).iter().zip(expected) {
            assert!((f64::from(out[0]) - y).abs() < 1.01 && (f64::from(out[1]) + y).abs() < 1.01, "{out:?} {y}");
        }
    }
    assert_eq!(bench.config.delay[1].dirty, 0);
}

#[test]
fn a_delay_that_is_off_or_changes_its_length_forgets() {
    let mut bench = Bench::new();
    bench.bus(0, 1.0, false);
    bench.delay(0, 1, [0, 128, 0]);
    let loud = level([[0; 4], [500, 0, 0, 0], [0; 4]]);
    let quiet = level([[0; 4]; 3]);
    assert_eq!(bench.tick(&loud), SILENCE);
    assert_eq!(bench.tick(&loud)[0], [500, 0]);
    bench.delay(0, 2, [0, 128, 0]);
    for _ in 0..3 {
        assert_eq!(bench.tick(&quiet), SILENCE);
    }
    // Not dirty itself, so it stays
    bench.config.delay[0] = DelayConfig::zeroed();
    bench.mark(dirty::DELAY);
    assert_eq!(bench.tick(&loud), SILENCE);
    // Without a length it is off, and the sound goes past it.
    bench.delay(0, 0, [0, 128, 0]);
    assert_eq!(bench.tick(&loud)[0], [500, 0]);
    bench.delay(0, 1, [0, 128, 0]);
    assert_eq!(bench.tick(&quiet), SILENCE);
    bench.delay(0, 1, [0, 128, 0]);
    bench.config.delay[0].enable = 0;
    assert_eq!(bench.tick(&loud)[0], [500, 0]);
}

#[test]
fn the_longest_delay_is_four_seconds() {
    let mut bench = Bench::new();
    bench.bus(0, 1.0, false);
    bench.delay(0, u16::MAX, [0, 128, 0]);
    let mut input = level([[0; 4]; 3]);
    input[1][0][0] = 1234;
    assert_eq!(bench.tick(&input), SILENCE);
    let quiet = level([[0; 4]; 3]);
    let after = (1..).find_map(|frame| Some(frame * FRAME + bench.tick(&quiet).iter().position(|s| s[0] == 1234)?));
    assert_eq!(after, Some(4 * 32728));
}

#[test]
fn a_bus_of_the_application_is_silent_in_frames_mixed_ahead() {
    let mut bench = Bench::new();
    bench.config.master_volume = Word::from_float(0.0);
    bench.bus(0, 1.0, true);
    bench.bus(1, 0.5, false);
    bench.sent[0][0].fill(Word::new(3200));
    let input = level([[0; 4], [9; 4], [20, 0, 0, 0]]);
    assert_eq!(bench.tick(&input)[0], [3210, 0]);
    let down = bench.ahead(&input);
    assert_eq!((down[0], down[1], down[31], down[32]), ([3210, 0], [3110, 0], [110, 0], [10, 0]));
    assert_eq!(bench.ahead(&input), [[10, 0]; FRAME]);
    let up = bench.tick(&input);
    assert_eq!((up[0], up[1], up[31], up[32]), ([10, 0], [110, 0], [3110, 0], [3210, 0]));
    assert_eq!(bench.tick(&input), [[3210, 0]; FRAME]);
}

#[test]
fn sleep_and_state_bring_back_the_sound() {
    let mut bench = Bench::new();
    bench.bus(0, 1.0, false);
    bench.delay(0, 1, [0, 128, 0]);
    let loud = level([[1; 4], [500, 0, 0, 0], [0; 4]]);
    bench.tick(&loud);
    bench.mixers.sleep();
    for mode in [StateMode::SaveState, StateMode::RunAhead] {
        let mut data = Vec::new();
        bench.mixers.save(&mut StateWriter::new(&mut data, mode));
        let mut other = Bench::new();
        other.config.dirty = Word::new(0);
        other.mixers.load(&mut StateReader::new(&data, mode)).unwrap();
        assert_eq!(other.tick(&level([[0; 4]; 3]))[0], [500, 0]);
        other.mixers.reset();
        assert_eq!(other.tick(&loud), SILENCE);
        other.mixers.wake();
        assert_eq!(other.mixers.output()[0], [2, 2]);
        assert_eq!(other.tick(&level([[0; 4]; 3]))[0], [500, 0]);
        // There is nothing to go back to a second time.
        other.mixers.wake();
        assert_eq!(other.tick(&loud), SILENCE);
        for len in [0, 20, data.len() / 2, data.len() - 1] {
            assert!(other.mixers.load(&mut StateReader::new(&data[..len], mode)).is_err());
        }
    }
}
