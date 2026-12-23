// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/common/settings.h. Copyright Citra / Azahar Emulator Project contributors.
//! Resolved settings of one run.
//!
//! The C++ keeps a mutable global whose fields hold a global and a per-game value. Here the frontend
//! resolves the two, builds one `Settings` and swaps the `Arc` between frames; code reads
//! `machine.settings.field`. Field names are the C++ config keys. Load, save, ranges and per-game
//! merging are `cal3ds_common::settings` (units common-settings-hacks and rf-delta-settings).

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum InitClock {
    #[default]
    SystemTime = 0,
    FixedTime = 1,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum InitTicks {
    #[default]
    Random = 0,
    Fixed = 1,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum BatteryLevelSource {
    #[default]
    System = 0,
    Fixed = 1,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum LayoutOption {
    #[default]
    Default = 0,
    SingleScreen = 1,
    LargeScreen = 2,
    SideScreen = 3,
    HybridScreen = 4,
    CustomLayout = 5,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum InputMappingType {
    #[default]
    AllControllers = 0,
    Guid = 1,
    GuidPort = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum PortraitLayoutOption {
    #[default]
    PortraitTopFullWidth = 0,
    PortraitCustomLayout = 1,
    PortraitOriginal = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum SecondaryDisplayLayout {
    None = 0,
    TopScreenOnly = 1,
    BottomScreenOnly = 2,
    SideBySide = 3,
    #[default]
    OppositeScreenOnly = 4,
    Original = 5,
    Hybrid = 6,
    LargeScreen = 7,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum SmallScreenPosition {
    TopRight = 0,
    MiddleRight = 1,
    #[default]
    BottomRight = 2,
    TopLeft = 3,
    MiddleLeft = 4,
    BottomLeft = 5,
    AboveLarge = 6,
    BelowLarge = 7,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum StereoRenderOption {
    #[default]
    Off = 0,
    SideBySide = 1,
    SideBySideFull = 2,
    Anaglyph = 3,
    Interlaced = 4,
    ReverseInterlaced = 5,
    CardboardVr = 6,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum MonoRenderOption {
    #[default]
    LeftEye = 0,
    RightEye = 1,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum StereoWhichDisplay {
    #[default]
    None = 0,
    Both = 1,
    PrimaryOnly = 2,
    SecondaryOnly = 3,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum AudioEmulation {
    #[default]
    Hle = 0,
    Lle = 1,
    LleMultithreaded = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum AntiAliasingMethod {
    #[default]
    None = 0,
    Msaa2 = 1,
    Msaa4 = 2,
    Msaa8 = 3,
    Msaa16 = 4,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum TextureFilter {
    #[default]
    NoFilter = 0,
    Anime4K = 1,
    Bicubic = 2,
    ScaleForce = 3,
    Xbrz = 4,
    Mmpx = 5,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum TextureSampling {
    #[default]
    GameControlled = 0,
    NearestNeighbor = 1,
    Linear = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum StandInShaders {
    Off = 0,
    #[default]
    Auto = 1,
    On = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum LatencyMode {
    #[default]
    Standard = 0,
    LowLatency = 1,
    DirectFrontBuffer = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum ScreenUpscaling {
    #[default]
    Filter = 0,
    Sgsr1 = 1,
    Sgsr1Edge = 2,
    Light = 3,
    Cubic = 4,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum AspectRatio {
    #[default]
    Default = 0,
    R16x9 = 1,
    R4x3 = 2,
    R21x9 = 3,
    R16x10 = 4,
    Stretch = 5,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum GraphicsApi {
    Software = 0,
    #[default]
    Vulkan = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum SinkType {
    #[default]
    Auto = 0,
    Null = 1,
    Cubeb = 2,
    OpenAl = 3,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum InputType {
    #[default]
    Auto = 0,
    Null = 1,
    Static = 2,
    Cubeb = 3,
    OpenAl = 4,
}

/// `region_value`: take the region from the title.
pub const REGION_AUTO: i32 = -1;

/// One camera of the console (outer right, inner, outer left).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CameraSettings {
    pub name: String,
    pub config: String,
    pub flip: i32,
}

/// One screen on a display.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AppPlace {
    /// Left, top, right and bottom, from 0 to 1 of the window.
    pub rect: [f32; 4],
    pub bottom_screen: bool,
}
/// Where the app puts the screens of one display, instead of the layout settings here.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppLayout {
    /// In the order they are drawn. A third one is a second copy of a screen that is among the first two.
    pub places: Vec<AppPlace>,
    /// Of the second place.
    pub opacity: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub use_artic_base_controller: bool,
    pub enable_gamemode: bool,
    pub use_cpu_jit: bool,
    pub use_fastinterp: bool,
    pub use_native_execution: bool,
    /// 5 to 400
    pub cpu_clock_percentage: i32,
    pub is_new_3ds: bool,
    pub lle_applets: bool,
    pub deterministic_async_operations: bool,
    pub enable_required_online_lle_modules: bool,
    pub use_virtual_sd: bool,
    pub use_custom_storage: bool,
    pub compress_cia_installs: bool,
    pub async_fs_operations: bool,
    pub region_value: i32,
    pub init_clock: InitClock,
    pub init_time: u64,
    pub init_time_offset: i64,
    pub init_ticks_type: InitTicks,
    pub init_ticks_override: i64,
    pub battery_state_source: BatteryLevelSource,
    pub battery_charging: bool,
    /// 0 to 4
    pub battery_level: u8,
    pub plugin_loader_enabled: bool,
    pub allow_plugin_loader: bool,
    pub steps_per_hour: u16,
    pub apply_region_free_patch: bool,
    pub graphics_api: GraphicsApi,
    pub physical_device: u32,
    pub renderer_debug: bool,
    pub pica_debugging: bool,
    pub dump_command_buffers: bool,
    pub spirv_shader_gen: bool,
    pub disable_spirv_optimizer: bool,
    pub async_shader_compilation: bool,
    pub stand_in_shaders: StandInShaders,
    pub async_presentation: bool,
    pub use_hw_shader: bool,
    pub use_disk_shader_cache: bool,
    pub use_limit_frames_ahead_of_gpu: bool,
    pub latency_mode: LatencyMode,
    pub run_ahead_frames: i32,
    pub use_skip_duplicate_frames: bool,
    pub shaders_accurate_mul: bool,
    pub use_vsync: bool,
    pub use_display_refresh_rate_detection: bool,
    pub use_shader_jit: bool,
    /// 0 to 18
    pub resolution_factor: f32,
    /// 0 to 18
    pub bottom_resolution_factor: f32,
    pub dynamic_resolution: bool,
    pub antialiasing: AntiAliasingMethod,
    pub use_integer_scaling: bool,
    /// 0 to 1000 percent, 0 for no limit. Always the one in force: while turbo is on, the host sends settings that have
    /// `turbo_limit` here. The C++ keeps a temporary limit beside it.
    pub frame_limit: f64,
    /// 0 to 1000
    pub turbo_limit: f64,
    pub texture_filter: TextureFilter,
    pub texture_sampling: TextureSampling,
    pub fps_mod: String,
    pub external_mods: String,
    /// 0 to 65000
    pub delay_game_render_thread_us: u16,
    pub simulate_3ds_gpu_timings: bool,
    pub layout_option: LayoutOption,
    pub swap_screen: bool,
    pub upright_screen: bool,
    pub secondary_display_layout: SecondaryDisplayLayout,
    pub layouts_to_cycle: Vec<LayoutOption>,
    /// 1 to 16
    pub large_screen_proportion: f32,
    pub screen_gap: i32,
    pub small_screen_position: SmallScreenPosition,
    pub custom_top_x: u16,
    pub custom_top_y: u16,
    pub custom_top_width: u16,
    pub custom_top_height: u16,
    pub custom_bottom_x: u16,
    pub custom_bottom_y: u16,
    pub custom_bottom_width: u16,
    pub custom_bottom_height: u16,
    pub custom_second_layer_opacity: u16,
    pub aspect_ratio: AspectRatio,
    pub wide_top_screen: bool,
    pub screen_top_stretch: bool,
    pub screen_top_leftright_padding: u16,
    pub screen_top_topbottom_padding: u16,
    pub screen_bottom_stretch: bool,
    pub screen_bottom_leftright_padding: u16,
    pub screen_bottom_topbottom_padding: u16,
    pub portrait_layout_option: PortraitLayoutOption,
    pub custom_portrait_top_x: u16,
    pub custom_portrait_top_y: u16,
    pub custom_portrait_top_width: u16,
    pub custom_portrait_top_height: u16,
    pub custom_portrait_bottom_x: u16,
    pub custom_portrait_bottom_y: u16,
    pub custom_portrait_bottom_width: u16,
    pub custom_portrait_bottom_height: u16,
    pub bg_red: f32,
    pub bg_green: f32,
    pub bg_blue: f32,
    pub render_3d: StereoRenderOption,
    pub factor_3d: u32,
    pub swap_eyes_3d: bool,
    pub render_3d_which_display: StereoWhichDisplay,
    pub mono_render_option: MonoRenderOption,
    pub cardboard_screen_size: u32,
    pub cardboard_x_shift: i32,
    pub cardboard_y_shift: i32,
    pub filter_mode: bool,
    pub screen_upscaling: ScreenUpscaling,
    /// 0 to 200
    pub screen_upscaling_sharpness: u32,
    pub screen_upscaling_bottom: bool,
    pub screen_supersampling: bool,
    /// 30 to 100
    pub output_resolution: u32,
    pub pp_shader_name: String,
    pub anaglyph_shader_name: String,
    pub shader_preset: String,
    pub dump_textures: bool,
    pub custom_textures: bool,
    pub preload_textures: bool,
    pub async_custom_loading: bool,
    pub disable_right_eye_render: bool,
    pub audio_emulation: AudioEmulation,
    pub enable_audio_stretching: bool,
    pub enable_realtime_audio: bool,
    /// 0 to 1
    pub volume: f32,
    pub output_type: SinkType,
    pub output_device: String,
    pub input_type: InputType,
    pub input_device: String,
    pub simulate_headphones_plugged: bool,
    pub delay_start_for_lle_modules: bool,
    pub use_gdbstub: bool,
    pub gdbstub_port: u16,
    pub instant_debug_log: bool,
    pub game_card_read_timing: bool,
    pub enable_rpc_server: bool,
    pub toggle_unique_data_console_type: bool,
    pub enable_exception_handler: bool,
    pub web_api_url: String,
    pub network_token: String,
    pub log_filter: String,
    pub log_regex_filter: String,
    pub audio_muted: bool,
    /// By `Display`. No setting of the files: the app gives it for as long as the title runs.
    pub app_layout: [Option<AppLayout>; 2],
    pub cameras: [CameraSettings; 3],
    pub record_frame_times: bool,
    /// Module name of the service table to "run the console's own module".
    pub lle_modules: HashMap<String, bool>,
    pub video_encoder: VideoEncoderSettings,
}

/// Frame dumping (unit applets-misc-dumping).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoEncoderSettings {
    pub output_format: String,
    pub format_options: String,
    pub video_encoder: String,
    pub video_encoder_options: String,
    pub video_bitrate: u64,
    pub audio_encoder: String,
    pub audio_encoder_options: String,
    pub audio_bitrate: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            use_artic_base_controller: false,
            enable_gamemode: true,
            use_cpu_jit: true,
            use_fastinterp: true,
            use_native_execution: false,
            cpu_clock_percentage: 100,
            is_new_3ds: true,
            lle_applets: true,
            deterministic_async_operations: false,
            enable_required_online_lle_modules: false,
            use_virtual_sd: true,
            use_custom_storage: false,
            compress_cia_installs: false,
            async_fs_operations: true,
            region_value: REGION_AUTO,
            init_clock: InitClock::SystemTime,
            init_time: 946681277,
            init_time_offset: 0,
            init_ticks_type: InitTicks::Random,
            init_ticks_override: 0,
            battery_state_source: BatteryLevelSource::System,
            battery_charging: true,
            battery_level: 0,
            plugin_loader_enabled: false,
            allow_plugin_loader: true,
            steps_per_hour: 0,
            apply_region_free_patch: true,
            graphics_api: GraphicsApi::Vulkan,
            physical_device: 0,
            renderer_debug: false,
            pica_debugging: false,
            dump_command_buffers: false,
            spirv_shader_gen: true,
            disable_spirv_optimizer: true,
            async_shader_compilation: true,
            stand_in_shaders: StandInShaders::Auto,
            async_presentation: true,
            use_hw_shader: true,
            use_disk_shader_cache: true,
            use_limit_frames_ahead_of_gpu: false,
            latency_mode: LatencyMode::Standard,
            run_ahead_frames: 0,
            use_skip_duplicate_frames: false,
            shaders_accurate_mul: true,
            use_vsync: true,
            use_display_refresh_rate_detection: true,
            use_shader_jit: true,
            resolution_factor: 1.0,
            bottom_resolution_factor: 0.0,
            dynamic_resolution: false,
            antialiasing: AntiAliasingMethod::None,
            use_integer_scaling: false,
            frame_limit: 100.0,
            turbo_limit: 200.0,
            texture_filter: TextureFilter::NoFilter,
            texture_sampling: TextureSampling::GameControlled,
            fps_mod: String::new(),
            external_mods: String::new(),
            delay_game_render_thread_us: 0,
            simulate_3ds_gpu_timings: false,
            layout_option: LayoutOption::Default,
            swap_screen: false,
            upright_screen: false,
            secondary_display_layout: SecondaryDisplayLayout::OppositeScreenOnly,
            layouts_to_cycle: vec![
                LayoutOption::Default,
                LayoutOption::SingleScreen,
                LayoutOption::LargeScreen,
                LayoutOption::SideScreen,
                LayoutOption::HybridScreen,
                LayoutOption::CustomLayout,
            ],
            large_screen_proportion: 4.0,
            screen_gap: 0,
            small_screen_position: SmallScreenPosition::BottomRight,
            custom_top_x: 0,
            custom_top_y: 0,
            custom_top_width: 800,
            custom_top_height: 480,
            custom_bottom_x: 80,
            custom_bottom_y: 500,
            custom_bottom_width: 640,
            custom_bottom_height: 480,
            custom_second_layer_opacity: 100,
            aspect_ratio: AspectRatio::Default,
            wide_top_screen: false,
            screen_top_stretch: false,
            screen_top_leftright_padding: 0,
            screen_top_topbottom_padding: 0,
            screen_bottom_stretch: false,
            screen_bottom_leftright_padding: 0,
            screen_bottom_topbottom_padding: 0,
            portrait_layout_option: PortraitLayoutOption::PortraitTopFullWidth,
            custom_portrait_top_x: 0,
            custom_portrait_top_y: 0,
            custom_portrait_top_width: 800,
            custom_portrait_top_height: 480,
            custom_portrait_bottom_x: 80,
            custom_portrait_bottom_y: 500,
            custom_portrait_bottom_width: 640,
            custom_portrait_bottom_height: 480,
            bg_red: 0.0,
            bg_green: 0.0,
            bg_blue: 0.0,
            render_3d: StereoRenderOption::Off,
            factor_3d: 0,
            swap_eyes_3d: false,
            render_3d_which_display: StereoWhichDisplay::None,
            mono_render_option: MonoRenderOption::LeftEye,
            cardboard_screen_size: 85,
            cardboard_x_shift: 0,
            cardboard_y_shift: 0,
            filter_mode: true,
            screen_upscaling: ScreenUpscaling::Filter,
            screen_upscaling_sharpness: 100,
            screen_upscaling_bottom: false,
            screen_supersampling: false,
            output_resolution: 100,
            pp_shader_name: "None (builtin)".into(),
            anaglyph_shader_name: "Dubois (builtin)".into(),
            shader_preset: String::new(),
            dump_textures: false,
            custom_textures: false,
            preload_textures: false,
            async_custom_loading: true,
            disable_right_eye_render: true,
            audio_emulation: AudioEmulation::Hle,
            enable_audio_stretching: false,
            enable_realtime_audio: true,
            volume: 1.0,
            output_type: SinkType::Auto,
            output_device: "Auto".into(),
            input_type: InputType::Auto,
            input_device: "Auto".into(),
            simulate_headphones_plugged: false,
            delay_start_for_lle_modules: true,
            use_gdbstub: false,
            gdbstub_port: 24689,
            instant_debug_log: false,
            game_card_read_timing: false,
            enable_rpc_server: false,
            toggle_unique_data_console_type: false,
            enable_exception_handler: false,
            web_api_url: String::new(),
            network_token: String::new(),
            log_filter: "*:Info".into(),
            log_regex_filter: String::new(),
            audio_muted: false,
            app_layout: [None, None],
            cameras: Default::default(),
            record_frame_times: false,
            lle_modules: HashMap::new(),
            video_encoder: VideoEncoderSettings::default(),
        }
    }
}

impl Settings {
    pub fn low_latency_pacing(&self) -> bool {
        self.latency_mode != LatencyMode::Standard
    }
    pub fn direct_front_buffer(&self) -> bool {
        self.latency_mode == LatencyMode::DirectFrontBuffer
    }
}
