// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-dsp-hle-core`: the AAC decoder against faad2.
//!
//! The streams in `fixtures/` were made with ffmpeg from computed tones and noise, without noise substitution, which
//! each decoder does with random numbers of its own. The `.s16` files are what faad2 2.11.1, built as in azahar-rf for
//! low complexity only, makes of them when it is called as `AACDecoder::Decode` does: every ninth sample, interleaved.

use super::*;
use std::sync::Arc;

const SOURCE: u32 = FCRAM_PADDR + 0x1000;
const LEFT: u32 = FCRAM_PADDR + 0x10_0000;
const RIGHT: u32 = FCRAM_PADDR + 0x20_0000;

/// 44100 Hz stereo with attacks, for short windows. 8 frames.
const STEREO: &[u8] = include_bytes!("fixtures/stereo.aac");
/// 16000 Hz. 4 frames.
const MONO: &[u8] = include_bytes!("fixtures/mono.aac");
/// 48000 Hz stereo, which only a program configuration says. 4 frames.
const CONFIGURED: &[u8] = include_bytes!("fixtures/pce.aac");
/// The stream of the C++ test of the decoder: 48000 Hz stereo, one frame.
const ONE_FRAME: [u8; 41] = [
    0xff, 0xf1, 0x4c, 0x80, 0x05, 0x3f, 0xfc, 0x21, 0x1a, 0x4e, 0xb0, 0x00, 0x00, 0x00, 0x05, 0xfc, 0x4e, 0x1f, 0x08,
    0x88, 0x00, 0x00, 0x00, 0xc4, 0x1a, 0x03, 0xfc, 0x9c, 0x3e, 0x1d, 0x08, 0x84, 0x03, 0xd8, 0x3f, 0xe4, 0xe1, 0x20,
    0x00, 0x0b, 0x38,
];

struct Bench {
    memory: Arc<GuestMemory>,
    decoder: AacDecoder,
    in_run_ahead: bool,
}
impl Bench {
    fn new() -> Self {
        Self { memory: GuestMemory::new(false).unwrap(), decoder: AacDecoder::new(), in_run_ahead: false }
    }
    fn send(&mut self, codec: u16, command: u16, words: [u32; 6]) -> Message {
        let request = bytemuck::cast(Message { codec, command, result: 3, words });
        bytemuck::cast(if self.in_run_ahead {
            self.decoder.request_in_run_ahead(&self.memory, &request)
        } else {
            self.decoder.request(&self.memory, &request)
        })
    }
    /// Rate, channels and samples of the reply.
    fn decode(&mut self, data: &[u8]) -> [u32; 3] {
        assert!(self.memory.write_phys(PAddr(SOURCE), data));
        let reply = self.send(1, command::DECODE, [SOURCE, data.len() as u32, LEFT, RIGHT, 7, 7]);
        let [rate, channels, size, 0, 0, samples] = reply.words else { panic!("{reply:?}") };
        assert_eq!((reply.codec, reply.command, reply.result, size), (1, command::DECODE, ERROR, data.len() as u32));
        [rate, channels, samples]
    }
    fn samples(&self, address: u32, count: u32) -> Vec<i16> {
        bytemuck::pod_collect_to_vec(&read_fcram(&self.memory, address, count * 2).unwrap())
    }
    fn fill_targets(&self) {
        for target in [LEFT, RIGHT] {
            assert!(self.memory.write_phys(PAddr(target), &[0x55; 0x8000]));
        }
    }
}

fn frames(mut data: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    while !data.is_empty() {
        let (_, end) = split_frame(data).unwrap();
        frames.push(&data[..end]);
        data = &data[end..];
    }
    frames
}

/// `channels` are the samples that were decoded, `known` is one of the `.s16` files.
fn assert_as_faad2(channels: &[Vec<i16>], known: &[u8]) {
    let known: Vec<i16> = bytemuck::pod_collect_to_vec(known);
    let ours: Vec<i16> =
        (0..channels[0].len()).step_by(9).flat_map(|n| channels.iter().map(move |channel| channel[n])).collect();
    assert_eq!(ours.len(), known.len());
    assert!(known.iter().any(|sample| sample.unsigned_abs() > 10000));
    let worst = ours.iter().zip(&known).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(worst <= 1, "{worst}");
}

#[test]
fn a_whole_stream_is_what_faad2_makes_of_it() {
    for (data, rate, samples, known) in [
        (STEREO, 1, 7 * 1024, &include_bytes!("fixtures/stereo.s16")[..]),
        (CONFIGURED, 0, 3 * 1024, include_bytes!("fixtures/pce.s16")),
    ] {
        let mut bench = Bench::new();
        // The first frame gives nothing.
        assert_eq!(bench.decode(data), [rate, 2, samples]);
        assert_as_faad2(&[bench.samples(LEFT, samples), bench.samples(RIGHT, samples)], known);
    }
    let mut bench = Bench::new();
    bench.fill_targets();
    assert_eq!(bench.decode(MONO), [5, 1, 3 * 1024]);
    assert_as_faad2(&[bench.samples(LEFT, 3 * 1024)], include_bytes!("fixtures/mono.s16"));
    assert_eq!(bench.samples(RIGHT, 4), [0x5555; 4]);
}

#[test]
fn frames_one_at_a_time_overlap_across_requests() {
    let mut bench = Bench::new();
    let mut channels = [Vec::new(), Vec::new()];
    for (n, frame) in frames(STEREO).into_iter().enumerate() {
        let samples = if n == 0 { 0 } else { 1024 };
        assert_eq!(bench.decode(frame), [1, 2, samples]);
        channels[0].extend(bench.samples(LEFT, samples));
        channels[1].extend(bench.samples(RIGHT, samples));
    }
    assert_as_faad2(&channels, include_bytes!("fixtures/stereo.s16"));

    // Init starts over.
    assert_eq!(bench.send(1, command::INIT, [0; 6]).result, SUCCESS);
    assert_eq!(bench.decode(frames(STEREO)[1]), [1, 2, 0]);
}

#[test]
fn frames_without_headers_are_44100_hz() {
    let mut bench = Bench::new();
    let mut channels = [Vec::new(), Vec::new()];
    for (n, frame) in frames(STEREO).into_iter().enumerate() {
        let samples = if n == 0 { 0 } else { 1024 };
        assert_eq!(bench.decode(&frame[7..]), [1, 2, samples]);
        channels[0].extend(bench.samples(LEFT, samples));
        channels[1].extend(bench.samples(RIGHT, samples));
    }
    assert_as_faad2(&channels, include_bytes!("fixtures/stereo.s16"));
}

#[test]
fn garbage_before_a_header_is_skipped() {
    let mut bench = Bench::new();
    assert_eq!(bench.decode(&ONE_FRAME), [0, 2, 0]);
    let mut data = vec![0x11; 767];
    data.extend(ONE_FRAME);
    assert_eq!(bench.decode(&data), [0, 2, 1024]);
    data.insert(0, 0x11);
    bench.fill_targets();
    assert_eq!(bench.decode(&data), [0, 2, 1024]);
    // That was the reply for a failure.
    assert_eq!(bench.samples(LEFT, 2), [0x5555; 2]);
}

#[test]
fn a_failure_writes_nothing_and_says_1024_samples() {
    let good = frames(STEREO);
    let mut cut = good[0].to_vec();
    cut.extend(&good[1][..100]);
    let mut other_profile = good[0].to_vec();
    other_profile[2] &= 0x3F;
    let mut other_rate = good[0].to_vec();
    other_rate[2] |= 15 << 2;
    for (data, rate) in
        [(&cut[..], 1), (&other_profile, 0), (&other_rate, 0), (&[], 0), (&[0xFF, 0xF1], 0), (&[0xE0], 0)]
    {
        let mut bench = Bench::new();
        bench.fill_targets();
        assert_eq!(bench.decode(data), [rate, 2, 1024], "{:x?}", &data[..data.len().min(8)]);
        assert_eq!(bench.samples(LEFT, 2), [0x5555; 2]);
    }
    // Once a stream is open, no data is no failure.
    let mut bench = Bench::new();
    bench.decode(good[0]);
    assert_eq!(bench.decode(&[]), [0, 2, 0]);
}

#[test]
fn addresses_outside_of_fcram_are_refused() {
    let mut bench = Bench::new();
    let len = STEREO.len() as u32;
    for source in [0, FCRAM_PADDR - 4, 0x1800_0000, u32::MAX - 4, FCRAM_PADDR + 0x1000_0000 - 4] {
        let reply = bench.send(1, command::DECODE, [source, len, LEFT, RIGHT, 0, 0]);
        assert_eq!(reply.words, [0, 2, len, 0, 0, 1024], "{source:#X}");
    }
    // The left channel is written before the right one is looked at.
    bench.fill_targets();
    assert!(bench.memory.write_phys(PAddr(SOURCE), STEREO));
    let reply = bench.send(1, command::DECODE, [SOURCE, len, LEFT, u32::MAX, 0, 0]);
    assert_eq!(reply.words, [1, 2, len, 0, 0, 1024]);
    assert_ne!(bench.samples(LEFT, 2), [0x5555; 2]);
}

#[test]
fn other_requests_are_given_back() {
    let mut bench = Bench::new();
    let words = [1, u32::MAX, 1, 0, 1, 0x20];
    for command in [command::INIT, command::SHUTDOWN, command::LOAD_STATE, command::SAVE_STATE] {
        assert_eq!(bench.send(1, command, words), Message { codec: 1, command, result: SUCCESS, words });
    }
    let refused = Message { codec: 0, command: 0, result: ERROR, words: [0; 6] };
    assert_eq!(bench.send(1, 5, words), refused);
    assert_eq!(bench.send(2, command::INIT, words), refused);
}

#[test]
fn a_replay_in_run_ahead_gives_the_same_again() {
    let mut bench = Bench::new();
    bench.in_run_ahead = true;
    let good = frames(STEREO);
    bench.decode(good[0]);
    let mut first = Vec::new();
    for frame in &good[1..4] {
        assert_eq!(bench.decode(frame), [1, 2, 1024]);
        first.push([bench.samples(LEFT, 1024), bench.samples(RIGHT, 1024)]);
    }
    // Back to before frame 2, and on from there.
    for (n, frame) in good[2..5].iter().enumerate() {
        bench.fill_targets();
        assert_eq!(bench.decode(frame), [1, 2, 1024]);
        let samples = [bench.samples(LEFT, 1024), bench.samples(RIGHT, 1024)];
        match first.get(n + 1) {
            Some(known) => assert_eq!(&samples, known),
            None => first.push(samples),
        }
    }
    let channels = [0, 1].map(|channel| first.iter().flat_map(|frame| frame[channel].clone()).collect::<Vec<_>>());
    let known = include_bytes!("fixtures/stereo.s16");
    assert_as_faad2(&channels, &known[..(4usize * 1024).div_ceil(9) * 4]);

    // Only four are kept, and none after Run-Ahead.
    for frame in &good[5..8] {
        bench.decode(frame);
    }
    assert_eq!(bench.decoder.replays.len(), MOST_REPLAYS);
    bench.in_run_ahead = false;
    bench.decode(good[1]);
    assert!(bench.decoder.replays.is_empty());
}
