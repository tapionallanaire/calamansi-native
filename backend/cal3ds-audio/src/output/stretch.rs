// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-output`: plays sound slower or faster without changing its pitch.
//!
//! The C++ hands the sound to SoundTouch. Here it is cut into segments that are laid over each other where they are
//! most alike (WSOLA, as SoundTouch does). The rule for the speed is that of the C++.

use cal3ds_api::dsp::SAMPLE_RATE;
use std::collections::VecDeque;

const SEGMENT: usize = 1024;
const OVERLAP: usize = 256;
const SEEK: usize = 192;
const HOP: usize = SEGMENT - OVERLAP;
/// Sound that waits to be cut: a full queue, twice.
const INPUT_MOST: usize = 0x4000 + SEGMENT + 2 * SEEK;
/// Sound that waits to be played. No more is taken in from half of it on.
const OUTPUT_MOST: usize = 0x10000;

pub struct TimeStretcher {
    /// Frames played per frame of output.
    ratio: f64,
    input: Vec<[f32; 2]>,
    /// Where the next segment begins in `input`, but for the search. May lie beyond its end.
    at: f64,
    /// What came after the last segment, to fade the next one in over.
    tail: Option<[[f32; 2]; OVERLAP]>,
    output: VecDeque<[i16; 2]>,
}

impl TimeStretcher {
    pub fn new() -> Self {
        // The audio thread uses this, and must not allocate
        Self {
            ratio: 1.0,
            input: Vec::with_capacity(INPUT_MOST),
            at: 0.0,
            tail: None,
            output: VecDeque::with_capacity(OUTPUT_MOST),
        }
    }

    /// Takes in what was made since the last call and fills `out` as far as it can. Returns the number of frames.
    pub fn process(&mut self, mut input: &[[i16; 2]], out: &mut [[i16; 2]]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let time = out.len() as f64 / SAMPLE_RATE as f64;
        let mut current = input.len() as f64 / out.len() as f64;

        const MOST_BACKLOG: f64 = SAMPLE_RATE as f64 * 0.25;
        let backlog = self.output.len() as f64 / MOST_BACKLOG;
        if backlog > 4.0 {
            // Too much waits already: do not add to it
            input = &[];
        }

        // We ideally want the backlog to be about 50% full. This gives some headroom both ways to prevent underflow and
        // overflow. The ratio is tweaked to encourage this.
        let tweak = (backlog - 0.5) * (time / 0.050);
        current *= (1.0 + 2.0 * tweak).powi(if tweak < 0.0 { 3 } else { 1 });

        // This low-pass filter smoothes out variance in the calculated ratio. The time scale determines how responsive
        // it is.
        self.ratio += (1.0 - (-time / 0.712).exp()) * (current - self.ratio);
        // When a game boots up, there will be many silent samples. These do not need to be stretched.
        self.ratio = self.ratio.max(0.05);

        self.feed(input);
        self.stretch(self.ratio);
        self.receive(out)
    }

    fn feed(&mut self, frames: &[[i16; 2]]) {
        let room = INPUT_MOST - self.input.len();
        self.input.extend(frames[..frames.len().min(room)].iter().map(|frame| frame.map(f32::from)));
    }

    fn receive(&mut self, out: &mut [[i16; 2]]) -> usize {
        let count = out.len().min(self.output.len());
        for (to, from) in out.iter_mut().zip(self.output.drain(..count)) {
            *to = from;
        }
        count
    }

    /// The place around `base` where the sound is most like what came after the last segment.
    fn best_start(&self, base: usize, tail: &[[f32; 2]; OVERLAP]) -> usize {
        let alike = |start: usize| {
            let (mut product, mut power) = (0.0f32, 1.0f32);
            for (a, b) in tail.iter().zip(&self.input[start..start + OVERLAP]).step_by(2) {
                let (a, b) = (a[0] + a[1], b[0] + b[1]);
                product += a * b;
                power += b * b;
            }
            product / power.sqrt()
        };
        // The place itself first: it wins where all are the same, as in silence, or at the speed of one
        let near = (base.saturating_sub(SEEK)..=base + SEEK).step_by(4);
        let mut best = (alike(base), base);
        for start in near {
            let score = alike(start);
            if score > best.0 {
                best = (score, start);
            }
        }
        best.1
    }

    fn put(&mut self, from: usize, count: usize) {
        for i in 0..count {
            let new = self.input[from + i];
            let mixed = match &self.tail {
                Some(tail) if i < OVERLAP => {
                    let weight = i as f32 / OVERLAP as f32;
                    std::array::from_fn(|c| tail[i][c] * (1.0 - weight) + new[c] * weight)
                }
                _ => new,
            };
            self.output.push_back(mixed.map(|value: f32| value.round() as i16));
        }
    }

    /// Turns all of the input that is long enough into output.
    fn stretch(&mut self, ratio: f64) {
        while self.output.len() + HOP <= OUTPUT_MOST {
            let base = self.at.round() as usize;
            if base + SEEK + SEGMENT > self.input.len() {
                break;
            }
            let start = match &self.tail {
                Some(tail) => self.best_start(base, tail),
                None => base,
            };
            self.put(start, HOP);
            self.tail = self.input[start + HOP..start + SEGMENT].try_into().ok();
            self.at += HOP as f64 * ratio;
        }
        let used = (self.at as usize).saturating_sub(SEEK).min(self.input.len());
        self.input.drain(..used);
        self.at -= used as f64;
    }

    /// Makes output of what is left of the input, however short.
    pub fn flush(&mut self) {
        let start = (self.at.round() as usize).min(self.input.len());
        let count = (self.input.len() - start).min(OUTPUT_MOST - self.output.len());
        self.put(start, count);
        self.input.clear();
        self.at = 0.0;
        self.tail = None;
    }

    pub fn clear(&mut self) {
        self.input.clear();
        self.at = 0.0;
        self.tail = None;
        self.output.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frames: usize) -> Vec<[i16; 2]> {
        (0..frames).map(|i| [((i as f64 * 0.08).sin() * 9000.0) as i16; 2]).collect()
    }

    /// Of `ctr-runtime`: at the speed of one nothing changes.
    #[test]
    fn passthrough_is_bit_exact_at_unity() {
        let square: Vec<[i16; 2]> =
            (0..48_000).map(|i| if (i / 37) % 2 == 0 { [6000; 2] } else { [-6000; 2] }).collect();
        let mut stretcher = TimeStretcher::new();
        let mut out = Vec::new();
        for chunk in square.chunks(547) {
            stretcher.feed(chunk);
            stretcher.stretch(1.0);
            out.extend(stretcher.output.drain(..));
        }
        assert!(out.len() > 40_000);
        assert_eq!(out, square[..out.len()]);
    }

    /// The length changes, the pitch and the level do not.
    #[test]
    fn stretches_without_changing_the_pitch() {
        for ratio in [0.3, 0.7, 0.95, 1.3, 2.5] {
            let input = sine(60_000);
            let mut stretcher = TimeStretcher::new();
            let mut out = Vec::new();
            for chunk in input.chunks(500) {
                stretcher.feed(chunk);
                stretcher.stretch(ratio);
                out.extend(stretcher.output.drain(..));
            }
            let expected = input.len() as f64 / ratio;
            assert!((out.len() as f64 / expected - 1.0).abs() < 0.05, "{ratio}: {}", out.len());
            let crossings = |sound: &[[i16; 2]]| {
                sound.windows(2).filter(|w| w[0][0] < 0 && w[1][0] >= 0).count() as f64 / sound.len() as f64
            };
            assert!((crossings(&out) / crossings(&input) - 1.0).abs() < 0.02, "{ratio}");
            // No jump that the sine does not have
            assert!(out.windows(2).all(|w| (w[1][0] as i32 - w[0][0] as i32).abs() < 1100), "{ratio}");
            let loudest =
                out[2000..].as_chunks::<200>().0.iter().map(|c| c.iter().map(|s| s[0]).max().unwrap()).min().unwrap();
            assert!(loudest > 8000, "{ratio}: {loudest}");
        }
    }

    /// An emulation at 60 % fills the output all the same, and an eighth of a second is kept waiting.
    #[test]
    fn slow_emulation_fills_the_output() {
        let input = sine(500_000);
        let mut stretcher = TimeStretcher::new();
        let mut out = [[0; 2]; 200];
        let mut waiting = Vec::new();
        for (i, chunk) in input.chunks(120).enumerate() {
            let count = stretcher.process(chunk, &mut out);
            if i > 2000 {
                assert_eq!(count, out.len());
                waiting.push(stretcher.output.len());
            }
        }
        assert!((stretcher.ratio - 0.6).abs() < 0.05, "{}", stretcher.ratio);
        let mean = waiting.iter().sum::<usize>() / waiting.len();
        assert!((3000..5500).contains(&mean), "{mean}");
    }

    #[test]
    fn ratio_follows_the_rule_of_the_cpp() {
        let mut stretcher = TimeStretcher::new();
        let mut out = [[0; 2]; 160];
        // Empty: the backlog is 0, so the ratio is pulled to 100/160 (1 - 0.5 * 2 * dt / 50 ms)^3
        stretcher.process(&sine(100), &mut out);
        let dt: f64 = 160.0 / 32728.0;
        let tweaked = 0.625 * (1.0 - dt / 0.05f64).powf(3.0);
        let expected = 1.0 + (1.0 - (-dt / 0.712).exp()) * (tweaked - 1.0);
        assert!((stretcher.ratio - expected).abs() < 1e-12);
        // Nothing comes for long: no slower than 5 %
        for _ in 0..3000 {
            stretcher.process(&[], &mut out);
        }
        assert_eq!(stretcher.ratio, 0.05);
    }

    /// Bursts, gaps, floods and switching off: never more memory than at first, and nothing is left after `clear`.
    #[test]
    fn never_grows() {
        let mut stretcher = TimeStretcher::new();
        let capacity = (stretcher.input.capacity(), stretcher.output.capacity());
        let sound = sine(0x2000);
        let mut out = vec![[0; 2]; 4000];
        for i in 0..3000usize {
            let input = [0, 0x2000, 300, 5, 0, 0, 0, 4000][i * i % 8];
            let wanted = [160, 1, 4000, 512][i / 40 % 4];
            assert!(stretcher.process(&sound[..input], &mut out[..wanted]) <= wanted);
            if i % 500 == 499 {
                stretcher.flush();
                assert!(stretcher.input.is_empty());
                stretcher.clear();
                assert_eq!(stretcher.receive(&mut out), 0);
            }
            assert_eq!((stretcher.input.capacity(), stretcher.output.capacity()), capacity);
        }
    }

    #[test]
    fn flush_gives_all_of_a_short_sound() {
        let mut stretcher = TimeStretcher::new();
        let sound = sine(700);
        stretcher.feed(&sound);
        stretcher.stretch(1.0);
        assert!(stretcher.output.is_empty());
        stretcher.flush();
        assert!(stretcher.output.iter().eq(&sound));
    }
}
