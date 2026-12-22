// SPDX-License-Identifier: GPL-3.0-or-later
//! Speeds that one thread sets and others read. In the C++ the audio and video code reach through
//! `System` for them; here everyone holds an `Arc<Pacing>` (`Machine::pacing`).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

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
    /// Rate at which the game produces audio frames, relative to the console. Written by the frame limiter.
    pub audio_production_speed: Gauge,
    /// Length of the last system frame over 1/60 s. Written by `PerfStats`.
    pub last_frame_time_scale: Gauge,
    /// The same, smoothed: it sets the DSP tick and does not jump on one slow frame.
    pub stable_frame_time_scale: Gauge,
}

impl Default for Pacing {
    fn default() -> Self {
        let one = || Gauge::new(1.0);
        Self {
            emulation_speed: one(),
            pacing_scale: one(),
            audio_production_speed: one(),
            last_frame_time_scale: one(),
            stable_frame_time_scale: one(),
        }
    }
}
