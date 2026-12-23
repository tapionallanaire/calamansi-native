// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-output`: the pacer against the C++ (`oracle.cpp`), and what a listener would notice.

use super::pacer::*;
use cal3ds_api::dsp::SAMPLE_RATE;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % n
    }
}

/// Times in frames of the device. A VBlank makes 547 samples.
struct Scenario {
    /// Between two VBlanks.
    period: u64,
    jitter: u64,
    /// In VBlanks, and how long.
    hitch_every: u64,
    hitch: u64,
    /// Whether the time of a hitch is made up for.
    catch_up: bool,
    /// Frames the device asks for.
    least: u64,
    most: u64,
    /// That is reported.
    speed: f64,
    /// 2: changes at random.
    steady: u8,
    /// 3: changes at random.
    depth: u32,
}

#[rustfmt::skip]
const SCENARIOS: [Scenario; 12] = {
    #[allow(clippy::too_many_arguments)]
    const fn s(period: u64, jitter: u64, hitch_every: u64, hitch: u64, catch_up: bool, least: u64, most: u64, speed: f64, steady: u8, depth: u32) -> Scenario {
        Scenario { period, jitter, hitch_every, hitch, catch_up, least, most, speed, steady, depth }
    }
    [
        s(547, 0, 0, 0, false, 160, 160, 1.0, 0, 0),      s(564, 60, 0, 0, false, 192, 192, 0.97, 0, 0),
        s(547, 100, 90, 1309, true, 131, 131, 1.0, 0, 0), s(547, 0, 200, 9000, false, 256, 256, 1.0, 0, 0),
        s(182, 40, 0, 0, false, 160, 160, 3.0, 0, 0),     s(547, 100, 90, 2600, true, 131, 131, 1.0, 1, 0),
        s(560, 50, 90, 2600, false, 192, 192, 1.0, 1, 0), s(547, 80, 0, 0, false, 160, 160, 1.0, 0, 1),
        s(547, 100, 50, 900, true, 160, 160, 1.0, 0, 2),  s(547, 120, 70, 3000, true, 64, 700, 1.0, 2, 3),
        s(800, 300, 40, 1500, true, 64, 700, 0.7, 2, 3),  s(545, 0, 300, 20000, true, 480, 480, 1.004, 1, 0),
    ]
};

struct Source<'a> {
    fifo: &'a Fifo,
    made: u32,
    rng: Rng,
}

impl Source<'_> {
    fn make(&mut self, count: u64) {
        for _ in 0..count {
            let k = self.made;
            let left = k.wrapping_mul(k).wrapping_mul(7).wrapping_add(k.wrapping_mul(131)) % 20001;
            let right = k.wrapping_mul(97) % 60001;
            self.fifo.push(&[[(left as i32 - 10000) as i16, (right as i32 - 30000) as i16]]);
            self.made += 1;
        }
    }
}

/// Runs a scenario and shows each request of the device to `see`.
fn simulate(index: usize, requests: usize, mut see: impl FnMut(&[[i16; 2]], Rendered)) {
    let s = &SCENARIOS[index];
    let fifo = Fifo::new();
    let mut pacer = OutputPacer::new();
    let mut source = Source { fifo: &fifo, made: 0, rng: Rng(99) };
    let mut rng = Rng(index as u64);
    let (mut now, mut nominal, mut stalled_until, mut vblanks, mut spare) = (0, s.period, 0, 0, 0);
    let mut due = nominal;
    let mut steady = s.steady == 1;
    let mut depth = if s.depth == 3 { 0 } else { s.depth };
    let mut buffer = [[0; 2]; 1024];
    for _ in 0..requests {
        let frames = s.least + rng.below(s.most - s.least + 1);
        now += frames;
        while due <= now {
            let left_out = spare.min(480);
            spare -= left_out;
            source.make(547 - left_out);
            vblanks += 1;
            nominal += s.period;
            if s.hitch_every != 0 && vblanks % s.hitch_every == 0 {
                if s.catch_up {
                    stalled_until = nominal + s.hitch;
                } else {
                    nominal += s.hitch;
                }
            }
            due = (nominal + rng.below(s.jitter + 1)).max(stalled_until);
        }
        if s.steady == 2 && rng.below(300) == 0 {
            steady = !steady;
        }
        if s.depth == 3 && rng.below(200) == 0 {
            depth = rng.below(3) as u32;
        }
        let mut queue = || {
            if source.rng.below(50) == 0 {
                return false;
            }
            source.make(160);
            true
        };
        let out = &mut buffer[..frames as usize];
        let result = pacer.render(&fifo, out, s.speed, if steady { Some(&mut queue) } else { None }, depth);
        spare += result.spare as u64;
        see(out, result);
    }
}

#[test]
fn does_what_the_cpp_does() {
    let mut lines = include_str!("oracle.txt").lines();
    for index in 0..SCENARIOS.len() {
        let (mut silent, mut ahead, mut spare, mut hash, mut sum, mut heard) = (0, 0, 0, 0u64, 0i64, 0);
        let mut request = 0;
        simulate(index, 60 * 64, |out, result| {
            silent += result.silent;
            ahead += result.ahead;
            spare += result.spare;
            for value in [result.rate.to_bits(), result.margin as u64, result.waiting as u64] {
                hash = (hash ^ value).wrapping_mul(0x100_0000_01B3);
                hash ^= hash >> 32;
            }
            heard += out.len() as i64;
            sum += out.as_flattened().iter().enumerate().map(|(k, &v)| v as i64 * (k as i64 % 3 + 1)).sum::<i64>();
            request += 1;
            if request % 64 != 0 {
                return;
            }
            let line = lines.next().unwrap();
            let mut fields = line.split(' ');
            let mut field = || fields.next().unwrap();
            let exact = format!("{index} {silent} {ahead} {spare} {hash:016x}");
            assert!(line.starts_with(&exact), "request {request}: {exact}, not {line}");
            (0..5).for_each(|_| _ = field());
            // The sine of another library may round a weight of the filter the other way: rarely, and by one
            let (their_sum, their_last): (i64, i32) = (field().parse().unwrap(), field().parse().unwrap());
            assert!((sum - their_sum).abs() <= heard / 100, "request {request}: sum {sum}, not {line}");
            assert!((out.last().unwrap()[1] as i32 - their_last).abs() <= 1, "request {request}: not {line}");
            (silent, ahead, spare, hash, sum, heard) = (0, 0, 0, 0, 0, 0);
        });
    }
    assert!(lines.next().is_none());
}

/// An emulation at full speed, one that is 3 % slow, and one with Run-Ahead play without a gap from the first sound on.
#[test]
fn even_emulation_is_heard_without_gaps() {
    for index in [0, 1, 7] {
        let mut request = 0;
        simulate(index, 6000, |_, result| {
            request += 1;
            if request > 20 {
                assert_eq!(result.silent, 0, "scenario {index}, request {request}");
                assert!((0.9..=1.05).contains(&result.rate));
            }
            if request > 4000 {
                let margin = result.margin as f64 * 1000.0 / SAMPLE_RATE as f64;
                assert!((9.9..25.0).contains(&margin), "scenario {index}: {margin} ms");
            }
        });
    }
}

/// Where frames can be had on request, hold-ups are not heard and the pitch stays.
#[test]
fn hold_ups_are_covered_by_frames_on_request() {
    let (mut request, mut ahead, mut silent, mut heard) = (0, 0, 0, 0);
    simulate(6, 6000, |out, result| {
        request += 1;
        heard += out.len();
        ahead += result.ahead;
        if request > 20 {
            silent += result.silent;
            assert!((result.rate - 1.0).abs() < 0.0031);
        }
    });
    assert!(ahead > 0);
    // The source refuses one in fifty
    assert!(silent * 100 < heard, "{silent} of {heard}");
}

/// A sine comes out as one, at any reading speed near one.
#[test]
fn filter_keeps_a_sine() {
    for speed in [1.0, 0.99, 1.02] {
        let fifo = Fifo::new();
        let mut pacer = OutputPacer::new();
        let step = 1000.0 * std::f64::consts::TAU / SAMPLE_RATE as f64;
        let mut made = 0.0;
        let mut phase = Vec::new();
        for request in 0..2000 {
            let mut count = 0;
            while (count as f64) < 160.0 * speed || fifo.len() < 700 {
                let sample = ((made * step).sin() * 12000.0) as i16;
                fifo.push(&[[sample, -sample]]);
                made += 1.0;
                count += 1;
            }
            let mut out = [[0; 2]; 160];
            pacer.render(&fifo, &mut out, speed, None, 0);
            if request < 1000 {
                continue;
            }
            for pair in out.windows(3) {
                assert!((pair[1][0] as i32 + pair[1][1] as i32).abs() <= 1);
                // For a sine, a + c = 2 b cos(step)
                let [a, b, c] = [pair[0][0], pair[1][0], pair[2][0]].map(f64::from);
                if b.abs() > 6000.0 {
                    phase.push(((a + c) / (2.0 * b)).acos() / step);
                }
            }
        }
        let mean = phase.iter().sum::<f64>() / phase.len() as f64;
        assert!((mean / speed - 1.0).abs() < 0.06, "{speed}: {mean}");
        assert!(phase.iter().all(|p| (p - mean).abs() < 0.01), "{speed}");
    }
}
