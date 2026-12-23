// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: Clear substitution, depth-first draws, reused command list results.
//!
//! Whether drawing depth first pays, found out for each target by comparing the GPU's time for its passes with and without.
//!
//! Frames with, without, without and with it take turns, so that a drift of the times cancels out. The better way is kept
//! for a while and then tried again, after a longer and longer time where it did not pay.

use ash::vk;
use ash::vk::Handle;
use std::time::Duration;

/// Draws whose depth can be drawn first in the frame before, for a target to be tried at all. (Luigi's Mansion has a dozen
/// small ones and is not worth it, the scene of Monster Hunter 4 Ultimate has more than 80.)
pub const MIN_ELIGIBLE: u32 = 12;
/// Frames of each of the four turns.
const TURN_FRAMES: u32 = 8;
const TRIAL_FRAMES: u32 = 4 * TURN_FRAMES;
/// How long the last times may take to come back from the GPU.
const WAIT_FRAMES: u32 = 30;
/// Passes that have to be timed each way for a trial to count.
const MIN_PASSES: u32 = 10;
/// Frames that a decision for it holds: about 20 s at 60 frames a second.
const HOLD_FRAMES: u32 = 1200;
/// The longest that one against it holds: about 5 minutes.
const LONGEST_HOLD: u32 = 16 * HOLD_FRAMES;
/// Frames that a new target is drawn as usual, so that nothing is measured while shaders are compiled for a scene.
const WARM_FRAMES: u32 = 180;
/// It has to be 3% faster, which is more than turns differ by themselves.
const WIN_RATIO: f64 = 0.97;

/// The viewport in whole pixels: passes over different parts of one buffer are told apart.
pub type Area = [u16; 4];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    Trying,
    On,
    #[default]
    Off,
}
/// The GPU's time for passes drawn one way.
#[derive(Clone, Copy, Debug, Default)]
struct Timed {
    time: Duration,
    passes: u32,
}
impl Timed {
    /// In nanoseconds a pass.
    fn average(&self) -> f64 {
        self.time.as_nanos() as f64 / f64::from(self.passes)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Target {
    framebuffer: vk::Framebuffer,
    area: Area,
    /// The last one it was drawn to in. 0 if the entry is free.
    frame: u64,
    /// Draws whose depth can be drawn first, in this frame and in the one before.
    pub eligible: u32,
    pub eligible_before: u32,
    state: State,
    /// Since the state began.
    frames: u32,
    /// Depth is drawn first in this frame.
    pub on_now: bool,
    /// The last decision that was measured, for the log.
    decided: Option<bool>,
    /// Frames until the next trial.
    hold: u32,
    without: Timed,
    with: Timed,
}
impl Default for Target {
    fn default() -> Self {
        Self {
            framebuffer: vk::Framebuffer::null(),
            area: [0; 4],
            frame: 0,
            eligible: 0,
            eligible_before: 0,
            state: State::Off,
            frames: 0,
            on_now: false,
            decided: None,
            hold: WARM_FRAMES,
            without: Timed::default(),
            with: Timed::default(),
        }
    }
}
impl Target {
    fn advance_to(&mut self, frame: u64) {
        if self.frame == frame {
            return;
        }
        self.eligible_before = std::mem::take(&mut self.eligible);
        self.frame = frame;
        self.frames += 1;
        if self.state != State::Trying {
            self.on_now = self.state == State::On;
            if self.frames <= self.hold {
                return;
            }
            self.state = State::Trying;
            self.frames = 1;
            (self.without, self.with) = Default::default();
        }
        if self.frames <= TRIAL_FRAMES {
            self.on_now = matches!((self.frames - 1) / TURN_FRAMES, 0 | 3);
            return;
        }
        self.on_now = false;
        let is_measured = self.without.passes >= MIN_PASSES && self.with.passes >= MIN_PASSES;
        if is_measured || self.frames > TRIAL_FRAMES + WAIT_FRAMES {
            self.decide(is_measured);
        }
    }
    fn decide(&mut self, is_measured: bool) {
        let on = is_measured && self.with.average() < WIN_RATIO * self.without.average();
        if is_measured && self.decided != Some(on) {
            log::info!(
                target: "Render.Vulkan",
                "Depth first for the passes into {:X}: {:.2} ms a pass against {:.2} without, over {} and {} passes of about {} \
                 such draws: {}",
                self.framebuffer.as_raw(),
                self.with.average() / 1e6,
                self.without.average() / 1e6,
                self.with.passes,
                self.without.passes,
                self.eligible_before,
                if on { "kept for now" } else { "left for now" }
            );
        }
        if is_measured {
            self.decided = Some(on);
        }
        self.state = if on { State::On } else { State::Off };
        self.hold = if on { HOLD_FRAMES } else { (self.hold.max(HOLD_FRAMES / 2) * 2).min(LONGEST_HOLD) };
        self.frames = 0;
        self.on_now = on;
    }
}

#[derive(Debug, Default)]
pub struct DepthFirstPolicy {
    targets: [Target; 8],
}
impl DepthFirstPolicy {
    fn position(&self, framebuffer: vk::Framebuffer, area: Area) -> Option<usize> {
        self.targets.iter().position(|target| (target.framebuffer, target.area) == (framebuffer, area))
    }
    /// A target that had draws whose depth can be drawn first, for a draw that is none.
    pub fn known(&mut self, framebuffer: vk::Framebuffer, area: Area, frame: u64) -> Option<&Target> {
        let index = self.position(framebuffer, area)?;
        self.targets[index].advance_to(frame);
        Some(&self.targets[index])
    }
    /// A new one takes the place of the one that was drawn to longest ago.
    pub fn target(&mut self, framebuffer: vk::Framebuffer, area: Area, frame: u64) -> &mut Target {
        let index = self.position(framebuffer, area).unwrap_or_else(|| {
            let oldest = (0..self.targets.len()).min_by_key(|index| self.targets[*index].frame).unwrap_or(0);
            self.targets[oldest] = Target::default();
            // The areas of one framebuffer take their turns together, or the time of a pass over several would be of both
            // ways.
            let other = self.targets.iter().find(|other| other.framebuffer == framebuffer && other.frame != 0);
            let like = other.copied().unwrap_or_default();
            self.targets[oldest] = Target { framebuffer, area, eligible: 0, eligible_before: 0, ..like };
            oldest
        });
        let target = &mut self.targets[index];
        target.advance_to(frame);
        target
    }
    /// The GPU's time for passes that are over.
    pub fn note_pass_time(&mut self, framebuffer: vk::Framebuffer, with: bool, time: Duration, passes: u32) {
        for target in &mut self.targets {
            if target.framebuffer == framebuffer && target.state == State::Trying {
                let timed = if with { &mut target.with } else { &mut target.without };
                timed.time += time;
                timed.passes += passes;
            }
        }
    }
}

#[cfg(test)]
impl DepthFirstPolicy {
    pub fn framebuffers(&self) -> Vec<vk::Framebuffer> {
        self.targets.iter().filter(|target| target.frame != 0).map(|target| target.framebuffer).collect()
    }
    /// Timed without and with.
    pub fn passes(&self, framebuffer: vk::Framebuffer) -> (u32, u32) {
        let target = self.targets.iter().find(|target| target.framebuffer == framebuffer);
        target.map_or((0, 0), |target| (target.without.passes, target.with.passes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Area = [0, 0, 240, 400];
    fn buffer(number: u64) -> vk::Framebuffer {
        vk::Framebuffer::from_raw(number)
    }
    /// Draws a frame, whose pass takes so many microseconds with and without. Gives a copy of the target.
    fn frame(policy: &mut DepthFirstPolicy, frame: u64, with: u64, without: u64) -> Target {
        let target = policy.target(buffer(1), AREA, frame);
        target.eligible = 20;
        let target = *target;
        let time = Duration::from_micros(if target.on_now { with } else { without });
        policy.note_pass_time(buffer(1), target.on_now, time, 1);
        target
    }

    #[test]
    fn turns_and_then_the_winner() {
        let mut policy = DepthFirstPolicy::default();
        for at in 1..=u64::from(WARM_FRAMES) {
            let target = frame(&mut policy, at, 5500, 6300);
            assert_eq!((target.state, target.on_now), (State::Off, false));
            assert_eq!(target.eligible_before, if at == 1 { 0 } else { 20 });
        }
        let begin = u64::from(WARM_FRAMES) + 1;
        for turn in 0..u64::from(TRIAL_FRAMES) {
            let target = frame(&mut policy, begin + turn, 5500, 6300);
            assert_eq!((target.state, target.on_now), (State::Trying, matches!(turn, 0..8 | 24..32)), "{turn}");
        }
        let decided = begin + u64::from(TRIAL_FRAMES);
        let target = frame(&mut policy, decided, 5500, 6300);
        assert_eq!((target.state, target.on_now, target.hold), (State::On, true, HOLD_FRAMES));
        // It is kept, and tried again.
        for at in 1..=u64::from(HOLD_FRAMES) {
            assert!(frame(&mut policy, decided + at, 5500, 6300).on_now);
        }
        let again = frame(&mut policy, decided + u64::from(HOLD_FRAMES) + 1, 5500, 6300);
        assert_eq!((again.state, again.frames, again.with.passes), (State::Trying, 1, 0));
    }

    #[test]
    fn what_does_not_pay_is_tried_less_and_less() {
        let mut policy = DepthFirstPolicy::default();
        let mut holds = Vec::new();
        let mut last = State::Off;
        for at in 1..80_000 {
            // 1% is not enough.
            let target = frame(&mut policy, at, 6000, 6050);
            if last == State::Trying && target.state == State::Off {
                assert!(!target.on_now);
                holds.push(target.hold);
            }
            assert_ne!(target.state, State::On);
            last = target.state;
        }
        assert_eq!(holds[..6], [1200, 2400, 4800, 9600, 19200, 19200]);
    }

    #[test]
    fn a_trial_without_times_is_given_up() {
        let mut policy = DepthFirstPolicy::default();
        let end = u64::from(WARM_FRAMES + TRIAL_FRAMES + WAIT_FRAMES);
        for at in 1..=end {
            policy.target(buffer(1), AREA, at);
        }
        assert_eq!(policy.target(buffer(1), AREA, end).state, State::Trying);
        let target = policy.target(buffer(1), AREA, end + 1);
        assert_eq!((target.state, target.decided, target.hold), (State::Off, None, HOLD_FRAMES));
        // Times that come late do, within the wait.
        let mut policy = DepthFirstPolicy::default();
        for at in 1..end {
            policy.target(buffer(1), AREA, at);
        }
        for with in [false, true] {
            policy.note_pass_time(buffer(1), with, Duration::from_millis(if with { 10 } else { 20 }), MIN_PASSES);
            // Of another target.
            policy.note_pass_time(buffer(2), with, Duration::from_secs(9), 1);
        }
        assert_eq!(policy.target(buffer(1), AREA, end).state, State::On);
    }

    #[test]
    fn targets_come_and_go() {
        let mut policy = DepthFirstPolicy::default();
        assert!(policy.known(buffer(1), AREA, 1).is_none());
        for at in 1..=200 {
            policy.target(buffer(1), AREA, at).eligible += 3;
        }
        assert_eq!(policy.known(buffer(1), AREA, 201).map(|target| target.eligible_before), Some(3));
        // Another part of the same framebuffer goes along with the first.
        let part = policy.target(buffer(1), [0, 0, 8, 8], 201);
        assert_eq!((part.state, part.frames, part.eligible_before), (State::Trying, 21, 0));
        for number in 2..8 {
            assert_eq!(policy.target(buffer(number), AREA, 200 + number).state, State::Off);
        }
        // There is room for eight: the first, last drawn to in frame 201, goes.
        policy.target(buffer(1), [0, 0, 8, 8], 300);
        policy.target(buffer(9), AREA, 301);
        assert!(policy.known(buffer(1), AREA, 302).is_none());
        assert!(policy.known(buffer(2), AREA, 302).is_some());
    }
}
