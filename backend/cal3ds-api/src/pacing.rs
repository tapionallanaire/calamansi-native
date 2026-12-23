// SPDX-License-Identifier: GPL-3.0-or-later
//! Speeds that one thread sets and others read. In the C++ the audio and video code reach through
//! `System` for them; here everyone holds an `Arc<Pacing>` (`Machine::pacing`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// An `f64` that threads can share.
pub struct Gauge(AtomicU64);

impl Gauge {
    pub const fn new(value: f64) -> Self {
        Self(AtomicU64::new(value.to_bits()))
    }
    pub fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Relaxed))
    }
    pub fn set(&self, value: f64) {
        self.0.store(value.to_bits(), Relaxed);
    }
}

pub struct Pacing {
    /// Emulated time per real time over the last frames. Written by the frame limiter.
    pub emulation_speed: Gauge,
    /// Display refresh over console refresh while the frame pacer drives the emulation, else 1.
    /// Written by the presenter.
    pub pacing_scale: Gauge,
    /// The presenter gives each picture a time (`FramePacer::IsActive`). If it does not, a swap that waits for
    /// VSync eats the time the frame limiter meant to wait, and low latency waits before the input is read instead.
    /// Written by the presenter, after each frame.
    pub pacing_active: AtomicBool,
    /// Rate at which the game produces audio frames, relative to the console. Written by `FrameLimiter::limit`.
    pub audio_production_speed: Gauge,
    /// Length of the last system frame over 1/60 s. Written by `PerfStats`.
    pub last_frame_time_scale: Gauge,
    /// The same, smoothed: it sets the DSP tick and does not jump on one slow frame. Written by
    /// `PerfStats::end_system_frame`.
    pub stable_frame_time_scale: Gauge,
    /// Frames the game made since the title started. Written by `PerfStats::end_game_frame`.
    pub game_frames: AtomicU64,
    /// Emulated time of the last interval between two waits of the frame limiter, and the time the emulation worked for
    /// it, in microseconds. Written by `FrameLimiter::limit`.
    pub emulated_us: AtomicU64,
    pub work_us: AtomicU64,
}

impl Default for Pacing {
    fn default() -> Self {
        let one = || Gauge::new(1.0);
        Self {
            emulation_speed: one(),
            pacing_scale: one(),
            pacing_active: AtomicBool::new(false),
            audio_production_speed: one(),
            last_frame_time_scale: one(),
            stable_frame_time_scale: one(),
            game_frames: AtomicU64::new(0),
            emulated_us: AtomicU64::new(0),
            work_us: AtomicU64::new(0),
        }
    }
}
