// SPDX-License-Identifier: GPL-3.0-or-later
//! The system services of the console, in Rust, and what they share with the loaders.
//!
//! One module per service group. `loader_api` is a contract of wave 0; the other modules belong to units.
//! The command tables were generated from the C++ `FunctionInfo` tables; ids and names in them are complete, except that
//! `act:a` had two unimplemented ids twice, of which the first is kept.
#![allow(unused_variables, dead_code)] // Stubs. The integrator removes this with the last todo!.

pub mod ac;
pub mod act;
pub mod am;
pub mod am_install;
pub mod applet_manager;
pub mod applets;
pub mod apt;
pub mod bcfnt;
pub mod boot_code;
pub mod boss;
pub mod bundled_mods;
pub mod cam;
pub mod cecd;
pub mod cfg;
pub mod csnd;
pub mod dlp;
pub mod dsp;
pub mod err;
pub mod frd;
pub mod frontend_camera;
pub mod fs;
pub mod gsp;
pub mod hid;
pub mod http;
pub mod ir;
pub mod ldr;
pub mod loader_api;
pub mod mcu;
pub mod mic;
pub mod movie;
pub mod mvd;
pub mod ndm;
pub mod news;
pub mod nfc;
pub mod nim;
pub mod ns;
pub mod nwm;
pub mod plgldr;
pub mod plugin_3gx;
pub mod pm;
pub mod ps;
pub mod ptm;
pub mod pxi;
pub mod qtm;
pub mod services;
pub mod sm;
pub mod soc;
pub mod ssl;
pub mod system_titles;
pub mod title_launch;
pub mod y2r;
pub mod y2r_convert;
