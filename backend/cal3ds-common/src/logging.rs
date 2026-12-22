// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-logging-diagnostics`: Logging, debug checks, trace markers and the device diagnostics.
//!
//! Code logs through the `log` crate with the target as the class: `log::warn!(target: "Service.FS", ...)`.
//! This unit is the backend behind it, plus trace markers and debug toggles.

use std::path::PathBuf;

pub struct LogConfig {
    pub file: Option<PathBuf>,
    /// `*:Info Service.FS:Debug`, as in the C++ settings.
    pub filter: String,
    pub regex: String,
    /// Write each line at once, for crashes.
    pub instant: bool,
}
/// Installs the logger. A second call changes the filter only.
pub fn init(config: LogConfig) {
    todo!("common-logging-diagnostics")
}
pub fn flush() {
    todo!("common-logging-diagnostics")
}

/// Section in a system trace (ATrace on Android). Costs one atomic load while tracing is off.
#[must_use]
pub struct TraceSection(());
pub fn trace(name: &str) -> TraceSection {
    todo!("common-logging-diagnostics")
}
pub fn trace_counter(name: &str, value: i64) {
    todo!("common-logging-diagnostics")
}
/// Debug toggles of the C++ `TraceMarkers` experiments: each rule or shortcut that can be turned off to
/// find a fault. Read from `debug.*` properties on Android. Any environment variable goes into
/// `docs/env_switches.tsv`.
pub fn experiment(name: &'static str) -> bool {
    todo!("common-logging-diagnostics")
}
