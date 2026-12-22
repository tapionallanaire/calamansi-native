// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-gpu-guard`: GPU/CPU shared-page guard, write counts, late writes and cell marks.
//!
//! With a decoder thread, queued GPU work reads guest memory later than the console would. This keeps the
//! game from changing that memory too early: ranges that queued work uses are armed, and a write to one
//! takes a copy, posts the write for later or waits.
//!
//! Lock order: the GPU core, then page marks, then this. Never wait for the GPU with a lock of this held.

use cal3ds_api::PAddr;
use std::sync::Arc;

/// What the decoder read a range as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GpuUse {
    Other = 0,
    VertexData,
    IndexData,
    Texture,
    CalledList,
}

/// Writes to a range since the start. A changed count means the content may have changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteCounts {
    pub cpu: u32,
    pub gpu: u32,
}

/// Which references of queued work to arm.
#[derive(Clone, Copy, Debug)]
pub struct ArmRequest<'a> {
    /// The list or transfer that is handed over, by its number in the queue.
    pub serial: u64,
    pub for_list: bool,
    pub for_transfer: bool,
    /// Work up to this serial was queued before, and up to `done` is finished.
    pub queued_before: u64,
    pub done: u64,
    pub source: Option<(PAddr, u32)>,
    /// What the work will write.
    pub written: &'a [(PAddr, u32)],
    /// Arm the bytes that were read, not whole pages.
    pub narrow: bool,
}

/// What arming did.
#[derive(Clone, Debug, Default)]
pub struct ArmedReads {
    pub snapshot_pages: u32,
    pub snapshot_bytes: u64,
    /// Copies of volatile pages that the decoder is to read instead of memory.
    pub snapshot: Option<Arc<GpuSnapshot>>,
}

/// Pages as they were at hand-over.
#[derive(Debug, Default)]
pub struct GpuSnapshot {
    pages: Vec<(PAddr, Box<[u8]>)>,
}

/// Counters for the figures in the log. Taking them sets them back.
#[derive(Clone, Copy, Debug, Default)]
pub struct GuardFigures {
    pub narrow_passes: u32,
    pub first_reads: u32,
    pub snapshot_reads: u32,
    pub snapshot_misses: u32,
    pub gpu_written_waits: u32,
    pub late_writes: u32,
    /// Volatile pages by the frames since their last change.
    pub volatile_ages: [u32; 8],
}

pub struct GpuGuard {
    _private: (),
}

impl GpuGuard {
    pub(crate) fn new() -> Self {
        todo!("core-root-gpu-guard")
    }

    /// Which 64-byte cells of the pages surfaces cover, so that a write beside a surface stays cheap.
    pub fn set_surface_cells(&self, addr: PAddr, len: u32, covered: bool) {
        todo!("core-root-gpu-guard")
    }
    pub fn clear_surface_cells(&self) {
        todo!("core-root-gpu-guard")
    }
    /// A surface is newer than memory there, or no longer.
    pub fn note_holds_newer(&self, addr: PAddr, len: u32, newer: bool) {
        todo!("core-root-gpu-guard")
    }

    /// Decoder thread: starts or stops recording. While off, every access waits instead.
    pub fn track_references(&self, on: bool) {
        todo!("core-root-gpu-guard")
    }
    /// Decoder thread: queued work read or wrote the range.
    pub fn note_gpu_read(&self, addr: PAddr, len: u32, what: GpuUse) {
        todo!("core-root-gpu-guard")
    }
    pub fn note_gpu_written(&self, addr: PAddr, len: u32) {
        todo!("core-root-gpu-guard")
    }
    /// Decoder thread: what it does now is a transfer, not a list.
    pub fn set_reader_is_transfer(&self, transfer: bool) {
        todo!("core-root-gpu-guard")
    }
    /// Emulation thread, when it hands work over.
    pub fn arm(&self, request: &ArmRequest<'_>) -> ArmedReads {
        todo!("core-root-gpu-guard")
    }
    /// Work up to `serial` is done: its references no longer hold writes back.
    pub fn disarm(&self, serial: u64) {
        todo!("core-root-gpu-guard")
    }
    pub fn disarm_all(&self) {
        todo!("core-root-gpu-guard")
    }

    pub fn write_counts(&self, addr: PAddr, len: u32) -> WriteCounts {
        todo!("core-root-gpu-guard")
    }
    /// A write that bypassed the guest path, such as a DMA by a service.
    pub fn note_cpu_written(&self, addr: PAddr, len: u32) {
        todo!("core-root-gpu-guard")
    }

    /// The range changes between frames while the GPU reads it, so a copy at hand-over saves waits.
    pub fn is_volatile(&self, addr: PAddr, len: u32) -> bool {
        todo!("core-root-gpu-guard")
    }
    /// Emulation thread, before it follows a list's draws: takes the marks of the last list back. `false`
    /// if no volatile page holds vertex or index data; then every volatile page is copied.
    pub fn begin_wanted_copies(&self) -> bool {
        todo!("core-root-gpu-guard")
    }
    /// Emulation thread: the list about to be handed over reads the range.
    pub fn want_copy(&self, addr: PAddr, len: u32) {
        todo!("core-root-gpu-guard")
    }
    /// Decoder thread: reads through this snapshot until the next call.
    pub fn use_snapshot(&self, snapshot: Option<Arc<GpuSnapshot>>) {
        todo!("core-root-gpu-guard")
    }

    /// A write that waits until the work reading the range is done.
    pub fn post_late_write(&self, addr: PAddr, data: Vec<u8>) {
        todo!("core-root-gpu-guard")
    }
    /// Emulation thread, after `disarm`.
    pub fn apply_late_writes(&self, memory: &crate::GuestMemory) {
        todo!("core-root-gpu-guard")
    }

    pub fn take_figures(&self) -> GuardFigures {
        todo!("core-root-gpu-guard")
    }
    pub(crate) fn reset(&self) {
        todo!("core-root-gpu-guard")
    }
}

impl crate::GuestMemory {
    /// Decoder thread: `MemorySystem::GpuRead`. From the snapshot in use if it has the range, else from
    /// memory; the read is noted either way.
    pub fn gpu_read(&self, addr: PAddr, len: u32, what: GpuUse) -> Option<crate::GuestSlice<'_>> {
        todo!("core-root-gpu-guard")
    }
}
