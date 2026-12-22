// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-concurrency-host`: Threads, queues, LRU and slot containers, arm64 host helpers and the fork's shared memory views.
//!
//! `std` covers `Condvar`, channels and `JoinHandle`; this has what it does not.

use std::sync::Arc;

/// A fixed set of named threads that run jobs in the order they come.
pub struct ThreadWorker {
    _private: (),
}

impl ThreadWorker {
    pub fn new(threads: usize, name: &'static str) -> Self {
        todo!("common-concurrency-host")
    }
    pub fn queue(&self, job: impl FnOnce() + Send + 'static) {
        todo!("common-concurrency-host")
    }
    /// Until every job queued before this call has run.
    pub fn wait_idle(&self) {
        todo!("common-concurrency-host")
    }
}

/// Lock-free ring for one producer and one consumer thread. `N` is a power of two.
pub struct RingBuffer<T, const N: usize> {
    slots: Box<[std::cell::UnsafeCell<T>]>,
}

// SAFETY: the unit keeps producer and consumer indices in atomics.
unsafe impl<T: Send, const N: usize> Sync for RingBuffer<T, N> {}

impl<T: Copy + Default, const N: usize> RingBuffer<T, N> {
    pub fn new() -> Self {
        todo!("common-concurrency-host")
    }
    /// Returns how many fitted.
    pub fn push(&self, items: &[T]) -> usize {
        todo!("common-concurrency-host")
    }
    pub fn pop(&self, out: &mut [T]) -> usize {
        todo!("common-concurrency-host")
    }
    pub fn len(&self) -> usize {
        todo!("common-concurrency-host")
    }
}

/// Index into a [`SlotVector`]. `NONE` is the C++ `NULL_SLOT`-style invalid id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct SlotId(pub u32);

impl SlotId {
    pub const NONE: Self = Self(u32::MAX);
    pub const fn is_some(self) -> bool {
        self.0 != u32::MAX
    }
}

/// Storage with stable ids that are used again after `remove`.
pub struct SlotVector<T> {
    slots: Vec<Option<T>>,
    free: Vec<u32>,
}

impl<T> Default for SlotVector<T> {
    fn default() -> Self {
        Self { slots: Vec::new(), free: Vec::new() }
    }
}

impl<T> SlotVector<T> {
    pub fn insert(&mut self, value: T) -> SlotId {
        todo!("common-concurrency-host")
    }
    pub fn remove(&mut self, id: SlotId) -> Option<T> {
        todo!("common-concurrency-host")
    }
    pub fn get(&self, id: SlotId) -> Option<&T> {
        todo!("common-concurrency-host")
    }
    pub fn get_mut(&mut self, id: SlotId) -> Option<&mut T> {
        todo!("common-concurrency-host")
    }
    /// Two different elements at once, for a copy between surfaces. `None` if `a == b` or either is gone.
    pub fn pair_mut(&mut self, a: SlotId, b: SlotId) -> Option<(&mut T, &mut T)> {
        todo!("common-concurrency-host")
    }
    pub fn iter(&self) -> impl Iterator<Item = (SlotId, &T)> {
        self.slots.iter().enumerate().filter_map(|(i, s)| Some((SlotId(i as u32), s.as_ref()?)))
    }
}

/// Kind of core a thread should run on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadRole {
    Emulation,
    GpuDecoder,
    Audio,
    Present,
    Background,
}
/// Name, priority and core affinity of the calling thread.
pub fn set_thread_role(name: &str, role: ThreadRole) {
    todo!("common-concurrency-host")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuFeatures {
    pub aes: bool,
    pub sha2: bool,
    pub crc32: bool,
    pub lse: bool,
    pub fp16: bool,
    pub dotprod: bool,
}
pub fn cpu_features() -> &'static CpuFeatures {
    todo!("common-concurrency-host")
}
/// Installed and available host memory, in bytes.
pub fn host_memory() -> (u64, u64) {
    todo!("common-concurrency-host")
}

/// Flushes the data cache and drops the instruction cache for freshly written code.
///
/// # Safety
/// `start..start + len` must be mapped.
pub unsafe fn sync_instruction_cache(start: *const u8, len: usize) {
    todo!("common-concurrency-host")
}

/// First library of `names` that loads. None of the callers may need it: they work without.
pub fn open_library(names: &[&str]) -> Option<Arc<libloading::Library>> {
    todo!("common-concurrency-host")
}
