// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::settings::fields::FIELDS;
use cal3ds_api::settings::*;
use std::sync::atomic::{AtomicU32, Ordering};

const TITLE: u64 = 0x0004_0000_000A_BC00;

/// A folder for one test, removed at its end.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("cal3ds-settings-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(path.join("custom")).unwrap();
        Self(path)
    }
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stored(global: &str, title: &str) -> Settings {
    SettingsFiles::parse(global, Some(title)).stored()
}

/// What the inih of the C++ program (5cc5e2c) makes of this file: text, `GetBoolean` with `false` and with `true` as
/// default, `GetInteger` and `GetReal` with -7 as default.
#[test]
fn files_are_read_as_inih_does() {
    let ini = Ini::parse(
        "\u{feff}k = before any section\n[A]\r\n; k = 9\nK=1 ; note\nk : 0x1F;kept\n  more ; cut\nkey = a=b:c\nx = 0\n\
         [a] tail\nx = 017abc\n[b\nkey = still in a\nno sign\n[B]\nkey =\nk = -2.5e1x\nx = Yes\n",
    );
    let expected = [
        ("", "k", Some(("before any section", false, true, -7, -7.0))),
        ("", "key", None),
        ("a", "k", Some(("1\n0x1F;kept\nmore", false, true, 1, 1.0))),
        ("A", "KEY", Some(("a=b:c\nstill in a", false, true, -7, -7.0))),
        ("A", "x", Some(("0\n017abc", false, true, 0, 0.0))),
        ("b", "k", Some(("-2.5e1x", false, true, -2, -25.0))),
        ("b", "key", Some(("", false, true, -7, -7.0))),
        ("b", "x", Some(("Yes", true, true, -7, -7.0))),
    ];
    for (section, key, value) in expected {
        let text = ini.get(section, key);
        let read = text.as_deref().map(|text| {
            let bool = ini::boolean(text);
            let (int, real) = (ini::integer(text).unwrap_or(-7), ini::real(text).unwrap_or(-7.0));
            (text, bool.unwrap_or(false), bool.unwrap_or(true), int, real)
        });
        assert_eq!(read, value, "{section}/{key}");
    }
}

#[test]
fn numbers_in_front_of_a_text() {
    for (text, int, real) in [
        ("017", Some(15), Some(17.0)),
        ("0x10", Some(16), Some(16.0)),
        ("-0x10", Some(-16), Some(-16.0)),
        ("09", Some(0), Some(9.0)),
        ("+3", Some(3), Some(3.0)),
        ("75.5%", Some(75), Some(75.5)),
        (".5", None, Some(0.5)),
        ("1e", Some(1), Some(1.0)),
        ("1.2.3", Some(1), Some(1.2)),
        ("99999999999999999999", Some(i64::MAX), Some(1e20)),
        ("-inf", None, Some(f64::NEG_INFINITY)),
        ("-", None, None),
        ("e5", None, None),
        ("", None, None),
    ] {
        assert_eq!((ini::integer(text), ini::real(text)), (int, real), "{text}");
    }
}

/// `Config::Reload` ends the C++ program if a key is neither in the default file nor on this list. Here each key also
/// has to be where it is read.
#[test]
fn the_default_file_has_every_key_in_its_section() {
    const OMITTED: [&str; 25] = [
        "fps_mod",
        "external_mods",
        "enable_gamemode",
        "use_custom_storage",
        "init_time_offset",
        "physical_device",
        "dump_command_buffers",
        "use_display_refresh_rate_detection",
        "screen_top_stretch",
        "screen_top_leftright_padding",
        "screen_top_topbottom_padding",
        "screen_bottom_stretch",
        "screen_bottom_leftright_padding",
        "screen_bottom_topbottom_padding",
        "mono_render_option",
        "log_regex_filter",
        "video_encoder",
        "video_encoder_options",
        "video_bitrate",
        "audio_encoder",
        "audio_encoder_options",
        "audio_bitrate",
        "enable_exception_handler",
        "use_gdbstub",
        "gdbstub_port",
    ];
    // Only the desktop program has these.
    const DESKTOP: [&str; 2] = ["output_format", "format_options"];
    let ini = Ini::parse(DEFAULT_INI);
    for key in KEYS.iter().filter(|key| !OMITTED.contains(&key.name)) {
        assert_eq!(ini.get(key.section, key.name).as_deref(), Some(""), "{}/{}", key.section, key.name);
    }
    for field in FIELDS {
        let known = Key::by_name(field.key).is_some();
        assert!(known || OMITTED.contains(&field.key) || DESKTOP.contains(&field.key), "{}", field.key);
    }
}

#[test]
fn keys_are_unique_and_lead_somewhere() {
    for (index, key) in KEYS.iter().enumerate() {
        assert!(KEYS[..index].iter().all(|other| other.name != key.name), "{}", key.name);
        let field = Field::by_key(key.name);
        assert!(field.is_some() || key.reader == Reader::App || key.name == "use_frame_limit", "{}", key.name);
        if let Some(field) = field.filter(|_| !key.default.is_empty()) {
            let value = key.parse(key.default, &field.get(&Settings::default()));
            assert!(field.set(&mut Settings::default(), value.unwrap()), "{}", key.name);
        }
    }
}

/// All values in which the app and the core differ, checked by hand against the Kotlin files.
#[test]
fn defaults_are_those_of_the_app() {
    let mut expected = Settings {
        lle_applets: false,
        shaders_accurate_mul: false,
        render_3d: StereoRenderOption::SideBySideFull,
        layout_option: LayoutOption::LargeScreen,
        small_screen_position: SmallScreenPosition::TopRight,
        large_screen_proportion: 2.25,
        custom_bottom_y: 480,
        custom_portrait_bottom_y: 480,
        init_time: 946731601,
        lle_modules: LLE_MODULES.iter().map(|name| (name.to_string(), false)).collect(),
        ..Settings::default()
    };
    for (camera, config) in expected.cameras.iter_mut().zip(["_back", "_front", "_back"]) {
        *camera = CameraSettings { name: "ndk".into(), config: config.into(), flip: 0 };
    }
    assert_eq!(stored("", ""), expected);
    assert_eq!(stored(DEFAULT_INI, ""), expected);
}

fn another(key: &Key, value: Value) -> Value {
    match value {
        Value::Bool(value) => Value::Bool(!value),
        Value::Int(0) => Value::Int(if key.name == "texture_filter" { 5 } else { 1 }),
        Value::Int(_) if key.name == "graphics_api" => Value::Int(0),
        Value::Int(value) => Value::Int(value - 1),
        Value::Float(value) if key.reader == Reader::App => Value::Float(value + 1.0),
        Value::Float(value) => Value::Float(if value == 0.0 { 0.25 } else { value * 0.5 }),
        Value::Text(_) if key.name == "layouts_to_cycle" => Value::Text("5,0".into()),
        Value::Text(_) => Value::Text(format!("a path/{}, 1", key.name)),
    }
}

/// Each key, in the global file and in a title's own.
#[test]
fn every_setting_comes_back_from_its_file() {
    let default = stored("", "");
    for key in KEYS {
        let Some(field) = Field::by_key(key.name) else { continue };
        let value = another(key, field.get(&default));
        let text = ini::with_value(DEFAULT_INI, key.section, key.name, Some(&value.to_string())).unwrap();
        let mut expected = default.clone();
        assert!(field.set(&mut expected, value), "{}", key.name);
        assert_ne!(expected, default, "{}", key.name);
        assert_eq!(stored(&text, ""), expected, "{}", key.name);
        assert_eq!(stored(DEFAULT_INI, &text), expected, "{}", key.name);
        // The title's file has the key, but empty.
        let hidden = key.reader == Reader::Core && Ini::parse(DEFAULT_INI).get(key.section, key.name).is_some();
        assert_eq!(stored(&text, DEFAULT_INI) == default, hidden, "{}", key.name);
    }
}

#[test]
fn a_title_is_over_the_global_file() {
    let global = "[Renderer]\nresolution_factor = 3\nframe_limit = 150\nlatency_mode = 1\nshader_preset = crt\n\
                  [Layout]\nswap_screen = 1\n[Debugging]\nLLE\\FS = true\nlle\\cecd = 1\n";
    let settings = stored(global, "[Renderer]\nresolution_factor = 4.5\n");
    assert_eq!((settings.resolution_factor, settings.frame_limit), (4.5, 150.0));
    assert_eq!((settings.latency_mode, settings.swap_screen), (LatencyMode::LowLatency, true));
    assert_eq!(
        (settings.lle_modules["FS"], settings.lle_modules["CECD"], settings.lle_modules["AM"]),
        (true, true, false)
    );

    // Empty or no number: the default and not the global value, but only where the core reads it.
    let own = "[Renderer]\nresolution_factor =\nframe_limit = fast\nlatency_mode = 9\nshader_preset =\n\
               [Layout]\nswap_screen =\n[Debugging]\nLLE\\FS = 0\n";
    let settings = stored(global, own);
    assert_eq!((settings.resolution_factor, settings.frame_limit), (1.0, 100.0));
    assert_eq!((settings.latency_mode, settings.shader_preset.as_str()), (LatencyMode::Standard, ""));
    assert!(settings.swap_screen && !settings.lle_modules["FS"]);

    // The core looks into one section only, the app into all of them.
    let elsewhere = stored("[Core]\nturbo_limit = 300\nframe_limit = 50\n[Storage]\nscreen_gap = 5\n", "");
    assert_eq!((elsewhere.turbo_limit, elsewhere.frame_limit, elsewhere.screen_gap), (300.0, 100.0, 0));
}

#[test]
fn values_are_brought_into_range() {
    let settings = stored(
        "[Core]\ncpu_clock_percentage = 2\n[Renderer]\nresolution_factor = 40\nscreen_upscaling_sharpness = 900\n\
         output_resolution = 1\ntexture_filter = 1\ngraphics_api = 1\nframe_limit = 9999\nbg_red = nan\n\
         custom_second_layer_opacity = 62.5\n[Audio]\nvolume = 3\n[Debugging]\ngdbstub_port = 70000\n",
        "",
    );
    assert_eq!((settings.cpu_clock_percentage, settings.resolution_factor), (5, 18.0));
    assert_eq!((settings.screen_upscaling_sharpness, settings.output_resolution), (200, 30));
    assert_eq!((settings.texture_filter, settings.graphics_api), (TextureFilter::NoFilter, GraphicsApi::Vulkan));
    assert_eq!((settings.frame_limit, settings.volume, settings.bg_red), (1000.0, 1.0, 0.0));
    assert_eq!((settings.custom_second_layer_opacity, settings.gdbstub_port), (62, 24689));
}

/// `std::stoll` takes no other base, and the C++ keeps the value from before if it throws.
#[test]
fn the_time_is_a_decimal_number() {
    let time = |text: &str| stored(&format!("[System]\ninit_time = {text}\n"), "").init_time;
    assert_eq!((time("0946731602"), time("+12 s"), time("0x10")), (946731602, 12, 0));
    for text in ["", "soon", "-", "99999999999999999999"] {
        assert_eq!(time(text), 946731601, "{text}");
    }
}

/// The files that the Kotlin side wrote have `turbo_limit` below `[Core]`, here behind `[Renderer]`.
#[test]
fn a_new_turbo_limit_is_not_hidden_by_that_of_another_section() {
    let folder = Folder::new();
    let title = format!("custom/{TITLE:016X}.ini");
    let own = folder.write(&title, "[Renderer]\nframe_limit = 90\n[Core]\nturbo_limit = 150\n");
    let turbo = || load(&folder.0, Some(TITLE)).unwrap().turbo_limit;
    assert_eq!(turbo(), 150.0);
    set_current(&folder.0, Some(TITLE), "turbo_limit", "300").unwrap();
    assert_eq!(turbo(), 300.0);
    std::fs::write(&own, "[Core]\nturbo_limit = 150\n").unwrap();
    set_value(&own, "Renderer", "turbo_limit", None).unwrap();
    assert!(!own.exists());
    // What the core reads counts in its section only, and stays in the others.
    let global = folder.write("config.ini", "[Core]\nframe_limit = 1\n");
    set_value(&global, "Renderer", "frame_limit", Some("50")).unwrap();
    assert!(std::fs::read_to_string(&global).unwrap().starts_with("[Core]\nframe_limit = 1\n"));
}

#[test]
fn without_the_limiter_there_is_no_limit() {
    let global = "[Renderer]\nuse_frame_limit = false\nframe_limit = 150\n";
    assert_eq!(stored(global, "").frame_limit, 0.0);
    assert_eq!(stored(global, "[Renderer]\nuse_frame_limit = 1\n").frame_limit, 150.0);
}

#[test]
fn values_of_the_app_and_devices() {
    let files = SettingsFiles::parse(
        "[Layout]\nhitch_overlay_enable = 1\nscreen_orientation = 8\nperformance_overlay_position = x\n\
         layouts_to_cycle = ,\n[Controls]\nswap_left_stick_dpad = yes\ncombo_button_buttons = 700, x, 5\n\
         motion_device =\ntouch_device = engine:cemuhookudp,min_x:1\nudp_input_port = 0x10 or so\n",
        Some("[Layout]\nhitch_overlay_enable = false\n"),
    );
    let value = |key| files.app_value(key).unwrap();
    assert_eq!(value("hitch_overlay_enable"), Value::Bool(false));
    assert_eq!(value("performance_overlay_show_fps"), Value::Bool(true));
    // The Kotlin side does not know `yes`.
    assert_eq!(value("swap_left_stick_dpad"), Value::Bool(false));
    assert_eq!((value("screen_orientation"), value("performance_overlay_position")), (Value::Int(8), Value::Int(0)));
    assert_eq!(value("combo_button_buttons"), Value::Text("700,5".into()));
    assert_eq!(files.app_value("use_vsync"), None);
    assert_eq!(files.stored().layouts_to_cycle, Settings::default().layouts_to_cycle);
    let lines = [("touch_device", "engine:cemuhookudp,min_x:1"), ("udp_input_port", "16")];
    assert_eq!(files.input_lines(), lines.map(|(key, value)| (key.to_owned(), value.to_owned())));
}

#[test]
fn what_applies_in_a_running_game() {
    for key in ["screen_upscaling", "latency_mode", "run_ahead_frames", "swap_screen", "turbo_limit"] {
        assert!(!needs_restart(key), "{key}");
    }
    for key in [
        "region_value",
        "init_clock",
        "graphics_api",
        "stand_in_shaders",
        "fps_mod",
        "external_mods",
        "use_native_execution",
        "none",
    ] {
        assert!(needs_restart(key), "{key}");
    }
}

#[test]
fn one_value_changes_and_the_rest_stays() {
    let with = |text: &str, value| ini::with_value(text, "Core", "a", value);
    let set = |text: &str| with(text, Some("2")).unwrap();
    assert_eq!(set(""), "[Core]\na = 2\n");
    assert_eq!(set("[X]\r\nb=1"), "[X]\r\nb=1\r\n\r\n[Core]\r\na = 2\r\n");
    assert_eq!(set("# top\n[core]\n# about a\nA =\n\n[X]\na = 1\n"), "# top\n[core]\n# about a\na = 2\n\n[X]\na = 1\n");
    assert_eq!(set("[Core]\r\na=1 ; why\r\nb = 1\r\n"), "[Core]\r\na = 2 ; why\r\nb = 1\r\n");
    // Every further value of the key goes, or the two would be read as one text.
    assert_eq!(set("[Core]\na = 1\n  more\nb = 1\n[Core]\na = 3\n"), "[Core]\na = 2\nb = 1\n[Core]\n");
    assert_eq!(set("[Core]\nb = 1\n\n# X\n\n[X]\n"), "[Core]\nb = 1\n\n# X\na = 2\n\n[X]\n");
    assert_eq!(set("\u{feff}[Core]\na = 1"), "\u{feff}[Core]\na = 2");
    assert_eq!(with("[Core]\na = 1\n  more\n# b\nb = 1\n", None).unwrap(), "[Core]\n# b\nb = 1\n");
    // These would not be read back as they are.
    for value in ["1\n2", "1\n[X]", "a ; b", "1\n  2"] {
        assert_eq!(with("[Core]\na = 1\n", Some(value)), None, "{value:?}");
    }
    assert_eq!(ini::with_value("", "Core", "a = b", Some("1")), None);
}

#[test]
fn files_come_and_go() {
    let folder = Folder::new();
    let config = folder.0.join("new");
    assert_eq!(load(&config, Some(TITLE)).unwrap(), stored("", ""));
    assert_eq!(std::fs::read_to_string(global_file(&config)).unwrap(), default_ini());

    let own = title_file(&config, TITLE);
    assert!(own.ends_with("custom/00040000000ABC00.ini"));
    set_value(&own, "Core", "cpu_clock_percentage", None).unwrap();
    assert!(!own.exists());
    set_value(&own, "Core", "cpu_clock_percentage", Some("50")).unwrap();
    // The title has the one, not the other.
    set_current(&config, Some(TITLE), "cpu_clock_percentage", "70").unwrap();
    set_current(&config, Some(TITLE), "screen_gap", "7").unwrap();
    assert!(set_current(&config, Some(TITLE), "no_such_key", "7").is_err());
    let read =
        |title| load(&config, title).map(|settings| (settings.cpu_clock_percentage, settings.screen_gap)).unwrap();
    assert_eq!((read(Some(TITLE)), read(None), read(Some(0))), ((70, 7), (100, 7), (100, 7)));

    set_value(&own, "Core", "cpu_clock_percentage", None).unwrap();
    assert!(!own.exists(), "nothing is left in it");
    set_value(&own, "Core", "cpu_clock_percentage", Some("50")).unwrap();
    reset_titles(&config).unwrap();
    reset_titles(&config).unwrap();
    reset_global(&config).unwrap();
    assert_eq!(read(Some(TITLE)), (100, 0));

    // A file that cannot be read is not taken for a missing one, and what is not text is not written back.
    std::fs::remove_file(global_file(&config)).unwrap();
    std::fs::create_dir(global_file(&config)).unwrap();
    assert!(load(&config, None).is_err());
    let latin = folder.0.join("latin.ini");
    std::fs::write(&latin, b"[Core]\n# \xE9\n").unwrap();
    assert!(set_value(&latin, "Core", "a", Some("1")).is_err());
    assert_eq!(std::fs::read(&latin).unwrap(), b"[Core]\n# \xE9\n");
}

#[test]
fn native_execution_is_switched_off_once() {
    let folder = Folder::new();
    let global = folder.write("config.ini", "[Core]\n# about it\nuse_native_execution = true\nuse_cpu_jit = 1\n");
    let only = folder.write("custom/0004000000000001.ini", "[Core]\nuse_native_execution = 1\n");
    let more = folder.write("custom/0004000000000002.ini", "[Core]\nuse_native_execution = 0\nuse_cpu_jit = 0\n");
    let none = folder.write("custom/0004000000000003.ini", "[Core]\nuse_cpu_jit = 0\n");
    let done = folder.0.join("done");
    assert_eq!(reset_native_execution_once(&folder.0, &done).unwrap(), 3);
    let text = |path: &Path| std::fs::read_to_string(path).unwrap();
    assert_eq!(text(&global), "[Core]\n# about it\nuse_native_execution = \nuse_cpu_jit = 1\n");
    assert!(!only.exists());
    assert_eq!((text(&more), text(&none)), ("[Core]\nuse_cpu_jit = 0\n".into(), "[Core]\nuse_cpu_jit = 0\n".into()));
    // Now it is the user's.
    set_current(&folder.0, None, "use_native_execution", "true").unwrap();
    assert_eq!(reset_native_execution_once(&folder.0, &done).unwrap(), 0);
    assert!(load(&folder.0, None).unwrap().use_native_execution);
}
