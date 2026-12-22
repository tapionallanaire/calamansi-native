// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-output`: plays the sound the emulation makes at the rate it is made.
//!
//! The device asks for sound at a steady rate. The emulation makes it in bursts, a video frame's worth at a time, at
//! a rate that is only nominally the device's: a fraction of a percent off to stay in step with the display, a few
//! percent slow in a heavy scene, and not at all for the length of a hitch. Whenever the queue between the two is
//! empty the device gets nothing to play, which is heard as a crack.
//!
//! Three things keep that from happening:
//! - The queue is read at the speed it is filled, which is the speed the emulation runs at. The reading speed is nudged
//!   so that the least the queue holds between two bursts stays at a margin. Reading slower or faster changes the pitch
//!   by as much, which goes unnoticed for small changes and is the lesser evil for large ones.
//! - The margin follows how unevenly the emulation runs. It grows when the queue came close to empty or ran out, and
//!   shrinks slowly while it never does, so that a game that runs evenly is not delayed for the sake of one that does
//!   not.
//! - When the queue does run out, the sound is faded out over its last milliseconds and faded back in once there is a
//!   margin again, instead of stopping and starting in mid-wave.

use cal3ds_api::dsp::{SAMPLE_RATE, SAMPLES_PER_FRAME};
use cal3ds_common::host::RingBuffer;
use cal3ds_common::logging::trace_markers::trace_counter;
use std::f64::consts::PI;
use std::sync::LazyLock;

/// The queue between the emulation, which makes sound, and the device, which plays it. A quarter of a second.
pub type Fifo = RingBuffer<[i16; 2], 0x2000>;

const fn frames_in(milliseconds: f64) -> f64 {
    milliseconds * SAMPLE_RATE as f64 / 1000.0
}

// The margin: what the queue should still hold at its lowest
const MARGIN_START: f64 = frames_in(16.0);
const MARGIN_LEAST: f64 = frames_in(10.0);
/// For a Run-Ahead of one frame: keeps the usual depth of the queue (about 19 ms) next to that without Run-Ahead (about
/// 17 ms), and above [`CLOSE_CALL`] through rollbacks of about 2.5 ms.
const RUN_AHEAD_MARGIN_1: f64 = frames_in(10.0);
/// For two frames: 2 ms more for rollbacks of about 3 ms.
const RUN_AHEAD_MARGIN_2: f64 = frames_in(12.0);
const MARGIN_MOST: f64 = frames_in(50.0);
/// Less than this left counts as having come close to running out.
const CLOSE_CALL: f64 = frames_in(6.0);
const CLOSE_CALL_RAISE: f64 = frames_in(2.0);
/// How often the margin is raised for close calls at the most, and reviewed for lowering.
const RAISE_INTERVAL: f64 = frames_in(500.0);
const REVIEW_INTERVAL: f64 = frames_in(1000.0);
const REVIEW_LOWER: f64 = frames_in(1.0);
/// The margin is lowered while the queue never held less than this much over the least margin.
const REVIEW_SLACK: f64 = frames_in(2.0);
/// How long the margin is left alone after it was raised.
const RAISE_HOLD: f64 = frames_in(10000.0);
/// A pause longer than this is not something to keep a margin for.
const LONGEST_COVERED_PAUSE: f64 = frames_in(60.0);
/// What the margin is raised by over the length of a pause it did not cover.
const PAUSE_RAISE: f64 = frames_in(5.0);
/// New sound counts as having arrived once the queue grew by this much.
const ARRIVAL: f64 = frames_in(2.0);
/// After the sound ran out it starts again with this much of the margin at the most, so as not to add to the silence.
/// The rest is made up by playing a little slower for a while.
const RESTART_MARGIN: f64 = frames_in(12.0);

// The reading speed
const RATE_LEAST: f64 = 0.5;
const RATE_MOST: f64 = 1.05;
/// Change of speed for each frame the lowest level is off the margin.
const LEVEL_GAIN: f64 = 0.001 / frames_in(1.0);
/// With this much more than the margin in the queue the speed in use is plainly too low: it is then raised by this much
/// more for each further frame.
const PLAINLY_TOO_MUCH: f64 = frames_in(30.0);
const TOO_MUCH_GAIN: f64 = 0.004 / frames_in(1.0);
/// Most the speed is raised to shorten the queue.
const MOST_SPEEDUP: f64 = 0.6;
/// With this much more than the margin in it at its lowest, the queue is cut short rather than played down, which would
/// take seconds of sound that is audibly too fast. So it is when it is about to overflow.
const FAR_TOO_MUCH: f64 = frames_in(70.0);
const NEARLY_FULL: f64 = frames_in(190.0);
const CUT_DOWN_TO: f64 = frames_in(120.0);
/// How much slower the queue is read as it comes close to empty, on top of the above, and what it holds when that
/// begins: a share of the margin, and no more than a few milliseconds.
const EMPTY_SLOWDOWN: f64 = 0.15;
const EMPTY_FROM: f64 = 0.6;
const EMPTY_FROM_MOST: f64 = frames_in(8.0);
/// Requests of the device over which the queue is watched for coming close to empty: long enough to span the bursts
/// sound comes in, short enough to let go when the danger is over.
const EMPTY_WINDOW: usize = 8;
/// Slow correction of what the measured speed is off by, and its bounds.
const TRIM_GAIN: f64 = 5e-7 / (frames_in(1.0) * frames_in(1.0));
const TRIM_MOST: f64 = 0.05;
/// Most the speed changes from one request of the device to the next, so that the pitch glides rather than steps.
const MOST_RATE_RISE: f64 = 0.02;
const MOST_RATE_FALL: f64 = 0.03;
/// Time over which the measured speed is followed: slowly while it is about what is in use, as each measurement is off
/// by half a percent or so, and quickly once it is clearly another.
const SPEED_SMOOTHING_SLOW: f64 = frames_in(3000.0);
const SPEED_SMOOTHING_FAST: f64 = frames_in(300.0);
const CLEARLY_ANOTHER_SPEED: f64 = 0.03;

// With frames to be had on request the speed is held
/// What the queue should hold at its lowest.
const STEADY_TARGET: f64 = frames_in(14.0);
/// Change of speed for each frame the lowest level is off that, and the most of it: a third of a percent, which is not
/// heard, to settle the level and to take up what the two clocks differ by.
const STEADY_GAIN: f64 = 0.002 / frames_in(10.0);
const STEADY_MOST: f64 = 0.003;
/// Most the speed changes from one request of the device to the next.
const STEADY_STEP: f64 = 0.0002;
/// With this much over the target at its lowest, the queue holds frames to spare: they are reported, down to this much
/// over it.
const STEADY_SPARE_FROM: f64 = frames_in(30.0);
const STEADY_SPARE_KEEP: f64 = frames_in(8.0);

/// Correction of the pitch, below what people can tell apart, while Run-Ahead runs at full speed: a change of its depth
/// then settles silently over a few seconds instead of bending the pitch by 2 to 6 %.
const RUN_AHEAD_GENTLE_MOST: f64 = 0.004;
/// Outside of these the usual, stronger rules apply: the least the queue held just now, the most over the margin, and
/// the least speed.
const RUN_AHEAD_GENTLE_LOW: f64 = frames_in(3.0);
const RUN_AHEAD_GENTLE_HIGH: f64 = frames_in(50.0);
const RUN_AHEAD_GENTLE_SPEED: f64 = 0.97;

/// Frames over which the sound is faded out and in.
const FADE_FRAMES: usize = 96;
/// Requests of the device over which the lowest level of the queue is taken.
const LOW_WINDOW: usize = 64;

// Resampling: a windowed sinc, tabulated at this many places between two input frames
const TAPS: usize = 16;
const PHASES: usize = 256;
/// The share of the spectrum let through. What lies above would fold back when sound is read faster than it was made.
const PASSBAND: f64 = 0.90;

static FILTER: LazyLock<Box<[[f32; TAPS]]>> = LazyLock::new(|| {
    let bessel = |x: f64| {
        let mut term = 1.0;
        (1..32).fold(1.0, |sum, k| {
            term *= (x / (2.0 * k as f64)) * (x / (2.0 * k as f64));
            sum + term
        })
    };
    const BETA: f64 = 8.0;
    const HALF: f64 = (TAPS / 2) as f64;
    (0..=PHASES)
        .map(|phase| {
            let fraction = phase as f64 / PHASES as f64;
            let row: [f64; TAPS] = std::array::from_fn(|tap| {
                // Distance of this input frame from the output frame
                let x = tap as f64 - (HALF - 1.0) - fraction;
                let sinc = if x.abs() < 1e-9 { PASSBAND } else { (PI * PASSBAND * x).sin() / (PI * x) };
                let reach = x / HALF;
                let window =
                    if reach.abs() < 1.0 { bessel(BETA * (1.0 - reach * reach).sqrt()) / bessel(BETA) } else { 0.0 };
                sinc * window
            });
            let total: f64 = row.iter().sum();
            row.map(|weight| (weight / total) as f32)
        })
        .collect()
});

fn min_margin(run_ahead_depth: u32) -> f64 {
    match run_ahead_depth {
        0 => MARGIN_LEAST,
        1 => RUN_AHEAD_MARGIN_1,
        _ => RUN_AHEAD_MARGIN_2,
    }
}

fn microseconds(frames: f64) -> i64 {
    (frames * 1e6 / SAMPLE_RATE as f64) as i64
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rendered {
    /// Frames written as silence because there was no sound.
    pub silent: usize,
    /// Speed the queue was read at, relative to the nominal one.
    pub rate: f64,
    /// Frames aimed for in the queue at its lowest.
    pub margin: usize,
    /// Frames that were waiting, in the queue and here.
    pub waiting: usize,
    /// Frames that had to be asked for.
    pub ahead: usize,
    /// Frames there are too many of, for the source of the sound to leave out as many of what it makes next.
    pub spare: usize,
}

/// Queues another frame at once, for when the queue would run out before the emulation fills it. Returns whether it did.
///
/// With it the speed is held. Without, the queue has to be read at the speed it is filled at, which is heard as the
/// pitch giving way whenever the emulation runs a little slow, and a reserve has to be rebuilt after every hold-up by
/// playing slower for a while. With it the sound is read at the speed the emulation is meant to run at (within a fraction
/// of a percent of one), what is missing is asked for, and what is too much is reported back for the source to leave
/// out.
pub type Refill<'a> = &'a mut dyn FnMut() -> bool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Silent until the queue holds a margin again.
    Waiting,
    Playing,
    /// Running out: playing what is left ever more quietly.
    Fading,
}

pub struct OutputPacer {
    phase: Phase,
    /// Frames popped from the queue; those in `next..end` have not gone into the filter yet.
    input: Vec<[i16; 2]>,
    next: usize,
    end: usize,
    /// The frames the filter spans, oldest first, and the place of the next output frame between the middle two.
    history: [[f32; 2]; TAPS],
    position: f64,

    rate: f64,
    rate_target: f64,
    speed: f64,
    trim: f64,
    gain: f32,

    /// In frames.
    margin: f64,
    /// What was left after each of the last times the device asked, to find the lowest.
    recent_left: [usize; LOW_WINDOW],
    recent_next: usize,
    since_raise: usize,
    since_review: usize,
    lowest_since_review: usize,
    /// While silent: for how long no sound came, and what the queue held when it ran out.
    frames_waiting: usize,
    waiting_when_silent: usize,
    sound_arrived: bool,
    /// Whether any sound was played yet.
    started: bool,
    /// The queue grew too long: what is too much of it is left out once the sound has faded.
    skip_ahead: bool,
    /// The least the queue held lately, as the speed was last set by.
    lowest_lately: f64,
    /// Whether frames can be asked for, and the speed is held.
    steady: bool,
}

impl OutputPacer {
    pub fn new() -> Self {
        // Built here rather than on the audio thread
        LazyLock::force(&FILTER);
        Self {
            phase: Phase::Waiting,
            // More than any device asks for at once, so that the audio thread does not allocate
            input: vec![[0; 2]; 0x4000],
            next: 0,
            end: 0,
            history: [[0.0; 2]; TAPS],
            position: 0.0,
            rate: 1.0,
            rate_target: 1.0,
            speed: 1.0,
            trim: 0.0,
            gain: 0.0,
            margin: MARGIN_START,
            recent_left: [0; LOW_WINDOW],
            recent_next: 0,
            since_raise: 0,
            since_review: 0,
            lowest_since_review: 0,
            frames_waiting: 0,
            waiting_when_silent: 0,
            sound_arrived: false,
            started: false,
            skip_ahead: false,
            lowest_lately: 0.0,
            steady: false,
        }
    }

    /// Takes the next frame of the queue into the resampling filter. `false` if there is none.
    fn take_input_frame(&mut self) -> bool {
        if self.next == self.end {
            return false;
        }
        self.history.copy_within(1.., 0);
        self.history[TAPS - 1] = self.input[self.next].map(f32::from);
        self.next += 1;
        true
    }

    /// Reads up to `count` frames of the queue behind those that were popped before.
    fn pop(&mut self, fifo: &Fifo, count: usize) {
        self.input.resize(self.input.len().max(self.end + count), [0; 2]);
        self.end += fifo.pop(&mut self.input[self.end..self.end + count]);
    }

    fn update_rate(&mut self, waiting: usize, frames: usize, measured: f64, run_ahead_depth: u32) {
        // The speed sound is made at, followed smoothly
        let difference = (measured - self.speed) / CLEARLY_ANOTHER_SPEED;
        let clearly = (difference * difference).min(1.0);
        let smoothing = SPEED_SMOOTHING_SLOW + clearly * (SPEED_SMOOTHING_FAST - SPEED_SMOOTHING_SLOW);
        self.speed += (measured - self.speed) * (frames as f64 / smoothing).min(1.0);

        // The lowest the queue has been, counting what this request will leave of it: over a while, which is what the
        // margin is held against, and just now
        let after = (waiting as f64 - frames as f64 * self.rate).max(0.0);
        let least = |lowest: f64, left: usize| lowest.min(left as f64);
        let lowest = self.recent_left.iter().copied().fold(after, least);
        let lowest_now = (1..=EMPTY_WINDOW)
            .map(|back| self.recent_left[(self.recent_next + LOW_WINDOW - back) % LOW_WINDOW])
            .fold(after, least);
        let off = lowest - self.margin;
        self.lowest_lately = lowest;

        // At full speed Run-Ahead is settled at an inaudible rate with the slew of the steady mode, instead of the gains
        // below, which audibly bend the pitch when its depth changes
        let gentle = run_ahead_depth > 0
            && self.speed >= RUN_AHEAD_GENTLE_SPEED
            && lowest_now >= RUN_AHEAD_GENTLE_LOW
            && off <= RUN_AHEAD_GENTLE_HIGH;
        if self.steady || gentle {
            // Held at the speed the emulation is meant to run at
            self.speed = measured;
            self.trim = 0.0;
            let correction = if self.steady {
                (STEADY_GAIN * (lowest - STEADY_TARGET)).clamp(-STEADY_MOST, STEADY_MOST)
            } else {
                (STEADY_GAIN * off).clamp(-RUN_AHEAD_GENTLE_MOST, RUN_AHEAD_GENTLE_MOST)
            };
            self.rate_target = (measured * (1.0 + correction)).clamp(self.rate - STEADY_STEP, self.rate + STEADY_STEP);
        } else {
            if off.abs() < PLAINLY_TOO_MUCH {
                self.trim = (self.trim + TRIM_GAIN * off * frames as f64).clamp(-TRIM_MOST, TRIM_MOST);
            }
            let mut correction = LEVEL_GAIN * off;
            if off > PLAINLY_TOO_MUCH {
                correction += TOO_MUCH_GAIN * (off - PLAINLY_TOO_MUCH);
            }
            correction = correction.min(MOST_SPEEDUP) + self.trim;
            // Ever slower as the queue empties, to make what is left last
            let safe = (EMPTY_FROM * self.margin).min(EMPTY_FROM_MOST);
            if lowest_now < safe {
                let emptiness = (safe - lowest_now) / safe;
                correction -= EMPTY_SLOWDOWN * emptiness * emptiness;
            }
            self.rate_target = (self.speed * (1.0 + correction))
                .clamp(RATE_LEAST, RATE_MOST)
                .clamp(self.rate - MOST_RATE_FALL, self.rate + MOST_RATE_RISE);
            trace_counter("azahar.audio_produced_e5", (self.speed * 1e5) as i64);
        }
        trace_counter("azahar.audio_rate_e5", (self.rate_target * 1e5) as i64);
        trace_counter("azahar.audio_lowest_us", microseconds(lowest));
        if !self.steady {
            trace_counter("azahar.audio_margin_us", microseconds(self.margin));
        }
    }

    fn update_margin(&mut self, left: usize, frames: usize, run_ahead_depth: u32) {
        self.recent_left[self.recent_next] = left;
        self.recent_next = (self.recent_next + 1) % LOW_WINDOW;

        if self.steady {
            // Nothing to learn: a hold-up costs no sound, so there is no reserve to keep for one
            self.margin = STEADY_TARGET;
            self.since_raise = 0;
            self.since_review = 0;
            self.lowest_since_review = usize::MAX;
            return;
        }

        let least = min_margin(run_ahead_depth);
        self.margin = self.margin.max(least);

        self.since_raise += frames;
        if self.phase == Phase::Playing && (left as f64) < CLOSE_CALL && self.since_raise as f64 >= RAISE_INTERVAL {
            self.margin = (self.margin + CLOSE_CALL_RAISE).min(MARGIN_MOST);
            self.since_raise = 0;
        }

        // Lowered again, slowly, once the queue has not been close to empty for a while
        self.lowest_since_review = self.lowest_since_review.min(left);
        self.since_review += frames;
        if self.since_review as f64 >= REVIEW_INTERVAL {
            if self.since_raise as f64 >= RAISE_HOLD && self.lowest_since_review as f64 > least + REVIEW_SLACK {
                self.margin = (self.margin - REVIEW_LOWER).max(least);
            }
            self.since_review = 0;
            self.lowest_since_review = usize::MAX;
        }
    }

    /// Leaves out what the queue holds too much of, after the sound has faded.
    fn cut_short(&mut self, fifo: &Fifo, waiting: usize) {
        // What the queue holds at its lowest over the margin is too much. The queue swings by a video frame's worth of
        // sound around that, which is to stay.
        let mut too_much = (self.lowest_lately - self.margin).max(0.0);
        if waiting as f64 - too_much > CUT_DOWN_TO {
            too_much = waiting as f64 - CUT_DOWN_TO;
        }
        let mut to_discard = too_much as usize;
        self.next = 0;
        self.end = 0;
        while to_discard != 0 {
            let popped = fifo.pop(&mut self.input[..to_discard.min(256)]);
            if popped == 0 {
                break;
            }
            to_discard -= popped;
        }
        self.lowest_lately = self.margin;
        self.phase = Phase::Waiting;
        self.waiting_when_silent = fifo.len();
        self.sound_arrived = true;
        self.frames_waiting = 0;
    }

    /// Fills `out` from the queue, which is being filled at `production_speed` times the nominal rate. Audio thread.
    ///
    /// With `run_ahead_depth` over 0 the sound comes in bursts of a VBlank while that many frames are guessed ahead, so
    /// the least margin follows it.
    pub fn render(
        &mut self,
        fifo: &Fifo,
        out: &mut [[i16; 2]],
        production_speed: f64,
        mut refill: Option<Refill<'_>>,
        run_ahead_depth: u32,
    ) -> Rendered {
        let frames = out.len();
        if self.steady != refill.is_some() {
            self.steady = refill.is_some();
            if self.steady {
                self.margin = STEADY_TARGET;
                // High levels on record from the larger margin of Run-Ahead would have 30 to 50 ms of sound reported as
                // spare at once
                self.recent_left.fill(STEADY_TARGET as usize);
                self.lowest_lately = STEADY_TARGET;
            }
        }
        if !self.steady && run_ahead_depth > 0 {
            self.margin = self.margin.max(min_margin(run_ahead_depth));
        }
        let mut waiting = fifo.len() + (self.end - self.next);
        let restart = self.margin.min(RESTART_MARGIN) + frames as f64;

        if self.phase == Phase::Playing
            && (self.lowest_lately > self.margin + FAR_TOO_MUCH || waiting as f64 > NEARLY_FULL)
        {
            // Far more sound than there should be: the emulation caught up after a slow stretch, or runs unthrottled.
            // Fade out, leave out what is too much, fade back in.
            self.phase = Phase::Fading;
            self.skip_ahead = true;
        }

        if self.phase != Phase::Playing && self.gain == 0.0 {
            // Silent. Sound starts again when there is enough of it to keep going.
            if std::mem::take(&mut self.skip_ahead) {
                self.cut_short(fifo, waiting);
                waiting = self.waiting_when_silent;
            }
            if self.phase != Phase::Waiting {
                self.phase = Phase::Waiting;
                self.waiting_when_silent = waiting;
                self.sound_arrived = false;
            }
            if (waiting as f64) < restart {
                // How long the sound stayed away, up to when more of it came
                self.sound_arrived |= waiting as f64 > self.waiting_when_silent as f64 + ARRIVAL;
                if !self.sound_arrived {
                    self.frames_waiting += frames;
                }
                out.fill([0; 2]);
                self.update_margin(waiting, frames, run_ahead_depth);
                return Rendered {
                    silent: frames,
                    rate: self.rate,
                    margin: self.margin as usize,
                    waiting,
                    ahead: 0,
                    spare: 0,
                };
            }
            // The emulation paused for longer than the margin. A short pause is worth covering the next time; a long
            // one, or the silence before the first sound, is not.
            let paused = self.frames_waiting as f64;
            if self.started && paused > 0.0 && paused <= LONGEST_COVERED_PAUSE {
                self.margin = (self.margin + paused + PAUSE_RAISE).min(MARGIN_MOST);
                self.since_raise = 0;
            }
            self.started = true;
            self.frames_waiting = 0;
            self.phase = Phase::Playing;
            self.rate = if self.steady { production_speed } else { self.speed }.clamp(RATE_LEAST, RATE_MOST);
            self.rate_target = self.rate;
            self.recent_left.fill(waiting);
        } else if self.phase == Phase::Fading && !self.skip_ahead && waiting as f64 >= restart {
            // More came before the sound was gone
            self.phase = Phase::Playing;
        }

        self.update_rate(waiting, frames, production_speed, run_ahead_depth);

        // More than enough at its lowest: the emulation caught up after a hold-up that was covered by frames mixed
        // ahead, or made more sound than time passed. Rather than play it down faster, or cut it, the source is told to
        // leave as much out of what it makes next. The levels on record are lowered by as much, so that the same frames
        // are not reported twice.
        let mut spare = 0;
        if self.steady && self.phase == Phase::Playing && self.lowest_lately > STEADY_TARGET + STEADY_SPARE_FROM {
            let too_much = self.lowest_lately - (STEADY_TARGET + STEADY_SPARE_KEEP);
            spare = too_much as usize / SAMPLES_PER_FRAME * SAMPLES_PER_FRAME;
            for left in &mut self.recent_left {
                *left = left.saturating_sub(spare);
            }
            self.lowest_lately -= spare as f64;
        }

        // Bring in what this request can take at the most
        let wanted = (self.rate.max(self.rate_target) * frames as f64).ceil() as usize + 2;
        self.input.copy_within(self.next..self.end, 0);
        self.end -= self.next;
        self.next = 0;
        self.pop(fifo, wanted.saturating_sub(self.end));
        // Not enough for this request and a little beyond it, because the emulation is late: the frames that are missing
        // are asked for, instead of letting the sound fade away. Enough is left over for this not to be taken for the
        // end of the sound further down.
        let mut ahead = 0;
        if let Some(refill) = refill.as_mut().filter(|_| self.phase != Phase::Waiting && !self.skip_ahead) {
            const KEPT: usize = FADE_FRAMES + TAPS + 1;
            // No more than would fill what is missing, should the frames not end up in the queue
            let most = wanted + KEPT + SAMPLES_PER_FRAME;
            let mut refused = false;
            while self.end + fifo.len() < wanted + KEPT && ahead < most {
                if !refill() {
                    refused = true;
                    break;
                }
                ahead += SAMPLES_PER_FRAME;
            }
            if ahead != 0 {
                self.pop(fifo, wanted.saturating_sub(self.end));
            }
            if !refused && self.phase == Phase::Fading {
                // It was running out, and it no longer is
                self.phase = Phase::Playing;
            }
        }
        let left_in_fifo = fifo.len();

        let filter = &**FILTER;
        let rate_step = (self.rate_target - self.rate) / frames as f64;
        let mut silent = 0;
        for frame in out {
            while self.position >= 1.0 {
                if !self.take_input_frame() {
                    // Nothing left: the last of the sound is held while it fades
                    self.position = 1.0;
                    self.phase = Phase::Fading;
                    break;
                }
                self.position -= 1.0;
            }
            // Fade out over the last of what there is, rather than stop on it
            let remaining = (self.end - self.next) + left_in_fifo;
            if self.phase == Phase::Playing && remaining < FADE_FRAMES + TAPS {
                self.phase = Phase::Fading;
            }
            const GAIN_STEP: f32 = 1.0 / FADE_FRAMES as f32;
            self.gain = if self.phase == Phase::Playing {
                (self.gain + GAIN_STEP).min(1.0)
            } else {
                (self.gain - GAIN_STEP).max(0.0)
            };
            if self.gain == 0.0 {
                *frame = [0; 2];
                silent += 1;
                continue;
            }

            let place = self.position.min(1.0) * PHASES as f64;
            let phase = (place as usize).min(PHASES - 1);
            let between = (place - phase as f64) as f32;
            let mut sum = [0.0f32; 2];
            for ((near, far), sample) in filter[phase].iter().zip(&filter[phase + 1]).zip(&self.history) {
                let weight = near + between * (far - near);
                sum[0] += weight * sample[0];
                sum[1] += weight * sample[1];
            }
            *frame = sum.map(|value| (value * self.gain) as i16);

            if self.phase == Phase::Playing || self.next != self.end {
                self.position += self.rate;
            }
            self.rate += rate_step;
        }
        self.rate = self.rate_target;
        if self.phase == Phase::Fading && self.gain == 0.0 {
            self.frames_waiting += silent;
        }

        self.update_margin(left_in_fifo + (self.end - self.next), frames, run_ahead_depth);
        Rendered { silent, rate: self.rate, margin: self.margin as usize, waiting, ahead, spare }
    }
}
