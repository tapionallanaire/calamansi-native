// SPDX-License-Identifier: GPL-3.0-or-later
//! Helpers that no 3DS subsystem owns.
#![cfg_attr(not(target_arch = "aarch64"), allow(unused_variables, dead_code))] // What only the handheld uses.

pub use bytemuck; // For `bit_fields!`.

pub mod base;
pub mod container;
pub mod files;
pub mod hitch_tracker;
pub mod host;
pub mod logging;
pub mod math;
pub mod settings;
pub mod settings_files;
pub mod speculation;
