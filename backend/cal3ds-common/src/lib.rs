// SPDX-License-Identifier: GPL-3.0-or-later
//! Helpers that no 3DS subsystem owns.
#![allow(unused_variables, dead_code)] // Stubs. The integrator removes this with the last todo!.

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
