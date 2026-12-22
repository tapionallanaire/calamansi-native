//! `ctr-runtime`: Standalone Calamansi Native 3DS AOT + Vulkan 1.3 + Dual-Screen + AAudio runtime.

pub mod audio;
pub mod awakening;
pub mod builder;
pub mod gates;
pub mod profiles;
pub mod recall;
mod recall_pages;
pub mod saves;
pub mod title_host;

use crate::audio::{AudioEngine, AudioTelemetry};
use crate::builder::{load_build_manifest, BuildManifest};
use crate::gates::{apply_profile_env, ResolvedProfileEnv, ResolvedSwitch};
use crate::profiles::profile_for_title;
use crate::saves::maybe_import_existing_save;
use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::Instant;
use zakuro_common::{ConsoleModel, Screen};
use zakuro_core::services::hid::{InputState, PadState};
use zakuro_core::{Config, FrameOutcome, System};
use zakuro_gpu::backend::vulkan::VulkanPresenter;
use zakuro_gpu::backend::{Overlay, Presenter, ScreenFilter, ScreenImage, ScreenLayout};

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
    pub fps: f32,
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
    pub active_switches: Vec<ResolvedSwitch>,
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
    pub custom_driver: Option<PathBuf>,
    pub resolved_env: ResolvedProfileEnv,
    frame_count: u64,
    fps_window_start: Instant,
    fps_window_frames: u32,
    current_fps: f32,
    last_frame_ms: f32,
    last_emu_ms: f32,
    last_present_ms: f32,
    backend_label: String,
    pending_second: Option<(*mut c_void, u32, u32)>,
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
        let manifest = load_build_manifest(build_dir)?;
        let scale = res_scale.clamp(1, 4);

        // Resolve per-game profile switches & baseline epoch gates (never blindly apply new defaults to untested titles)
        let active_profile =
            profile_for_title(manifest.info.title_id).or_else(|| manifest.profile.clone());
        let cache_path = build_dir.join("vk_pipeline_cache.bin");
        let resolved_env = apply_profile_env(
            &manifest.info.title_id_hex,
            active_profile.as_ref(),
            data_dir,
            &cache_path,
            custom_driver,
        );

        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("create data dir {}", data_dir.display()))?;
        maybe_import_existing_save(manifest.info.title_id, data_dir);

        // Create shared Vulkan 1.3 presenter if primary ANativeWindow is already available
        let mut presenter = if !primary_window.is_null() && primary_w > 0 && primary_h > 0 {
            let mut p = VulkanPresenter::from_android_window(primary_window, (primary_w, primary_h))
                .map_err(|e| anyhow!("Vulkan presenter init failed: {e}"))?;
            p.set_layout(ScreenLayout::LargeTop);
            p.set_swap_screens(swap_screens);
            Some(p)
        } else {
            None
        };

        let shared_device = presenter.as_ref().and_then(|p| p.shared_device());

        let lib_path = PathBuf::from(&manifest.library_path);
        let recompiled = lib_path.is_file().then_some(lib_path);

        let switched = |key: &str, value: &str| {
            resolved_env.active_switches.iter().any(|s| s.key == key && s.value == value)
        };
        let use_hw = !switched("ZAKURO_RASTERIZER", "software");
        let mut enhancements = std::collections::BTreeMap::new();
        if let Ok(val) = std::env::var("ZAKURO_ENHANCE") {
            let names: Vec<String> = val
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if !names.is_empty() {
                enhancements.insert(manifest.info.title_id, names);
            }
        }
        let config = Config {
            model: ConsoleModel::New3ds,
            new3ds: true,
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
            enhancements,
            request_wait_idle: !switched("ZAKURO_REQUEST_WAIT", "0"),
            username: "Cal".to_owned(),
            ..Config::default()
        };

        let mut system = zakuro_core::loader::load(&manifest.dump_path, config)
            .map_err(|e| anyhow!("load title {}: {e}", manifest.dump_path))?;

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

        // No screen of ours shows the right eye
        system.gpu.right_eye_shown = !switched("ZAKURO_RIGHT_EYE", "0");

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

        let audio = AudioEngine::start();
        if let Some(p) = presenter.as_mut() {
            p.set_swap_screens(swap_screens);
        }

        Ok(Self {
            manifest,
            build_dir: build_dir.to_path_buf(),
            data_dir: data_dir.to_path_buf(),
            system,
            presenter,
            audio,
            res_scale: scale,
            swap_screens,
            custom_driver: custom_driver.map(Path::to_path_buf),
            resolved_env,
            frame_count: 0,
            fps_window_start: Instant::now(),
            fps_window_frames: 0,
            current_fps: 0.0,
            last_frame_ms: 0.0,
            last_emu_ms: 0.0,
            last_present_ms: 0.0,
            backend_label,
            pending_second: None,
            recall,
            held_at_recall: recall::Held::default(),
            recall_messages: 0,
            recall_message: String::new(),
        })
    }

    /// Attach or detach Android `ANativeWindow*` (`slot`: 0 = primary top, 1 = secondary bottom).
    pub fn set_android_surface(
        &mut self,
        slot: usize,
        native_window: *mut c_void,
        width: u32,
        height: u32,
    ) -> Result<()> {
        if slot == 0 {
            if let Some(p) = self.presenter.as_mut() {
                p.replace_android_window(native_window, (width, height))
                    .map_err(|e| anyhow!("replace primary surface: {e}"))?;
            } else if !native_window.is_null() && width > 0 && height > 0 {
                let mut p = VulkanPresenter::from_android_window(native_window, (width, height))
                    .map_err(|e| anyhow!("init primary surface: {e}"))?;
                p.set_layout(ScreenLayout::LargeTop);
                p.set_swap_screens(self.swap_screens);
                if let Some(dev) = p.shared_device() {
                    self.system.config.device = Some(dev.clone());
                    if self.system.gpu.draws_on_gpu() {
                        self.restart_renderer(self.res_scale);
                    } else if let Err(error) = self.system.gpu.enable_hardware_renderer(
                        self.res_scale,
                        Some(dev),
                        Some(self.manifest.info.title_id),
                    ) {
                        log::warn!("{error}, Vulkan could not start, drawing in software");
                    } else {
                        self.prewarm();
                    }
                    self.backend_label = format!("Vulkan 1.3 Direct ({}x)", self.res_scale);
                }
                if let Some((sec_win, sw, sh)) = self.pending_second.take() {
                    let _ = p.set_second_android_window(sec_win, (sw, sh));
                }
                self.presenter = Some(p);
            }
        } else if slot == 1 {
            if let Some(p) = self.presenter.as_mut() {
                p.set_second_android_window(native_window, (width, height))
                    .map_err(|e| anyhow!("set secondary surface: {e}"))?;
            } else if !native_window.is_null() && width > 0 && height > 0 {
                self.pending_second = Some((native_window, width, height));
            } else {
                self.pending_second = None;
            }
        }
        Ok(())
    }

    /// Draw at another internal resolution from now on, with the game running on.
    pub fn set_resolution_scale(&mut self, scale: u32) {
        let clamped = scale.clamp(1, 4);
        if clamped != self.system.gpu.scale() {
            self.restart_renderer(clamped);
        }
    }

    /// Start the hardware renderer again at `scale` on the presenter's device, its surfaces made again from memory.
    fn restart_renderer(&mut self, scale: u32) {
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
        if let Some(p) = self.presenter.as_mut() {
            p.set_swap_screens(swap);
        }
    }

    /// 0 = Off (Linear), 1 = FXAA, 2 = FXAA High, 3 = Sharp-Bilinear
    pub fn set_anti_aliasing(&mut self, mode: u32) {
        let filter = match mode {
            1 => ScreenFilter::Fxaa,
            2 => ScreenFilter::FxaaHigh,
            3 => ScreenFilter::Sharp,
            _ => ScreenFilter::Smooth,
        };
        if let Some(p) = self.presenter.as_mut() {
            p.set_scaling(filter, false);
        }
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

    /// Submit the user's software keyboard response back to the game.
    pub fn answer_keyboard(&mut self, text: &str, button: usize) {
        self.system.answer_keyboard(text, button);
    }

    /// Step one full 3DS frame (~60 Hz VBlank), push stereo PCM to AAudio, and present zero-copy
    /// to both Android Vulkan swapchains.
    pub fn step_frame(&mut self, input: CtrInputState) -> FrameOutcome {
        let t0 = Instant::now();

        let (pressed, touched) =
            self.held_at_recall.filter(PadState::from_bits_truncate(input.buttons_mask), input.touch_pressed);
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

        self.system.set_input(InputState {
            buttons,
            circle_x: input.stick_x.clamp(-1.0, 1.0),
            circle_y: input.stick_y.clamp(-1.0, 1.0),
            c_stick_x: input.cstick_x.clamp(-1.0, 1.0),
            c_stick_y: input.cstick_y.clamp(-1.0, 1.0),
            touch: touched.then_some((input.touch_x.min(319), input.touch_y.min(239))),
            tilt: [input.tilt_x, input.tilt_y],
            motion: None,
        });

        let outcome = self.system.run_frame();
        if let Some(message) = self.recall.as_mut().and_then(|recall| recall.after_frame(&mut self.system)) {
            self.held_at_recall.hold(PadState::from_bits_truncate(input.buttons_mask), input.touch_pressed);
            self.recall_messages += 1;
            self.recall_message = message;
        }
        self.last_emu_ms = t0.elapsed().as_secs_f32() * 1000.0;

        // Feed DSP audio to AAudio + WSOLA thread
        let audio_samples = self.system.take_audio();
        if !audio_samples.is_empty() {
            self.audio.push(audio_samples);
        }

        // Present zero-copy from Vulkan GPU images (fallback to CPU pixels for 2D/CPU LCD buffers)
        let t_pres = Instant::now();
        if self.presenter.is_some() {
            let direct = self.system.gpu.shows_directly();
            let top_gpu = if direct {
                self.system.gpu_screen(Screen::Top)
            } else {
                None
            };
            let bot_gpu = if direct {
                self.system.gpu_screen(Screen::Bottom)
            } else {
                None
            };
            let top_cpu = if top_gpu.is_none() {
                Some(self.system.read_screen_scaled(Screen::Top))
            } else {
                None
            };
            let bot_cpu = if bot_gpu.is_none() {
                Some(self.system.read_screen_scaled(Screen::Bottom))
            } else {
                None
            };

            let empty = || ScreenImage {
                width: 0,
                height: 0,
                pixels: &[],
                gpu: None,
            };
            let top_img = if let Some(gpu) = top_gpu {
                ScreenImage {
                    width: 400,
                    height: 240,
                    pixels: &[],
                    gpu: Some(gpu),
                }
            } else if let Some((ref px, w, h)) = top_cpu {
                ScreenImage {
                    width: w,
                    height: h,
                    pixels: px,
                    gpu: None,
                }
            } else {
                empty()
            };
            let bot_img = if let Some(gpu) = bot_gpu {
                ScreenImage {
                    width: 320,
                    height: 240,
                    pixels: &[],
                    gpu: Some(gpu),
                }
            } else if let Some((ref px, w, h)) = bot_cpu {
                ScreenImage {
                    width: w,
                    height: h,
                    pixels: px,
                    gpu: None,
                }
            } else {
                empty()
            };

            if let Some(p) = self.presenter.as_mut() {
                let _ = p.present(top_img, bot_img, empty(), &Overlay::default());
            }
        }

        self.last_present_ms = t_pres.elapsed().as_secs_f32() * 1000.0;
        self.last_frame_ms = t0.elapsed().as_secs_f32() * 1000.0;
        self.frame_count = self.frame_count.wrapping_add(1);
        self.fps_window_frames += 1;
        let elapsed = self.fps_window_start.elapsed().as_secs_f32();
        if elapsed >= 0.5 {
            self.current_fps = (self.fps_window_frames as f32) / elapsed;
            self.fps_window_frames = 0;
            self.fps_window_start = Instant::now();
        }
        outcome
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
        RuntimeStats {
            title_id_hex: self.manifest.info.title_id_hex.clone(),
            title_name,
            res_scale: self.res_scale,
            swap_screens: self.swap_screens,
            dual_screen: self.presenter.as_ref().is_some_and(|p| p.has_second_display()),
            fps: self.current_fps,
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
            active_switches: self.resolved_env.active_switches.clone(),
            recall_messages: self.recall_messages,
            recall_message: self.recall_message.clone(),
        }
    }
}
