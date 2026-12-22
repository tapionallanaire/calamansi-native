// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-settings`: Settings: keys, rf defaults, per-game overrides, INI reading, live-changeable set.
// Ported from azahar-rf src/android/app/src/main/jni/config.cpp, default_ini.h and
// org/citra/citra_emu/features/settings/utils/SettingsFile.kt. Copyright Citra / Azahar Emulator Project contributors.
//!
//! `config.ini` and `custom/<title id>.ini`, as the Kotlin settings screens write them. The key names
//! are those of `Settings`.
//!
//! The defaults here are those of the app, which differ from `Settings::default()` in places (accurate multiplication,
//! layout, own applets of the console): in the C++ too the Kotlin side has the last word.
//!
//! Five keys, `swap_screen`, `turbo_limit`, `layouts_to_cycle`, `delay_start_for_lle_modules` and
//! `deterministic_async_operations`, are not read by `config.cpp`, or from a section in which the app does not write them.
//! The Kotlin side hands the first ones over in other ways; the last two never arrived, although there are switches for
//! them. Here they are settings like the others.

mod ini;
mod keys;

use crate::files;
use crate::logging::{PROFILING, diagnostics};
use crate::settings::{Field, Value};
use cal3ds_api::Settings;
use cal3ds_api::settings::TextureFilter;
use ini::Ini;
use keys::KEYS;
use std::io;
use std::path::{Path, PathBuf};

const DEFAULT_INI: &str = include_str!("settings_files/default.ini");

/// A module of the console runs in place of ours with `LLE\<name> = true` below `[Debugging]`. The names are those of
/// `service_module_map`.
const LLE_MODULES: [&str; 41] = [
    "FS", "PM", "LDR", "PXI", "ERR", "AC", "ACT", "AM", "BOSS", "CAM", "CECD", "CFG", "DLP", "DSP", "FRD", "GSP",
    "HID", "IR", "MIC", "MVD", "NDM", "NEWS", "NFC", "NIM", "NS", "NWM", "PTM", "QTM", "CSND", "HTTP", "SOC", "SSL",
    "PS", "PLGLDR", "MCU", "CDC", "GPIO", "I2C", "MP", "PDN", "SPI",
];

/// One setting in the files.
struct Key {
    section: &'static str,
    name: &'static str,
    reader: Reader,
    /// As the file would have it. Empty for that of `Settings::default()`.
    default: &'static str,
    change: Change,
}

/// Whose rules count for a value.
#[derive(Clone, Copy, PartialEq)]
enum Reader {
    /// `config.cpp`: in its section only, and a title's own value counts even if it cannot be read.
    Core,
    /// The Kotlin side: in any section, and what cannot be read is as good as not there.
    App,
}

#[derive(Clone, Copy, PartialEq)]
enum Change {
    /// Has an effect in a running game.
    Live,
    /// The app does not let it be changed while a game runs, or has no screen for it.
    Restart,
}

impl Key {
    fn by_name(name: &str) -> Option<&'static Self> {
        KEYS.iter().find(|key| key.name == name)
    }

    /// `kind` is a value of the kind that is wanted.
    fn parse(&self, text: &str, kind: &Value) -> Option<Value> {
        match (self.reader, kind) {
            (_, Value::Text(_)) if self.name == "layouts_to_cycle" || self.name == "combo_button_buttons" => {
                let numbers = text.split(',').filter_map(|number| number.trim().parse::<i32>().ok());
                let numbers: Vec<String> = numbers.map(|number| number.to_string()).collect();
                // There has to be a layout to switch to.
                let usable = !numbers.is_empty() || self.name != "layouts_to_cycle";
                usable.then(|| Value::Text(numbers.join(",")))
            }
            (_, Value::Text(_)) => Some(text).filter(|text| !text.is_empty()).map(|text| Value::Text(text.into())),
            // `std::stoll`: base 10, unlike the other numbers. One that does not fit is no value.
            (_, Value::Int(_)) if self.name == "init_time" => {
                let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
                let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
                let number = text[..text.len() - digits.len() + end].parse::<i64>().ok()?;
                Some(Value::Int(number.into()))
            }
            (Reader::Core, Value::Bool(_)) => ini::boolean(text).map(Value::Bool),
            (Reader::Core, Value::Int(_)) => ini::integer(text).map(|number| Value::Int(number.into())),
            (Reader::Core, Value::Float(_)) => ini::real(text).map(Value::Float),
            (Reader::App, kind) => {
                let number = match text.to_ascii_lowercase().as_str() {
                    "true" => 1,
                    "false" => 0,
                    text => text.parse::<i32>().ok()?,
                };
                match (kind, number) {
                    (Value::Bool(_), 0 | 1) => Some(Value::Bool(number == 1)),
                    (Value::Bool(_), _) => None,
                    _ => Some(Value::Int(number.into())),
                }
            }
        }
    }

    /// For a key that is the app's alone, the default says the kind.
    fn app_default(&self) -> Value {
        match (self.default.parse(), self.default.parse()) {
            (Ok(value), _) => Value::Bool(value),
            (_, Ok(value)) => Value::Int(value),
            _ => Value::Text(self.default.into()),
        }
    }
}

/// The global file and that of a title.
pub struct SettingsFiles {
    global: Ini,
    title: Option<Ini>,
}

impl SettingsFiles {
    /// Writes the global file if there is none, or an empty one.
    pub fn open(config_dir: &Path, title_id: Option<u64>) -> io::Result<Self> {
        let path = global_file(config_dir);
        let mut text = read_text(&path)?.unwrap_or_default();
        if text.is_empty() {
            log::warn!(target: "Config", "No settings in {}. Creating the file from defaults...", path.display());
            text = DEFAULT_INI.into();
            if let Err(error) = files::write_atomic(&path, text.as_bytes()) {
                log::error!(target: "Config", "Could not write {}: {error}", path.display());
            }
        }
        let title = match title_id.filter(|&id| id != 0) {
            Some(id) => read_text(&title_file(config_dir, id))?,
            None => None,
        };
        Ok(Self::parse(&text, title.as_deref()))
    }

    fn parse(global: &str, title: Option<&str>) -> Self {
        Self { global: Ini::parse(global), title: title.map(Ini::parse) }
    }

    /// The settings to run with. A profiling build is there for its log, which people send in, so nothing set on the
    /// device may thin that out; `debug.azahar.log_more` asks for more of it (`Service.CECD:Debug`).
    pub fn settings(&self) -> Settings {
        let mut settings = self.stored();
        if PROFILING {
            settings.log_filter = "*:Info".into();
            if let Some(more) = diagnostics::property("debug.azahar.log_more") {
                settings.log_filter += &format!(" {more}");
            }
            settings.log_regex_filter.clear();
        }
        settings
    }

    fn stored(&self) -> Settings {
        let mut settings = Settings::default();
        for key in KEYS {
            let Some(field) = Field::by_key(key.name) else { continue };
            let kind = field.get(&settings);
            if let Some(default) = key.parse(key.default, &kind) {
                field.set(&mut settings, default);
            }
            let text = match key.reader {
                Reader::Core => self.core_text(key.section, key.name),
                Reader::App => self.app_text(key, &kind),
            };
            let Some(text) = text.filter(|text| !text.is_empty()) else { continue };
            if !key.parse(&text, &kind).is_some_and(|value| field.set(&mut settings, value)) {
                log::warn!(target: "Config", "The setting {} cannot be {text:?}", key.name);
            }
        }
        if self.core_text("Renderer", "use_frame_limit").and_then(|text| ini::boolean(&text)) == Some(false) {
            settings.frame_limit = 0.0;
        }
        for name in LLE_MODULES {
            let on = self.core_text("Debugging", &format!("LLE\\{name}")).and_then(|text| ini::boolean(&text));
            settings.lle_modules.insert(name.into(), on == Some(true));
        }
        // The renderer has no such filter any more. The app tells the user.
        if settings.texture_filter == TextureFilter::Anime4K {
            settings.texture_filter = TextureFilter::NoFilter;
        }
        settings
    }

    /// A setting of the app itself, which `Settings` does not have: `hitch_overlay_enable`, `swap_left_stick_dpad`,
    /// `screen_orientation` and so on. `None` for a key that is not the app's.
    pub fn app_value(&self, name: &str) -> Option<Value> {
        let key = Key::by_name(name).filter(|key| key.reader == Reader::App)?;
        let default = key.app_default();
        let text = self.app_text(key, &default);
        Some(text.and_then(|text| key.parse(&text, &default)).unwrap_or(default))
    }

    /// The motion and touch devices, for `HostInput`, which knows the defaults. Buttons arrive mapped from the app.
    pub fn input_lines(&self) -> Vec<(String, String)> {
        let names = ["motion_device", "touch_device", "udp_input_address", "udp_input_port", "udp_pad_index"];
        let line = |name: &str| {
            let text = self.core_text("Controls", name).filter(|text| !text.is_empty())?;
            let number = name == "udp_input_port" || name == "udp_pad_index";
            let text = if number { ini::integer(&text)?.to_string() } else { text };
            Some((name.to_owned(), text))
        };
        names.into_iter().filter_map(line).collect()
    }

    fn core_text(&self, section: &str, name: &str) -> Option<String> {
        self.title.as_ref().and_then(|title| title.get(section, name)).or_else(|| self.global.get(section, name))
    }

    fn app_text(&self, key: &Key, kind: &Value) -> Option<String> {
        let readable = |text: &str| key.parse(text, kind).map(|_| text.to_owned());
        [self.title.as_ref(), Some(&self.global)].into_iter().flatten().find_map(|ini| ini.last(key.name, readable))
    }
}

/// The global file with the title's file on top. A missing file or key means the default; an
/// unreadable value is logged and ignored.
///
/// A key that the title's file has hides the global one even if it is empty or cannot be read, as in the C++.
pub fn load(config_dir: &Path, title_id: Option<u64>) -> io::Result<Settings> {
    Ok(SettingsFiles::open(config_dir, title_id)?.settings())
}

/// The commented file that a fresh install gets.
///
/// The layout keys are below `[Layout]`, where they are read. In the C++ file they are below `[Storage]`, and a value
/// that somebody puts there has no effect.
pub fn default_ini() -> String {
    DEFAULT_INI.into()
}

/// Sets one `section/key` and leaves the rest of the file, comments included, as it is.
///
/// A value that the app would find in another section goes, or it could hide the new one: the Kotlin side writes
/// `turbo_limit` below `[Core]`, and the sections of a title's file come in any order.
///
/// Makes the file if there is none. `None` takes the key out, and the file away with it if that was all it held.
pub fn set_value(file: &Path, section: &str, key: &str, value: Option<&str>) -> io::Result<()> {
    let old = match files::read(file) {
        // Not `read_text`: what is not UTF-8 would be lost.
        Ok(data) => String::from_utf8(data).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
        Err(_) if !files::exists(file) => String::new(),
        Err(error) => return Err(error),
    };
    let others = match Key::by_name(key) {
        Some(Key { reader: Reader::App, .. }) => Ini::parse(&old).other_sections(section, key),
        _ => Vec::new(),
    };
    let cleared = others.iter().try_fold(old.clone(), |text, other| ini::with_value(&text, other, key, None));
    let new = cleared.and_then(|text| ini::with_value(&text, section, key, value)).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, format!("{section}/{key} cannot be {value:?} in a settings file"))
    })?;
    if new == old {
        Ok(())
    } else if value.is_none() && ini::is_bare(&new) {
        files::delete(file)
    } else {
        files::write_atomic(file, new.as_bytes())
    }
}

/// Changes a setting from inside a game: in the title's file if that has the setting, else in the global one.
pub fn set_current(config_dir: &Path, title_id: Option<u64>, key: &str, value: &str) -> io::Result<()> {
    let section = Key::by_name(key).map(|key| key.section);
    let section = section.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("No setting {key}")))?;
    let own = title_id.filter(|&id| id != 0).map(|id| title_file(config_dir, id));
    if let Some(own) = own {
        let has_it = |text: String| Ini::parse(&text).last(key, |_| Some(())).is_some();
        if read_text(&own)?.is_some_and(has_it) {
            return set_value(&own, section, key, Some(value));
        }
    }
    set_value(&global_file(config_dir), section, key, Some(value))
}

/// Whether a change of this setting has to wait for the next start of a game. The others, among them the upscaling,
/// the latency mode and Run-Ahead, apply at once.
pub fn needs_restart(key: &str) -> bool {
    Key::by_name(key).is_none_or(|key| key.change == Change::Restart)
}

pub fn global_file(config_dir: &Path) -> PathBuf {
    config_dir.join("config.ini")
}
/// Where the values are that a title has for itself.
pub fn title_file(config_dir: &Path, title_id: u64) -> PathBuf {
    title_folder(config_dir).join(format!("{title_id:016X}.ini"))
}
fn title_folder(config_dir: &Path) -> PathBuf {
    config_dir.join("custom")
}

/// Puts the default file in place of the global one.
pub fn reset_global(config_dir: &Path) -> io::Result<()> {
    files::write_atomic(&global_file(config_dir), DEFAULT_INI.as_bytes())
}
/// Removes the values of all titles.
pub fn reset_titles(config_dir: &Path) -> io::Result<()> {
    let folder = title_folder(config_dir);
    if files::exists(&folder) { files::delete_dir_all(&folder) } else { Ok(()) }
}

/// Switches native code execution off once where it is stored as on: in the global file and in every title's own.
/// Returns how many files changed. To be called before the first [`load`].
///
/// The builds that brought the setting had it on unless switched off, and a game came out wrong with it (Asphalt 3D).
/// It is off unless switched on now, and a device that has it stored as on starts from off as well. `done` is a file
/// of the app that remembers this: after that the switch is the user's again. After an error it is tried again at the
/// next start.
pub fn reset_native_execution_once(config_dir: &Path, done: &Path) -> io::Result<usize> {
    const KEY: (&str, &str) = ("Core", "use_native_execution");
    if files::exists(done) {
        return Ok(0);
    }
    let stored = |path: &Path| -> io::Result<Option<String>> {
        Ok(read_text(path)?.and_then(|text| Ini::parse(&text).get(KEY.0, KEY.1)))
    };
    let mut changed = 0;
    let global = global_file(config_dir);
    if stored(&global)?.and_then(|text| ini::boolean(&text)) == Some(true) {
        set_value(&global, KEY.0, KEY.1, Some(""))?;
        changed += 1;
    }
    let folder = title_folder(config_dir);
    let names = if files::is_dir(&folder) { files::list(&folder)? } else { Vec::new() };
    for path in names.iter().filter(|name| name.ends_with(".ini")).map(|name| folder.join(name)) {
        if !files::is_dir(&path) && stored(&path)?.is_some_and(|text| !text.is_empty()) {
            set_value(&path, KEY.0, KEY.1, None)?;
            changed += 1;
        }
    }
    files::write_atomic(done, b"")?;
    log::info!(target: "Config", "Native code execution: switched off once where it was on ({changed} files changed)");
    Ok(changed)
}

/// `None` if there is no such file.
fn read_text(path: &Path) -> io::Result<Option<String>> {
    match files::read(path) {
        Ok(data) => Ok(Some(String::from_utf8_lossy(&data).into_owned())),
        Err(_) if !files::exists(path) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;
