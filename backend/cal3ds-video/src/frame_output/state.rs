// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-frame-output`: the part of `RendererBase` that belongs to the GPU.
//!
//! `EndFrame` of the C++ does work for the emulation and for the GPU in turn. What it does for the emulation (figures,
//! speed limit, clock of the processor, input) is done by who owns the machine; this has the rest. At each VBlank, on the
//! thread that uses the rasterizer:
//!
//! 1. [`FrameState::should_present`], and the image is composed if it says so,
//! 2. [`FrameState::wait_for_gpu`],
//! 3. [`FrameState::govern_resolution`], and [`FrameState::end_frame`].
//!
//! Where the decoder thread composes, the emulation ends its frame at the same time, so the figures it gives to 3 may be
//! those of the interval before. That is so in the C++ too, and does not matter: 3 adds up 30 of them.

use crate::layout::FramebufferLayout;
use crate::policies::{DynamicResolution, Governor, ScaleChange};
use cal3ds_api::Settings;
use cal3ds_api::gpu::Screenshot;
use cal3ds_api::host::Display;
use cal3ds_api::settings::GraphicsApi;
use cal3ds_common::hitch_tracker::{Category, HitchScope, ScopeMode, hitch_scope, is_enabled};
use cal3ds_common::logging::{PROFILING, diagnostics, trace};
use cal3ds_common::math::ResolutionScale;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// VBlanks without a known change after which an image is presented at every VBlank again. A game that stopped swapping
/// buffers may be drawing into the ones on display, and what else goes into the image (settings, for one) is not
/// followed either.
const MAX_UNCHANGED_VBLANKS: u32 = 6;

/// What the end of a frame has to know of the emulation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EmulationTimes {
    /// `PerfStats::game_frames`.
    pub game_frames: u64,
    /// Of `FrameLimiter::last_interval`: emulated time, and time the emulation worked for it.
    pub emulated: Duration,
    pub work: Duration,
}

/// How busy the host GPU was, for the overlay (`Hitches::SetHostGpu`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostGpu {
    /// Part of the time that it was at work.
    pub load: f32,
    /// Part of the time that the emulation waited for it to finish a frame.
    pub waited: f32,
    /// Resolution scale in use.
    pub scale: f32,
    /// Resolution scale of the settings.
    pub asked_scale: f32,
}

/// What other threads ask and say without the lock of the GPU.
#[derive(Debug, Default)]
pub struct FrameFigures {
    model_costs_frames: AtomicBool,
    gpu_time_wanted: AtomicBool,
    last_gpu_ns: AtomicU64,
}
impl FrameFigures {
    /// Whether the model of the console's GPU time is left to make the game miss VBlanks: only while the host has no room
    /// for more frames than the game then draws. `false` where the host's GPU time is not measured.
    pub fn modelled_gpu_costs_frames(&self) -> bool {
        self.model_costs_frames.load(Relaxed)
    }
    /// Asks for the host GPU's time to be measured whatever else wants it, for the performance hints of Android.
    pub fn want_gpu_time(&self, wanted: bool) {
        self.gpu_time_wanted.store(wanted, Relaxed);
    }
    /// The time the host's GPU worked on what was sent to it in the last VBlank. Zero where it is not measured.
    pub fn last_gpu_time(&self) -> Duration {
        Duration::from_nanos(self.last_gpu_ns.load(Relaxed))
    }
}

pub struct ScreenshotRequest {
    pub layout: FramebufferLayout,
    pub done: Box<dyn FnOnce(Screenshot) + Send>,
}

/// What the renderer is to do with the next image. It takes each one when it does it.
#[derive(Default)]
pub struct FrameRequests {
    pub screenshot: Option<ScreenshotRequest>,
    /// The colour behind the screens may have changed.
    pub background: bool,
    /// The shaders for the screens may have changed.
    pub shaders: bool,
}
impl FrameRequests {
    fn any(&self) -> bool {
        self.screenshot.is_some() || self.background || self.shaders
    }
}

/// What every renderer does at the end of a frame (`RendererBase`): layout per display and counters.
pub struct FrameState {
    /// `None` where there is no window. The second one is there on Android also while it is hidden.
    pub layouts: [Option<FramebufferLayout>; 2],
    /// The console's VBlanks so far (`GetCurrentFrame`).
    pub vblanks: u64,
    /// Of those, the ones with an image to present.
    pub presented: u64,
    /// The primary window is upright (`IsPortraitMode`). For the next layout.
    pub portrait: bool,
    pub requests: FrameRequests,
    /// Since the first window of 30 VBlanks was over.
    pub host_gpu: Option<HostGpu>,

    figures: Arc<FrameFigures>,
    /// Whole factors that the resolution scale is lowered by.
    reduction: u32,
    resolution: DynamicResolution,
    /// Frame of the game at the last wait for the GPU.
    limited_game_frame: u64,

    screen_changed: bool,
    unchanged_vblanks: u32,
    presented_layouts: [Option<FramebufferLayout>; 2],
}

impl FrameState {
    pub fn new(_: &Settings) -> Self {
        Self {
            layouts: [None; 2],
            vblanks: 0,
            presented: 0,
            portrait: false,
            requests: FrameRequests::default(),
            host_gpu: None,
            figures: Arc::default(),
            reduction: 0,
            resolution: DynamicResolution::default(),
            limited_game_frame: 0,
            screen_changed: true,
            unchanged_vblanks: 0,
            presented_layouts: [None; 2],
        }
    }
    /// For the threads that must not wait for the GPU.
    pub fn figures(&self) -> Arc<FrameFigures> {
        self.figures.clone()
    }

    pub fn resize(&mut self, display: Display, width: u32, height: u32, settings: &Settings) {
        self.layouts[display as usize] =
            Some(FramebufferLayout::from_settings(display, width, height, self.portrait, settings));
    }
    /// The settings or `portrait` changed: lays out the windows anew at their size.
    pub fn update_layouts(&mut self, settings: &Settings) {
        for display in [Display::Primary, Display::Secondary] {
            if let Some(FramebufferLayout { width, height, .. }) = self.layouts[display as usize] {
                self.resize(display, width, height, settings);
            }
        }
    }
    /// New settings are in force.
    pub fn apply_settings(&mut self, settings: &Settings) {
        self.update_layouts(settings);
        self.requests.background = true;
        self.requests.shaders = true;
    }

    /// Asks for a picture of the next frame. While another one is pending this one is dropped, and `done` with it.
    pub fn request_screenshot(&mut self, layout: FramebufferLayout, done: Box<dyn FnOnce(Screenshot) + Send>) {
        if self.requests.screenshot.is_some() {
            log::error!(target: "Render", "A screenshot is already requested or in progress, ignoring the request");
            return;
        }
        self.requests.screenshot = Some(ScreenshotRequest { layout, done });
    }

    /// The scale of the settings.
    fn asked_scale(&self, settings: &Settings) -> ResolutionScale {
        if settings.graphics_api == GraphicsApi::Software {
            // Always draws at the console's resolution.
            return ResolutionScale::ONE;
        }
        match settings.resolution_factor {
            0.0 => self.layouts[0].map_or(ResolutionScale::ONE, |layout| layout.scaling_ratio()),
            factor => ResolutionScale::from_factor(factor),
        }
    }
    /// The scale that is drawn at: that of the settings, or a lower one while the GPU cannot keep up with it.
    pub fn resolution_scale(&self, settings: &Settings) -> ResolutionScale {
        self.lowered(self.asked_scale(settings))
    }
    fn lowered(&self, asked: ResolutionScale) -> ResolutionScale {
        DynamicResolution::reduced(asked, self.reduction.min(DynamicResolution::most_reduction(asked)))
    }
    /// The scale the bottom screen is drawn at: one of its own where the settings ask for that, else that of the top
    /// screen. What it applies to is found by the rasterizer cache.
    pub fn bottom_resolution_scale(&self, settings: &Settings) -> ResolutionScale {
        // Only the Vulkan rasterizer tells the screens apart.
        if settings.graphics_api != GraphicsApi::Vulkan {
            return self.resolution_scale(settings);
        }
        if PROFILING && let Some(scale) = measured_bottom_scale(diagnostics::property("debug.azahar.bottom_scale")) {
            return scale;
        }
        // Dynamic resolution lowers and raises both screens. A scale of its own stays as it is set.
        match settings.bottom_resolution_factor {
            own if own >= 1.0 => ResolutionScale::from_factor(own),
            _ => self.resolution_scale(settings),
        }
    }

    /// Something that shows on a screen changed: a buffer swap, a write into a buffer on display, a display register.
    pub fn note_screen_changed(&mut self) {
        self.screen_changed = true;
    }
    /// Whether the image of this VBlank can differ from the last one. Once per VBlank.
    ///
    /// The image of the last VBlank again would be composed and queued for nothing, and in the queue it gets in the way of
    /// those that differ: it delays the next one or takes the place of the one before.
    pub fn should_present(&mut self) -> bool {
        let screen_changed = std::mem::take(&mut self.screen_changed);
        self.unchanged_vblanks = if screen_changed { 0 } else { self.unchanged_vblanks.saturating_add(1) };
        let layout_changed = self.layouts != self.presented_layouts;
        self.presented_layouts = self.layouts;

        let present =
            screen_changed || layout_changed || self.requests.any() || self.unchanged_vblanks >= MAX_UNCHANGED_VBLANKS;
        self.presented += u64::from(present);
        present
    }

    /// Lets the GPU be at most one frame of the game behind, if the settings or the renderer (`always`) want that. Below
    /// 60 FPS a frame of the game spans several VBlanks, and its work may still run while the next one is emulated.
    ///
    /// `wait` waits for the work of the frame before the last one.
    pub fn wait_for_gpu(&mut self, game_frames: u64, always: bool, settings: &Settings, wait: impl FnOnce()) {
        if game_frames == self.limited_game_frame {
            return;
        }
        self.limited_game_frame = game_frames;
        if settings.use_limit_frames_ahead_of_gpu || always {
            let _trace = trace("LimitFramesAheadOfGpu");
            let _hitch = gpu_behind();
            let start = Instant::now();
            wait();
            self.resolution.note_gpu_wait(start.elapsed());
        }
    }

    /// Whether anything needs the time of the GPU that [`Self::govern_resolution`] takes.
    pub fn wants_gpu_time(&self, settings: &Settings) -> bool {
        settings.dynamic_resolution
            || settings.simulate_3ds_gpu_timings
            || self.figures.gpu_time_wanted.load(Relaxed)
            || hitches_are_tracked()
    }
    /// Once per VBlank: follows how busy the host's GPU is and, with dynamic resolution, lowers the scale while the GPU
    /// holds the emulation back and raises it again when there is room.
    ///
    /// `busy` is the time that the GPU worked since the last call. `None` if it is not known or not wanted.
    pub fn govern_resolution(
        &mut self,
        now: Instant,
        busy: Option<Duration>,
        times: &EmulationTimes,
        settings: &Settings,
    ) {
        let figures = &self.figures;
        figures.last_gpu_ns.store(busy.unwrap_or_default().as_nanos() as u64, Relaxed);
        let Some(busy) = busy else {
            self.reduction = 0;
            self.resolution.close_window();
            figures.model_costs_frames.store(false, Relaxed);
            return;
        };

        let speed_limit = settings.frame_limit / 100.0;
        let Some(load) = self.resolution.vblank(now, busy, times.work, times.emulated, times.game_frames, speed_limit)
        else {
            return;
        };
        let asked = self.asked_scale(settings);
        let model_costs_frames = figures.modelled_gpu_costs_frames();
        let decision = self.resolution.evaluate(
            &load,
            &Governor {
                asked,
                reduction: self.reduction,
                governs: settings.dynamic_resolution,
                models: settings.simulate_3ds_gpu_timings,
                model_costs_frames,
                speed_limit,
            },
        );

        let percent = |part: f32| part * 100.0;
        if decision.model_changed {
            figures.model_costs_frames.store(decision.model_costs_frames, Relaxed);
            log::info!(
                target: "Render",
                "Host GPU {:.0}% busy with {:.2} frames of the game a VBlank{}: the model of the console's GPU time {}",
                percent(load.load),
                load.frame_rate,
                if load.behind { ", the emulation behind" } else { "" },
                if model_costs_frames {
                    "is kept from costing the game VBlanks from now on"
                } else {
                    "sets the game's pace from now on"
                }
            );
        } else if !settings.simulate_3ds_gpu_timings {
            figures.model_costs_frames.store(false, Relaxed);
        }

        // With the scale that this window was drawn at.
        self.host_gpu = Some(HostGpu {
            load: load.load,
            waited: load.waited,
            scale: self.lowered(asked).factor(),
            asked_scale: asked.factor(),
        });
        self.reduction = decision.reduction;
        let scale = self.lowered(asked);
        match decision.change {
            None => {}
            Some(ScaleChange::Lowered) => log::info!(
                target: "Render",
                "Resolution scale lowered to {scale}x of {asked}x: the GPU was at work {:.0}% of the time and the \
                 emulation waited for it {:.0}%",
                percent(load.load),
                percent(load.waited)
            ),
            Some(change) => log::info!(
                target: "Render",
                "Resolution scale raised to {scale}x of {asked}x ({}): the GPU was at work {:.0}% of the time",
                if change == ScaleChange::RaisedRoom { "room for it" } else { "as a try" },
                percent(load.load)
            ),
        }
    }

    /// The frame of this VBlank is over.
    pub fn end_frame(&mut self, vblank: u64) {
        self.vblanks = vblank + 1;
    }
}

/// For measuring: `debug.azahar.bottom_scale`, the scale in quarters (16 is 4x), comes before the setting. Nothing or 0
/// leaves it to the setting.
fn measured_bottom_scale(property: Option<String>) -> Option<ResolutionScale> {
    let steps = u32::try_from(diagnostics::leading_number(&property?, 10)).ok()?;
    (ResolutionScale::STEPS..=18 * ResolutionScale::STEPS).contains(&steps).then(|| ResolutionScale::from_steps(steps))
}

// The tests of this crate must not depend on another unit's stubs.
fn hitches_are_tracked() -> bool {
    cfg!(not(test)) && is_enabled()
}
fn gpu_behind() -> Option<HitchScope> {
    cfg!(not(test)).then(|| hitch_scope(Category::GpuBehind, ScopeMode::Absorb))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::settings::LayoutOption;

    const VBLANK: Duration = Duration::from_micros(16_715);

    fn at_scale(resolution_factor: f32) -> Settings {
        Settings { resolution_factor, ..Settings::default() }
    }
    fn whole(factor: u32) -> ResolutionScale {
        ResolutionScale::whole(factor)
    }

    #[test]
    fn unchanged_images_are_left_out_for_five_vblanks() {
        let settings = Settings::default();
        let mut state = FrameState::new(&settings);
        state.resize(Display::Primary, 1920, 1080, &settings);
        let next = |state: &mut FrameState, count: usize| -> Vec<bool> {
            (0..count).map(|_| state.should_present()).collect()
        };
        let pause = [true, false, false, false, false, false, true, true];
        assert_eq!(next(&mut state, 8), pause);
        state.note_screen_changed();
        state.note_screen_changed();
        assert_eq!(next(&mut state, 8), pause);
        assert_eq!(state.presented, 6);

        // A window of another size, a second one, and a request count, but do not start the count anew.
        state.note_screen_changed();
        next(&mut state, 1);
        state.resize(Display::Primary, 1080, 1920, &settings);
        assert_eq!(next(&mut state, 2), [true, false]);
        state.resize(Display::Secondary, 640, 480, &settings);
        assert_eq!(next(&mut state, 2), [true, false]);
        // The same layout again does not.
        state.resize(Display::Secondary, 640, 480, &settings);
        assert_eq!(next(&mut state, 2), [false, true]);

        state.note_screen_changed();
        next(&mut state, 1);
        state.apply_settings(&settings);
        assert!(state.requests.background && state.requests.shaders);
        // Until the renderer has taken them.
        assert_eq!(next(&mut state, 2), [true, true]);
        state.requests = FrameRequests::default();
        assert_eq!(next(&mut state, 1), [false]);
    }

    #[test]
    fn one_screenshot_at_a_time() {
        let settings = Settings::default();
        let mut state = FrameState::new(&settings);
        let layout = FramebufferLayout::from_scale(1, false, false, &settings);
        let (send, shots) = std::sync::mpsc::channel();
        for width in [1, 2] {
            let send = send.clone();
            let done = move |shot: Screenshot| send.send(shot.width + width).unwrap();
            state.request_screenshot(layout, Box::new(done));
        }
        drop(send);
        assert!(state.should_present() && state.should_present());
        let request = state.requests.screenshot.take().unwrap();
        (request.done)(Screenshot { width: 400, ..Screenshot::default() });
        assert_eq!(shots.iter().collect::<Vec<_>>(), [401]);
        assert!(!state.should_present());
    }

    #[test]
    fn layouts_follow_settings_and_orientation() {
        let settings = Settings::default();
        let mut state = FrameState::new(&settings);
        state.resize(Display::Primary, 1080, 1920, &settings);
        assert_eq!(state.layouts[1], None);
        let single = Settings { layout_option: LayoutOption::SingleScreen, ..Settings::default() };
        state.apply_settings(&single);
        let expected =
            |portrait| Some(FramebufferLayout::from_settings(Display::Primary, 1080, 1920, portrait, &single));
        assert_eq!(state.layouts, [expected(false), None]);
        state.portrait = true;
        state.update_layouts(&single);
        assert_eq!(state.layouts, [expected(true), None]);
        assert_ne!(expected(true), expected(false));
    }

    #[test]
    fn scales_of_the_settings() {
        let mut state = FrameState::new(&Settings::default());
        assert_eq!(state.resolution_scale(&at_scale(1.5)), ResolutionScale::from_steps(6));
        // By the window: 1080 lines for two screens.
        assert_eq!(state.resolution_scale(&at_scale(0.0)), ResolutionScale::ONE);
        state.resize(Display::Primary, 1920, 1080, &at_scale(0.0));
        assert_eq!(state.resolution_scale(&at_scale(0.0)), state.layouts[0].unwrap().scaling_ratio());
        assert!(state.resolution_scale(&at_scale(0.0)) > ResolutionScale::ONE);

        let bottom = |bottom_resolution_factor, graphics_api| {
            let settings = Settings { bottom_resolution_factor, graphics_api, ..at_scale(4.0) };
            state.bottom_resolution_scale(&settings)
        };
        assert_eq!(bottom(0.0, GraphicsApi::Vulkan), whole(4));
        assert_eq!(bottom(2.25, GraphicsApi::Vulkan), ResolutionScale::from_steps(9));
        assert_eq!(bottom(2.25, GraphicsApi::Software), ResolutionScale::ONE);

        let measured = |text: &str| measured_bottom_scale(Some(text.into()));
        assert_eq!((measured("16"), measured(" 72x")), (Some(whole(4)), Some(whole(18))));
        assert_eq!([measured("0"), measured("3"), measured("73"), measured("-1"), measured("")], [None; 5]);
    }

    /// Plays windows of 30 VBlanks at 60 Hz in which the GPU is busy and waited for that long in each VBlank.
    struct Game {
        state: FrameState,
        settings: Settings,
        now: Instant,
        times: EmulationTimes,
    }
    impl Game {
        fn new(settings: Settings) -> Self {
            let state = FrameState::new(&settings);
            let times = EmulationTimes { emulated: VBLANK, work: VBLANK, game_frames: 0 };
            Self { state, settings, now: Instant::now(), times }
        }
        fn vblank(&mut self, busy: Option<Duration>) {
            self.now += VBLANK;
            self.times.game_frames += 1;
            self.state.govern_resolution(self.now, busy, &self.times, &self.settings);
        }
        fn windows(&mut self, count: u32, busy_ms: u64, waited_ms: u64, work_ms: u64) {
            self.times.work = Duration::from_millis(work_ms);
            for _ in 0..count * DynamicResolution::LOAD_WINDOW {
                self.state.resolution.note_gpu_wait(Duration::from_millis(waited_ms));
                self.vblank(Some(Duration::from_millis(busy_ms)));
            }
        }
        fn scale(&self) -> ResolutionScale {
            self.state.resolution_scale(&self.settings)
        }
    }

    #[test]
    fn the_scale_goes_down_with_the_gpu_and_up_again() {
        let mut game = Game::new(Settings { dynamic_resolution: true, ..at_scale(4.0) });
        assert!(game.state.wants_gpu_time(&game.settings) && !game.state.wants_gpu_time(&at_scale(4.0)));
        // Opens the first window.
        game.vblank(Some(Duration::ZERO));
        game.windows(2, 16, 4, 20);
        assert_eq!(game.scale(), whole(4));
        game.windows(1, 16, 4, 20);
        assert_eq!(game.scale(), whole(3));
        // The figures are of the window before the change.
        let shown = game.state.host_gpu.unwrap();
        assert_eq!((shown.scale, shown.asked_scale), (4.0, 4.0));
        assert!((shown.load - 16.0 / 16.715).abs() < 1e-3 && (shown.waited - 4.0 / 16.715).abs() < 1e-3);
        assert_eq!(game.state.figures().last_gpu_time(), Duration::from_millis(16));
        // Never below half of what was asked for.
        game.windows(20, 16, 4, 20);
        assert_eq!(game.scale(), whole(2));
        assert_eq!(game.state.host_gpu.unwrap().scale, 2.0);
        // Another setting has other bounds: 2x is not lowered. The bottom screen follows, unless it has a scale.
        assert_eq!(game.state.resolution_scale(&at_scale(2.0)), whole(2));
        assert_eq!(game.state.bottom_resolution_scale(&game.settings), whole(2));
        let own = Settings { bottom_resolution_factor: 4.0, ..game.settings.clone() };
        assert_eq!(game.state.bottom_resolution_scale(&own), whole(4));

        game.windows(30, 4, 0, 10);
        assert_eq!(game.scale(), whole(4));

        // Without the time of the GPU nothing is lowered.
        game.windows(10, 16, 4, 20);
        assert!(game.scale() < whole(4));
        game.vblank(None);
        assert_eq!((game.scale(), game.state.figures().last_gpu_time()), (whole(4), Duration::ZERO));
    }

    #[test]
    fn the_model_costs_frames_only_while_the_host_is_full() {
        let mut game = Game::new(Settings { simulate_3ds_gpu_timings: true, ..at_scale(4.0) });
        let figures = game.state.figures();
        game.vblank(Some(Duration::ZERO));
        game.windows(1, 16, 0, 10);
        assert!(!figures.modelled_gpu_costs_frames());
        game.windows(1, 16, 0, 10);
        assert!(figures.modelled_gpu_costs_frames());
        // It does not lower the scale.
        assert_eq!(game.scale(), whole(4));
        game.windows(2, 4, 0, 10);
        assert!(!figures.modelled_gpu_costs_frames());
        game.windows(2, 16, 0, 10);
        assert!(figures.modelled_gpu_costs_frames());
        game.settings.simulate_3ds_gpu_timings = false;
        game.windows(1, 16, 0, 10);
        assert!(!figures.modelled_gpu_costs_frames());

        assert!(!game.state.wants_gpu_time(&game.settings));
        figures.want_gpu_time(true);
        assert!(game.state.wants_gpu_time(&game.settings));
    }

    #[test]
    fn waits_once_per_frame_of_the_game() {
        let mut settings = Settings::default();
        let mut state = FrameState::new(&settings);
        let mut waits = 0;
        // A game at 30 FPS.
        for vblank in 0..8 {
            state.wait_for_gpu(vblank / 2, true, &settings, || waits += 1);
            state.end_frame(vblank);
        }
        assert_eq!((waits, state.vblanks), (3, 8));
        state.wait_for_gpu(4, false, &settings, || waits += 1);
        assert_eq!(waits, 3);
        settings.use_limit_frames_ahead_of_gpu = true;
        // That frame has had its turn.
        state.wait_for_gpu(4, false, &settings, || waits += 1);
        state.wait_for_gpu(5, false, &settings, || waits += 1);
        assert_eq!(waits, 4);
    }
}
