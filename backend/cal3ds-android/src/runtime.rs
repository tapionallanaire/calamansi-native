// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-android-runtime`: Android runtime: emulation thread placement, ADPF hints, Turnip driver probe and fallback order, display refresh, debug hooks.
//!
//! Where the emulation thread runs, what the system is told about its work, which Vulkan driver opens, and the rate
//! of the displays.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Keeps the calling thread off the slowest cores, if at least two faster ones exist.
pub fn place_emulation_thread() {
    todo!("rf-delta-android-runtime")
}

/// `APerformanceHint`. Does nothing where the system has none.
pub struct PerformanceHint {
    _private: (),
}

impl PerformanceHint {
    pub fn new(threads: &[i32], target: Duration) -> Self {
        todo!("rf-delta-android-runtime")
    }
    /// Work of one frame. `floor` is what Run-Ahead may need at once.
    pub fn report(&mut self, cpu: Duration, gpu: Option<Duration>, floor: Duration) {
        todo!("rf-delta-android-runtime")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriverChoice {
    /// The one the user picked, in the app's own folder.
    Custom(PathBuf),
    BuiltIn(PathBuf),
    System,
}

/// Tries the drivers in order and remembers one that crashed, for this app version and system build.
pub fn choose_driver(
    custom: Option<PathBuf>,
    built_in: Option<PathBuf>,
    state_dir: &Path,
    build: &str,
) -> DriverChoice {
    todo!("rf-delta-android-runtime")
}
/// For `OpenRequest::driver`.
pub fn open_driver(choice: &DriverChoice, native_library_dir: &Path) -> Option<Arc<libloading::Library>> {
    todo!("rf-delta-android-runtime")
}

/// The display mode to ask for: 60 Hz, or a multiple for a mod that draws more.
pub fn pick_refresh_rate(modes: &[f32], refresh_multiplier: u32) -> Option<f32> {
    todo!("rf-delta-android-runtime")
}
