// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-settings-hacks`: Settings, per-game overrides, hack table, build id and play time.
// Ported from azahar-rf src/common/settings.cpp. Copyright Citra / Azahar Emulator Project contributors.
//!
//! `Settings` has the values of one run. Here are their keys, ranges and merging ([`fields`]) and what stands around them.
//! What the C++ has in globals beside them is elsewhere: the limit of turbo is in `Settings::frame_limit`, and muting is
//! up to the audio output.

pub mod build;
pub mod fields;
mod hacks;
mod input_profiles;
mod play_time;

pub use fields::{Field, Value, for_title};
pub use hacks::{Hack, HackMode, find_hack, hack_mode, is_listed, with_hack};
pub use input_profiles::{ANALOG_KEYS, BUTTON_KEYS, InputProfile, InputProfiles, TouchFromButtonMap};
pub use play_time::PlayTime;

use crate::files::{UserDirs, UserPath};
use cal3ds_api::Settings;
use cal3ds_api::settings::{AntiAliasingMethod, AudioEmulation, StereoRenderOption, TextureFilter};

/// Clamps every ranged field to the range in its doc comment. One that is not a number gets its default.
pub fn sanitize(settings: &mut Settings) {
    for field in fields::FIELDS.iter().filter(|field| field.range.is_some()) {
        if !field.set(settings, field.get(settings)) {
            field.set(settings, field.get(&Settings::default()));
        }
    }
}

pub fn sample_count(method: AntiAliasingMethod) -> u8 {
    match method {
        AntiAliasingMethod::None => 1,
        AntiAliasingMethod::Msaa2 => 2,
        AntiAliasingMethod::Msaa4 => 4,
        AntiAliasingMethod::Msaa8 => 8,
        AntiAliasingMethod::Msaa16 => 16,
    }
}

/// Writes the settings to the log, all of them: the reader of a log cannot know the defaults of that build.
pub fn log_settings(settings: &Settings) {
    log::info!(target: "Config", "{} Configuration:", build::NAME);
    for (name, value) in log_lines(settings) {
        log::info!(target: "Config", "{name}: {value}");
    }
}

/// Where the console's storage is, if the user moved it.
pub fn log_storage(settings: &Settings, dirs: &UserDirs) {
    if settings.use_custom_storage {
        log::info!(target: "Config", "DataStorage_SdmcDir: {}", dirs.path(UserPath::Sdmc).display());
        log::info!(target: "Config", "DataStorage_NandDir: {}", dirs.path(UserPath::Nand).display());
    }
}

/// Build name and commit for the log and save states.
pub fn build_description() -> &'static str {
    use build::*;
    static TEXT: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| format!("{NAME} {FULL_NAME} | {BRANCH}-{DESCRIPTION}"));
    &TEXT
}

fn log_lines(settings: &Settings) -> impl Iterator<Item = (&'static str, String)> {
    let shown = |key: &str| key != "anaglyph_shader_name" || settings.render_3d == StereoRenderOption::Anaglyph;
    LOGGED.iter().filter(move |(_, key)| shown(key)).map(|&(name, key)| {
        // The names of the C++, where they are not those of the variants.
        let value = match key {
            "graphics_api" => format!("{:?}", settings.graphics_api),
            "audio_emulation" => match settings.audio_emulation {
                AudioEmulation::Hle => "HLE".into(),
                AudioEmulation::Lle => "LLE".into(),
                AudioEmulation::LleMultithreaded => "LLE Multithreaded".into(),
            },
            "texture_filter" => match settings.texture_filter {
                TextureFilter::NoFilter => "None".into(),
                TextureFilter::Xbrz => "xBRZ".into(),
                TextureFilter::Mmpx => "MMPX".into(),
                filter => format!("{filter:?}"),
            },
            "texture_sampling" => format!("{:?}", settings.texture_sampling),
            _ => Field::by_key(key).expect("LOGGED has only keys of FIELDS").get(settings).to_string(),
        };
        (name, value)
    })
}

/// Name in the log, which tools that read logs know, and key.
const LOGGED: &[(&str, &str)] = &[
    ("Core_UseCpuJit", "use_cpu_jit"),
    ("Core_UseFastInterp", "use_fastinterp"),
    ("Core_UseNativeExecution", "use_native_execution"),
    ("Core_CPUClockPercentage", "cpu_clock_percentage"),
    ("Controller_UseArticController", "use_artic_base_controller"),
    ("Renderer_GraphicsAPI", "graphics_api"),
    ("Renderer_AsyncShaders", "async_shader_compilation"),
    ("Renderer_StandInShaders", "stand_in_shaders"),
    ("Renderer_AsyncPresentation", "async_presentation"),
    ("Renderer_SpirvShaderGen", "spirv_shader_gen"),
    ("Renderer_DisableSpirvOptimizer", "disable_spirv_optimizer"),
    ("Renderer_Debug", "renderer_debug"),
    ("Renderer_PicaDebugging", "pica_debugging"),
    ("Renderer_UseHwShader", "use_hw_shader"),
    ("Renderer_ShadersAccurateMul", "shaders_accurate_mul"),
    ("Renderer_UseShaderJit", "use_shader_jit"),
    ("Renderer_UseResolutionFactor", "resolution_factor"),
    ("Renderer_BottomResolutionFactor", "bottom_resolution_factor"),
    ("Renderer_DynamicResolution", "dynamic_resolution"),
    ("Renderer_SampleCount", "antialiasing"),
    ("Renderer_UseIntegerScaling", "use_integer_scaling"),
    ("Renderer_FrameLimit", "frame_limit"),
    ("Renderer_VSyncNew", "use_vsync"),
    ("Renderer_SkipDuplicateFrames", "use_skip_duplicate_frames"),
    ("Renderer_UseLimitFramesAheadOfGPU", "use_limit_frames_ahead_of_gpu"),
    ("Renderer_LatencyMode", "latency_mode"),
    ("Renderer_RunAheadFrames", "run_ahead_frames"),
    ("Renderer_PostProcessingShader", "pp_shader_name"),
    ("Renderer_ShaderPreset", "shader_preset"),
    ("Renderer_FilterMode", "filter_mode"),
    ("Renderer_ScreenUpscaling", "screen_upscaling"),
    ("Renderer_ScreenUpscalingSharpness", "screen_upscaling_sharpness"),
    ("Renderer_ScreenUpscalingBottom", "screen_upscaling_bottom"),
    ("Renderer_ScreenSupersampling", "screen_supersampling"),
    ("Renderer_OutputResolution", "output_resolution"),
    ("Renderer_TextureFilter", "texture_filter"),
    ("Renderer_TextureSampling", "texture_sampling"),
    ("Mods_FpsMod", "fps_mod"),
    ("Mods_ExternalMods", "external_mods"),
    ("Renderer_DelayGameRenderThreadUs", "delay_game_render_thread_us"),
    ("Renderer_Simulate3DSGPUTimings", "simulate_3ds_gpu_timings"),
    ("Renderer_DisableRightEyeRender", "disable_right_eye_render"),
    ("Stereoscopy_Render3d", "render_3d"),
    ("Stereoscopy_Factor3d", "factor_3d"),
    ("Stereoscopy_Swap_Eyes", "swap_eyes_3d"),
    ("Stereoscopy_Render_3d_to_which_display", "render_3d_which_display"),
    ("Stereoscopy_MonoRenderOption", "mono_render_option"),
    ("Renderer_AnaglyphShader", "anaglyph_shader_name"),
    ("Layout_LayoutOption", "layout_option"),
    ("Layout_PortraitLayoutOption", "portrait_layout_option"),
    ("Layout_SecondaryDisplayLayout", "secondary_display_layout"),
    ("Layout_AspectRatio", "aspect_ratio"),
    ("Layout_WideTopScreen", "wide_top_screen"),
    ("Layout_SwapScreen", "swap_screen"),
    ("Layout_UprightScreen", "upright_screen"),
    ("Layout_ScreenGap", "screen_gap"),
    ("Layout_LargeScreenProportion", "large_screen_proportion"),
    ("Layout_SmallScreenPosition", "small_screen_position"),
    ("Utility_DumpTextures", "dump_textures"),
    ("Utility_CustomTextures", "custom_textures"),
    ("Utility_PreloadTextures", "preload_textures"),
    ("Utility_AsyncCustomLoading", "async_custom_loading"),
    ("Utility_UseDiskShaderCache", "use_disk_shader_cache"),
    ("Audio_Emulation", "audio_emulation"),
    ("Audio_OutputType", "output_type"),
    ("Audio_OutputDevice", "output_device"),
    ("Audio_InputType", "input_type"),
    ("Audio_InputDevice", "input_device"),
    ("Audio_EnableAudioStretching", "enable_audio_stretching"),
    ("Audio_EnableRealtime", "enable_realtime_audio"),
    ("Camera_OuterRightName", "camera_outer_right_name"),
    ("Camera_OuterRightConfig", "camera_outer_right_config"),
    ("Camera_OuterRightFlip", "camera_outer_right_flip"),
    ("Camera_InnerName", "camera_inner_name"),
    ("Camera_InnerConfig", "camera_inner_config"),
    ("Camera_InnerFlip", "camera_inner_flip"),
    ("Camera_OuterLeftName", "camera_outer_left_name"),
    ("Camera_OuterLeftConfig", "camera_outer_left_config"),
    ("Camera_OuterLeftFlip", "camera_outer_left_flip"),
    ("DataStorage_UseVirtualSd", "use_virtual_sd"),
    ("DataStorage_UseCustomStorage", "use_custom_storage"),
    ("System_IsNew3ds", "is_new_3ds"),
    ("System_LLEApplets", "lle_applets"),
    ("System_RegionValue", "region_value"),
    ("System_PluginLoader", "plugin_loader"),
    ("System_PluginLoaderAllowed", "allow_plugin_loader"),
    ("System_ApplyRegionFreePatch", "apply_region_free_patch"),
    ("Debugging_DelayStartForLLEModules", "delay_start_for_lle_modules"),
    ("Debugging_UseGdbstub", "use_gdbstub"),
    ("Debugging_GdbstubPort", "gdbstub_port"),
    ("Debugging_InstantDebugLog", "instant_debug_log"),
    ("Debugging_GameCardReadTiming", "game_card_read_timing"),
    ("Debugging_ToggleUniqueDataConsoleType", "toggle_unique_data_console_type"),
    ("Debugging_EnableExceptionHandler", "enable_exception_handler"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_reaches_every_range() {
        let mut settings = Settings {
            cpu_clock_percentage: 1000,
            battery_level: 9,
            resolution_factor: -1.0,
            bottom_resolution_factor: 19.0,
            frame_limit: f64::NAN,
            turbo_limit: f64::INFINITY,
            delay_game_render_thread_us: u16::MAX,
            large_screen_proportion: 0.0,
            screen_upscaling_sharpness: 201,
            output_resolution: 0,
            volume: 1.5,
            // No range.
            run_ahead_frames: 5,
            ..Settings::default()
        };
        sanitize(&mut settings);
        let expected = Settings {
            cpu_clock_percentage: 400,
            battery_level: 4,
            resolution_factor: 0.0,
            bottom_resolution_factor: 18.0,
            frame_limit: 100.0,
            turbo_limit: 1000.0,
            delay_game_render_thread_us: 65000,
            large_screen_proportion: 1.0,
            screen_upscaling_sharpness: 200,
            output_resolution: 30,
            volume: 1.0,
            run_ahead_frames: 5,
            ..Settings::default()
        };
        assert_eq!(settings, expected);
        sanitize(&mut settings);
        assert_eq!(settings, expected);
    }

    #[test]
    fn values_in_the_log() {
        let line = |settings: &Settings, name| log_lines(settings).find(|line| line.0 == name).map(|line| line.1);
        let mut settings = Settings { volume: 0.3, resolution_factor: 2.25, ..Settings::default() };
        settings.cameras[1].name = "ndk".into();
        for (name, value) in [
            ("Core_UseCpuJit", "true"),
            ("Renderer_GraphicsAPI", "Vulkan"),
            ("Renderer_TextureFilter", "None"),
            ("Audio_Emulation", "HLE"),
            ("Renderer_UseResolutionFactor", "2.25"),
            ("Renderer_FrameLimit", "100"),
            ("Renderer_StandInShaders", "1"),
            ("Layout_SecondaryDisplayLayout", "4"),
            ("Camera_InnerName", "ndk"),
            ("System_RegionValue", "-1"),
        ] {
            assert_eq!(line(&settings, name).as_deref(), Some(value), "{name}");
        }
        assert_eq!(line(&settings, "Renderer_AnaglyphShader"), None);
        settings.render_3d = StereoRenderOption::Anaglyph;
        assert_eq!(line(&settings, "Renderer_AnaglyphShader").as_deref(), Some("Dubois (builtin)"));
        assert_eq!(log_lines(&settings).count(), LOGGED.len());
        // Secrets stay out of the log.
        assert!(LOGGED.iter().all(|(_, key)| *key != "network_token"));
    }
}
