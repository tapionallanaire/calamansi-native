// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: dynamic resolution, and whether the model of the console's GPU sets the pace.

use cal3ds_common::math::ResolutionScale;
use std::time::{Duration, Instant};

/// How busy the host was in one window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuLoad {
    /// Part of the time that the GPU was at work.
    pub load: f32,
    /// Part of the time that the emulation waited for it.
    pub waited: f32,
    /// Frames of the game per VBlank.
    pub frame_rate: f32,
    /// The emulation took longer than it had.
    pub behind: bool,
}

/// What is governed, and how it is now.
#[derive(Clone, Copy, Debug)]
pub struct Governor {
    /// The scale of the settings.
    pub asked: ResolutionScale,
    /// Whole factors that it is lowered by.
    pub reduction: u32,
    /// The scale may be lowered.
    pub governs: bool,
    /// The console's GPU time is modelled.
    pub models: bool,
    /// The model may cost the game VBlanks.
    pub model_costs_frames: bool,
    /// 1.0 for full speed, 0 for no limit.
    pub speed_limit: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScaleChange {
    Lowered,
    /// The GPU has room for it.
    RaisedRoom,
    /// The GPU was not in the way for a long time.
    RaisedTry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolutionDecision {
    pub model_changed: bool,
    pub model_costs_frames: bool,
    pub reduction: u32,
    pub change: Option<ScaleChange>,
}

#[derive(Clone, Copy, Debug)]
struct Window {
    start: Instant,
    vblanks: u32,
    busy: Duration,
    waited: Duration,
    work: Duration,
    emulated: Duration,
    game_frames: u64,
}

/// Lowers the resolution while the host GPU holds the emulation back, and raises it again when there is room.
///
/// After each change it waits until the cost has settled. A raise that does not last makes the next try wait twice as
/// long.
#[derive(Clone, Debug)]
pub struct DynamicResolution {
    window: Option<Window>,
    // Windows in a row that speak for something.
    model_change: u32,
    overloaded: u32,
    roomy: u32,
    calm: u32,
    /// Windows left to ignore after a change.
    settling: u32,
    since_raise: u32,
    raise_unproven: bool,
    raise_patience: u32,
}
impl Default for DynamicResolution {
    fn default() -> Self {
        Self {
            window: None,
            model_change: 0,
            overloaded: 0,
            roomy: 0,
            calm: 0,
            settling: 0,
            since_raise: 0,
            raise_unproven: false,
            raise_patience: Self::CALM_WINDOWS,
        }
    }
}
impl DynamicResolution {
    /// VBlanks per window.
    pub const LOAD_WINDOW: u32 = 30;
    /// Windows in which the GPU does not hold the emulation back until a raise is tried.
    pub const CALM_WINDOWS: u32 = 60;

    /// Whole factors that a scale may be lowered by: down to half of it, but never to that of the console.
    pub fn most_reduction(asked: ResolutionScale) -> u32 {
        if asked <= ResolutionScale::whole(2) { 0 } else { asked.steps() / (2 * ResolutionScale::STEPS) }
    }
    /// `reduction` is no more than [`Self::most_reduction`].
    pub fn reduced(asked: ResolutionScale, reduction: u32) -> ResolutionScale {
        ResolutionScale::from_steps(asked.steps() - reduction * ResolutionScale::STEPS)
    }

    /// The emulation thread waited for the GPU.
    pub fn note_gpu_wait(&mut self, time: Duration) {
        if let Some(window) = &mut self.window {
            window.waited += time;
        }
    }
    /// The time of the GPU is not known.
    pub fn close_window(&mut self) {
        self.window = None;
    }
    /// Once per VBlank, with the time the GPU was busy since the last call. `work` and `emulated` are those of the last
    /// interval of the frame limiter. Gives the load when a window is over.
    pub fn vblank(
        &mut self,
        now: Instant,
        busy: Duration,
        work: Duration,
        emulated: Duration,
        game_frames: u64,
        speed_limit: f64,
    ) -> Option<GpuLoad> {
        /// The work may be this much more than the time before the emulation counts as behind.
        const BEHIND_MARGIN: f64 = 1.003;

        let load = self.window.as_mut().map(|window| {
            window.busy += busy;
            window.work += work;
            window.emulated += emulated;
            window.vblanks += 1;
            (window.vblanks >= Self::LOAD_WINDOW).then(|| {
                let wall = now.saturating_duration_since(window.start).as_secs_f64();
                let share = |time: Duration| if wall > 0.0 { (time.as_secs_f64() / wall) as f32 } else { 0.0 };
                let us = |time: Duration| time.as_micros() as f64;
                GpuLoad {
                    load: share(window.busy),
                    waited: share(window.waited),
                    frame_rate: game_frames.wrapping_sub(window.game_frames) as f32 / Self::LOAD_WINDOW as f32,
                    behind: speed_limit > 0.0 && us(window.work) > us(window.emulated) / speed_limit * BEHIND_MARGIN,
                }
            })
        });
        // In the middle of a window.
        if load == Some(None) {
            return None;
        }
        self.window = Some(Window {
            start: now,
            vblanks: 0,
            busy: Duration::ZERO,
            waited: Duration::ZERO,
            work: Duration::ZERO,
            emulated: Duration::ZERO,
            game_frames,
        });
        load.flatten()
    }

    /// What follows from the load of a window.
    pub fn evaluate(&mut self, load: &GpuLoad, now: &Governor) -> ResolutionDecision {
        /// The GPU can be what holds the emulation back.
        const BUSY_LOAD: f32 = 0.85;
        /// Wait from which on the GPU holds the emulation back.
        const HELD_BACK: f32 = 0.10;
        const OVERLOADED_WINDOWS: u32 = 3;
        const ROOMY_WINDOWS: u32 = 10;
        const MAX_CALM_WINDOWS: u32 = 1200;
        /// A raise that lasted this long was right.
        const PROVEN_WINDOWS: u32 = 40;
        const SETTLING_WINDOWS: u32 = 2;
        /// Most load to be expected at the next scale for a raise.
        const ROOM_LOAD: f32 = 0.80;

        let (model_changed, model_costs_frames) = self.model(load, now);
        let most = Self::most_reduction(now.asked);
        let reduction = now.reduction.min(most);
        let stay = ResolutionDecision { model_changed, model_costs_frames, reduction, change: None };

        if !now.governs || now.speed_limit <= 0.0 || now.speed_limit > 1.0 {
            (self.overloaded, self.roomy, self.calm) = (0, 0, 0);
            return ResolutionDecision { reduction: if now.governs { reduction } else { 0 }, ..stay };
        }
        if self.settling != 0 {
            self.settling -= 1;
            return stay;
        }
        if self.raise_unproven {
            self.since_raise += 1;
            if self.since_raise >= PROVEN_WINDOWS {
                self.raise_unproven = false;
                self.raise_patience = Self::CALM_WINDOWS;
            }
        }

        if load.waited >= HELD_BACK && load.load >= BUSY_LOAD {
            (self.roomy, self.calm) = (0, 0);
            if !load.behind {
                return stay;
            }
            self.overloaded = self.overloaded.saturating_add(1);
            if self.overloaded < OVERLOADED_WINDOWS || reduction >= most {
                return stay;
            }
            self.overloaded = 0;
            self.settling = SETTLING_WINDOWS;
            if std::mem::take(&mut self.raise_unproven) {
                self.raise_patience = (self.raise_patience * 2).min(MAX_CALM_WINDOWS);
            }
            return ResolutionDecision { reduction: reduction + 1, change: Some(ScaleChange::Lowered), ..stay };
        }
        self.overloaded = 0;
        if reduction == 0 {
            (self.roomy, self.calm) = (0, 0);
            return stay;
        }

        // How many times as many pixels the next scale has.
        let scale = Self::reduced(now.asked, reduction).factor();
        let pixels = ((scale + 1.0) * (scale + 1.0)) / (scale * scale);
        self.roomy = if load.load * pixels <= ROOM_LOAD { self.roomy + 1 } else { 0 };
        self.calm = if load.waited < HELD_BACK { self.calm + 1 } else { 0 };
        let room = self.roomy >= ROOMY_WINDOWS;
        if !room && self.calm < self.raise_patience {
            return stay;
        }
        (self.roomy, self.calm) = (0, 0);
        self.settling = SETTLING_WINDOWS;
        self.since_raise = 0;
        self.raise_unproven = true;
        let change = if room { ScaleChange::RaisedRoom } else { ScaleChange::RaisedTry };
        ResolutionDecision { reduction: reduction - 1, change: Some(change), ..stay }
    }
    /// Whether the model of the console's GPU changes over, and whether it costs the game VBlanks from now on. It must
    /// not where the host has room to run the game at its full rate.
    fn model(&mut self, load: &GpuLoad, now: &Governor) -> (bool, bool) {
        /// Load at the full rate of the game below which the model stops to cost VBlanks.
        const ROOM_LOAD: f32 = 0.85;
        /// Load above which it may.
        const FULL_LOAD: f32 = 0.93;
        const CHANGE_WINDOWS: u32 = 2;

        if !now.models {
            self.model_change = 0;
            return (false, false);
        }
        let speaks_for_change = if now.model_costs_frames {
            !load.behind && load.load / load.frame_rate.clamp(0.25, 1.0) < ROOM_LOAD
        } else {
            load.behind || load.load > FULL_LOAD
        };
        self.model_change = if speaks_for_change { self.model_change + 1 } else { 0 };
        let changed = self.model_change >= CHANGE_WINDOWS;
        if changed {
            self.model_change = 0;
        }
        (changed, now.model_costs_frames != changed)
    }

    /// Calm windows until the next raise is tried.
    pub fn raise_patience(&self) -> u32 {
        self.raise_patience
    }
}
