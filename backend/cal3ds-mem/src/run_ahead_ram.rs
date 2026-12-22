// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-run-ahead`: Run-Ahead: input policy, RAM undo log, checkpoints and controller.
//!
//! Undo log of guest RAM for Run-Ahead: pages are write-protected at the checkpoint, the first write to
//! one keeps its old content, and the restore puts those back.
//!
//! It is the [`crate::WriteLog`] of guest memory: the log hears of writes that go past the protection.

use crate::GuestMemory;
use cal3ds_api::PAddr;
use std::sync::Arc;

pub struct RamDelta {
    memory: Arc<GuestMemory>,
}

impl RamDelta {
    pub fn new(memory: Arc<GuestMemory>) -> Self {
        Self { memory }
    }
    /// Starts to record at the current content.
    pub fn begin(&mut self) {
        todo!("core-root-run-ahead")
    }
    /// A write that the page protection does not see (host writes through another mapping).
    pub fn note_host_write(&self, addr: PAddr, len: u32) {
        todo!("core-root-run-ahead")
    }
    /// Puts memory back and returns the pages that changed, for the GPU caches and code invalidation.
    pub fn restore(&mut self) -> Vec<PAddr> {
        todo!("core-root-run-ahead")
    }
    /// Stops recording without a restore.
    pub fn end(&mut self) {
        todo!("core-root-run-ahead")
    }
}
