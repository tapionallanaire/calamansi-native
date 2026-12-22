// SPDX-License-Identifier: GPL-3.0-or-later
//! A whole console: opens a title, runs it frame by frame, saves and loads its state.
//!
//! `session` is what the app holds and a contract of wave 0; the other modules belong to units.
#![allow(unused_variables, dead_code)] // Stubs. The integrator removes this with the last todo!.

pub mod bundled_mods;
pub mod cheats;
pub mod dumping;
pub mod external_mods;
pub mod gdbstub;
pub mod host_input;
pub mod loader;
pub mod loader_3dsx;
pub mod loader_artic;
pub mod loader_elf;
pub mod loader_ncch;
pub mod rpc;
pub mod run_ahead;
pub mod run_ahead_policy;
pub mod save_state;
pub mod session;
pub mod system;

pub use session::{BackendHandle, MovieRequest, OpenError, OpenRequest, RunOutcome};
pub use system::Backend;
