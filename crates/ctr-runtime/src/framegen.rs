//! Frame generation as the player set it: the options the presenter runs with, and the fall back from
//! 4x to 2x on a panel that stays at 60 Hz. The pictures are made in `zakuro_gpu::backend::framegen`.

use parking_lot::Mutex;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use zakuro_gpu::backend::framegen::{self, FrameGenOptions};
use zakuro_gpu::backend::vulkan::VulkanPresenter;

pub use framegen::{import, shaders_ready};

static WANTED: Mutex<Option<FrameGenOptions>> = Mutex::new(None);

/// What the player asked for, from the next picture on. A multiplier below 2 turns it off.
pub fn configure(multiplier: u32, flow_percent: u32, dir: PathBuf) {
    let options = (multiplier >= 2 && shaders_ready(&dir)).then(|| FrameGenOptions {
        multiplier: if multiplier >= 4 { 4 } else { 2 },
        flow_percent: flow_percent.clamp(25, 100),
        dir,
    });
    zakuro_gpu::backend::set_frame_generation_wanted(options.is_some());
    *WANTED.lock() = options;
}

const HELD: &str = "This screen is set to 60 Hz, so frame generation makes 2× instead of 4×. Allow 120 Hz in the Android display settings for 4×.";
const FAILED: &str = "Frame generation could not start on this device or driver. The game goes on without it.";

/// Frames between looks at the pace.
const WINDOW: u32 = 120;

/// A longer break between two pictures is a pause, which says nothing about the pace.
const PAUSE: Duration = Duration::from_millis(500);

/// Whether 4x's two presents a frame run into a panel held at 60 Hz: the game then runs at half speed
/// with nothing else wrong. A GPU that can't keep up lands elsewhere.
fn held_at_60(frames: u32, elapsed: Duration) -> bool {
    (29.0..31.0).contains(&(f64::from(frames) / elapsed.as_secs_f64()))
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct FrameGenStats {
    /// Pictures shown for each of the game's: 0 while off, else 2 or 4.
    pub multiplier: u32,
    /// Generated pictures shown a second.
    pub shown_fps: f64,
    /// GPU time of making those between two of the game's pictures.
    pub gpu_ms: f64,
    /// What the player should be told, empty for nothing.
    pub notice: &'static str,
}

/// One session's frame generation.
pub struct FrameGeneration {
    since: Instant,
    last: Instant,
    frames: u32,
    held: bool,
    on: bool,
    stats: FrameGenStats,
}

impl Default for FrameGeneration {
    fn default() -> Self {
        Self { since: Instant::now(), last: Instant::now(), frames: 0, held: false, on: false, stats: FrameGenStats::default() }
    }
}

impl FrameGeneration {
    pub fn stats(&self) -> FrameGenStats {
        self.stats.clone()
    }

    /// Whether the screen paces the game's pictures, two for each of its frames at 4x.
    pub fn on(&self) -> bool {
        self.on
    }

    /// Hands the player's choice to the presenter, before each present, which must then wait for the screen while
    /// this is `on`: the pictures between are only even when each does. Off while the game doesn't run as it was made.
    pub fn apply(&mut self, presenter: &mut VulkanPresenter, normal: bool) {
        let mut options = WANTED.lock().clone().filter(|_| normal);
        match &mut options {
            Some(options) if self.held => options.multiplier = 2,
            Some(_) => {}
            // turned off and on again, the panel may be allowed 120 Hz by now
            None => self.held = false,
        }
        presenter.set_frame_generation(options.as_ref());
        let failed = presenter.frame_generation_failed();
        let on = options.is_some() && !failed;
        if on != self.on {
            (self.on, self.frames, self.since) = (on, 0, Instant::now());
            self.measure();
        }
        if !on {
            (self.stats.shown_fps, self.stats.gpu_ms) = (0.0, 0.0);
        }
        self.stats.multiplier = options.as_ref().filter(|_| on).map_or(0, |options| options.multiplier);
        self.stats.notice = match (failed, self.held) {
            (true, _) => FAILED,
            (_, true) => HELD,
            _ => "",
        };
        self.watch();
    }

    /// Takes the counters since the last look.
    fn measure(&mut self) {
        let shown = framegen::GENERATED_SHOWN.swap(0, Relaxed);
        self.stats.shown_fps = shown as f64 / self.since.elapsed().as_secs_f64().max(0.001);
        self.stats.gpu_ms = framegen::take_stats().0;
    }

    fn watch(&mut self) {
        let paused = self.last.elapsed() > PAUSE;
        self.last = Instant::now();
        if paused {
            (self.frames, self.since) = (0, self.last);
        }
        self.frames += 1;
        if self.frames < WINDOW {
            return;
        }
        if self.stats.multiplier == 4 && held_at_60(self.frames, self.since.elapsed()) {
            log::warn!("frame generation: the panel stays at 60 Hz, 2x from here on");
            self.held = true;
        }
        if self.on {
            self.measure();
        }
        (self.frames, self.since) = (0, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_half_speed_counts_as_a_panel_held_at_60() {
        let window = |fps: f64| Duration::from_secs_f64(f64::from(WINDOW) / fps);
        assert!(held_at_60(WINDOW, window(30.0)));
        assert!(!held_at_60(WINDOW, window(60.0)));
        assert!(!held_at_60(WINDOW, window(48.0)));
        assert!(!held_at_60(WINDOW, window(24.0)));
    }

    #[test]
    fn a_held_panel_gets_2x_and_4x_only_where_it_was_asked_for() {
        let mut generation = FrameGeneration::default();
        let second = |generation: &mut FrameGeneration, multiplier| {
            generation.stats.multiplier = multiplier;
            generation.since = Instant::now() - Duration::from_secs(4);
            (0..WINDOW).for_each(|_| generation.watch());
        };
        second(&mut generation, 2);
        assert!(!generation.held);
        second(&mut generation, 4);
        assert!(generation.held);
    }

    #[test]
    fn a_pause_does_not_pass_for_a_panel_held_at_60() {
        let mut generation = FrameGeneration::default();
        generation.stats.multiplier = 4;
        (0..WINDOW / 2).for_each(|_| generation.watch());
        // two seconds at 60 and two paused average 30
        let before = Instant::now() - Duration::from_secs(4);
        (generation.since, generation.last) = (before, before);
        (0..WINDOW).for_each(|_| generation.watch());
        assert!(!generation.held);
    }
}
