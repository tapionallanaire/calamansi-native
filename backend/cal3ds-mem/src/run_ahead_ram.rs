// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/run_ahead_ram.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-run-ahead`: Run-Ahead: input policy, RAM undo log, checkpoints and controller.
//!
//! Undo log of guest RAM for Run-Ahead: pages are write-protected at the checkpoint, the first write to
//! one keeps its old content, and the restore puts those back.
//!
//! It is the [`crate::WriteLog`] of guest memory: the log hears of writes that go past the protection.
//!
//! One slot of the log is for one frame played ahead, and there are two. Pages that are written each frame are copied
//! at its start instead of protected: a copy of 4 KiB costs less than a fault and two changes of the protection.
//!
//! Where the C++ differs:
//! - A frame that writes more pages than it may is only reported (`overflowed`), and what it wrote is still kept. The
//!   C++ keeps nothing past the limit, and the replay it then asks for goes back to a mixture of two moments.
//! - A page may be shown at several addresses. All of them are protected again when it is no longer copied ahead.
//! - The log stays with guest memory from the first checkpoint to the last, so it hears of pages that are mapped anew
//!   during a replay too.

use crate::memory::WriteLog;
use crate::{AddressSpace, FaultClient, GuestMemory, PageTable, add_fault_client_first, remove_fault_client};
use cal3ds_api::regions::{AXI_WRAM_PADDR, DSP_RAM_PADDR, FCRAM_PADDR, PAGE_BITS, PAGE_COUNT, PAGE_SIZE, VRAM_PADDR};
use cal3ds_api::{PAddr, VAddr};
use memmap2::{MmapMut, MmapRaw};
use parking_lot::Mutex;
use std::ffi::c_void;
use std::ops::Range;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicUsize, Ordering::*};

const PAGE: usize = PAGE_SIZE as usize;

/// Frames that can be taken back.
pub const SLOTS: usize = 2;
/// 32 MiB. A frame that writes more loads a level, say, and is not worth to be played ahead.
const MAX_DIRTY_PAGES: u32 = 8192;
/// 4 MiB, which take about 0.15 ms to copy with the memory of a phone.
const MAX_HOT_PAGES: usize = 1024;
/// Every so many frames is looked which of the pages copied ahead were written at all: comparing them all takes time.
const HOT_CHECK_INTERVAL: u32 = 4;
/// Looks in a row without a write, about a second, until a page is no longer copied ahead. Buffers that a game uses in
/// turn come back within 20 to 60 frames.
const HOT_IDLE_CHECKS: u8 = 16;
/// Longest store of translated code, and of its accesses that are carried out for it.
const LONGEST_STORE: u32 = 8;
const MAX_OPENED: usize = 2 * MAX_DIRTY_PAGES as usize;

/// States of a page in the slot that is written.
const CLEAN: u8 = 0;
const COPYING: u8 = 1;
const KEPT: u8 = 2;

/// In an entry of a slot, besides the page: a store found its view protected.
const BY_STORE: u32 = 1 << 31;
/// In [`UndoLog::shown_at`]: at more places than are noted.
const MORE: u32 = u32::MAX;

struct Region {
    base: *mut u8,
    addr: PAddr,
    /// Number of its first page. Pages are counted through all regions.
    first: u32,
    pages: u32,
    /// Its restored pages are reported.
    for_gpu: bool,
    /// Copied at each start: written by pointers that nobody announces.
    always_hot: bool,
}

impl Region {
    fn end(&self) -> u32 {
        self.first + self.pages
    }
    fn page(&self, page: u32) -> *mut u8 {
        self.base.wrapping_add((page - self.first) as usize * PAGE)
    }
}

/// The part that the decoder thread and the handler of faults use. They are told of writes only while the emulation
/// runs, and [`RamDelta`] changes the rest only while it stands still.
struct UndoLog {
    regions: Vec<Region>,
    limit: u32,
    /// Writes are kept.
    tracking: AtomicBool,
    states: Box<[AtomicU8]>,
    /// Entries of the slot that is written, and where that is.
    count: AtomicUsize,
    entries: AtomicPtr<AtomicU32>,
    saved: AtomicPtr<u8>,
    faults: AtomicU32,

    /// Host view of the process that runs, or null, and its table.
    view: AtomicPtr<u8>,
    table: AtomicPtr<PageTable>,
    /// By page of the view: write-protected by this. A hint, so that a page is not opened twice.
    closed: Box<[AtomicU8]>,
    /// Pages of the view opened since the last start.
    opened: Box<[AtomicU32]>,
    opened_count: AtomicUsize,
    /// That list or the notes below were too short: everything is to be protected again.
    arm_all: AtomicBool,
    /// By page of memory: where the view shows it, plus one; 0 for nowhere.
    shown_at: Box<[[AtomicU32; 2]]>,
    /// Parts of the view that were mapped writable since the last start.
    mapped: Mutex<Vec<Range<u32>>>,
}

// SAFETY: the pointers go to guest memory, slots, a view and its table, all of which `RamDelta` keeps alive while they
// are set. Two threads never copy to the same place of a slot, since `count` gives each place out once.
unsafe impl Send for UndoLog {}
// SAFETY: as above.
unsafe impl Sync for UndoLog {}

impl UndoLog {
    fn new(regions: Vec<Region>, limit: u32) -> Self {
        let pages = regions.last().map_or(0, Region::end) as usize;
        Self {
            regions,
            limit,
            tracking: AtomicBool::new(false),
            states: (0..pages).map(|_| AtomicU8::new(CLEAN)).collect(),
            count: AtomicUsize::new(0),
            entries: AtomicPtr::new(null_mut()),
            saved: AtomicPtr::new(null_mut()),
            faults: AtomicU32::new(0),
            view: AtomicPtr::new(null_mut()),
            table: AtomicPtr::new(null_mut()),
            closed: (0..PAGE_COUNT).map(|_| AtomicU8::new(0)).collect(),
            opened: (0..MAX_OPENED).map(|_| AtomicU32::new(0)).collect(),
            opened_count: AtomicUsize::new(0),
            arm_all: AtomicBool::new(true),
            shown_at: (0..pages).map(|_| Default::default()).collect(),
            mapped: Mutex::default(),
        }
    }

    fn region(&self, page: u32) -> &Region {
        self.regions.iter().find(|region| page < region.end()).expect("a page of a region")
    }
    fn page_of(&self, memory: *const u8) -> Option<u32> {
        self.regions.iter().find_map(|region| {
            let page = (memory as usize).checked_sub(region.base as usize)? / PAGE;
            (page < region.pages as usize).then(|| region.first + page as u32)
        })
    }
    /// Pages with a part in the range.
    fn pages_at(&self, addr: PAddr, len: u32) -> impl Iterator<Item = u32> {
        let (start, end) = (u64::from(addr.0), u64::from(addr.0) + u64::from(len));
        self.regions.iter().flat_map(move |region| {
            let base = u64::from(region.addr.0);
            let first = start.max(base);
            let last = end.min(base + u64::from(region.pages) * PAGE as u64);
            let page = |at: u64| region.first + ((at - base) >> PAGE_BITS) as u32;
            if first < last { page(first)..page(last - 1) + 1 } else { 0..0 }
        })
    }

    /// Keeps the page as it is, unless this slot has it already. Returns once it is kept, so that the caller may write.
    fn keep(&self, page: u32, by_store: bool) {
        let state = &self.states[page as usize];
        if state.load(Acquire) == KEPT {
            return;
        }
        if state.compare_exchange(CLEAN, COPYING, AcqRel, Acquire).is_err() {
            // The other thread is at it, for some 150 ns.
            while state.load(Acquire) == COPYING {
                std::hint::spin_loop();
            }
            return;
        }
        let at = self.count.fetch_add(1, AcqRel);
        // SAFETY: a slot has room for all pages, and each is kept once.
        unsafe {
            (*self.entries.load(Acquire).add(at)).store(page | if by_store { BY_STORE } else { 0 }, Relaxed);
            let to = self.saved.load(Acquire).add(at * PAGE);
            to.copy_from_nonoverlapping(self.region(page).page(page), PAGE);
        }
        state.store(KEPT, Release);
    }

    // The view

    fn table(&self) -> Option<&PageTable> {
        // SAFETY: `RamDelta` holds the table while it is set.
        unsafe { self.table.load(Acquire).as_ref() }
    }
    /// Page of memory that the view shows there for loads and stores.
    fn shown(&self, table: &PageTable, at: u32) -> Option<u32> {
        let memory = table.ptrs[at as usize].load(Acquire);
        if memory.is_null() { None } else { self.page_of(memory) }
    }
    fn note_shown(&self, table: &PageTable, page: u32, at: u32) {
        let places = &self.shown_at[page as usize];
        if places.iter().any(|place| place.load(Relaxed) == at + 1) {
            return;
        }
        let is_free = |place: &&AtomicU32| match place.load(Relaxed) {
            0 => true,
            MORE => false,
            old => self.shown(table, old - 1) != Some(page),
        };
        match places.iter().find(is_free) {
            Some(place) => place.store(at + 1, Relaxed),
            None => places[1].store(MORE, Relaxed),
        }
    }

    /// Changes the protection of pages of the view that show memory.
    fn protect(&self, table: &PageTable, pages: Range<u32>, writable: bool) -> bool {
        for closed in &self.closed[pages.start as usize..pages.end as usize] {
            closed.store(!writable as u8, Relaxed);
        }
        let view = self.view.load(Acquire);
        let at = |page: u32| view.wrapping_add(page as usize * PAGE);
        if !host::protect(at(pages.start), pages.len() * PAGE, if writable { host::WRITABLE } else { host::READABLE }) {
            return false;
        }
        // The decoder thread may have taken a page off the view meanwhile: first its pointer, then the page. If it was
        // done with both, the page that it left empty is open now. Shut, it is right in either case: an access faults
        // and is looked up.
        for page in pages {
            if table.ptrs[page as usize].load(SeqCst).is_null() {
                host::protect(at(page), PAGE, host::SHUT);
            }
        }
        true
    }
    /// Lets stores through to a page of the view.
    fn open(&self, table: &PageTable, at: u32) -> bool {
        if !self.protect(table, at..at + 1, true) {
            return false;
        }
        match self.opened.get(self.opened_count.fetch_add(1, AcqRel)) {
            Some(place) => place.store(at, Release),
            None => self.arm_all.store(true, Release),
        }
        true
    }
    /// Where the page is shown and shut.
    fn shut_places<'a>(&'a self, table: &'a PageTable, page: u32) -> impl Iterator<Item = u32> + 'a {
        self.shown_at[page as usize].iter().filter_map(move |place| {
            let at = place.load(Relaxed);
            let is_shut = at != 0
                && at != MORE
                && self.closed[at as usize - 1].load(Relaxed) != 0
                && self.shown(table, at - 1) == Some(page);
            is_shut.then(|| at - 1)
        })
    }
}

impl WriteLog for UndoLog {
    fn before_write(&self, addr: PAddr, len: u32) {
        let tracking = self.tracking.load(Acquire);
        // Perhaps a store of translated code that found its page shut, which the JIT carries out here. The ones after
        // it need not come the long way.
        let store = len <= LONGEST_STORE;
        if len == 0 || !tracking && !store {
            return;
        }
        let table = self.table().filter(|_| store);
        for page in self.pages_at(addr, len) {
            let shut = || table.into_iter().flat_map(|table| self.shut_places(table, page).map(move |at| (table, at)));
            // Kept before it is open: other threads may write there from then on.
            if tracking {
                self.keep(page, shut().next().is_some());
            }
            for (table, at) in shut() {
                self.open(table, at);
            }
        }
    }
    fn view_made_writable(&self, memory: *const u8, view: *mut u8, offset: usize, len: usize) {
        let pages = (len / PAGE) as u32;
        if self.tracking.load(Acquire)
            && let Some(first) = self.page_of(memory)
        {
            // What is mapped in one go is in one region or in several that follow each other.
            for page in first..(first + pages).min(self.states.len() as u32) {
                self.keep(page, false);
            }
        }
        if view == self.view.load(Acquire) {
            let first = (offset / PAGE) as u32;
            for closed in &self.closed[first as usize..(first + pages) as usize] {
                closed.store(0, Relaxed);
            }
            self.mapped.lock().push(first..first + pages);
        }
    }
}

impl FaultClient for UndoLog {
    fn fault(&self, addr: *const u8, write: bool, _: *mut c_void) -> bool {
        let view = self.view.load(Acquire);
        let Some(table) = self.table().filter(|_| write && !view.is_null()) else { return false };
        let Some(at) = (addr as usize).checked_sub(view as usize).map(|offset| offset / PAGE) else { return false };
        // Not mapped, or the rasterizer has it: the JIT's to look at.
        let Some(page) = (at < PAGE_COUNT).then(|| self.shown(table, at as u32)).flatten() else { return false };
        // In a replay, which is not taken back, the page is only opened.
        if self.tracking.load(Acquire) {
            self.keep(page, true);
            self.faults.fetch_add(1, Relaxed);
        }
        self.open(table, at as u32)
    }
}

/// What one frame has changed.
#[derive(Default)]
struct Slot {
    /// Room for all pages of memory. The host gives the pages of it when they are written.
    saved: Option<MmapRaw>,
    entries: Box<[AtomicU32]>,
    count: usize,
    /// Of `count`: kept at the start.
    ahead: usize,
    overflowed: bool,
}

/// The undo log of guest memory. Emulation thread, and between frames: the GPU is idle, or a page that its thread is
/// about to keep is counted in the wrong slot.
pub struct RamDelta {
    log: Arc<UndoLog>,
    /// `None` for a test's own memory. The log points into it.
    _memory: Option<Arc<GuestMemory>>,
    client: Option<Arc<dyn FaultClient>>,
    table: Option<Arc<PageTable>>,
    /// The oldest first.
    slots: [Slot; SLOTS],
    filled: usize,
    /// The newest slot is being written.
    running: bool,
    armed: bool,
    /// Parts of the view that may show memory, in order.
    runs: Vec<Range<u32>>,

    /// Pages that are copied ahead, apart from the regions where all are.
    hot: Vec<u32>,
    is_hot: Box<[bool]>,
    max_hot: usize,
    idle_checks: Box<[u8]>,
    commits: u32,
    last_faults: u32,
}

impl RamDelta {
    pub fn new(memory: Arc<GuestMemory>) -> Self {
        let mut first = 0;
        let regions = memory.regions().into_iter().map(|(addr, slice)| {
            let pages = (slice.len() / PAGE) as u32;
            let region = Region {
                base: slice.as_ptr().cast_mut(),
                addr,
                first,
                pages,
                for_gpu: matches!(addr.0, FCRAM_PADDR | VRAM_PADDR),
                // The DSP writes its memory by pointers, and the kernel its two pages.
                always_hot: matches!(addr.0, DSP_RAM_PADDR | AXI_WRAM_PADDR),
            };
            first += pages;
            region
        });
        let mut delta = Self::over(regions.collect(), MAX_DIRTY_PAGES, MAX_HOT_PAGES);
        delta._memory = Some(memory);
        delta
    }
    fn over(regions: Vec<Region>, limit: u32, max_hot: usize) -> Self {
        let log = Arc::new(UndoLog::new(regions, limit));
        let pages = log.states.len();
        Self {
            log,
            _memory: None,
            client: None,
            table: None,
            slots: Default::default(),
            filled: 0,
            running: false,
            armed: false,
            runs: Vec::new(),
            hot: Vec::new(),
            is_hot: vec![false; pages].into(),
            max_hot,
            idle_checks: vec![0; pages].into(),
            commits: 0,
            last_faults: 0,
        }
    }

    /// The process that runs, whose host view is protected. Without a view all its writes are announced.
    pub fn set_space(&mut self, table: &Arc<PageTable>, space: &AddressSpace) {
        let view = space.host_view().map_or(null_mut(), |view| view.base.as_ptr());
        if view == self.log.view.load(Relaxed) && self.table.as_ref().is_none_or(|old| Arc::ptr_eq(old, table)) {
            return;
        }
        self.forget_space();
        if view.is_null() {
            return;
        }
        self.log.table.store(Arc::as_ptr(table).cast_mut(), Release);
        self.log.view.store(view, Release);
        self.table = Some(table.clone());
        // Also what the rasterizer has now: it may give it back while there is no log to hear of that.
        self.runs = runs_of(0..PAGE_COUNT as u32, |at| space.is_mapped(VAddr(at << PAGE_BITS), PAGE_SIZE));
        if self.client.is_none() {
            let client: Arc<dyn FaultClient> = self.log.clone();
            add_fault_client_first(client.clone());
            self.client = Some(client);
        }
    }
    /// The view is looked at anew at the next [`Self::set_space`]: its areas have changed.
    pub fn forget_space(&mut self) {
        self.disarm();
        self.log.view.store(null_mut(), Release);
        self.log.table.store(null_mut(), Release);
        self.table = None;
        self.runs.clear();
        self.log.mapped.lock().clear();
        for places in &self.log.shown_at {
            places.iter().for_each(|place| place.store(0, Relaxed));
        }
    }

    /// Starts to record at the current content, in a new slot. `false` if there is none or no memory for it.
    pub fn begin(&mut self) -> bool {
        self.seal();
        if self.filled == SLOTS {
            return false;
        }
        let log = self.log.clone();
        let pages = log.states.len();
        let slot = &mut self.slots[self.filled];
        if slot.saved.is_none() {
            match MmapMut::map_anon(pages * PAGE) {
                Ok(memory) => slot.saved = Some(memory.into()),
                Err(error) => {
                    log::error!("no memory to play frames ahead: {error}");
                    return false;
                }
            }
            slot.entries = (0..pages).map(|_| AtomicU32::new(0)).collect();
        }
        let saved = slot.saved.as_ref().expect("made above").as_mut_ptr();
        log.saved.store(saved, Relaxed);
        log.entries.store(slot.entries.as_ptr().cast_mut(), Relaxed);
        log.faults.store(0, Relaxed);

        // Runs of pages in one piece. Nobody else writes yet.
        self.hot.sort_unstable();
        let mut count = 0;
        let mut copy = |region: &Region, first: u32, len: u32| {
            // SAFETY: the run is in the region, and each page is copied once, for which there is room.
            unsafe {
                saved.add(count * PAGE).copy_from_nonoverlapping(region.page(first), len as usize * PAGE);
            }
            for page in first..first + len {
                log.states[page as usize].store(KEPT, Relaxed);
                slot.entries[count].store(page, Relaxed);
                count += 1;
            }
        };
        for region in log.regions.iter().filter(|region| region.always_hot) {
            copy(region, region.first, region.pages);
        }
        for region in &log.regions {
            let start = self.hot.partition_point(|&page| page < region.first);
            let end = self.hot.partition_point(|&page| page < region.end());
            for run in self.hot[start..end].chunk_by(|a, b| a + 1 == *b) {
                copy(region, run[0], run.len() as u32);
            }
        }
        slot.ahead = count;
        log.count.store(count, Release);
        self.filled += 1;
        self.running = true;

        self.arm();
        log.tracking.store(true, Release);
        true
    }

    /// The frame has ended, and what it changed stays apart from what the next one does.
    pub fn seal(&mut self) {
        self.log.tracking.store(false, Release);
        if !std::mem::take(&mut self.running) {
            return;
        }
        let slot = &mut self.slots[self.filled - 1];
        slot.count = self.log.count.swap(0, AcqRel);
        slot.overflowed = slot.count > self.log.limit as usize;
        self.last_faults = self.log.faults.load(Relaxed);
        for entry in &slot.entries[..slot.count] {
            self.log.states[(entry.load(Relaxed) & !BY_STORE) as usize].store(CLEAN, Relaxed);
        }
    }

    /// The oldest frame was right: it cannot be taken back any more. The protection stays.
    pub fn commit(&mut self) {
        let ran = self.running;
        self.seal();
        if ran {
            self.choose_hot_pages();
        }
        if self.filled != 0 {
            self.slots[0].clear();
            self.slots.rotate_left(1);
            self.filled -= 1;
        }
    }
    /// Stops recording without a restore.
    pub fn end(&mut self) {
        while self.filled != 0 {
            self.commit();
        }
        self.disarm();
    }

    /// Puts memory back to the oldest slot's start and returns the pages that changed, in order, for the caches of the
    /// GPU and of translated code. `keep_armed`: the view stays protected for the slot that begins after the replay.
    pub fn restore(&mut self, keep_armed: bool) -> Vec<PAddr> {
        self.seal();
        if !keep_armed {
            self.disarm();
        }
        let log = &self.log;
        let mut restored = Vec::new();
        // The oldest copy of a page is the one from before all frames: later ones are passed over.
        for slot in &self.slots[..self.filled] {
            let Some(saved) = &slot.saved else { continue };
            for (at, entry) in slot.entries[..slot.count].iter().enumerate() {
                let entry = entry.load(Relaxed);
                let page = entry & !BY_STORE;
                if log.states[page as usize].swap(KEPT, Relaxed) == KEPT {
                    continue;
                }
                let region = log.region(page);
                let memory = region.page(page);
                // SAFETY: a page of guest memory and one of the slot. Nothing else runs.
                unsafe {
                    let saved = saved.as_ptr().add(at * PAGE);
                    if entry & BY_STORE == 0 && is_same(memory, saved) {
                        continue;
                    }
                    memory.copy_from_nonoverlapping(saved, PAGE);
                }
                if region.for_gpu {
                    restored.push(region.addr.offset((page - region.first) * PAGE_SIZE));
                }
            }
        }
        for slot in &mut self.slots[..self.filled] {
            for entry in &slot.entries[..slot.count] {
                log.states[(entry.load(Relaxed) & !BY_STORE) as usize].store(CLEAN, Relaxed);
            }
            slot.clear();
        }
        self.filled = 0;
        restored.sort_unstable_by_key(|addr| addr.0);
        restored
    }

    /// Whether a frame wrote so much that it is better taken back and not played ahead.
    pub fn overflowed(&self) -> bool {
        self.running && self.dirty_pages() > self.log.limit as usize
            || self.slots[..self.filled].iter().any(|slot| slot.overflowed)
    }
    /// Kept by the frame that runs, those copied ahead included.
    pub fn dirty_pages(&self) -> usize {
        self.log.count.load(Acquire)
    }
    pub fn hot_pages(&self) -> usize {
        self.hot.len()
    }
    /// Of the frame that runs, or of the last one: stores that found a page shut and came here.
    pub fn last_faults(&self) -> u32 {
        if self.running { self.log.faults.load(Relaxed) } else { self.last_faults }
    }
    pub fn filled_slots(&self) -> usize {
        self.filled
    }
    /// For [`GuestMemory::set_write_log`], from the first [`Self::begin`] until after [`Self::end`].
    pub fn write_log(&self) -> Arc<dyn WriteLog> {
        self.log.clone()
    }

    fn choose_hot_pages(&mut self) {
        let slot = &self.slots[self.filled - 1];
        let Some(saved) = &slot.saved else { return };
        let page_at = |at: usize| slot.entries[at].load(Relaxed);
        // Only pages whose store faulted: what the GPU and HLE write announces itself, and to copy that ahead would cost
        // 2 to 3 MiB a frame for nothing. Without a view nothing faults, and all are taken.
        let has_view = self.table.is_some();
        for entry in (slot.ahead..slot.count).map(page_at) {
            let page = entry & !BY_STORE;
            if (entry & BY_STORE != 0 || !has_view) && self.hot.len() < self.max_hot {
                self.is_hot[page as usize] = true;
                self.idle_checks[page as usize] = 0;
                self.hot.push(page);
            }
        }

        self.commits = self.commits.wrapping_add(1);
        if !self.commits.is_multiple_of(HOT_CHECK_INTERVAL) {
            return;
        }
        for at in 0..slot.ahead {
            let page = page_at(at);
            if self.is_hot[page as usize] {
                // SAFETY: as in `restore`.
                let idle = unsafe { is_same(self.log.region(page).page(page), saved.as_ptr().add(at * PAGE)) };
                let checks = &mut self.idle_checks[page as usize];
                *checks = if idle { *checks + 1 } else { 0 };
            }
        }
        let (log, is_hot) = (&self.log, &mut self.is_hot);
        self.hot.retain(|&page| {
            if self.idle_checks[page as usize] < HOT_IDLE_CHECKS {
                return true;
            }
            is_hot[page as usize] = false;
            // Its places in the view are open, and `arm` shuts what is in the list.
            for place in &log.shown_at[page as usize] {
                match place.load(Relaxed) {
                    0 => {}
                    MORE => log.arm_all.store(true, Relaxed),
                    at => match log.opened.get(log.opened_count.fetch_add(1, Relaxed)) {
                        Some(place) => place.store(at - 1, Relaxed),
                        None => log.arm_all.store(true, Relaxed),
                    },
                }
            }
            false
        });
    }

    /// Shuts all pages of the view that are not kept yet.
    fn arm(&mut self) {
        let Some(table) = self.table.clone() else { return };
        let log = self.log.clone();
        let is_cold = |at: u32| {
            log.shown(&table, at).is_some_and(|page| {
                log.note_shown(&table, page, at);
                log.states[page as usize].load(Acquire) == CLEAN
            })
        };
        let shut = |pages: Range<u32>| {
            for run in runs_of(pages, &is_cold) {
                log.protect(&table, run, false);
            }
        };
        let mapped = std::mem::take(&mut *log.mapped.lock());
        self.runs.extend(mapped.iter().cloned());
        if !mapped.is_empty() {
            self.runs.sort_unstable_by_key(|run| run.start);
            self.runs.dedup_by(|next, run| {
                let joins = next.start <= run.end;
                if joins {
                    run.end = run.end.max(next.end);
                }
                joins
            });
        }
        let all = log.arm_all.swap(false, AcqRel) || !self.armed;
        let opened = log.opened_count.swap(0, AcqRel).min(MAX_OPENED);
        if all {
            self.runs.iter().cloned().for_each(shut);
        } else {
            // In one call for pages in a row: each one interrupts the other cores.
            let mut pages: Vec<u32> = log.opened[..opened].iter().map(|place| place.load(Acquire)).collect();
            pages.sort_unstable();
            pages.dedup();
            for run in pages.chunk_by(|a, b| a + 1 == *b) {
                shut(run[0]..run[0] + run.len() as u32);
            }
            mapped.into_iter().for_each(shut);
        }
        self.armed = true;
    }
    fn disarm(&mut self) {
        let Some(table) = self.table.clone().filter(|_| std::mem::take(&mut self.armed)) else { return };
        for run in &self.runs {
            for run in runs_of(run.clone(), |at| !table.ptrs[at as usize].load(Acquire).is_null()) {
                self.log.protect(&table, run, true);
            }
        }
        self.log.opened_count.store(0, Relaxed);
    }
}

impl Drop for RamDelta {
    fn drop(&mut self) {
        self.log.tracking.store(false, Release);
        self.forget_space();
        if let Some(client) = &self.client {
            remove_fault_client(client);
        }
    }
}

impl Slot {
    fn clear(&mut self) {
        (self.count, self.ahead) = (0, 0);
        if std::mem::take(&mut self.overflowed) {
            // More of it may be in use than will be again.
            self.saved = None;
        }
    }
}

/// Parts of the range where all pages are of a kind.
fn runs_of(pages: Range<u32>, mut is: impl FnMut(u32) -> bool) -> Vec<Range<u32>> {
    let mut runs: Vec<Range<u32>> = Vec::new();
    for page in pages.filter(|&page| is(page)) {
        match runs.last_mut() {
            Some(run) if run.end == page => run.end += 1,
            _ => runs.push(page..page + 1),
        }
    }
    runs
}

/// # Safety
/// Two pages, which nobody writes meanwhile.
unsafe fn is_same(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller's.
    unsafe { std::slice::from_raw_parts(a, PAGE) == std::slice::from_raw_parts(b, PAGE) }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod host {
    pub const WRITABLE: i32 = libc::PROT_READ | libc::PROT_WRITE;
    pub const READABLE: i32 = libc::PROT_READ;
    pub const SHUT: i32 = libc::PROT_NONE;

    /// Whole pages of a view.
    pub fn protect(at: *mut u8, len: usize, protection: i32) -> bool {
        // SAFETY: the range is in the reservation of a view that `RamDelta` keeps alive.
        unsafe { libc::mprotect(at.cast(), len, protection) == 0 }
    }
}
/// Other hosts have no view.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod host {
    pub const WRITABLE: i32 = 0;
    pub const READABLE: i32 = 0;
    pub const SHUT: i32 = 0;

    pub fn protect(_: *mut u8, _: usize, _: i32) -> bool {
        false
    }
}

#[cfg(test)]
mod tests;
