// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-memory`: page tables, the marks of pages, and the host's view that follows both.

use super::backing::Backing;
use super::{AccessKind, WriteLog};
use cal3ds_api::VAddr;
use cal3ds_api::regions::*;
use cal3ds_common::host::AddressSpaceView;
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};

const PAGE: usize = PAGE_SIZE as usize;

/// What a page table entry is. The JITs read it, so the numbers are fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PageKind {
    Unmapped = 0,
    /// The pointer is valid; load and store go straight to memory.
    Memory = 1,
    /// A GPU surface may be newer or must hear of writes: go through the slow path.
    Cached = 2,
    /// A debugger watches the page.
    Watchpoint = 3,
    CachedWatchpoint = 4,
}

impl PageKind {
    fn from_bits(bits: u8) -> Self {
        match bits {
            1 => Self::Memory,
            2 => Self::Cached,
            3 => Self::Watchpoint,
            4 => Self::CachedWatchpoint,
            _ => Self::Unmapped,
        }
    }
}

/// Another process's copy of a host view: told the same changes, in the same runs of pages. `offset` is a
/// guest address, `backing_offset` a place in the host pool. For the runner of native code execution.
pub trait ViewMirror: Send {
    fn map(&mut self, offset: usize, backing_offset: usize, len: usize, writable: bool);
    fn unmap(&mut self, offset: usize, len: usize);
    /// Everything is unmapped.
    fn reset(&mut self);
}

pub(super) type WatchHandler = Arc<dyn Fn(VAddr, u32, AccessKind) + Send + Sync>;

/// Lookup by virtual page. `ptrs` is null unless the kind is `Memory`. The decoder thread changes entries
/// while the emulation thread reads them, so a page goes off the fast path kind first and comes back
/// pointer first: who finds a null pointer then finds the kind that goes with it, or looks again.
/// The JITs load the pointer only.
pub struct PageTable {
    pub ptrs: Box<[AtomicPtr<u8>]>,
    pub kinds: Box<[AtomicU8]>,
    /// Taken after the lock for page marks (`GuestMemory::tables`).
    pub(super) state: Mutex<TableState>,
    pub(super) watch_handler: RwLock<Option<WatchHandler>>,
}

#[derive(Default)]
pub(super) struct TableState {
    /// Made when it is first asked for.
    pub view: Option<AddressSpaceView>,
    pub view_refused: bool,
    pub mirror: Option<Box<dyn ViewMirror>>,
    /// Pages without a pointer that the view shows all the same, readable only: a load there needs no
    /// announcing, a store faults and takes the slow path.
    read_only: HashMap<u32, *mut u8>,
    /// Entries that the view has yet to follow, so that it does so in runs of pages.
    changed: Vec<u32>,
    pub watched: HashMap<u32, WatchedPage>,
}

// SAFETY: the pointers go into guest memory, which is shared by design.
unsafe impl Send for TableState {}

pub(super) struct WatchedPage {
    pub count: u32,
    pub memory: *mut u8,
}

impl PageTable {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            // SAFETY: all zeros are null pointers and `Unmapped`. A rollback of Run-Ahead makes a table each time, so the
            // host gives its 9 MiB only where they are written.
            ptrs: unsafe { Box::new_zeroed_slice(PAGE_COUNT).assume_init() },
            kinds: unsafe { Box::new_zeroed_slice(PAGE_COUNT).assume_init() },
            state: Mutex::default(),
            watch_handler: RwLock::default(),
        })
    }

    #[inline]
    pub(super) fn ptr(&self, addr: u32) -> *mut u8 {
        self.ptrs[(addr >> PAGE_BITS) as usize].load(Ordering::Acquire)
    }
    #[inline]
    pub(super) fn kind(&self, addr: u32) -> PageKind {
        PageKind::from_bits(self.kinds[(addr >> PAGE_BITS) as usize].load(Ordering::Acquire))
    }
    pub(super) fn set_kind(&self, page: u32, kind: PageKind) {
        self.kinds[page as usize].store(kind as u8, Ordering::Release);
    }
    pub(super) fn set_ptr(&self, state: &mut TableState, page: u32, ptr: *mut u8) {
        self.ptrs[page as usize].store(ptr, Ordering::Release);
        state.note_change(page);
    }

    pub(super) fn clear(&self, state: &mut TableState, backing: &Backing) {
        for page in 0..PAGE_COUNT {
            self.kinds[page].store(PageKind::Unmapped as u8, Ordering::Release);
            self.ptrs[page].store(null_mut(), Ordering::Release);
        }
        state.read_only.clear();
        state.changed.clear();
        state.watched.clear();
        self.apply_to_view(state, backing, None, 0..PAGE_COUNT as u32, false);
    }

    pub(super) fn told_of_access(&self, addr: u32, len: usize, access: AccessKind) {
        let handler = self.watch_handler.read().clone();
        if let Some(handler) = handler {
            handler(VAddr(addr), len as u32, access);
        }
    }

    /// Brings the view up to the entries that changed, a run of pages at a time.
    pub(super) fn follow_changes(&self, state: &mut TableState, backing: &Backing, log: Option<&Arc<dyn WriteLog>>) {
        let mut changed = std::mem::take(&mut state.changed);
        if state.view.is_some() {
            changed.sort_unstable();
            changed.dedup();
            for run in changed.chunk_by(|a, b| a + 1 == *b) {
                self.apply_to_view(state, backing, log, run[0]..run[0] + run.len() as u32, false);
            }
        }
        changed.clear();
        state.changed = changed;
    }

    /// `only_map`: the view is empty there already.
    pub(super) fn apply_to_view(
        &self,
        state: &mut TableState,
        backing: &Backing,
        log: Option<&Arc<dyn WriteLog>>,
        pages: std::ops::Range<u32>,
        only_map: bool,
    ) {
        let TableState { view: Some(view), mirror, read_only, .. } = state else { return };
        self.walk_runs(read_only, backing, pages, |offset, len, shown| match shown {
            Some((backing_offset, writable)) => {
                if writable && let Some(log) = log {
                    // Mapping a page again takes away the write protection that the log waits on.
                    let memory = backing.base().wrapping_add(backing_offset);
                    log.view_made_writable(memory, view.base().as_ptr(), offset, len);
                }
                if !view.map(offset, backing_offset, len, writable) {
                    log::error!("the host refused to show {len:#X} bytes at {offset:#010X} of a view");
                }
                if let Some(mirror) = mirror {
                    mirror.map(offset, backing_offset, len, writable);
                }
            }
            None if only_map => {}
            None => {
                view.unmap(offset, len);
                if let Some(mirror) = mirror {
                    mirror.unmap(offset, len);
                }
            }
        });
    }

    /// What the view is to show, in runs: offset, length and either the place in the backing and whether it
    /// is writable, or nothing.
    fn walk_runs(
        &self,
        read_only: &HashMap<u32, *mut u8>,
        backing: &Backing,
        pages: std::ops::Range<u32>,
        mut run: impl FnMut(usize, usize, Option<(usize, bool)>),
    ) {
        let shown = |page: u32| -> Option<(usize, bool)> {
            let ptr = self.ptrs[page as usize].load(Ordering::Relaxed);
            let (ptr, writable) = if ptr.is_null() { (*read_only.get(&page)?, false) } else { (ptr, true) };
            Some((backing.offset_of(ptr)?, writable))
        };
        let mut page = pages.start;
        let mut now = if pages.is_empty() { None } else { shown(page) };
        while page < pages.end {
            let mut count = 1;
            let mut next = None;
            while page + count < pages.end {
                next = shown(page + count);
                let goes_on = match (now, next) {
                    (None, None) => true,
                    (Some((at, writable)), Some((next_at, next_writable))) => {
                        writable == next_writable && next_at == at + count as usize * PAGE
                    }
                    _ => false,
                };
                if !goes_on {
                    break;
                }
                count += 1;
            }
            run(page as usize * PAGE, count as usize * PAGE, now);
            page += count;
            now = next;
        }
    }

    pub(super) fn set_mirror(&self, state: &mut TableState, backing: &Backing, mirror: Option<Box<dyn ViewMirror>>) {
        state.mirror = mirror;
        let TableState { view: Some(_), mirror: Some(mirror), read_only, .. } = state else { return };
        mirror.reset();
        self.walk_runs(read_only, backing, 0..PAGE_COUNT as u32, |offset, len, shown| {
            if let Some((backing_offset, writable)) = shown {
                mirror.map(offset, backing_offset, len, writable);
            }
        });
    }
}

impl TableState {
    fn note_change(&mut self, page: u32) {
        if self.view.is_some() {
            self.changed.push(page);
        }
    }
    /// Null takes it back.
    pub fn set_read_only(&mut self, page: u32, memory: *mut u8) {
        if self.view.is_none() {
            return;
        }
        let before = if memory.is_null() { self.read_only.remove(&page) } else { self.read_only.insert(page, memory) };
        if before.unwrap_or(null_mut()) != memory {
            self.note_change(page);
        }
    }
}

/// Marks of the pages the rasterizer can reach, by virtual address: main memory shows at two addresses, and
/// a plugin's framebuffer at a third. The bits are also those of `describe_page`.
pub(super) mod mark {
    pub const CACHED: u8 = 1;
    /// Cached, and nothing newer than memory is held of it: loads need no announcing.
    pub const READABLE: u8 = 2;
    pub const WATCHED: u8 = 4;
    pub const ARMED: u8 = 8;
    pub const SHUT: u8 = 16;
    /// Any of these takes a page off the fast path.
    pub const SPECIAL: u8 = CACHED | WATCHED | ARMED | SHUT;
}

/// Changed under the lock for page marks, read without one.
pub(super) struct Marks(Box<[AtomicU8]>);

/// Virtual areas with marks: start and size.
const MARKED_AREAS: [(u32, u32); 4] = [
    (VRAM_VADDR, VRAM_SIZE),
    (LINEAR_HEAP_VADDR, LINEAR_HEAP_SIZE),
    (NEW_LINEAR_HEAP_VADDR, NEW_LINEAR_HEAP_SIZE),
    (PLUGIN_3GX_FB_VADDR, PLUGIN_3GX_FB_SIZE),
];

impl Marks {
    pub fn new() -> Self {
        let pages: u32 = MARKED_AREAS.iter().map(|(_, size)| size >> PAGE_BITS).sum();
        Self((0..pages).map(|_| AtomicU8::new(0)).collect())
    }
    fn index(addr: u32) -> Option<usize> {
        let mut first = 0;
        for (start, size) in MARKED_AREAS {
            let offset = addr.wrapping_sub(start);
            if offset < size {
                return Some((first + (offset >> PAGE_BITS)) as usize);
            }
            first += size >> PAGE_BITS;
        }
        None
    }
    #[inline]
    pub fn get(&self, addr: u32) -> u8 {
        Self::index(addr).map_or(0, |at| self.0[at].load(Ordering::Acquire))
    }
    #[inline]
    pub fn has(&self, addr: u32, bits: u8) -> bool {
        self.get(addr) & bits != 0
    }
    pub fn set(&self, addr: u32, bits: u8, on: bool) {
        if let Some(at) = Self::index(addr) {
            if on {
                self.0[at].fetch_or(bits, Ordering::AcqRel);
            } else {
                self.0[at].fetch_and(!bits, Ordering::AcqRel);
            }
        }
    }
    pub fn clear(&self) {
        for page in &self.0 {
            page.store(0, Ordering::Release);
        }
    }
}

/// Whether a page off the fast path may still be read in the host's view. What reads a page that is only
/// watched, or cached with nothing newer held of it, need not be told of.
pub(super) fn reads_through(kind: PageKind, marks: u8) -> bool {
    use mark::*;
    kind == PageKind::Cached
        && marks & SHUT == 0
        && if marks & CACHED != 0 { marks & READABLE != 0 } else { marks & (WATCHED | ARMED) != 0 }
}
