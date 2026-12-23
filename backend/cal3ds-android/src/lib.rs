// SPDX-License-Identifier: GPL-3.0-or-later
//! The backend on Android: the session behind the app's JNI calls, devices as a `Host`, and the parts of the system
//! that keep it fast. `crates/ctr-android` links this crate; the `extern "system"` functions of `session` end up in
//! `libcalamansi_native.so` with its own.
#![cfg_attr(not(target_os = "android"), allow(unused_variables, dead_code))] // What only the handheld uses.

pub mod game_info;
pub mod host;
pub mod runtime;
pub mod session;
