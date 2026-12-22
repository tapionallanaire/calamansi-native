// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-memory`: Memory system: physical backing, page tables, host view, slow paths and rasterizer flush.
//!
//! `Memory::MemorySystem` split by who needs what: [`GuestMemory`] is the physical memory that all
//! threads share, [`AddressSpace`] is one process's view of it.

use crate::gpu_guard::GpuGuard;
use bytemuck::Pod;
use cal3ds_api::gpu::RasterizerHooks;
use cal3ds_api::{PAddr, VAddr};
use std::io;
use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicPtr, AtomicU8};
use std::sync::{Arc, OnceLock};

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

/// Reasons to take a page off the fast path. Each is set and cleared by its own owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageMark {
    /// The rasterizer cache holds a surface there.
    Cached,
    /// Draws read the page in place (`vk_guest_memory`).
    Watched,
    /// Queued GPU work refers to it.
    Armed,
    /// Reads must take the slow path too: a surface is newer.
    Shut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessKind {
    Read,
    Write,
}

/// Lookup by virtual page. `ptrs` is null unless the kind is `Memory`. Writers store the pointer first
/// and the kind second; the JITs load the pointer only.
pub struct PageTable {
    pub ptrs: Box<[AtomicPtr<u8>]>,
    pub kinds: Box<[AtomicU8]>,
}

impl PageTable {
    pub fn new() -> Arc<Self> {
        todo!("core-root-memory")
    }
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
        todo!("core-root-memory")
    }
    pub fn copy_to(&self, offset: usize, out: &mut [u8]) -> bool {
        todo!("core-root-memory")
    }
    pub fn sub(&self, offset: usize, len: usize) -> Option<GuestSlice<'a>> {
        todo!("core-root-memory")
    }
}

/// Physical memory of the console and everything that watches it.
pub struct GuestMemory {
    rasterizer: OnceLock<Arc<dyn RasterizerHooks>>,
    /// Bookkeeping of what queued GPU work reads and writes (unit core-root-gpu-guard).
    pub guard: GpuGuard,
}

impl GuestMemory {
    pub fn new(new_3ds: bool) -> io::Result<Arc<Self>> {
        todo!("core-root-memory")
    }
    /// Once, before the first guest instruction.
    pub fn bind_rasterizer(&self, hooks: Arc<dyn RasterizerHooks>) {
        todo!("core-root-memory")
    }
    pub(crate) fn rasterizer(&self) -> Option<&Arc<dyn RasterizerHooks>> {
        self.rasterizer.get()
    }

    /// `None` unless the whole range lies in one region of RAM, VRAM or DSP RAM.
    pub fn phys(&self, addr: PAddr, len: u32) -> Option<GuestSlice<'_>> {
        todo!("core-root-memory")
    }
    /// Bytes from `addr` to the end of its region, 0 if it is not memory.
    pub fn phys_len_from(&self, addr: PAddr) -> u32 {
        todo!("core-root-memory")
    }
    /// Write to physical memory by a device or service: tells rasterizer and Run-Ahead log first.
    pub fn write_phys(&self, addr: PAddr, data: &[u8]) -> bool {
        todo!("core-root-memory")
    }
    /// The same for a caller that fills the range itself, such as an audio decoder.
    pub fn begin_write(&self, addr: PAddr, len: u32) -> Option<GuestWrite<'_>> {
        todo!("core-root-memory")
    }
    /// What the GPU decoder writes: no rasterizer call, because its own thread holds the caches.
    pub fn write_phys_from_gpu(&self, addr: PAddr, data: &[u8]) -> bool {
        todo!("core-root-memory")
    }
    /// Physical page behind a host address of the backing memory, for the signal handler.
    pub fn phys_of_host(&self, ptr: *const u8) -> Option<PAddr> {
        todo!("core-root-memory")
    }

    /// Changes the kind of the pages in every registered page table.
    pub fn mark(&self, addr: PAddr, len: u32, mark: PageMark, on: bool) {
        todo!("core-root-memory")
    }

    pub fn space(self: &Arc<Self>, table: &Arc<PageTable>) -> AddressSpace {
        AddressSpace { mem: self.clone(), table: table.clone() }
    }
    pub fn register_table(&self, table: &Arc<PageTable>) {
        todo!("core-root-memory")
    }
    pub fn unregister_table(&self, table: &Arc<PageTable>) {
        todo!("core-root-memory")
    }
    /// Framebuffer of a 3GX plugin, which the plugin's mapping shows instead of plain FCRAM.
    pub fn set_plugin_framebuffer(&self, addr: Option<PAddr>) {
        todo!("core-root-memory")
    }

    /// Descriptor and size of the shared mapping behind RAM: NCE maps it into its child process and the
    /// Vulkan backend imports it. `None` where the host has no such handle.
    pub fn backing_descriptor(&self) -> Option<(i32, usize)> {
        todo!("core-root-memory")
    }
    /// Host mapping of all RAM: base and size.
    pub fn host_pool(&self) -> (NonNull<u8>, usize) {
        todo!("core-root-memory")
    }
    /// All regions in order, for save states and the Run-Ahead checkpoint.
    pub fn regions(&self) -> Vec<(PAddr, GuestSlice<'_>)> {
        todo!("core-root-memory")
    }
    /// Forgets marks, references and late writes. After a state was loaded.
    pub fn reset_for_state_load(&self) {
        todo!("core-root-memory")
    }
}

/// `Memory::GuestWrite`: caches were told of the range; writes go straight to memory until it is dropped,
/// which publishes them (write counts, code invalidation).
pub struct GuestWrite<'a> {
    memory: &'a GuestMemory,
    addr: PAddr,
    slice: GuestSlice<'a>,
}

impl GuestWrite<'_> {
    pub fn write(&mut self, offset: usize, data: &[u8]) {
        todo!("core-root-memory")
    }
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.slice.ptr.as_ptr()
    }
}

impl Drop for GuestWrite<'_> {
    fn drop(&mut self) {
        todo!("core-root-memory")
    }
}

/// A process's virtual memory. Cheap to clone; the kernel keeps the page table.
///
/// `read` and `write` behave like a guest access: cached pages reach the rasterizer, IO pages the GPU
/// registers, and an unmapped page is logged and reads as zero.
#[derive(Clone)]
pub struct AddressSpace {
    pub mem: Arc<GuestMemory>,
    pub table: Arc<PageTable>,
}

impl AddressSpace {
    pub fn read<T: Pod>(&self, addr: VAddr) -> T {
        todo!("core-root-memory")
    }
    pub fn try_read<T: Pod>(&self, addr: VAddr) -> Option<T> {
        todo!("core-root-memory")
    }
    pub fn write<T: Pod>(&self, addr: VAddr, value: T) {
        todo!("core-root-memory")
    }
    /// Stores `new` if memory still holds `expected`; the store half of `strex`.
    pub fn write_exclusive<T: Pod + Eq>(&self, addr: VAddr, new: T, expected: T) -> bool {
        todo!("core-root-memory")
    }
    pub fn read_block(&self, addr: VAddr, out: &mut [u8]) {
        todo!("core-root-memory")
    }
    pub fn write_block(&self, addr: VAddr, data: &[u8]) {
        todo!("core-root-memory")
    }
    pub fn zero_block(&self, addr: VAddr, len: u32) {
        todo!("core-root-memory")
    }
    pub fn copy_block(&self, to: &AddressSpace, dst: VAddr, src: VAddr, len: u32) {
        todo!("core-root-memory")
    }
    /// Up to the first NUL or `max` bytes.
    pub fn read_c_string(&self, addr: VAddr, max: u32) -> Vec<u8> {
        todo!("core-root-memory")
    }
    pub fn is_mapped(&self, addr: VAddr, len: u32) -> bool {
        todo!("core-root-memory")
    }
    pub fn to_phys(&self, addr: VAddr) -> Option<PAddr> {
        todo!("core-root-memory")
    }
    /// `RasterizerFlushVirtualRegion`: cache maintenance over a virtual range that may span regions.
    pub fn flush_gpu(&self, addr: VAddr, len: u32, then_invalidate: bool) {
        todo!("core-root-memory")
    }

    /// Page-aligned. The kernel's `VmManager` is the only caller.
    pub fn map(&self, base: VAddr, len: u32, target: PAddr) {
        todo!("core-root-memory")
    }
    pub fn unmap(&self, base: VAddr, len: u32) {
        todo!("core-root-memory")
    }

    pub fn set_watchpoint(&self, addr: VAddr, len: u32, on: bool) {
        todo!("core-root-memory")
    }
    /// Told of each access to a watched page or to an unmapped one. The debugger installs it, and so does the run
    /// loop when `enable_exception_handler` stops a title at its first bad access.
    pub fn set_watch_handler(&self, handler: Option<Arc<dyn Fn(VAddr, u32, AccessKind) + Send + Sync>>) {
        todo!("core-root-memory")
    }

    /// 4 GiB view for JIT fastmem, with inaccessible pages where the table is not `Memory`. `None` if the
    /// host cannot reserve it.
    pub fn host_view(&self) -> Option<HostView> {
        todo!("core-root-memory")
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

/// Address translation that does not depend on a process: VRAM, IO and the linear heaps.
pub fn linear_to_phys(addr: VAddr) -> Option<PAddr> {
    todo!("core-root-memory")
}
pub fn phys_to_linear(addr: PAddr) -> Option<VAddr> {
    todo!("core-root-memory")
}

/// A fault inside guest memory views. One handler per process serves JIT fastmem and Run-Ahead write
/// tracking, because two libraries that both install a SIGSEGV handler lose faults to each other.
pub trait FaultClient: Send + Sync {
    /// Runs in the signal handler: no allocation, no lock. `true` if the access may be tried again.
    /// `context` is the host's `ucontext_t` or `CONTEXT`, which the JIT patches to skip the access.
    fn fault(&self, addr: *const u8, write: bool, context: *mut std::ffi::c_void) -> bool;
}
/// Installs the handler on the first call. Clients are asked in the order they came.
pub fn add_fault_client(client: Arc<dyn FaultClient>) {
    todo!("core-root-memory")
}
