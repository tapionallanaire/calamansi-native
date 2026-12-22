// SPDX-License-Identifier: GPL-3.0-or-later
//! Contracts shared by every backend crate. Wave 0 owns this crate: a unit that needs a change here
//! asks the integrator (see `backend/DESIGN.md`).

pub mod addr;
pub mod cpu;
pub mod dsp;
pub mod gpu;
pub mod host;
pub mod object;
pub mod pacing;
pub mod regions;
pub mod result;
pub mod settings;
pub mod state;

pub use addr::{PAddr, VAddr};
pub use bytemuck::{Pod, Zeroable};
pub use cpu::{CpuState, Halt, SvcExit, ThreadContext};
pub use object::{Handle, KRef, ObjId};
pub use result::{ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, code_of};
pub use settings::Settings;
pub use state::{State, StateError, StateMode, StateReader, StateWriter};
