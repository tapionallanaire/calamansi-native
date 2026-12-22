// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-settings`: Settings: keys, rf defaults, per-game overrides, INI reading, live-changeable set.
//!
//! `config.ini` and `custom/<title id>.ini`, as the Kotlin settings screens write them. The key names
//! are those of `Settings`.

use cal3ds_api::Settings;
use std::io;
use std::path::Path;

/// The global file with the title's file on top. A missing file or key means the default; an
/// unreadable value is logged and ignored.
pub fn load(config_dir: &Path, title_id: Option<u64>) -> io::Result<Settings> {
    todo!("rf-delta-settings")
}
/// The commented file that a fresh install gets.
pub fn default_ini() -> String {
    todo!("rf-delta-settings")
}
/// Sets one `section/key` and leaves the rest of the file, comments included, as it is.
pub fn set_value(file: &Path, section: &str, key: &str, value: Option<&str>) -> io::Result<()> {
    todo!("rf-delta-settings")
}
