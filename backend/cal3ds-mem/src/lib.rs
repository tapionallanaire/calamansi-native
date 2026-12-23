// SPDX-License-Identifier: GPL-3.0-or-later
//! Guest memory: RAM, page tables, the marks that keep GPU caches coherent, and the undo log of
//! Run-Ahead. Everything here is `Send + Sync`; guest loads and stores take no lock.
#![allow(unused_variables, dead_code)] // Stubs. The integrator removes this with the last todo!.

pub mod gpu_guard;
pub mod memory;
pub mod run_ahead_ram;

pub use gpu_guard::{ArmRequest, ArmedReads, GpuGuard, GpuUse, WriteCounts};
pub use memory::{
    AccessKind, AddressSpace, FaultClient, GuestMemory, GuestSlice, GuestWrite, HostView, PageKind, PageMark,
    PageTable, ViewMirror, WriteGuardLayout, WriteLog, add_fault_client, add_fault_client_first,
    remove_fault_client,
};
