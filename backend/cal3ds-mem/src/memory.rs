// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory.cpp, memory.h and memory/guest_write.h. Copyright Citra / Azahar
// Emulator Project contributors.
//! Unit `core-root-memory`: Memory system: physical backing, page tables, host view, slow paths and rasterizer flush.
//!
//! `Memory::MemorySystem` split by who needs what: [`GuestMemory`] is the physical memory that all
//! threads share, [`AddressSpace`] is one process's view of it.

mod backing;
mod fault;
mod rules;
mod table;
#[cfg(test)]
mod tests;

pub use fault::{FaultClient, add_fault_client, remove_fault_client};
pub use rules::WriteGuardLayout;
pub use table::{PageKind, PageTable, ViewMirror};

use crate::gpu_guard::GpuGuard;
use backing::{Backing, REGIONS, View, region_offset};
use bytemuck::Pod;
use cal3ds_api::gpu::{GpuWait, RasterizerHooks};
use cal3ds_api::regions::*;
use cal3ds_api::{PAddr, StateError, StateMode, StateReader, StateWriter, VAddr};
use parking_lot::{Mutex, RwLock};
use rules::{FlushMode, GuardRules};
use std::io;
use std::marker::PhantomData;
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock, Weak};
use table::{Marks, TableState, WatchedPage, mark, reads_through};

const PAGE: usize = PAGE_SIZE as usize;
/// Luma3DS shows main memory and IO to plugins with this bit set, past the page tables.
const LUMA_ALIAS_BIT: u32 = 0x8000_0000;

/// Reasons to take a page off the fast path. Each is set and cleared by its own owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageMark {
    /// The rasterizer cache holds a surface there.
    Cached,
    /// Not a reason but the opposite: of a page that is `Cached`, nothing newer than memory is held, so loads
    /// need no announcing. Ends by itself when the page stops being cached.
    Readable,
    /// Draws read the page in place (`vk_guest_memory`): stores are announced, loads need not be.
    Watched,
    /// Queued GPU work refers to it.
    Armed,
    /// Queued GPU work writes it: neither loads nor stores go straight to memory.
    Shut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessKind {
    Read,
    Write,
}

/// Run-Ahead's undo log, told of writes to guest memory before they are made.
pub trait WriteLog: Send + Sync {
    fn before_write(&self, addr: PAddr, len: u32);
    /// `len` bytes at `offset` of the host view at `view` are about to be mapped writable; they show `memory`.
    /// Write protection that the log put there is gone after this. Called with the locks of page marks and page
    /// table held, on the decoder thread too: it must not mark, map or watch pages.
    fn view_made_writable(&self, memory: *const u8, view: *mut u8, offset: usize, len: usize);
}

/// A window on guest RAM. Not a `&[u8]`, because the game or the GPU thread may write it meanwhile.
#[derive(Clone, Copy)]
pub struct GuestSlice<'a> {
    ptr: NonNull<u8>,
    len: usize,
    memory: PhantomData<&'a GuestMemory>,
}

// SAFETY: a pointer into a mapping that lives as long as `GuestMemory`, which is `Sync`; the accessors
// copy with raw reads.
unsafe impl Send for GuestSlice<'_> {}

impl<'a> GuestSlice<'a> {
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// For Vulkan imports and SIMD decoders. The bytes may change while they are read.
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }
    pub fn read<T: Pod>(&self, offset: usize) -> Option<T> {
        let from = self.sub(offset, size_of::<T>())?;
        // SAFETY: `sub` checked the range, and any bytes make a `Pod`.
        Some(unsafe { from.as_ptr().cast::<T>().read_unaligned() })
    }
    /// `false`, and `out` untouched, if the range is not all inside.
    pub fn copy_to(&self, offset: usize, out: &mut [u8]) -> bool {
        let Some(from) = self.sub(offset, out.len()) else { return false };
        // SAFETY: `sub` checked the range; `out` is host memory, so the two do not overlap.
        unsafe { from.as_ptr().copy_to_nonoverlapping(out.as_mut_ptr(), out.len()) };
        true
    }
    /// Of other memory than the guest's own, such as a snapshot of it.
    ///
    /// # Safety
    /// `ptr` stays good for `len` bytes for as long as the guest memory.
    pub(crate) unsafe fn from_raw(ptr: NonNull<u8>, len: usize) -> Self {
        Self { ptr, len, memory: PhantomData }
    }
    pub fn sub(&self, offset: usize, len: usize) -> Option<GuestSlice<'a>> {
        if offset > self.len || len > self.len - offset {
            return None;
        }
        // SAFETY: at most one past the end.
        Some(Self { ptr: unsafe { self.ptr.add(offset) }, len, memory: PhantomData })
    }
}

/// Physical memory of the console and everything that watches it.
pub struct GuestMemory {
    rasterizer: OnceLock<Arc<dyn RasterizerHooks>>,
    /// Bookkeeping of what queued GPU work reads and writes (unit core-root-gpu-guard). Made at its first
    /// use.
    pub guard: LazyLock<GpuGuard, Box<dyn FnOnce() -> GpuGuard + Send>>,
    #[cfg(test)]
    test_guard: OnceLock<Box<dyn GuardRules + Send + Sync>>,

    backing: Arc<Backing>,
    new_3ds: bool,
    marks: Marks,
    /// Every page table that marks are shown in. Its lock is the one for page marks: one thread at a time
    /// changes marks, page kinds and views.
    tables: Mutex<Vec<Arc<PageTable>>>,
    /// Physical address, 0 for none.
    plugin_framebuffer: AtomicU32,
    unannounced_reads: AtomicU32,
    /// Reads and writes of the game that the rasterizer was told of.
    announced: [AtomicU32; 2],
    checkpoint: AtomicBool,

    has_write_guard: bool,

    /// Whether `write_log` has one, for the fast path.
    logging: AtomicBool,
    write_log: RwLock<Option<Arc<dyn WriteLog>>>,
}

impl GuestMemory {
    pub fn new(new_3ds: bool) -> io::Result<Arc<Self>> {
        Self::make(new_3ds, false)
    }
    /// With a descriptor, for native code execution, whose child process maps the memory too. Where the host
    /// has none, this is the same as [`Self::new`].
    pub fn with_descriptor(new_3ds: bool) -> io::Result<Arc<Self>> {
        Self::make(new_3ds, true)
    }
    fn make(new_3ds: bool, with_descriptor: bool) -> io::Result<Arc<Self>> {
        let backing = Arc::new(Backing::new(backing::BACKING_SIZE, with_descriptor)?);
        Ok(Arc::new_cyclic(|memory| Self {
            rasterizer: OnceLock::new(),
            guard: LazyLock::new(Self::guard_of(memory.clone())),
            #[cfg(test)]
            test_guard: OnceLock::new(),
            // The tests look at the table on hosts without descriptors too.
            has_write_guard: with_descriptor && (cfg!(test) || backing.descriptor().is_some()),
            backing,
            new_3ds,
            marks: Marks::new(),
            tables: Mutex::default(),
            plugin_framebuffer: AtomicU32::new(0),
            unannounced_reads: AtomicU32::new(0),
            announced: Default::default(),
            checkpoint: AtomicBool::new(false),
            logging: AtomicBool::new(false),
            write_log: RwLock::new(None),
        }))
    }
    fn guard_of(memory: Weak<Self>) -> Box<dyn FnOnce() -> GpuGuard + Send> {
        Box::new(move || {
            let guard = GpuGuard::new();
            // Somebody is using the memory at this moment.
            let memory = memory.upgrade().expect("guest memory in use");
            guard.bind(&memory);
            if memory.has_write_guard {
                // SAFETY: inside the backing.
                let at = |offset| unsafe { NonNull::new_unchecked(memory.backing.base().add(offset)) };
                // SAFETY: both are inside the backing, which goes after the guard, aligned to a page, and used
                // by nobody else.
                unsafe {
                    guard.attach_edges(at(backing::EDGE_OFFSET).cast());
                    guard.attach_guard_words(at(backing::GUARD_OFFSET).cast());
                }
            }
            guard
        })
    }

    /// Once, before the first guest instruction. Until then the console counts as switched off, and nothing
    /// is announced.
    ///
    /// The hooks live as long as this. They must not own the memory (hold it weakly, or a handle to the GPU
    /// weakly), or neither is ever freed.
    pub fn bind_rasterizer(&self, hooks: Arc<dyn RasterizerHooks>) {
        if self.rasterizer.set(hooks).is_err() {
            log::error!("guest memory has a rasterizer already");
        }
    }
    pub(crate) fn rasterizer(&self) -> Option<&Arc<dyn RasterizerHooks>> {
        self.rasterizer.get()
    }
    #[cfg(not(test))]
    fn rules(&self) -> &GpuGuard {
        &self.guard
    }
    #[cfg(test)]
    fn rules(&self) -> &dyn GuardRules {
        self.test_guard.get().map_or_else(|| &*self.guard as &dyn GuardRules, |guard| &**guard)
    }

    /// Region of [`REGIONS`] and offset in it. The end counts as inside, because callers pass the open right
    /// bound of a range too. Nothing is remembered from call to call: more than one thread asks.
    fn region_of(addr: u32) -> Option<(usize, u32)> {
        REGIONS
            .iter()
            .position(|&(start, size)| addr >= start && addr - start < size)
            .or_else(|| REGIONS.iter().position(|&(start, size)| addr == start + size))
            .map(|index| (index, addr - REGIONS[index].0))
    }
    /// `None` unless the whole range lies in one region of RAM, VRAM or DSP RAM.
    pub fn phys(&self, addr: PAddr, len: u32) -> Option<GuestSlice<'_>> {
        let Some((index, offset)) = Self::region_of(addr.0) else {
            log::error!("no memory at physical address {:#010X}", addr.0);
            return None;
        };
        if len > REGIONS[index].1 - offset {
            return None;
        }
        // SAFETY: inside the backing.
        let ptr = unsafe { self.backing.pool().0.add(region_offset(index) + offset as usize) };
        Some(GuestSlice { ptr, len: len as usize, memory: PhantomData })
    }
    /// Bytes from `addr` to the end of its region, 0 if it is not memory.
    pub fn phys_len_from(&self, addr: PAddr) -> u32 {
        Self::region_of(addr.0).map_or(0, |(index, offset)| REGIONS[index].1 - offset)
    }
    /// Write to physical memory by a device or service: tells rasterizer and Run-Ahead log first.
    pub fn write_phys(&self, addr: PAddr, data: &[u8]) -> bool {
        self.write_phys_with(addr, data, || self.invalidate_phys(addr, data.len() as u32))
    }
    /// The same for a caller that fills the range itself, such as an audio decoder. Emulation thread.
    pub fn begin_write(&self, addr: PAddr, len: u32) -> Option<GuestWrite<'_>> {
        let slice = self.phys(addr, len)?;
        self.invalidate_phys(addr, len);
        Some(GuestWrite { memory: self, addr, slice })
    }
    /// What the GPU decoder writes: no rasterizer call, because its own thread holds the caches. What the
    /// emulated GPU itself writes is noted with [`Self::note_gpu_written`] besides; a surface that is written
    /// back is not.
    pub fn write_phys_from_gpu(&self, addr: PAddr, data: &[u8]) -> bool {
        self.write_phys_with(addr, data, || self.log_write(addr, data.len() as u32))
    }
    fn write_phys_with(&self, addr: PAddr, data: &[u8], announce: impl FnOnce()) -> bool {
        let Some(to) = u32::try_from(data.len()).ok().and_then(|len| self.phys(addr, len)) else { return false };
        announce();
        // SAFETY: `phys` checked the range; `data` is host memory.
        unsafe { to.ptr.as_ptr().copy_from_nonoverlapping(data.as_ptr(), data.len()) };
        true
    }
    /// Decoder thread: `MemorySystem::NoteGpuWritten`. Logs the range for Run-Ahead and tells the guard.
    pub fn note_gpu_written(&self, addr: PAddr, len: u32) {
        self.log_write(addr, len);
        self.guard.note_gpu_written(addr, len);
    }
    /// `InvalidatePhysicalRegion`: announces a host-side write before it is made. Costs next to nothing when no
    /// page of the range is marked.
    pub fn invalidate_phys(&self, addr: PAddr, len: u32) {
        if len == 0 || self.rasterizer().is_none() {
            // Switched off: no caches, and no Run-Ahead either.
            return;
        }
        self.log_write(addr, len);
        self.announce_phys(addr, len);
    }
    /// The same without the log. `len` is not 0.
    fn announce_phys(&self, addr: PAddr, len: u32) {
        let announce = |start: u32, len: u32| {
            let pages = start >> PAGE_BITS..=(start + (len - 1)) >> PAGE_BITS;
            if pages.into_iter().any(|page| self.marks.has(page << PAGE_BITS, mark::SPECIAL)) {
                self.announce(start, len, FlushMode::Invalidate);
            }
        };
        let last = u64::from(addr.0) + u64::from(len) - 1;
        if addr.0 >= FCRAM_PADDR && last < u64::from(FCRAM_N3DS_PADDR_END) {
            let offset = addr.0 - FCRAM_PADDR;
            // The smaller heap shows the first half only.
            let low = FCRAM_SIZE.saturating_sub(offset).min(len);
            if low != 0 {
                announce(LINEAR_HEAP_VADDR + offset, low);
            }
            if low != len {
                announce(NEW_LINEAR_HEAP_VADDR + offset + low, len - low);
            }
        } else if addr.0 >= VRAM_PADDR && last < u64::from(VRAM_PADDR_END) {
            announce(addr.0 - VRAM_PADDR + VRAM_VADDR, len);
        }
    }

    /// Physical page behind a host address of the backing memory, for the signal handler.
    pub fn phys_of_host(&self, ptr: *const u8) -> Option<PAddr> {
        let offset = self.backing.offset_of(ptr)?;
        (0..REGIONS.len()).find_map(|index| {
            let into = offset.checked_sub(region_offset(index))? as u32;
            (into < REGIONS[index].1).then(|| PAddr(REGIONS[index].0 + into))
        })
    }

    /// Changes the kind of the pages in every registered page table. Emulation or decoder thread.
    pub fn mark(&self, addr: PAddr, len: u32, mark: PageMark, on: bool) {
        if addr.is_null() || len == 0 {
            return;
        }
        let pages = addr.0 >> PAGE_BITS..=((u64::from(addr.0) + u64::from(len) - 1) >> PAGE_BITS) as u32;
        let tables = self.tables.lock();
        for page in pages.clone() {
            let paddr = page << PAGE_BITS;
            if mark == PageMark::Readable {
                // Looked at anew at the next read that is announced.
                self.rules().note_holds_newer(PAddr(paddr), PAGE_SIZE, false);
            }
            let aliases = self.rasterizer_aliases(paddr);
            if aliases == [None; 2] {
                // Some games (Pokemon Super Mystery Dungeon) use textures that go past the end of VRAM.
                log::error!("physical address {paddr:#010X} is not for the rasterizer");
            }
            for vaddr in aliases.into_iter().flatten() {
                match mark {
                    PageMark::Cached => {
                        self.marks.set(vaddr, mark::CACHED, on);
                        if !on {
                            // Nothing is left to be readable in spite of.
                            self.marks.set(vaddr, mark::READABLE, false);
                        }
                    }
                    // Only of a cached page can this be said.
                    PageMark::Readable => {
                        self.marks.set(vaddr, mark::READABLE, on && self.marks.has(vaddr, mark::CACHED))
                    }
                    PageMark::Watched => self.marks.set(vaddr, mark::WATCHED, on),
                    PageMark::Armed => self.marks.set(vaddr, mark::ARMED, on),
                    PageMark::Shut => self.marks.set(vaddr, mark::SHUT, on),
                }
            }
        }
        let log = self.log();
        for table in tables.iter() {
            let state = &mut table.state.lock();
            for page in pages.clone() {
                for vaddr in self.rasterizer_aliases(page << PAGE_BITS).into_iter().flatten() {
                    self.settle_page(table, state, vaddr);
                }
            }
            table.follow_changes(state, &self.backing, log.as_ref());
        }
        pages.for_each(|page| self.tell_marks(page << PAGE_BITS));
    }

    /// Gives a page the state that its marks ask for.
    fn settle_page(&self, table: &PageTable, state: &mut TableState, vaddr: u32) {
        let page = vaddr >> PAGE_BITS;
        let special = self.marks.has(vaddr, mark::SPECIAL);
        match (table.kind(vaddr), special) {
            // Off the fast path: the kind first. On it again: the pointer first. Another thread that reads the
            // two meanwhile must not find a plain page without a pointer.
            (PageKind::Memory, true) => {
                table.set_kind(page, PageKind::Cached);
                table.set_ptr(state, page, null_mut());
            }
            (PageKind::Watchpoint, true) => table.set_kind(page, PageKind::CachedWatchpoint),
            (PageKind::Cached, false) => {
                table.set_ptr(state, page, self.cached_ptr(vaddr).unwrap_or(null_mut()));
                table.set_kind(page, PageKind::Memory);
            }
            (PageKind::CachedWatchpoint, false) => table.set_kind(page, PageKind::Watchpoint),
            // A process need not have the area mapped: a system module has no VRAM.
            (PageKind::Unmapped, _) | (PageKind::Memory | PageKind::Watchpoint, false) => {}
            // By another mark already.
            (PageKind::Cached | PageKind::CachedWatchpoint, true) => {}
        }
        self.settle_read_through(table, state, vaddr);
    }
    fn settle_read_through(&self, table: &PageTable, state: &mut TableState, vaddr: u32) {
        let shown = reads_through(table.kind(vaddr), self.marks.get(vaddr));
        let memory = self.cached_ptr(vaddr).filter(|_| shown).unwrap_or(null_mut());
        state.set_read_only(vaddr >> PAGE_BITS, memory);
    }

    /// Virtual pages that show a physical page the rasterizer can reach.
    fn rasterizer_aliases(&self, addr: u32) -> [Option<u32>; 2] {
        let plugin = self.plugin_framebuffer.load(Ordering::Relaxed);
        match addr {
            VRAM_PADDR..VRAM_PADDR_END => [Some(addr - VRAM_PADDR + VRAM_VADDR), None],
            // Before main memory, which it is a part of.
            _ if plugin != 0 && addr.wrapping_sub(plugin) < PLUGIN_3GX_FB_SIZE => {
                [Some(addr - plugin + PLUGIN_3GX_FB_VADDR), None]
            }
            FCRAM_PADDR..FCRAM_PADDR_END => {
                [Some(addr - FCRAM_PADDR + LINEAR_HEAP_VADDR), Some(addr - FCRAM_PADDR + NEW_LINEAR_HEAP_VADDR)]
            }
            FCRAM_PADDR_END..FCRAM_N3DS_PADDR_END => [Some(addr - FCRAM_PADDR + NEW_LINEAR_HEAP_VADDR), None],
            _ => [None; 2],
        }
    }
    /// `RasterizerCachePointer`: memory of a page that has no pointer because of its marks, good up to the end
    /// of the page. Only the linear heaps, VRAM and a plugin's framebuffer have marks, so the address tells
    /// where it is.
    fn cached_ptr(&self, addr: u32) -> Option<*mut u8> {
        let plugin = self.plugin_framebuffer.load(Ordering::Relaxed);
        let paddr = match addr {
            LINEAR_HEAP_VADDR..LINEAR_HEAP_VADDR_END => addr - LINEAR_HEAP_VADDR + FCRAM_PADDR,
            NEW_LINEAR_HEAP_VADDR..NEW_LINEAR_HEAP_VADDR_END => addr - NEW_LINEAR_HEAP_VADDR + FCRAM_PADDR,
            VRAM_VADDR..VRAM_VADDR_END => addr - VRAM_VADDR + VRAM_PADDR,
            PLUGIN_3GX_FB_VADDR..PLUGIN_3GX_FB_VADDR_END if plugin != 0 => addr - PLUGIN_3GX_FB_VADDR + plugin,
            _ => return None,
        };
        Some(self.phys(PAddr(paddr), PAGE_SIZE - (addr & PAGE_MASK))?.ptr.as_ptr())
    }

    pub fn space(self: &Arc<Self>, table: &Arc<PageTable>) -> AddressSpace {
        AddressSpace { mem: self.clone(), table: table.clone() }
    }
    /// Shows the marks of pages in the table from now on. Pages that are mapped already keep what they have,
    /// so register a table before anything is mapped in it.
    pub fn register_table(&self, table: &Arc<PageTable>) {
        self.tables.lock().push(table.clone());
    }
    pub fn unregister_table(&self, table: &Arc<PageTable>) {
        let mut tables = self.tables.lock();
        if let Some(at) = tables.iter().position(|have| Arc::ptr_eq(have, table)) {
            tables.remove(at);
        }
    }
    /// Framebuffer of a 3GX plugin, which the plugin's mapping shows instead of plain FCRAM.
    pub fn set_plugin_framebuffer(&self, addr: Option<PAddr>) {
        self.plugin_framebuffer.store(addr.map_or(0, |addr| addr.0), Ordering::Relaxed);
        self.rules().set_plugin_framebuffer(addr.is_some());
    }
    pub fn plugin_framebuffer(&self) -> Option<PAddr> {
        Some(PAddr(self.plugin_framebuffer.load(Ordering::Relaxed))).filter(|addr| !addr.is_null())
    }

    /// Descriptor and size of the shared mapping behind RAM, for NCE's child process. `None` where the host
    /// has no such handle, if [`Self::new`] made the memory, and once it was closed.
    pub fn backing_descriptor(&self) -> Option<(i32, usize)> {
        self.backing.descriptor().map(|fd| (fd, self.backing.pool().1))
    }
    /// Has to come before a host GPU driver gets the pool: the Adreno kernel driver refuses to import memory
    /// whose file has an open descriptor. The memory stays.
    pub fn close_backing_descriptor(&self) {
        self.backing.close_descriptor();
    }
    /// Host mapping of all RAM: base and size. It starts and ends on a page of the host.
    pub fn host_pool(&self) -> (NonNull<u8>, usize) {
        self.backing.pool()
    }
    /// Where the kernel's configuration page and shared page are in the pool, for the native runner.
    pub fn kernel_pages_offset(&self) -> usize {
        backing::KERNEL_PAGES_OFFSET
    }
    /// All regions in order, for save states and the Run-Ahead checkpoint. An Old 3DS has half the main
    /// memory and no extra memory.
    pub fn regions(&self) -> Vec<(PAddr, GuestSlice<'_>)> {
        Self::region_sizes(self.new_3ds)
            .filter_map(|(addr, size)| Some((PAddr(addr), self.phys(PAddr(addr), size)?)))
            .collect()
    }
    fn region_sizes(new_3ds: bool) -> impl Iterator<Item = (u32, u32)> {
        REGIONS.into_iter().filter_map(move |region| match region.0 {
            FCRAM_PADDR if !new_3ds => Some((FCRAM_PADDR, FCRAM_SIZE)),
            N3DS_EXTRA_RAM_PADDR if !new_3ds => None,
            _ => Some(region),
        })
    }

    /// Memory and the plugin's framebuffer. A Run-Ahead checkpoint leaves the memory to the undo log. Page
    /// tables are the kernel's to map again from its areas; marks are not kept, since the rasterizer starts
    /// over. Both GPU and guard are idle (`disarm_all`).
    pub fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"MEM ", 1, |w| {
            w.pod(&self.plugin_framebuffer.load(Ordering::Relaxed));
            if w.mode() == StateMode::SaveState {
                w.flag(self.new_3ds);
                for (_, region) in self.regions() {
                    // SAFETY: the emulation is stopped and the decoder idle, so nothing writes.
                    w.bytes(unsafe { std::slice::from_raw_parts(region.as_ptr(), region.len()) });
                }
            }
        });
    }
    /// After [`Self::reset_for_state_load`] for a save state.
    pub fn load(&self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"MEM ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let plugin: u32 = r.pod()?;
            if r.mode() == StateMode::SaveState {
                let regions: Vec<_> = Self::region_sizes(r.flag()?).collect();
                if r.remaining() < regions.iter().map(|(_, size)| *size as usize).sum() {
                    return Err(StateError::Truncated);
                }
                for (addr, size) in regions {
                    let from = r.bytes(size as usize)?;
                    let to = self.phys(PAddr(addr), size).ok_or(StateError::Invalid("unknown memory"))?;
                    // SAFETY: `phys` checked the range; the emulation is stopped.
                    unsafe { to.ptr.as_ptr().copy_from_nonoverlapping(from.as_ptr(), from.len()) };
                }
            }
            self.set_plugin_framebuffer(Some(PAddr(plugin)).filter(|addr| !addr.is_null()));
            Ok(())
        })
    }
    /// Before a state is loaded: forgets page tables, marks, references and late writes. The memory itself and
    /// its mapping stay. The kernel registers the tables of the loaded processes again.
    pub fn reset_for_state_load(&self) {
        {
            let mut tables = self.tables.lock();
            tables.clear();
            self.marks.clear();
        }
        self.unannounced_reads.store(0, Ordering::Relaxed);
        self.plugin_framebuffer.store(0, Ordering::Relaxed);
        // One that was never used has nothing to forget.
        if let Some(guard) = LazyLock::get(&self.guard) {
            guard.reset();
        }
    }

    /// While a Run-Ahead checkpoint is taken or put back, new mappings drop surfaces without writing them back:
    /// the memory they would go to belongs to another moment (`IsRunAheadCheckpointMode`).
    pub fn set_checkpoint_mode(&self, on: bool) {
        self.checkpoint.store(on, Ordering::Relaxed);
    }
    /// Every write to guest memory from now on is told to `log` first; `None` ends that. Between frames only,
    /// because a write on its way may still go past a new log.
    pub fn set_write_log(&self, log: Option<Arc<dyn WriteLog>>) {
        let on = log.is_some();
        *self.write_log.write() = log;
        self.logging.store(on, Ordering::Release);
    }
    /// Reads and writes of the game since the last call that went to the rasterizer, for the hitch summary
    /// (`GpuCall::MemoryRead` and `MemoryWrite`).
    pub fn take_announced(&self) -> [u32; 2] {
        [0, 1].map(|which| self.announced[which].swap(0, Ordering::Relaxed))
    }
    fn log(&self) -> Option<Arc<dyn WriteLog>> {
        if self.logging.load(Ordering::Acquire) { self.write_log.read().clone() } else { None }
    }
    /// For a write that goes past the functions here. [`Self::invalidate_phys`] does this too.
    #[inline]
    pub fn log_write(&self, addr: PAddr, len: u32) {
        if let Some(log) = self.log() {
            log.before_write(addr, len);
        }
    }
    #[inline]
    fn log_write_at(&self, ptr: *const u8, len: usize) {
        if self.logging.load(Ordering::Acquire)
            && let Some(addr) = self.phys_of_host(ptr)
        {
            self.log_write(addr, len as u32);
        }
    }

    /// Whether a page that was found plain and without a pointer, which none is, is so all the same. The marks
    /// of a page are changed by the decoder thread, kind and pointer one after the other. They are to be
    /// believed while nobody changes them.
    fn is_plain_without_pointer(&self, table: &PageTable, addr: u32) -> bool {
        let _marks = self.tables.lock();
        table.ptr(addr).is_null() && table.kind(addr) == PageKind::Memory
    }
}

/// `Memory::GuestWrite`: caches were told of the range; writes go straight to memory until it is dropped,
/// which tells the caches again, so that they see the new bytes.
pub struct GuestWrite<'a> {
    memory: &'a GuestMemory,
    addr: PAddr,
    slice: GuestSlice<'a>,
}

impl GuestWrite<'_> {
    pub fn len(&self) -> usize {
        self.slice.len()
    }
    pub fn is_empty(&self) -> bool {
        self.slice.is_empty()
    }
    /// Panics if the data does not fit.
    pub fn write(&mut self, offset: usize, data: &[u8]) {
        let to = self.slice.sub(offset, data.len()).expect("a guest write past its range");
        // SAFETY: `sub` checked the range; `data` is host memory.
        unsafe { to.ptr.as_ptr().copy_from_nonoverlapping(data.as_ptr(), data.len()) };
    }
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.slice.ptr.as_ptr()
    }
}

impl Drop for GuestWrite<'_> {
    fn drop(&mut self) {
        // Not logged again: the log wants to see memory as it was before the write.
        if !self.is_empty() {
            self.memory.announce_phys(self.addr, self.slice.len() as u32);
        }
    }
}

/// A process's virtual memory. Cheap to clone; the kernel keeps the page table.
///
/// `read` and `write` behave like a guest access: cached pages reach the rasterizer, the IO area behind
/// Luma3DS's alias (bit 31) the GPU registers, and an unmapped page is logged and reads as zero.
#[derive(Clone)]
pub struct AddressSpace {
    pub mem: Arc<GuestMemory>,
    pub table: Arc<PageTable>,
}

/// Memory of an access, after everyone who has to hear of it was told.
struct Found {
    ptr: *mut u8,
    /// Bytes to the end of the page. What follows in memory may be another page of the process, or none.
    room: usize,
    /// The debugger watches the page.
    watched: bool,
}

/// The parts of a range that lie in one page each: address and length.
fn chunks(addr: u32, len: usize) -> impl Iterator<Item = (u32, usize)> {
    let mut done = 0;
    std::iter::from_fn(move || {
        let at = addr.wrapping_add(done as u32);
        let take = (len - done).min(PAGE - (at & PAGE_MASK) as usize);
        done += take;
        (take != 0).then_some((at, take))
    })
}

impl AddressSpace {
    #[inline]
    pub fn read<T: Pod>(&self, addr: VAddr) -> T {
        self.try_read(addr).unwrap_or_else(T::zeroed)
    }
    /// `None` if the page is unmapped. That is logged and told to the handler as well.
    #[inline]
    pub fn try_read<T: Pod>(&self, addr: VAddr) -> Option<T> {
        // Nothing more may go into this path: every load of the interpreters takes it.
        let ptr = self.table.ptr(addr.0);
        let offset = (addr.0 & PAGE_MASK) as usize;
        if !ptr.is_null() && offset + size_of::<T>() <= PAGE {
            // SAFETY: the pointer of a page is good for the page.
            return Some(unsafe { ptr.add(offset).cast::<T>().read_unaligned() });
        }
        let mut value = T::zeroed();
        self.read_slow(addr.0, bytemuck::bytes_of_mut(&mut value)).then_some(value)
    }
    #[inline]
    pub fn write<T: Pod>(&self, addr: VAddr, value: T) {
        let ptr = self.table.ptr(addr.0);
        let offset = (addr.0 & PAGE_MASK) as usize;
        if !ptr.is_null() && offset + size_of::<T>() <= PAGE {
            // SAFETY: as in `try_read`.
            unsafe {
                self.mem.log_write_at(ptr.add(offset), size_of::<T>());
                ptr.add(offset).cast::<T>().write_unaligned(value);
            }
            return;
        }
        self.write_slow(addr.0, bytemuck::bytes_of(&value));
    }

    /// The page's memory, found by its kind. `None` if it is unmapped. Tells the rasterizer of the part
    /// of the access that is in this page.
    fn find(&self, addr: u32, len: usize, access: AccessKind) -> Option<Found> {
        let offset = (addr & PAGE_MASK) as usize;
        let room = PAGE - offset;
        let in_page = |page: *mut u8, watched| Some(Found { ptr: page.wrapping_add(offset), room, watched });
        loop {
            let ptr = self.table.ptr(addr);
            if !ptr.is_null() {
                return in_page(ptr, false);
            }
            let kind = self.table.kind(addr);
            match kind {
                PageKind::Unmapped => return None,
                PageKind::Memory => {
                    if self.mem.is_plain_without_pointer(&self.table, addr) {
                        log::error!("mapped page without a pointer at {addr:#010X}");
                        return None;
                    }
                }
                PageKind::Watchpoint => {
                    if let Some(page) = self.table.state.lock().watched.get(&(addr >> PAGE_BITS)) {
                        return in_page(page.memory, true);
                    }
                }
                PageKind::Cached | PageKind::CachedWatchpoint => {
                    let len = len.min(room) as u32;
                    match access {
                        AccessKind::Write => self.mem.announce(addr, len, FlushMode::Invalidate),
                        // Not for a page the rasterizer holds nothing newer of.
                        AccessKind::Read if !self.mem.reads_direct(addr) => {
                            self.mem.announce(addr, len, FlushMode::Flush)
                        }
                        AccessKind::Read => {}
                    }
                    let ptr = self.mem.cached_ptr(addr)?;
                    return Some(Found { ptr, room, watched: kind == PageKind::CachedWatchpoint });
                }
            }
        }
    }

    /// `false` if the page is unmapped. `out` is zeroes when it comes.
    #[cold]
    fn read_slow(&self, addr: u32, out: &mut [u8]) -> bool {
        if out.is_empty() {
            return true;
        }
        if out.len() > PAGE {
            // Not an access a guest can make.
            self.read_block(VAddr(addr), out);
            return self.is_mapped(VAddr(addr), out.len() as u32);
        }
        if addr & LUMA_ALIAS_BIT != 0
            && let Some(alias) = self.luma_alias(addr, out.len())
        {
            match alias {
                LumaAlias::Memory(from) => {
                    from.copy_to(0, out);
                }
                LumaAlias::Register(register) => {
                    let value = self.mem.rasterizer().map_or(0, |gpu| gpu.read_reg(register));
                    let len = out.len().min(4);
                    out[..len].copy_from_slice(&value.to_le_bytes()[..len]);
                }
                LumaAlias::Nothing => {}
            }
            return true;
        }
        let Some(found) = self.find(addr, out.len(), AccessKind::Read) else {
            log::error!("unmapped Read{} @ {addr:#010X}", out.len() * 8);
            self.table.told_of_access(addr, out.len(), AccessKind::Read);
            return false;
        };
        let (here, beyond) = out.split_at_mut(found.room.min(out.len()));
        // SAFETY: `find` checked the room; `out` is host memory.
        unsafe { found.ptr.copy_to_nonoverlapping(here.as_mut_ptr(), here.len()) };
        // The next page of the process may be anywhere.
        for (i, byte) in beyond.iter_mut().enumerate() {
            *byte = self.read(VAddr(addr.wrapping_add((here.len() + i) as u32)));
        }
        if found.watched {
            self.table.told_of_access(addr, out.len(), AccessKind::Read);
        }
        true
    }
    #[cold]
    fn write_slow(&self, addr: u32, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if data.len() > PAGE {
            return self.write_block(VAddr(addr), data);
        }
        if addr & LUMA_ALIAS_BIT != 0
            && let Some(alias) = self.luma_alias(addr, data.len())
        {
            match alias {
                LumaAlias::Memory(_) => {
                    self.mem.write_phys(PAddr(addr & !LUMA_ALIAS_BIT), data);
                }
                LumaAlias::Register(register) => match (<[u8; 4]>::try_from(data), self.mem.rasterizer()) {
                    (Ok(value), Some(gpu)) => gpu.write_reg(register, u32::from_le_bytes(value)),
                    (Ok(_), None) => {}
                    (Err(_), _) => log::error!("GPU register {register:?} written with {} bytes", data.len()),
                },
                LumaAlias::Nothing => {}
            }
            return;
        }
        let Some(found) = self.find(addr, data.len(), AccessKind::Write) else {
            return self.unmapped_write(addr, data);
        };
        let (here, beyond) = data.split_at(found.room.min(data.len()));
        self.mem.log_write_at(found.ptr, here.len());
        // SAFETY: as in `read_slow`.
        unsafe { found.ptr.copy_from_nonoverlapping(here.as_ptr(), here.len()) };
        for (i, byte) in beyond.iter().enumerate() {
            self.write(VAddr(addr.wrapping_add((here.len() + i) as u32)), *byte);
        }
        if found.watched {
            self.table.told_of_access(addr, data.len(), AccessKind::Write);
        }
    }
    fn unmapped_write(&self, addr: u32, data: &[u8]) {
        log::error!("unmapped Write{} {data:02X?} @ {addr:#010X}", data.len() * 8);
        self.table.told_of_access(addr, data.len(), AccessKind::Write);
    }
    /// `None`: an ordinary address after all.
    fn luma_alias(&self, addr: u32, len: usize) -> Option<LumaAlias<'_>> {
        let paddr = addr & !LUMA_ALIAS_BIT;
        match paddr & 0xF000_0000 {
            FCRAM_PADDR => Some(self.mem.phys(PAddr(paddr), len as u32).map_or(LumaAlias::Nothing, LumaAlias::Memory)),
            0x1000_0000 if paddr >= IO_AREA_PADDR => {
                Some(LumaAlias::Register(VAddr(paddr - IO_AREA_PADDR + IO_AREA_VADDR)))
            }
            _ => None,
        }
    }

    /// Stores `new` if memory still holds `expected`; the store half of `strex`. A store to an unmapped page
    /// is dropped and counts as made, so that the guest does not try for ever.
    pub fn write_exclusive<T: Pod + Eq>(&self, addr: VAddr, new: T, expected: T) -> bool {
        let len = size_of::<T>();
        let Some(found) = self.find(addr.0, len, AccessKind::Write) else {
            self.unmapped_write(addr.0, bytemuck::bytes_of(&new));
            return true;
        };
        if found.room < len {
            // No reservation of the console spans pages, and no host can do this in one step.
            let same = self.read::<T>(addr) == expected;
            if same {
                self.write(addr, new);
            }
            return same;
        }
        self.mem.log_write_at(found.ptr, len);
        // SAFETY: `find` checked the room.
        let stored = unsafe { compare_and_swap(found.ptr, new, expected) };
        if found.watched {
            self.table.told_of_access(addr.0, len, AccessKind::Write);
        }
        stored
    }

    pub fn read_block(&self, addr: VAddr, out: &mut [u8]) {
        let mut rest = out;
        for (at, len) in chunks(addr.0, rest.len()) {
            let (here, next) = std::mem::take(&mut rest).split_at_mut(len);
            rest = next;
            match self.find(at, len, AccessKind::Read) {
                // SAFETY: a chunk does not leave its page.
                Some(found) => unsafe { found.ptr.copy_to_nonoverlapping(here.as_mut_ptr(), len) },
                None => {
                    log::error!("unmapped read of a block @ {at:#010X} (from {:#010X})", addr.0);
                    here.fill(0);
                }
            }
        }
    }
    pub fn write_block(&self, addr: VAddr, data: &[u8]) {
        // SAFETY: the pointer is good for the length.
        unsafe { self.write_from(addr, data.as_ptr(), data.len()) };
    }
    /// # Safety
    /// `from` has to be good for `len` bytes. They may be guest memory.
    unsafe fn write_from(&self, addr: VAddr, from: *const u8, len: usize) {
        self.change_block(addr, len, |to, done, len| unsafe { to.copy_from(from.add(done), len) });
    }
    pub fn zero_block(&self, addr: VAddr, len: u32) {
        // SAFETY: `change_block` gives memory that is good for the length.
        self.change_block(addr, len as usize, |to, _, len| unsafe { to.write_bytes(0, len) });
    }
    /// Calls `change` with memory, bytes done before and length, for each mapped part of the range.
    fn change_block(&self, addr: VAddr, len: usize, change: impl Fn(*mut u8, usize, usize)) {
        let mut done = 0;
        for (at, len) in chunks(addr.0, len) {
            match self.find(at, len, AccessKind::Write) {
                Some(found) => {
                    self.mem.log_write_at(found.ptr, len);
                    change(found.ptr, done, len);
                }
                None => log::error!("unmapped write of a block @ {at:#010X} (from {:#010X})", addr.0),
            }
            done += len;
        }
    }
    /// What is unmapped in the source becomes zeroes. Goes from the start on, page by page of the source.
    pub fn copy_block(&self, to: &AddressSpace, dst: VAddr, src: VAddr, len: u32) {
        let mut dst = dst;
        for (at, len) in chunks(src.0, len as usize) {
            match self.find(at, len, AccessKind::Read) {
                // SAFETY: a chunk does not leave its page.
                Some(found) => unsafe { to.write_from(dst, found.ptr, len) },
                None => {
                    log::error!("unmapped copy of a block @ {at:#010X} (from {:#010X})", src.0);
                    to.zero_block(dst, len as u32);
                }
            }
            dst = dst.offset(len as u32);
        }
    }
    /// Up to the first NUL or `max` bytes.
    pub fn read_c_string(&self, addr: VAddr, max: u32) -> Vec<u8> {
        (0..max).map(|i| self.read::<u8>(addr.offset(i))).take_while(|&byte| byte != 0).collect()
    }
    /// Every page of the range; for a length of 0 the page of `addr`.
    pub fn is_mapped(&self, addr: VAddr, len: u32) -> bool {
        let last = u64::from(addr.0) + u64::from(len.max(1)) - 1;
        last <= u64::from(u32::MAX)
            && (addr.0 >> PAGE_BITS..=(last as u32) >> PAGE_BITS)
                .all(|page| self.table.kind(page << PAGE_BITS) != PageKind::Unmapped)
    }
    /// Asks the page table and tells nobody.
    pub fn to_phys(&self, addr: VAddr) -> Option<PAddr> {
        let offset = (addr.0 & PAGE_MASK) as usize;
        loop {
            let ptr = self.table.ptr(addr.0);
            if !ptr.is_null() {
                return self.mem.phys_of_host(ptr.wrapping_add(offset));
            }
            match self.table.kind(addr.0) {
                PageKind::Unmapped => return None,
                PageKind::Cached | PageKind::CachedWatchpoint => {
                    return self.mem.phys_of_host(self.mem.cached_ptr(addr.0)?);
                }
                PageKind::Watchpoint => {
                    if let Some(page) = self.table.state.lock().watched.get(&(addr.0 >> PAGE_BITS)) {
                        return self.mem.phys_of_host(page.memory.wrapping_add(offset));
                    }
                }
                PageKind::Memory if self.mem.is_plain_without_pointer(&self.table, addr.0) => return None,
                // Changed between the two looks at it.
                PageKind::Memory => {}
            }
        }
    }
    /// `RasterizerFlushVirtualRegion`: cache maintenance over a virtual range that may span regions.
    pub fn flush_gpu(&self, addr: VAddr, len: u32, then_invalidate: bool) {
        self.mem.announce(addr.0, len, if then_invalidate { FlushMode::FlushAndInvalidate } else { FlushMode::Flush });
    }
    /// The same for a range that is about to be written: surfaces there are dropped and not written back.
    pub fn invalidate_gpu(&self, addr: VAddr, len: u32) {
        self.mem.announce(addr.0, len, FlushMode::Invalidate);
    }

    /// Page-aligned. The kernel's `VmManager` is the only caller. A target that is not memory, such as the IO
    /// area, is logged and leaves the pages unmapped.
    pub fn map(&self, base: VAddr, len: u32, target: PAddr) {
        assert!(target.0 & PAGE_MASK == 0, "mapping of unaligned memory {target:?}");
        let memory = self.mem.phys(target, len);
        if memory.is_none() {
            log::error!("{len:#X} bytes at {base:?} mapped to {target:?}, which is not memory");
        }
        self.map_pages(base, len, memory.map(|memory| memory.ptr.as_ptr()));
    }
    pub fn unmap(&self, base: VAddr, len: u32) {
        self.map_pages(base, len, None);
    }
    /// `PageTable::Clear`: nothing is mapped or watched any more. For a process that starts over; no cache is
    /// told, so the caller has seen to those. The host view and its mirror follow.
    pub fn clear(&self) {
        let _marks = self.mem.tables.lock();
        self.table.clear(&mut self.table.state.lock(), &self.mem.backing);
    }
    fn map_pages(&self, base: VAddr, len: u32, memory: Option<*mut u8>) {
        assert!((base.0 | len) & PAGE_MASK == 0, "mapping of {len:#X} bytes at {base:?} is not page-aligned");
        assert!(u64::from(base.0) + u64::from(len) <= 1 << 32, "mapping of {len:#X} bytes at {base:?} is out of range");
        let mem = &*self.mem;
        if let Some(gpu) = mem.rasterizer() {
            // Not while the thread that decodes commands marks pages.
            gpu.wait_idle(GpuWait::MapPages);
            let checkpoint = mem.checkpoint.load(Ordering::Relaxed);
            mem.announce(base.0, len, if checkpoint { FlushMode::Invalidate } else { FlushMode::FlushAndInvalidate });
        }
        let log = mem.log();
        let _marks = mem.tables.lock();
        let state = &mut self.table.state.lock();
        for offset in (0..len).step_by(PAGE) {
            let vaddr = base.0 + offset;
            let page = vaddr >> PAGE_BITS;
            let marks = mem.marks.get(vaddr);
            let mut shown = null_mut();
            match memory {
                Some(memory) => {
                    let memory = memory.wrapping_add(offset as usize);
                    if marks & mark::SPECIAL != 0 {
                        // The rasterizer has marked the page already.
                        self.table.set_kind(page, PageKind::Cached);
                        self.table.set_ptr(state, page, null_mut());
                        if reads_through(PageKind::Cached, marks) {
                            shown = memory;
                        }
                    } else {
                        self.table.set_ptr(state, page, memory);
                        self.table.set_kind(page, PageKind::Memory);
                    }
                }
                None => {
                    self.table.set_kind(page, PageKind::Unmapped);
                    self.table.set_ptr(state, page, null_mut());
                }
            }
            state.set_read_only(page, shown);
        }
        self.table.follow_changes(state, &mem.backing, log.as_ref());
    }

    /// Watches the pages of the range, or takes one watch of them back: they are counted.
    pub fn set_watchpoint(&self, addr: VAddr, len: u32, on: bool) {
        let log = self.mem.log();
        let _marks = self.mem.tables.lock();
        let state = &mut *self.table.state.lock();
        for (at, _) in chunks(addr.0, len as usize) {
            let page = at >> PAGE_BITS;
            if on {
                self.watch_page(state, page);
            } else {
                self.unwatch_page(state, page);
            }
            self.mem.settle_read_through(&self.table, state, page << PAGE_BITS);
        }
        self.table.follow_changes(state, &self.mem.backing, log.as_ref());
    }
    fn watch_page(&self, state: &mut TableState, page: u32) {
        let base = page << PAGE_BITS;
        if let Some(watched) = state.watched.get_mut(&page) {
            watched.count += 1;
            return;
        }
        let (kind, memory) = match self.table.kind(base) {
            PageKind::Memory => (PageKind::Watchpoint, Some(self.table.ptr(base))),
            PageKind::Cached => (PageKind::CachedWatchpoint, self.mem.cached_ptr(base)),
            _ => (PageKind::Unmapped, None),
        };
        let Some(memory) = memory else {
            log::error!("no memory to watch at {base:#010X}");
            return;
        };
        state.watched.insert(page, WatchedPage { count: 1, memory });
        self.table.set_kind(page, kind);
        self.table.set_ptr(state, page, null_mut());
    }
    fn unwatch_page(&self, state: &mut TableState, page: u32) {
        let base = page << PAGE_BITS;
        let Some(watched) = state.watched.get_mut(&page) else {
            log::error!("no watchpoint at {base:#010X}");
            return;
        };
        watched.count -= 1;
        if watched.count != 0 {
            return;
        }
        let memory = watched.memory;
        match self.table.kind(base) {
            PageKind::Watchpoint => {
                self.table.set_ptr(state, page, memory);
                self.table.set_kind(page, PageKind::Memory);
            }
            PageKind::CachedWatchpoint => self.table.set_kind(page, PageKind::Cached),
            // Mapped anew while it was watched.
            kind => log::error!("page {base:#010X} was watched and is {kind:?}"),
        }
        state.watched.remove(&page);
    }
    /// Told of each access to a watched page or to an unmapped one, after it was made. Block copies of the
    /// kernel are not told. The debugger installs it, and so does the run loop when
    /// `enable_exception_handler` stops a title at its first bad access. It is kept with the page table.
    pub fn set_watch_handler(&self, handler: Option<Arc<dyn Fn(VAddr, u32, AccessKind) + Send + Sync>>) {
        *self.table.watch_handler.write() = handler;
    }

    /// 4 GiB view for JIT fastmem, with inaccessible pages where the table is not `Memory`; those whose loads
    /// need no announcing can be read. `None` if the host cannot reserve it.
    ///
    /// Made at the first call and kept in step with the table from then on. It lives as long as the table.
    pub fn host_view(&self) -> Option<HostView> {
        let log = self.mem.log();
        let _marks = self.mem.tables.lock();
        let state = &mut *self.table.state.lock();
        if state.view.is_none() && !state.view_refused {
            state.view = View::new(&self.mem.backing);
            if state.view.is_none() {
                state.view_refused = true;
                log::warn!("no view of an address space on this host: its code will look every address up");
                return None;
            }
            for page in 0..PAGE_COUNT as u32 {
                if self.table.kind(page << PAGE_BITS) == PageKind::Cached {
                    self.mem.settle_read_through(&self.table, state, page << PAGE_BITS);
                }
            }
            self.table.apply_to_view(state, &self.mem.backing, log.as_ref(), 0..PAGE_COUNT as u32, true);
        }
        let view = state.view.as_ref()?;
        Some(HostView { base: view.base(), guard: view.guard(), access: view.access() })
    }
    /// Has every change to the host view made in `mirror` too, which is first made the same as the view.
    /// `None` stops it. Does nothing without a view.
    pub fn set_view_mirror(&self, mirror: Option<Box<dyn ViewMirror>>) {
        let _marks = self.mem.tables.lock();
        self.table.set_mirror(&mut self.table.state.lock(), &self.mem.backing, mirror);
    }
}

enum LumaAlias<'a> {
    Memory(GuestSlice<'a>),
    Register(VAddr),
    /// Past the end of main memory.
    Nothing,
}

/// # Safety
/// `ptr` has to be good for a `T`.
unsafe fn compare_and_swap<T: Pod + Eq>(ptr: *mut u8, new: T, expected: T) -> bool {
    macro_rules! swap {
        ($atomic:ty, $word:ty) => {{
            let word = |value: &T| bytemuck::pod_read_unaligned::<$word>(bytemuck::bytes_of(value));
            // SAFETY: aligned (checked below) and good for the size.
            let at = unsafe { <$atomic>::from_ptr(ptr.cast()) };
            at.compare_exchange(word(&expected), word(&new), Ordering::SeqCst, Ordering::SeqCst).is_ok()
        }};
    }
    match size_of::<T>() {
        len if !(ptr as usize).is_multiple_of(len.max(1)) => {
            // A guest that does this gets an alignment fault on the console.
            let at = ptr.cast::<T>();
            let same = unsafe { at.read_unaligned() } == expected;
            if same {
                unsafe { at.write_unaligned(new) };
            }
            same
        }
        1 => swap!(AtomicU8, u8),
        2 => swap!(AtomicU16, u16),
        4 => swap!(AtomicU32, u32),
        8 => swap!(AtomicU64, u64),
        len => unreachable!("exclusive store of {len} bytes"),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HostView {
    /// Host address of guest address 0; aligned to 4 GiB.
    pub base: NonNull<u8>,
    /// Bytes before and after the 4 GiB that fault as well, for immediate offsets.
    pub guard: usize,
    /// Per guest page, whether the view allows a load and a store (bits 0 and 1).
    pub access: *const u8,
}

/// Areas that show the same physical memory in every process: virtual, physical, size. The first that fits
/// wins, because the smaller heap shows the first half of main memory.
const LINEAR_AREAS: [(u32, u32, u32); 6] = [
    (LINEAR_HEAP_VADDR, FCRAM_PADDR, LINEAR_HEAP_SIZE),
    (NEW_LINEAR_HEAP_VADDR, FCRAM_PADDR, NEW_LINEAR_HEAP_SIZE),
    (VRAM_VADDR, VRAM_PADDR, VRAM_SIZE),
    (N3DS_EXTRA_RAM_VADDR, N3DS_EXTRA_RAM_PADDR, N3DS_EXTRA_RAM_SIZE),
    (IO_AREA_VADDR, IO_AREA_PADDR, IO_AREA_SIZE),
    (DSP_RAM_VADDR, DSP_RAM_PADDR, DSP_RAM_SIZE),
];

/// Address translation that does not depend on a process: VRAM, IO and the linear heaps.
pub fn linear_to_phys(addr: VAddr) -> Option<PAddr> {
    LINEAR_AREAS.iter().find_map(|&(virt, phys, size)| {
        let offset = addr.0.wrapping_sub(virt);
        (offset < size).then(|| PAddr(phys + offset))
    })
}
/// Main memory at its older address where that shows it.
pub fn phys_to_linear(addr: PAddr) -> Option<VAddr> {
    LINEAR_AREAS.iter().find_map(|&(virt, phys, size)| {
        let offset = addr.0.wrapping_sub(phys);
        (offset < size).then(|| VAddr(virt + offset))
    })
}
