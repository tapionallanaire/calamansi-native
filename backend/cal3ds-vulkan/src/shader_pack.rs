// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-shader-presets`: RetroArch shader preset pack: download, unpack, preset listing.
//!
//! Installs the shader pack that the app downloaded (`ShaderPack.kt`). The download stays in the app.

use std::io;
use std::path::Path;

/// Unpacks presets and what they include into `folder`, and returns the presets' names.
pub fn install(zip: &Path, folder: &Path, progress: &dyn Fn(u64, u64) -> bool) -> io::Result<Vec<String>> {
    todo!("rf-delta-shader-presets")
}
pub fn presets(folder: &Path) -> Vec<String> {
    todo!("rf-delta-shader-presets")
}
