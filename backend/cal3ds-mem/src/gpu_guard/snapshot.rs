// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-gpu-guard`: copies of volatile pages, and the memory they are kept in.

use super::zeroed;
use cal3ds_api::regions::PAGE_SIZE;
use parking_lot::Mutex;
use std::fmt;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::AtomicU8;

/// Buffers for snapshots. They are used again and only freed with the pool: [`crate::GuestSlice`]s into
/// them live as long as the guest memory, so a slice kept for too long reads newer bytes, as it could from
/// guest memory, but never freed memory.
#[derive(Default)]
pub(crate) struct BufferPool {
    /// `Vec`, not `Box`: a box may not be moved while pointers into it are in use.
    free: Mutex<Vec<Vec<AtomicU8>>>,
}

impl BufferPool {
    /// At least `len` bytes, whole pages. The content is undefined.
    pub fn take(self: &Arc<Self>, len: usize) -> Buffer {
        // Sizes by powers of two, so that the lists of a frame find each other's buffers.
        let size = len.max(PAGE_SIZE as usize).next_power_of_two();
        let mut free = self.free.lock();
        let found = free.iter().position(|bytes| bytes.len() == size).map(|at| free.swap_remove(at));
        drop(free);
        Buffer { bytes: found.unwrap_or_else(|| zeroed(size).into_vec()), pool: self.clone() }
    }
}

pub(crate) struct Buffer {
    bytes: Vec<AtomicU8>,
    pool: Arc<BufferPool>,
}

impl Buffer {
    /// Writable: the bytes are atomics.
    pub fn at(&self, offset: usize) -> NonNull<u8> {
        NonNull::from(&self.bytes[offset..]).cast()
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.pool.free.lock().push(std::mem::take(&mut self.bytes));
    }
}

/// Pages as they were at hand-over.
#[derive(Default)]
pub struct GpuSnapshot {
    /// Numbers of the pages in rising order, and their content in the same order.
    pub(super) pages: Vec<u32>,
    pub(super) bytes: Option<Buffer>,
}

impl GpuSnapshot {
    pub(super) fn page(&self, slot: usize) -> NonNull<u8> {
        self.bytes.as_ref().expect("a snapshot with pages has bytes").at(slot * PAGE_SIZE as usize)
    }
}

impl fmt::Debug for GpuSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuSnapshot").field("pages", &self.pages).finish_non_exhaustive()
    }
}
