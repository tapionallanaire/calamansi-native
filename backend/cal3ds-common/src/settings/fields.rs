// SPDX-License-Identifier: GPL-3.0-or-later
//! The settings by the key that the configuration files, the settings screens and the C++ program use for them.
// Ported from azahar-rf src/common/settings.h and setting_keys.h.in. Copyright Citra / Azahar Emulator Project contributors.

use cal3ds_api::settings::*;
use std::fmt;

/// A setting's value as a file has it. Enums are numbers.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i128),
    Float(f64),
    Text(String),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Bool(value) => value.fmt(f),
            Self::Int(value) => value.fmt(f),
            // Most are an f32, which has more digits as an f64 than anybody typed.
            Self::Float(value) => (*value as f32).fmt(f),
            Self::Text(value) => value.fmt(f),
        }
    }
}

/// One setting. Its kind is that of the value `get` gives, and its default is what `get` gives for
/// `Settings::default()`.
pub struct Field {
    pub key: &'static str,
    /// Lowest and highest value. Others are moved to the nearest of the two.
    pub range: Option<(f64, f64)>,
    get: fn(&Settings) -> Value,
    set: fn(&mut Settings, Value) -> bool,
}

impl Field {
    pub fn by_key(key: &str) -> Option<&'static Self> {
        FIELDS.iter().find(|field| field.key == key)
    }

    pub fn get(&self, settings: &Settings) -> Value {
        (self.get)(settings)
    }

    /// `false`, and no change, if the value is of another kind, does not fit its type, is not a number or names no
    /// variant of an enum. The C++ keeps such a number in its enum, and every `switch` over it goes to the default.
    pub fn set(&self, settings: &mut Settings, value: Value) -> bool {
        let value = match (value, self.range) {
            (Value::Int(value), Some((min, max))) => Value::Int(value.clamp(min as i128, max as i128)),
            (Value::Float(value), Some((min, max))) => Value::Float(value.clamp(min, max)),
            (value, _) => value,
        };
        (self.set)(settings, value)
    }
}

/// The settings of a title: `global` with the title's own values over it. Unlike the C++ program, which switches each
/// setting back by hand after a game and forgets some (aspect ratio, region, turbo speed), nothing of one title can
/// stay for the next, because `global` does not change. A value that cannot be used is logged and left out.
pub fn for_title<'a>(global: &Settings, own: impl IntoIterator<Item = (&'a str, Value)>) -> Settings {
    let mut settings = global.clone();
    for (key, value) in own {
        let shown = value.to_string();
        if !Field::by_key(key).is_some_and(|field| field.set(&mut settings, value)) {
            log::warn!(target: "Config", "The title's setting {key} cannot be {shown:?}");
        }
    }
    settings
}

trait Stored: Sized {
    fn to_value(&self) -> Value;
    fn from_value(value: Value) -> Option<Self>;
}

impl Stored for bool {
    fn to_value(&self) -> Value {
        Value::Bool(*self)
    }
    fn from_value(value: Value) -> Option<Self> {
        if let Value::Bool(value) = value { Some(value) } else { None }
    }
}

impl Stored for String {
    fn to_value(&self) -> Value {
        Value::Text(self.clone())
    }
    fn from_value(value: Value) -> Option<Self> {
        if let Value::Text(value) = value { Some(value) } else { None }
    }
}

macro_rules! stored_ints {
    ($($int:ty)*) => {$(
        impl Stored for $int {
            fn to_value(&self) -> Value {
                Value::Int((*self).into())
            }
            fn from_value(value: Value) -> Option<Self> {
                if let Value::Int(value) = value { value.try_into().ok() } else { None }
            }
        }
    )*};
}
stored_ints!(u8 u16 u32 i32 u64 i64);

impl Stored for f64 {
    fn to_value(&self) -> Value {
        Value::Float(*self)
    }
    fn from_value(value: Value) -> Option<Self> {
        match value {
            Value::Float(value) => Some(value).filter(|value| value.is_finite()),
            Value::Int(value) => Some(value as f64),
            _ => None,
        }
    }
}

impl Stored for f32 {
    fn to_value(&self) -> Value {
        Value::Float((*self).into())
    }
    fn from_value(value: Value) -> Option<Self> {
        f64::from_value(value).map(|value| value as f32).filter(|value| value.is_finite())
    }
}

macro_rules! stored_enums {
    ($($name:ident { $($variant:ident)* })*) => {$(
        impl Stored for $name {
            fn to_value(&self) -> Value {
                Value::Int(*self as i128)
            }
            fn from_value(value: Value) -> Option<Self> {
                let Value::Int(number) = value else { return None };
                [$(Self::$variant),*].into_iter().find(|variant| *variant as i128 == number)
            }
        }
        // Does not compile if a variant is missing above.
        const _: fn($name) = |value| match value { $($name::$variant => {})* };
    )*};
}
stored_enums! {
    InitClock { SystemTime FixedTime }
    InitTicks { Random Fixed }
    BatteryLevelSource { System Fixed }
    LayoutOption { Default SingleScreen LargeScreen SideScreen HybridScreen CustomLayout }
    PortraitLayoutOption { PortraitTopFullWidth PortraitCustomLayout PortraitOriginal }
    SecondaryDisplayLayout {
        None TopScreenOnly BottomScreenOnly SideBySide OppositeScreenOnly Original Hybrid LargeScreen
    }
    SmallScreenPosition { TopRight MiddleRight BottomRight TopLeft MiddleLeft BottomLeft AboveLarge BelowLarge }
    StereoRenderOption { Off SideBySide SideBySideFull Anaglyph Interlaced ReverseInterlaced CardboardVr }
    MonoRenderOption { LeftEye RightEye }
    StereoWhichDisplay { None Both PrimaryOnly SecondaryOnly }
    AudioEmulation { Hle Lle LleMultithreaded }
    AntiAliasingMethod { None Msaa2 Msaa4 Msaa8 Msaa16 }
    TextureFilter { NoFilter Anime4K Bicubic ScaleForce Xbrz Mmpx }
    TextureSampling { GameControlled NearestNeighbor Linear }
    StandInShaders { Off Auto On }
    LatencyMode { Standard LowLatency DirectFrontBuffer }
    ScreenUpscaling { Filter Sgsr1 Sgsr1Edge Light Cubic }
    AspectRatio { Default R16x9 R4x3 R21x9 R16x10 Stretch }
    SinkType { Auto Null Cubeb OpenAl }
    InputType { Auto Null Static Cubeb OpenAl }
}

/// `GetWorkingGraphicsAPI` of the C++: OpenGL (1), kept from an earlier build, runs with Vulkan, since this program has no
/// OpenGL renderer.
impl Stored for GraphicsApi {
    fn to_value(&self) -> Value {
        Value::Int(*self as i128)
    }
    fn from_value(value: Value) -> Option<Self> {
        match value {
            Value::Int(0) => Some(Self::Software),
            Value::Int(1 | 2) => Some(Self::Vulkan),
            _ => None,
        }
    }
}

/// Numbers with commas between them. The numbers are those of Android, where there are no separate windows.
impl Stored for Vec<LayoutOption> {
    fn to_value(&self) -> Value {
        let numbers: Vec<String> = self.iter().map(|layout| (*layout as u32).to_string()).collect();
        Value::Text(numbers.join(","))
    }
    fn from_value(value: Value) -> Option<Self> {
        let Value::Text(text) = value else { return None };
        let numbers = text.split(',').filter(|number| !number.trim().is_empty());
        numbers.map(|number| LayoutOption::from_value(Value::Int(number.trim().parse().ok()?))).collect()
    }
}

macro_rules! field {
    ($name:ident $(, $min:literal ..= $max:literal)?) => {
        field!(stringify!($name) => $name $(, $min..=$max)?)
    };
    ($key:expr => $first:ident $([$index:literal])? $(. $rest:ident)? $(, $min:literal ..= $max:literal)?) => {
        Field {
            key: $key,
            range: [$(($min, $max))?].first().copied(),
            get: |settings| settings.$first$([$index])?$(.$rest)?.to_value(),
            set: |settings, value| match Stored::from_value(value) {
                Some(value) => {
                    settings.$first$([$index])?$(.$rest)? = value;
                    true
                }
                None => false,
            },
        }
    };
}

/// Every setting that has a key, in the order of `GenerateSettingKeys.cmake`. Not here: `audio_muted`, which is not
/// stored, `lle_modules`, whose keys are `LLE\` and the name of a module, and `use_gles`, which this program has no use
/// for.
pub static FIELDS: &[Field] = &[
    field!(use_artic_base_controller),
    field!(enable_gamemode),
    field!(use_cpu_jit),
    field!(use_fastinterp),
    field!(use_native_execution),
    field!(cpu_clock_percentage, 5.0..=400.0),
    field!(is_new_3ds),
    field!(lle_applets),
    field!(deterministic_async_operations),
    field!(enable_required_online_lle_modules),
    field!(use_virtual_sd),
    field!(use_custom_storage),
    field!(compress_cia_installs),
    field!(async_fs_operations),
    field!(region_value),
    field!(init_clock),
    field!(init_time),
    field!(init_time_offset),
    field!(init_ticks_type),
    field!(init_ticks_override),
    field!(battery_state_source),
    field!(battery_charging),
    field!(battery_level, 0.0..=4.0),
    field!("plugin_loader" => plugin_loader_enabled),
    field!(allow_plugin_loader),
    field!(steps_per_hour),
    field!(apply_region_free_patch),
    field!(graphics_api, 0.0..=2.0),
    field!(physical_device),
    field!(renderer_debug),
    field!(pica_debugging),
    field!(dump_command_buffers),
    field!(spirv_shader_gen),
    field!(disable_spirv_optimizer),
    field!(async_shader_compilation),
    field!(stand_in_shaders),
    field!(async_presentation),
    field!(use_hw_shader),
    field!(use_disk_shader_cache),
    field!(shaders_accurate_mul),
    field!(use_vsync),
    field!(use_limit_frames_ahead_of_gpu),
    field!(latency_mode),
    field!(run_ahead_frames),
    field!(use_skip_duplicate_frames),
    field!(use_display_refresh_rate_detection),
    field!(use_shader_jit),
    field!(resolution_factor, 0.0..=18.0),
    field!(bottom_resolution_factor, 0.0..=18.0),
    field!(dynamic_resolution),
    field!(antialiasing),
    field!(frame_limit, 0.0..=1000.0),
    field!(turbo_limit, 0.0..=1000.0),
    field!(texture_filter),
    field!(texture_sampling),
    field!(fps_mod),
    field!(external_mods),
    field!(delay_game_render_thread_us, 0.0..=65000.0),
    field!(simulate_3ds_gpu_timings),
    field!(layout_option),
    field!(swap_screen),
    field!(upright_screen),
    field!(secondary_display_layout),
    field!(large_screen_proportion, 1.0..=16.0),
    field!(screen_gap),
    field!(small_screen_position),
    field!(custom_top_x),
    field!(custom_top_y),
    field!(custom_top_width),
    field!(custom_top_height),
    field!(custom_bottom_x),
    field!(custom_bottom_y),
    field!(custom_bottom_width),
    field!(custom_bottom_height),
    field!(custom_second_layer_opacity),
    field!(aspect_ratio),
    field!(wide_top_screen),
    field!(screen_top_stretch),
    field!(screen_top_leftright_padding),
    field!(screen_top_topbottom_padding),
    field!(screen_bottom_stretch),
    field!(screen_bottom_leftright_padding),
    field!(screen_bottom_topbottom_padding),
    field!(portrait_layout_option),
    field!(custom_portrait_top_x),
    field!(custom_portrait_top_y),
    field!(custom_portrait_top_width),
    field!(custom_portrait_top_height),
    field!(custom_portrait_bottom_x),
    field!(custom_portrait_bottom_y),
    field!(custom_portrait_bottom_width),
    field!(custom_portrait_bottom_height),
    field!(bg_red),
    field!(bg_green),
    field!(bg_blue),
    field!(render_3d),
    field!(factor_3d),
    field!(swap_eyes_3d),
    field!(render_3d_which_display),
    field!(mono_render_option),
    field!(cardboard_screen_size),
    field!(cardboard_x_shift),
    field!(cardboard_y_shift),
    field!(filter_mode),
    field!(screen_upscaling),
    field!(screen_upscaling_sharpness, 0.0..=200.0),
    field!(screen_upscaling_bottom),
    field!(screen_supersampling),
    field!(output_resolution, 30.0..=100.0),
    field!(pp_shader_name),
    field!(anaglyph_shader_name),
    field!(shader_preset),
    field!(dump_textures),
    field!(custom_textures),
    field!(preload_textures),
    field!(async_custom_loading),
    field!(disable_right_eye_render),
    field!(audio_emulation),
    field!(enable_audio_stretching),
    field!(enable_realtime_audio),
    field!(volume, 0.0..=1.0),
    field!(output_type),
    field!(output_device),
    field!(input_type),
    field!(input_device),
    field!(simulate_headphones_plugged),
    field!(delay_start_for_lle_modules),
    field!(use_gdbstub),
    field!(gdbstub_port),
    field!(instant_debug_log),
    field!(game_card_read_timing),
    field!(enable_rpc_server),
    field!(log_filter),
    field!(log_regex_filter),
    field!(toggle_unique_data_console_type),
    field!(enable_exception_handler),
    field!(use_integer_scaling),
    field!(layouts_to_cycle),
    field!("camera_inner_flip" => cameras[1].flip),
    field!("camera_outer_left_flip" => cameras[2].flip),
    field!("camera_outer_right_flip" => cameras[0].flip),
    field!("camera_inner_name" => cameras[1].name),
    field!("camera_inner_config" => cameras[1].config),
    field!("camera_outer_left_name" => cameras[2].name),
    field!("camera_outer_left_config" => cameras[2].config),
    field!("camera_outer_right_name" => cameras[0].name),
    field!("camera_outer_right_config" => cameras[0].config),
    field!("video_encoder" => video_encoder.video_encoder),
    field!("video_encoder_options" => video_encoder.video_encoder_options),
    field!("video_bitrate" => video_encoder.video_bitrate),
    field!("audio_encoder" => video_encoder.audio_encoder),
    field!("audio_encoder_options" => video_encoder.audio_encoder_options),
    field!("audio_bitrate" => video_encoder.audio_bitrate),
    field!(record_frame_times),
    field!(web_api_url),
    field!(network_token),
    field!("output_format" => video_encoder.output_format),
    field!("format_options" => video_encoder.format_options),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Key, type, whether titles have their own value in the desktop program, default, minimum and maximum, from
    /// `settings.h` by script. Enums have their number of variants.
    const CPP: &str = include_str!("cpp_defaults.tsv");

    fn row(line: &str) -> (&str, &str, &str, Option<(f64, f64)>) {
        let columns: Vec<&str> = line.split('\t').collect();
        let range = columns.get(5).map(|max| (columns[4].parse().unwrap(), max.parse().unwrap()));
        (columns[0], columns[1], columns[3].trim_matches('"'), range)
    }

    #[test]
    fn keys_defaults_and_ranges_are_those_of_the_cpp() {
        let mut keys = 0;
        for (key, kind, default, range) in CPP.lines().map(row).filter(|row| row.0 != "use_gles") {
            let field = Field::by_key(key).unwrap_or_else(|| panic!("{key} is missing"));
            let value = field.get(&Settings::default());
            assert_eq!(value.to_string(), default, "{key}");
            assert_eq!(field.range, range, "{key}");
            let expected = match kind {
                "bool" => matches!(value, Value::Bool(_)),
                "float" | "double" => matches!(value, Value::Float(_)),
                "string" | "vector<LayoutOption>" => matches!(value, Value::Text(_)),
                _ => matches!(value, Value::Int(_)),
            };
            assert!(expected, "{key} is a {kind}, not {value:?}");
            keys += 1;
        }
        assert_eq!(keys, 140);
    }

    #[test]
    fn enums_have_the_numbers_of_the_cpp() {
        for (key, kind, ..) in CPP.lines().map(row) {
            let Some(count) = kind.strip_prefix("enum ").map(|count| count.parse::<i128>().unwrap()) else { continue };
            let field = Field::by_key(key).unwrap();
            for number in 0..count {
                let mut settings = Settings::default();
                let taken = field.set(&mut settings, Value::Int(number));
                match (key, number) {
                    ("graphics_api", 1) => assert_eq!(settings.graphics_api, GraphicsApi::Vulkan),
                    ("output_type", 4) => assert!(!taken, "SDL"),
                    _ => assert_eq!((taken, field.get(&settings)), (true, Value::Int(number)), "{key}"),
                }
            }
            if field.range.is_none() {
                let mut settings = Settings::default();
                assert!(!field.set(&mut settings, Value::Int(count)), "{key}");
                assert_eq!(settings, Settings::default());
            }
        }
    }

    fn another(field: &Field) -> Value {
        match field.get(&Settings::default()) {
            Value::Bool(value) => Value::Bool(!value),
            Value::Int(0) => Value::Int(1),
            Value::Int(_) if field.key == "graphics_api" => Value::Int(0),
            Value::Int(value) => Value::Int(value - 1),
            Value::Float(value) => Value::Float(if value == 0.0 { 0.5 } else { value * 0.5 }),
            Value::Text(_) if field.key == "layouts_to_cycle" => Value::Text("5,0".into()),
            Value::Text(_) => Value::Text(field.key.into()),
        }
    }

    /// Each key reaches a place of its own, and together they reach all of `Settings`.
    #[test]
    fn every_setting_has_its_own_key() {
        let default = Settings::default();
        let mut all = default.clone();
        for field in FIELDS {
            let mut settings = default.clone();
            assert!(field.set(&mut settings, another(field)), "{}", field.key);
            for other in FIELDS {
                let expected = if other.key == field.key { another(field) } else { other.get(&default) };
                assert_eq!(other.get(&settings), expected, "{} after {}", other.key, field.key);
            }
            assert!(field.set(&mut all, another(field)));
        }
        let lines = |settings: &Settings| -> Vec<String> {
            let text = format!("{settings:#?}");
            // Without the elements of `layouts_to_cycle`, of which there may be fewer.
            text.lines().filter(|line| line.contains(": ")).map(Into::into).collect()
        };
        let (before, after) = (lines(&default), lines(&all));
        assert_eq!(before.len(), after.len());
        let same: Vec<&str> = before.iter().zip(&after).filter(|(a, b)| a == b).map(|(a, _)| a.trim()).collect();
        let blocks = ["layouts_to_cycle: [", "cameras: [", "video_encoder: VideoEncoderSettings {"];
        assert_eq!(same, [blocks[0], "audio_muted: false,", "app_layout: [", blocks[1], "lle_modules: {},", blocks[2]]);
    }

    #[test]
    fn values_out_of_range_are_moved_into_it() {
        let mut settings = Settings::default();
        let mut set = |key, value| {
            let field = Field::by_key(key).unwrap();
            (field.set(&mut settings, value), field.get(&settings))
        };
        assert_eq!(set("cpu_clock_percentage", Value::Int(1)), (true, Value::Int(5)));
        assert_eq!(set("battery_level", Value::Int(300)), (true, Value::Int(4)));
        assert_eq!(set("resolution_factor", Value::Float(18.25)), (true, Value::Float(18.0)));
        assert_eq!(set("output_resolution", Value::Int(-1)), (true, Value::Int(30)));
        assert_eq!(set("frame_limit", Value::Int(2000)), (true, Value::Float(1000.0)));
        // No range, or no number.
        assert_eq!(set("gdbstub_port", Value::Int(70000)), (false, Value::Int(24689)));
        assert_eq!(set("volume", Value::Float(f64::NAN)), (false, Value::Float(1.0)));
        assert_eq!(set("use_vsync", Value::Int(0)), (false, Value::Bool(true)));
        assert!(!set("layouts_to_cycle", Value::Text("0,9".into())).0);
    }

    /// The settings that the C++ program forgets to switch back are among them.
    #[test]
    fn a_title_leaves_nothing_for_the_next() {
        let global = Settings { frame_limit: 90.0, ..Settings::default() };
        let first = [
            ("aspect_ratio", Value::Int(3)),
            ("region_value", Value::Int(2)),
            ("turbo_limit", Value::Int(400)),
            ("no_such_key", Value::Int(1)),
            ("fps_mod", Value::Text("60fps".into())),
        ];
        let first = for_title(&global, first);
        assert_eq!((first.aspect_ratio, first.region_value, first.turbo_limit), (AspectRatio::R21x9, 2, 400.0));
        assert_eq!((first.fps_mod.as_str(), first.frame_limit), ("60fps", 90.0));
        assert_eq!(for_title(&global, []), global);
    }
}
