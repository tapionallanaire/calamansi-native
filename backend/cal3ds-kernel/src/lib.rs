// SPDX-License-Identifier: GPL-3.0-or-later
//! HLE kernel: time, objects, processes, IPC, SVCs, and the frame that services plug into.
//!
//! `errors`, `kernel` and `machine` are contracts of wave 0; the other modules belong to units.
#![allow(unused_variables, dead_code)] // Stubs. The integrator removes this with the last todo!.

pub mod errors;
pub mod framework;
pub mod ipc;
pub mod kernel;
pub mod machine;
pub mod objects;
pub mod perf;
pub mod process;
pub mod svc;
pub mod timing;

pub use framework::{Module, ModuleEntry, ModuleId, Port, PortKind, RunAheadPolicy, Target};
pub use ipc::{Args, Lane, MappedBuffer, Reply, Request, Wake};
pub use kernel::{KObject, KRefMap, Kernel, Kind};
pub use machine::{DynModule, Extensions, Hooks, Machine};
pub use objects::{Reset, WakeReason};
pub use timing::{EventFn, EventId, Timing, TimingRemote};
