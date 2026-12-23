//! `ctr-runtime`: Standalone Calamansi Native 3DS AOT + Vulkan 1.3 + Dual-Screen + AAudio runtime.

pub mod audio;
pub mod awakening;
pub mod build_identity;
pub mod builder;
pub mod capture;
pub mod cheat_list;
pub mod console_files;
pub mod content;
pub mod driver;
pub mod framegen;
pub mod gates;
pub mod motion;
mod object_cache;
pub mod one_screen;
pub mod options;
pub mod pacing;
pub mod performance;
pub mod player;
pub mod precompile;
mod presentation;
pub mod profiles;
pub mod pokemon60;
pub mod recall;
mod recall_pages;
pub mod run_inputs;
pub mod screens;
pub mod states;
pub mod title_code;
pub mod title_host;
pub mod toolchain;
pub mod warmup;
pub mod wireless;

use crate::audio::{AudioEngine, AudioTelemetry};
use crate::builder::{load_build_manifest, BuildManifest};
use crate::framegen::{FrameGenStats, FrameGeneration};
use crate::gates::{apply_profile_env, ResolvedProfileEnv, ResolvedSwitch};
use crate::one_screen::OneScreen;
use crate::performance::{PerfStats, Performance};
pub use crate::presentation::clear_shader_cache;
use crate::presentation::{cpu_pixels, rebuild, CpuImage, Repeats};
use crate::profiles::profile_for_title;
use crate::run_inputs::RunInputs;
use crate::states::StateFiles;
use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::Instant;
use zakuro_common::Screen;
pub use zakuro_core::services::hid::MotionSample;
use zakuro_core::services::hid::{InputState, PadState};
use zakuro_core::{Config, FrameOutcome, System};
use zakuro_gpu::backend::vulkan::VulkanPresenter;
use zakuro_gpu::backend::{Edges, PresentError, Presenter, Scaling, ScreenFilter, ScreenImage, StereoMode};

/// The game's native code is missing or not for this version: building the game again helps.
#[derive(Debug)]
pub struct NeedsBuild(pub String);

impl std::fmt::Display for NeedsBuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NeedsBuild {}

/// An Android window a screen is presented to. Whoever attached it keeps it alive until it is detached.
type AndroidWindow = (*mut c_void, u32, u32);

#[derive(Debug, Clone, Copy, Default)]
pub struct CtrInputState {
    pub buttons_mask: u32,
    pub stick_x: f32,
    pub stick_y: f32,
    pub cstick_x: f32,
    pub cstick_y: f32,
    pub touch_pressed: bool,
    pub touch_x: u16,
    pub touch_y: u16,
    pub tilt_x: f32,
    pub tilt_y: f32,
    /// the handheld's own sensors, instead of the tilt
    pub motion: Option<MotionSample>,
}

#[derive(Debug, Clone, Serialize)]
pub struct KeyboardPrompt {
    pub hint: String,
    pub text: String,
    pub max_length: usize,
    pub buttons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeStats {
    pub title_id_hex: String,
    pub title_name: String,
    pub res_scale: u32,
    pub swap_screens: bool,
    pub dual_screen: bool,
    /// the game's own pictures a second, not the presents
    pub fps: f32,
    pub present_fps: f32,
    /// 100 at the console's speed
    pub speed_pct: f32,
    pub frame_ms: f32,
    pub emu_ms: f32,
    pub present_ms: f32,
    pub frame_count: u64,
    pub aot_ratio_pct: f64,
    pub aot_insns: u64,
    pub fallback_insns: u64,
    pub translated_shaders: usize,
    pub pipelines_cached: usize,
    pub gpu_direct: bool,
    pub audio: AudioTelemetry,
    pub backend_label: String,
    pub profile_baseline: u32,
    pub max_epoch: u32,
    pub frame_pace: String,
    pub bg_pause: bool,
    pub perf: PerfStats,
    pub frame_generation: FrameGenStats,
    pub active_switches: Vec<ResolvedSwitch>,
    /// Why the driver the player picked is not the one drawing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver_warning: Option<String>,
    /// How many messages Recall Fate has had for the player, and the last one.
    pub recall_messages: u32,
    pub recall_message: String,
}

/// Active Play session for an AOT-recompiled 3DS title.
pub struct NativeTitleSession {
    pub manifest: BuildManifest,
    pub build_dir: PathBuf,
    pub data_dir: PathBuf,
    pub system: System,
    pub presenter: Option<VulkanPresenter>,
    pub audio: AudioEngine,
    pub res_scale: u32,
    pub swap_screens: bool,
    one_screen: OneScreen,
    /// the bottom screen's pixel the player touches
    touch: Option<(u16, u16)>,
    pub custom_driver: Option<PathBuf>,
    pub resolved_env: ResolvedProfileEnv,
    pub perf: Performance,
    pub screens: screens::Screens,
    filter: ScreenFilter,
    /// the right eye's picture is drawn even while nothing shows it (`ZAKURO_RIGHT_EYE`)
    right_eye_always: bool,
    frame_generation: FrameGeneration,
    seat: wireless::Seat,
    frame_count: u64,
    last_frame_ms: f32,
    last_emu_ms: f32,
    last_present_ms: f32,
    backend_label: String,
    windows: [Option<AndroidWindow>; 2],
    /// surfaces made again for each of the windows after present errors
    rebuilds: [u32; 2],
    second_failed: bool,
    failure: Option<String>,
    short_vsync: bool,
    repeats: Repeats,
    /// the pixels the presenter holds of the screens the CPU read
    cpu_images: [Option<CpuImage>; 3],
    /// the pictures of the last present, when both came straight from the GPU
    last_pictures: Option<[Option<(u64, [u32; 4], u64)>; 3]>,
    run_inputs: RunInputs,
    recall: Option<recall::Recall>,
    held_at_recall: recall::Held,
    recall_messages: u32,
    recall_message: String,
}

// SAFETY: Session is accessed exclusively under a mutex from the game thread / JNI surface lifecycle.
unsafe impl Send for NativeTitleSession {}

impl NativeTitleSession {
    /// Launch a built title. If `primary_window` is non-null, immediately initializes the shared
    /// Vulkan 1.3 presenter + hardware renderer for zero-copy GPU-to-swapchain presentation and
    /// pre-warms extracted vertex shaders before frame 1.
    #[allow(clippy::too_many_arguments)]
    pub fn launch(
        build_dir: &Path,
        data_dir: &Path,
        custom_driver: Option<&Path>,
        res_scale: u32,
        swap_screens: bool,
        primary_window: *mut c_void,
        primary_w: u32,
        primary_h: u32,
    ) -> Result<Self> {
        let manifest = load_build_manifest(build_dir).map_err(|e| NeedsBuild(format!("{e:#}")))?;
        let laid = content::laid(data_dir, manifest.info.title_id)?;
        // a Download Play program that was not prepared: wireless.rs says so, and it runs interpreted
        let unbuilt = manifest.library_path.is_empty();
        if !unbuilt {
            manifest.check_sources(laid.update.as_deref(), data_dir).map_err(|e| NeedsBuild(format!("{e:#}")))?;
        }
        let scale = res_scale.clamp(1, 8);

        // Resolve per-game profile switches & baseline epoch gates (never blindly apply new defaults to untested titles)
        let active_profile =
            profile_for_title(manifest.info.title_id).or_else(|| manifest.profile.clone());
        let cache_path = precompile::pipeline_cache_path(build_dir);
        let mut resolved_env = apply_profile_env(
            &manifest.info.title_id_hex,
            active_profile.as_ref(),
            data_dir,
            &cache_path,
            custom_driver,
        );
        // The switch does nothing in a library built without native 60, so it isn't shown either
        if !pokemon60::built_in(manifest.info.title_id, manifest.sources.build()) {
            if let Some((key, _)) = pokemon60::native60_switch(manifest.info.title_id) {
                resolved_env.active_switches.retain(|switch| switch.key != key);
            }
        }

        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("create data dir {}", data_dir.display()))?;
        // The app brings in another emulator's save before this, under its save lock (SaveTransfer.kt).
        let save_dir = data_dir.join(format!("user/savedata/{:016X}", manifest.info.title_id));
        std::fs::create_dir_all(&save_dir)
            .with_context(|| format!("create save dir {}", save_dir.display()))?;
        StateFiles::new(data_dir, manifest.info.title_id).recover();

        let short_vsync = std::env::var("CALAMANSI_SHORT_VSYNC").is_ok_and(|v| v == "1");

        // Create shared Vulkan 1.3 presenter if primary ANativeWindow is already available
        let presenter = if !primary_window.is_null() && primary_w > 0 && primary_h > 0 {
            let mut p = VulkanPresenter::from_android_window(primary_window, (primary_w, primary_h))
                .map_err(|e| anyhow!("Vulkan presenter init failed: {e}"))?;
            p.set_short_queue(short_vsync);
            Some(p)
        } else {
            None
        };

        let shared_device = presenter.as_ref().and_then(|p| p.shared_device());

        let lib_path = PathBuf::from(&manifest.library_path);
        let recompiled = lib_path.is_file().then_some(lib_path);
        // interpreted, a game crawls and looks broken, so only a developer may ask for it
        if recompiled.is_none() && !unbuilt && std::env::var("CALAMANSI_INTERPRET").map_or(true, |v| v != "1") {
            return Err(NeedsBuild(format!("The game's native code is missing ({}).", manifest.library_path)).into());
        }

        let switched = |key: &str, value: &str| {
            resolved_env.active_switches.iter().any(|s| s.key == key && s.value == value)
        };
        let use_hw = !switched("ZAKURO_RASTERIZER", "software");
        let (run_inputs, clock) = RunInputs::from_env(data_dir);
        let options = options::take_next_launch();
        let mut config = Config {
            clock,
            // a library this engine can't run stops the launch with why (loader::load),
            // rather than the whole game crawling in the interpreter
            require_recompiled: recompiled.is_some(),
            recompiled,
            find_recompiled: false,
            data_dir: Some(data_dir.to_path_buf()),
            hardware_renderer: use_hw,
            texture_packs: active_profile.as_ref().map_or(true, |p| p.default_texture_packs),
            resolution: scale,
            device: if use_hw { shared_device } else { None },
            request_wait_idle: !switched("ZAKURO_REQUEST_WAIT", "0"),
            update: laid.update.clone(),
            dlc: laid.dlc.clone(),
            ..Config::default()
        };
        options.apply(&mut config, manifest.info.title_id, data_dir, &laid, active_profile.as_ref(), &resolved_env);

        wireless::configure(&mut config, manifest.info.title_id, Path::new(&manifest.dump_path));

        let mut system = zakuro_core::loader::load(&manifest.dump_path, config)
            .map_err(|e| match e {
                zakuro_core::loader::LoadError::NativeLibrary(_) => anyhow!(NeedsBuild(e.to_string())),
                e => anyhow!("load title {}: {e}", manifest.dump_path),
            })?;
        if use_hw && !system.gpu.draws_on_gpu() {
            // in software the game would run at a few frames a second
            let driver = custom_driver.and_then(Path::file_name).map_or_else(
                || "the system's Vulkan driver".to_owned(),
                |name| format!("the Vulkan driver {}", name.to_string_lossy()),
            );
            return Err(anyhow!("The GPU renderer could not start on {driver}. Calamansi Native needs a driver for Vulkan 1.3; choose another one in the launcher."));
        }
        capture::attach(&mut system);
        let seat = wireless::Seat::take(&mut system, &manifest.info.app_title);

        // The game's handwritten overrides get what they call here, before any of its code runs
        awakening::launch(data_dir, manifest.info.title_id);
        let mut bound = 0;
        if system.recompiled.is_some() {
            match title_host::bind(Path::new(&manifest.library_path)) {
                Ok(0) => {}
                Ok(count) => {
                    bound = count;
                    log::info!("{bound} functions given to the game's overrides");
                }
                Err(error) => log::warn!("the game's overrides get no functions, {error}"),
            }
        }
        // a build without the overrides has no menu to go back from, so nothing is kept for it
        let recall = (bound > 0 && awakening::is_on(data_dir, manifest.info.title_id, awakening::Extra::NagasTear))
            .then(|| recall::Recall::new(manifest.info.title_id, &system))
            .flatten();

        options.apply_loaded(&mut system);

        // Only a 3D mode shows the right eye (`apply_screens`)
        let right_eye_always = !switched("ZAKURO_RIGHT_EYE", "0");
        system.gpu.right_eye_shown = right_eye_always;

        // Pre-warm all extracted GARC/BCH/DVLB vertex shaders BEFORE frame 1 (zero shader stutter!)
        let vertex_dir = PathBuf::from(&manifest.vertex_dir);
        let prewarmed = if vertex_dir.is_dir() {
            system.gpu.prewarm_vertex_shaders(&vertex_dir)
        } else {
            0
        };

        let backend_label = if system.gpu.shows_directly() {
            format!("Vulkan 1.3 Direct ({scale}x, {prewarmed} VS pre-warmed)")
        } else if system.gpu.draws_on_gpu() {
            format!("Vulkan 1.3 ({scale}x, {prewarmed} VS pre-warmed)")
        } else {
            "Software Fallback".to_owned()
        };
        log::info!(
            "Launched {} ({}) — {} — recompiled={}",
            manifest.info.app_title,
            manifest.info.title_id_hex,
            backend_label,
            system.recompiled.is_some()
        );

        let audio = AudioEngine::start(switched("CALAMANSI_AUDIO_QUEUE", "1"));
        let mut session = Self {
            manifest,
            build_dir: build_dir.to_path_buf(),
            data_dir: data_dir.to_path_buf(),
            system,
            presenter,
            audio,
            res_scale: scale,
            swap_screens,
            one_screen: OneScreen::default(),
            touch: None,
            custom_driver: custom_driver.map(Path::to_path_buf),
            repeats: Repeats::from_switch(
                resolved_env.active_switches.iter().find(|s| s.key == "CALAMANSI_SKIP_REPEATS").map_or("", |s| &s.value),
            ),
            perf: Performance::new(&resolved_env),
            resolved_env,
            screens: screens::Screens::default(),
            filter: ScreenFilter::default(),
            right_eye_always,
            frame_generation: FrameGeneration::default(),
            seat,
            frame_count: 0,
            last_frame_ms: 0.0,
            last_emu_ms: 0.0,
            last_present_ms: 0.0,
            backend_label,
            windows: [
                (!primary_window.is_null() && primary_w > 0 && primary_h > 0).then_some((primary_window, primary_w, primary_h)),
                None,
            ],
            rebuilds: [0; 2],
            second_failed: false,
            failure: None,
            short_vsync,
            cpu_images: [None, None, None],
            last_pictures: None,
            run_inputs,
            recall,
            held_at_recall: recall::Held::default(),
            recall_messages: 0,
            recall_message: String::new(),
        };
        session.apply_screens();
        Ok(session)
    }

    /// Attach or detach Android `ANativeWindow*` (`slot`: 0 = primary top, 1 = secondary bottom).
    pub fn set_android_surface(
        &mut self,
        slot: usize,
        native_window: *mut c_void,
        width: u32,
        height: u32,
    ) -> Result<()> {
        let window = (!native_window.is_null() && width > 0 && height > 0).then_some((native_window, width, height));
        self.windows[slot] = window;
        self.rebuilds[slot] = 0;
        let attached = self.attach_window(slot, native_window, width, height);
        self.apply_screens();
        if let (Some(_), Err(error)) = (window, &attached) {
            match slot {
                0 => self.lost_main(format!("The picture could not be shown: {error}")),
                _ => self.second_failed = true,
            }
        }
        attached
    }

    /// The next present shows both screens again, whatever the last one did.
    fn forget_presented(&mut self) {
        self.cpu_images = [None, None, None];
        self.last_pictures = None;
    }

    fn attach_window(&mut self, slot: usize, native_window: *mut c_void, width: u32, height: u32) -> Result<()> {
        if slot == 0 {
            self.perf.surface_changed();
            if let Some(p) = self.presenter.as_mut() {
                p.replace_android_window(native_window, (width, height))
                    .map_err(|e| anyhow!("replace primary surface: {e}"))?;
            } else if !native_window.is_null() && width > 0 && height > 0 {
                let mut p = VulkanPresenter::from_android_window(native_window, (width, height))
                    .map_err(|e| anyhow!("init primary surface: {e}"))?;
                p.set_short_queue(self.short_vsync);
                if let Some(dev) = p.shared_device().filter(|_| self.system.config.hardware_renderer) {
                    self.system.config.device = Some(dev.clone());
                    if self.system.gpu.draws_on_gpu() {
                        self.restart_renderer(self.res_scale);
                    } else if let Err(error) = self.system.gpu.enable_hardware_renderer(
                        self.res_scale,
                        Some(dev),
                        Some(self.manifest.info.title_id),
                    ) {
                        return Err(anyhow!("the GPU renderer could not start: {error}"));
                    } else {
                        self.prewarm();
                    }
                    self.backend_label = format!("Vulkan 1.3 Direct ({}x)", self.res_scale);
                }
                if let Some((window, w, h)) = self.windows[1] {
                    if let Err(error) = p.set_second_android_window(window, (w, h)) {
                        log::warn!("second display: {error}");
                        self.second_failed = true;
                    }
                }
                self.presenter = Some(p);
            }
        } else if slot == 1 {
            if let Some(p) = self.presenter.as_mut() {
                p.set_second_android_window(native_window, (width, height))
                    .map_err(|e| anyhow!("set secondary surface: {e}"))?;
            }
        }
        Ok(())
    }

    /// Draw at another internal resolution from now on, with the game running on.
    pub fn set_resolution_scale(&mut self, scale: u32) {
        let clamped = scale.clamp(1, 8);
        if clamped != self.system.gpu.scale() {
            self.restart_renderer(clamped);
            options::follow_resolution(&mut self.system);
        }
    }

    /// Draw the bottom screen at half the resolution where that is 2x or 4x, from now on.
    pub fn set_half_res_bottom(&mut self, on: bool) {
        if on == self.system.config.half_res_bottom {
            return;
        }
        self.system.config.half_res_bottom = on;
        if self.frame_count == 0 {
            // nothing is drawn yet, so nothing has to be made again
            self.system.gpu.set_half_res_bottom(on);
        } else {
            self.restart_renderer(self.system.gpu.scale());
        }
    }

    /// Start the hardware renderer again at `scale` on the presenter's device, its surfaces made again from memory.
    fn restart_renderer(&mut self, scale: u32) {
        self.forget_presented();
        let half_bottom = self.system.config.half_res_bottom;
        match self.system.set_resolution(scale, half_bottom) {
            Ok(name) => log::info!("drawing on {name}"),
            Err(error) => log::warn!("{error}"),
        }
        self.res_scale = self.system.gpu.scale();
        self.prewarm();
    }

    fn prewarm(&mut self) -> usize {
        let vertex_dir = PathBuf::from(&self.manifest.vertex_dir);
        if vertex_dir.is_dir() {
            self.system.gpu.prewarm_vertex_shaders(&vertex_dir)
        } else {
            0
        }
    }

    pub fn set_swap_screens(&mut self, swap: bool) {
        self.swap_screens = swap;
        self.apply_screens();
    }

    /// See `screen_filter` and `model_samples`.
    pub fn set_anti_aliasing(&mut self, mode: u32) {
        self.filter = screen_filter(mode);
        zakuro_gpu::set_multisampling(model_samples(mode));
        if self.system.gpu.multisampling_changed() {
            self.restart_renderer(self.system.gpu.scale());
        }
        self.apply_screens();
    }

    /// Check if the 3DS game opened the software keyboard (e.g. Pokemon Trainer Name entry).
    pub fn keyboard_prompt(&self) -> Option<KeyboardPrompt> {
        self.system.keyboard_request().map(|req| KeyboardPrompt {
            hint: req.hint.clone(),
            text: req.text.clone(),
            max_length: req.max_length,
            buttons: req.buttons.clone(),
        })
    }

    /// Submit the user's software keyboard response back to the game. False, with the keyboard still open,
    /// when its last button, which confirms, does not take that text.
    pub fn answer_keyboard(&mut self, text: &str, button: usize) -> bool {
        let refused = self
            .system
            .keyboard_request()
            .is_some_and(|request| button + 1 >= request.buttons.len() && !request.accepts(text));
        if !refused {
            self.system.answer_keyboard(text, button);
        }
        !refused
    }

    /// Whether the game gets the gyroscope as it reads (epoch 6) or, as before, a tilt made from gravity.
    pub fn device_motion(&self) -> bool {
        let switches = &self.resolved_env.active_switches;
        switches.iter().any(|s| s.key == "CALAMANSI_DEVICE_MOTION" && s.value != "0")
    }

    /// Where the bottom screen is drawn, for a cursor over it: the display slot, then left, top, width and height.
    pub fn bottom_place(&self) -> Option<(usize, [f32; 4])> {
        let (slot, place) = self.presenter.as_ref()?.bottom_place()?;
        Some((slot, [place.x, place.y, place.width, place.height]))
    }

    /// Step one full 3DS frame (~60 Hz VBlank), push stereo PCM to AAudio, and present zero-copy
    /// to both Android Vulkan swapchains.
    pub fn step_frame(&mut self, input: CtrInputState) -> FrameOutcome {
        let t0 = Instant::now();

        let held = (PadState::from_bits_truncate(input.buttons_mask), input.touch_pressed);
        let (pressed, touched) = self.held_at_recall.filter(held.0, held.1);
        let mut buttons = pressed;
        if input.stick_x > 0.35 {
            buttons.insert(PadState::CIRCLE_RIGHT);
        } else if input.stick_x < -0.35 {
            buttons.insert(PadState::CIRCLE_LEFT);
        }
        if input.stick_y > 0.35 {
            buttons.insert(PadState::CIRCLE_UP);
        } else if input.stick_y < -0.35 {
            buttons.insert(PadState::CIRCLE_DOWN);
        }
        if input.cstick_x > 0.35 {
            buttons.insert(PadState::C_STICK_RIGHT);
        } else if input.cstick_x < -0.35 {
            buttons.insert(PadState::C_STICK_LEFT);
        }
        if input.cstick_y > 0.35 {
            buttons.insert(PadState::C_STICK_UP);
        } else if input.cstick_y < -0.35 {
            buttons.insert(PadState::C_STICK_DOWN);
        }

        let input = self.run_inputs.next(InputState {
            buttons,
            circle_x: input.stick_x.clamp(-1.0, 1.0),
            circle_y: input.stick_y.clamp(-1.0, 1.0),
            c_stick_x: input.cstick_x.clamp(-1.0, 1.0),
            c_stick_y: input.cstick_y.clamp(-1.0, 1.0),
            touch: touched.then_some((input.touch_x.min(319), input.touch_y.min(239))),
            tilt: [input.tilt_x, input.tilt_y],
            motion: input.motion,
        });
        self.system.set_input(input);

        self.seat.follow(&mut self.system);
        self.perf.begin(&mut self.system);
        let outcome = self.system.run_frame();
        self.perf.emulated(&mut self.system);
        let loaded = self.system.states_loaded;
        if let Some(message) = self.recall.as_mut().and_then(|recall| recall.after_frame(&mut self.system)) {
            self.held_at_recall.hold(held.0, held.1);
            self.recall_messages += 1;
            self.recall_message = message;
            if self.system.states_loaded != loaded {
                self.state_loaded("the battle went back");
            }
        }
        self.last_emu_ms = t0.elapsed().as_secs_f32() * 1000.0;

        // Feed DSP audio to AAudio + WSOLA thread
        let audio_samples = self.system.take_audio();
        if !audio_samples.is_empty() {
            self.audio.set_speed(self.perf.audio_speed());
            self.audio.push(audio_samples);
        }

        let t_pres = Instant::now();
        self.touch = input.touch;
        if self.perf.wants_present() && self.present_screens(self.repeats) == Shown::Picture {
            let waited = self.presenter.as_ref().is_some_and(VulkanPresenter::waits_for_display);
            self.perf.presented(waited, self.presenter.as_ref().map_or(1, VulkanPresenter::last_pictures));
        }

        self.perf.end(self.system.cpu.cycles);
        self.last_present_ms = t_pres.elapsed().as_secs_f32() * 1000.0;
        self.last_frame_ms = t0.elapsed().as_secs_f32() * 1000.0;
        self.frame_count = self.frame_count.wrapping_add(1);
        outcome
    }

    /// Shows the last picture again, for a window or a setting that changed while the game is paused.
    pub fn redraw(&mut self) {
        // the first present in a changed window can only rebuild its swapchain
        if self.present_screens(Repeats::Show) == Shown::OutOfDate {
            self.present_screens(Repeats::Show);
        }
    }

    /// Presents both screens, or leaves out a present that would show what the last one did, as `repeats`
    /// says. A surface that fails is made again a few times; then see `failure` and `take_second_failed`.
    fn present_screens(&mut self, repeats: Repeats) -> Shown {
        let (Some(p), Some(window)) = (self.presenter.as_mut(), self.windows[0]) else {
            return Shown::Nothing;
        };
        self.frame_generation.apply(p, self.perf.normal());
        self.perf.generate(self.frame_generation.on());
        p.set_vsync(self.perf.wants_vsync());
        let (followed, panels) = self.one_screen.follow(&mut self.system, &self.screens, (window.1, window.2));
        self.screens.panels = panels;
        if self.screens.followed != followed {
            self.screens.followed = followed;
            self.screens.configure(p, self.filter, sizes(&self.windows));
            self.last_pictures = None;
        }
        let (overlay, buttons_changed) = self.one_screen.overlay(&self.screens, p.window_size(), self.touch);
        // zero-copy from the renderer's images, or the CPU's pixels for what the GPU didn't draw
        let shows = p.shows();
        let eyes = self.screens.settings.stereo != StereoMode::Off && self.system.gpu.right_eye_shown;
        let (system, perf) = (&mut self.system, &mut self.perf);
        let mut read = |screen: Screen, shown: bool| match shown.then(|| system.gpu_screen(screen)) {
            None => (None, None),
            Some(Some(gpu)) => (Some(gpu), None),
            Some(None) => {
                perf.read_back(screen as usize);
                (None, Some(system.read_screen_scaled(screen)))
            }
        };
        let top = read(Screen::Top, shows[0]);
        let bottom = read(Screen::Bottom, shows[1]);
        let right_gpu = if eyes { system.gpu_right_eye() } else { None };
        let right_cpu = if eyes && right_gpu.is_none() { system.read_right_eye_scaled() } else { None };
        let all_gpu = top.1.is_none() && bottom.1.is_none() && right_cpu.is_none() && (top.0.is_some() || bottom.0.is_some());
        let key = [top.0, bottom.0, right_gpu].map(|gpu| gpu.map(|gpu| gpu.picture_key()));
        let skip = !self.frame_generation.on() && match repeats {
            Repeats::Show => false,
            Repeats::SkipWhileBehind => p.behind(),
            Repeats::Skip => true,
        };
        if skip && all_gpu && !buttons_changed && self.last_pictures == Some(key) {
            return Shown::Nothing;
        }
        let [top_last, bottom_last, right_last] = &mut self.cpu_images;
        let top_pixels = cpu_pixels(top_last, top.1.as_ref());
        let bottom_pixels = cpu_pixels(bottom_last, bottom.1.as_ref());
        let right_pixels = cpu_pixels(right_last, right_cpu.as_ref());
        let result = p.present(
            screen_image(Screen::Top, top.0, top.1.as_ref(), top_pixels),
            screen_image(Screen::Bottom, bottom.0, bottom.1.as_ref(), bottom_pixels),
            screen_image(Screen::Top, right_gpu, right_cpu.as_ref(), right_pixels),
            &overlay,
        );
        self.last_pictures = (result.is_ok() && all_gpu && !p.missed_second()).then_some(key);
        if let (Some(error), Some((window, w, h))) = (p.take_second_error(), self.windows[1]) {
            self.last_pictures = None;
            let again = rebuild(&mut self.rebuilds[1], "second display", error, || {
                p.set_second_android_window(window, (w, h)).map_err(|e| e.to_string())
            });
            if let Err(error) = again {
                log::warn!("second display: {error}; given up on this surface");
                let _ = p.set_second_android_window(std::ptr::null_mut(), (0, 0));
                self.screens.second = false;
                self.screens.configure(p, self.filter, sizes(&self.windows));
                self.second_failed = true;
            }
        }
        match result {
            Ok(()) => Shown::Picture,
            Err(error) => {
                self.cpu_images = [None, None, None];
                if let PresentError::Backend(error) = error {
                    let (window, w, h) = window;
                    let again = rebuild(&mut self.rebuilds[0], "main display", error, || {
                        p.replace_android_window(window, (w, h)).map_err(|e| e.to_string())
                    });
                    if let Err(error) = again {
                        self.lost_main(format!("The picture could not be shown any more: {error}"));
                    }
                }
                Shown::OutOfDate
            }
        }
    }

    /// The main display's surface was given up on. A TV that goes takes its surface along before the app hands over
    /// another one: the game waits for that. Without the device's own there is nothing to wait for.
    fn lost_main(&mut self, message: String) {
        if self.screens.tv == Some(0) {
            log::warn!("{message}; waiting for another surface");
            self.windows[0] = None;
        } else {
            self.failure = Some(message);
        }
    }

    /// Why the game can't go on although it runs itself, none while it can.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Whether the second display's surface was given up on since the last call: only a new one brings it back.
    pub fn take_second_failed(&mut self) -> bool {
        std::mem::take(&mut self.second_failed)
    }

    pub fn save_caches(&self) {
        self.system.gpu.save_pipeline_cache();
    }

    pub fn stats(&self) -> RuntimeStats {
        let aot_insns = self.system.recompiled_instructions;
        let fallback_insns = self.system.interpreted_instructions;
        let total = aot_insns.saturating_add(fallback_insns);
        let aot_ratio_pct = if total > 0 {
            (aot_insns as f64 / total as f64) * 100.0
        } else {
            0.0
        };
        let (translated_shaders, pipelines_cached) = self.system.gpu.vulkan_stats();
        let title_name = self
            .manifest
            .profile
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| self.manifest.info.app_title.clone());
        let perf = self.perf.stats();
        RuntimeStats {
            title_id_hex: self.manifest.info.title_id_hex.clone(),
            title_name,
            res_scale: self.res_scale,
            swap_screens: self.swap_screens,
            dual_screen: self.presenter.as_ref().is_some_and(|p| p.has_second_display()),
            fps: perf.picture_fps(),
            present_fps: perf.shown_fps,
            speed_pct: perf.speed_pct,
            frame_ms: self.last_frame_ms,
            emu_ms: self.last_emu_ms,
            present_ms: self.last_present_ms,
            frame_count: self.frame_count,
            aot_ratio_pct,
            aot_insns,
            fallback_insns,
            translated_shaders,
            pipelines_cached,
            gpu_direct: self.system.gpu.shows_directly(),
            audio: self.audio.telemetry(),
            backend_label: self.backend_label.clone(),
            profile_baseline: self.resolved_env.profile_baseline,
            max_epoch: self.resolved_env.max_epoch,
            frame_pace: self.resolved_env.frame_pace.clone(),
            bg_pause: self.resolved_env.bg_pause,
            perf,
            frame_generation: self.frame_generation.stats(),
            active_switches: self.resolved_env.active_switches.clone(),
            driver_warning: self.resolved_env.driver_warning.clone().or_else(|| {
                zakuro_gpu::CUSTOM_DRIVER_FAILED
                    .load(std::sync::atomic::Ordering::Relaxed)
                    .then(|| "The graphics driver picked did not load on this device".to_owned())
            }),
            recall_messages: self.recall_messages,
            recall_message: self.recall_message.clone(),
        }
    }
}

/// What came of a present.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    Picture,
    /// no window, or nothing new
    Nothing,
    /// the surface or its swapchain was made again, the next present shows the picture
    OutOfDate,
}

fn screen_image<'a>(
    screen: Screen,
    gpu: Option<zakuro_gpu::GpuScreen>,
    cpu: Option<&CpuImage>,
    pixels: &'a [u8],
) -> ScreenImage<'a> {
    let (width, height) = match (gpu, cpu) {
        (Some(_), _) => (screen.width(), screen.height()),
        (None, Some((_, width, height))) => (*width, *height),
        (None, None) => (0, 0),
    };
    ScreenImage { width, height, pixels, gpu }
}

/// How large each display's window is, 0 by 0 for one that is not there.
fn sizes(windows: &[Option<AndroidWindow>; 2]) -> [(u32, u32); 2] {
    windows.map(|window| window.map_or((0, 0), |(_, width, height)| (width, height)))
}

/// The samples a pixel the app's number for anti-aliasing draws models with: 2 with 6 and 4 with 7 as its ones, else 1.
pub fn model_samples(mode: u32) -> u32 {
    match mode % 10 {
        6 => 2,
        7 => 4,
        _ => 1,
    }
}

/// What the app's number for anti-aliasing and upscaling asks for: 0 neither, 1 FXAA, 2 FXAA high, 3 sharp,
/// 4 pixels, or both in one, the tens the upscaler (1 sharp, 2 pixels) and the ones the anti-aliasing.
/// The other two kinds of anti-aliasing, 6 and 7, are drawn, not filtered: see `model_samples`.
fn screen_filter(mode: u32) -> ScreenFilter {
    let (edges, scaling) = match mode {
        3 | 4 => (0, mode - 2),
        _ => (mode % 10, mode / 10),
    };
    ScreenFilter {
        edges: match edges {
            1 => Edges::Fxaa,
            2 => Edges::FxaaHigh,
            _ => Edges::AsDrawn,
        },
        scaling: match scaling {
            1 => Scaling::Sharp,
            2 => Scaling::Pixels,
            _ => Scaling::Smooth,
        },
    }
}
