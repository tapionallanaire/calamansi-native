// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-memory`: the host memory behind guest RAM, and the 4 GiB views that show it again.

use cal3ds_api::regions::*;
use std::io;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};

const PAGE: usize = PAGE_SIZE as usize;

/// Memories of the console in the backing, one after the other: physical address and size.
///
/// The last one is the part of AXI WRAM that holds the kernel's configuration page and shared page. The
/// C++ keeps those two in the kernel and copies them behind the DSP's memory for native code execution;
/// here every mapping has a physical address, so they live there.
pub(super) const REGIONS: [(u32, u32); 5] = [
    (FCRAM_PADDR, FCRAM_N3DS_SIZE),
    (VRAM_PADDR, VRAM_SIZE),
    (N3DS_EXTRA_RAM_PADDR, N3DS_EXTRA_RAM_SIZE),
    (DSP_RAM_PADDR, DSP_RAM_SIZE),
    (AXI_WRAM_PADDR, KERNEL_PAGES_SIZE),
];
pub(super) const KERNEL_PAGES_SIZE: u32 = CONFIG_MEMORY_SIZE + SHARED_PAGE_SIZE;

/// Offset of a memory of [`REGIONS`] in the backing.
pub(super) const fn region_offset(index: usize) -> usize {
    let (mut offset, mut i) = (0, 0);
    while i < index {
        offset += REGIONS[i].1 as usize;
        i += 1;
    }
    offset
}
pub(super) const FCRAM_OFFSET: usize = region_offset(0);
pub(super) const VRAM_OFFSET: usize = region_offset(1);
pub(super) const KERNEL_PAGES_OFFSET: usize = region_offset(4);

/// Pages of main and video memory: what the GPU can reach.
pub(super) const CELL_PAGES: usize = ((FCRAM_N3DS_SIZE + VRAM_SIZE) >> PAGE_BITS) as usize;
/// Behind guest memory, for the native runner: which accesses it has to hand over, two words a page.
pub(super) const GUARD_OFFSET: usize = region_offset(REGIONS.len());
pub(super) const GUARD_SIZE: usize = (CELL_PAGES * 2 * size_of::<u64>()).next_multiple_of(PAGE);
/// And the same by the byte, for cells that a surface covers only in part: slots of five words.
pub(super) const EDGE_OFFSET: usize = GUARD_OFFSET + GUARD_SIZE;
pub(super) const EDGE_SLOTS: usize = 8192;
pub(super) const EDGE_PROBES: usize = 16;
const EDGE_SIZE: usize = (EDGE_SLOTS * 5 * size_of::<u64>()).next_multiple_of(PAGE);
pub(super) const BACKING_SIZE: usize = EDGE_OFFSET + EDGE_SIZE;

/// Guest RAM as one piece of host memory. On Linux it is shared memory, so that a [`View`] can map any
/// part of it again.
///
/// It has no descriptor unless asked for one. The Adreno kernel driver takes a mapping whose file has an
/// open descriptor for one of its own buffers, and refuses the import when it is not; so the descriptor
/// has to be closed before a GPU driver gets this memory.
pub(super) struct Backing {
    base: NonNull<u8>,
    size: usize,
    descriptor: AtomicI32,
}

// SAFETY: a plain mapping that lives as long as the value; accesses go through raw pointers.
unsafe impl Send for Backing {}
unsafe impl Sync for Backing {}

impl Backing {
    /// Starts out as zeroes.
    pub fn new(size: usize, with_descriptor: bool) -> io::Result<Self> {
        let (base, descriptor) = host::allocate(size, with_descriptor)?;
        Ok(Self { base, size, descriptor: AtomicI32::new(descriptor) })
    }
    pub fn base(&self) -> *mut u8 {
        self.base.as_ptr()
    }
    pub fn pool(&self) -> (NonNull<u8>, usize) {
        (self.base, self.size)
    }
    pub fn offset_of(&self, ptr: *const u8) -> Option<usize> {
        (ptr as usize).checked_sub(self.base() as usize).filter(|&offset| offset < self.size)
    }
    pub fn descriptor(&self) -> Option<i32> {
        Some(self.descriptor.load(Ordering::Acquire)).filter(|&fd| fd >= 0)
    }
    pub fn close_descriptor(&self) {
        let fd = self.descriptor.swap(-1, Ordering::AcqRel);
        if fd >= 0 {
            host::close(fd);
        }
    }
}

impl Drop for Backing {
    fn drop(&mut self) {
        self.close_descriptor();
        // SAFETY: made by `allocate` with this size; nothing borrows it any more.
        unsafe { host::free(self.base, self.size) };
    }
}

const VIEW_SIZE: u64 = 1 << 32;
/// Reserved before a view and behind it and never filled. Code that moves host addresses instead of guest
/// ones (an index of a word of up to 31 bits and a sign, added to an address) faults where it has left the
/// address space, instead of reaching whatever the host has there.
const VIEW_GUARD: u64 = 1 << 33;
/// For hosts without room for that. It keeps accesses right that start in the last bytes.
const VIEW_SMALL_GUARD: u64 = 16 << 20;

pub(super) const ACCESS_READ: u8 = 1;
pub(super) const ACCESS_WRITE: u8 = 2;

/// A guest address space laid out in the host's own, so that the host's MMU translates addresses.
/// Starts at a multiple of 4 GiB: the lower half of a host address in it is the guest address.
/// Every page is empty, and faults, until it is mapped.
pub(super) struct View {
    base: NonNull<u8>,
    guard: usize,
    /// For code that would rather ask than fault.
    access: Box<[AtomicU8]>,
    backing: Arc<Backing>,
}

// SAFETY: as for `Backing`; changes to the mappings are made under the lock of the page table.
unsafe impl Send for View {}
unsafe impl Sync for View {}

impl View {
    /// `None` if the host cannot map memory twice, has other pages than 4 KiB, or has no room.
    pub fn new(backing: &Arc<Backing>) -> Option<Self> {
        let size = usize::try_from(VIEW_SIZE).ok()?;
        [VIEW_GUARD, VIEW_SMALL_GUARD].into_iter().find_map(|guard| {
            let guard = usize::try_from(guard).ok()?;
            let base = host::reserve(size, guard)?;
            let access = (0..PAGE_COUNT).map(|_| AtomicU8::new(0)).collect();
            Some(Self { base, guard, access, backing: backing.clone() })
        })
    }
    pub fn base(&self) -> NonNull<u8> {
        self.base
    }
    pub fn guard(&self) -> usize {
        self.guard
    }
    pub fn access(&self) -> *const u8 {
        self.access.as_ptr().cast()
    }
    fn set_access(&self, offset: usize, len: usize, access: u8) {
        for page in &self.access[offset / PAGE..(offset + len) / PAGE] {
            page.store(access, Ordering::Relaxed);
        }
    }

    /// Shows a stretch of the backing. If the host refuses, the stretch is left empty.
    pub fn map(&self, offset: usize, backing_offset: usize, len: usize, writable: bool) {
        assert!(offset + len <= self.access.len() * PAGE && backing_offset + len <= self.backing.size);
        // SAFETY: both stretches were just checked to lie in the reservation and in the backing.
        let shown = unsafe {
            host::map_again(self.backing.base().add(backing_offset), self.base.as_ptr().add(offset), len, writable)
        };
        if shown {
            self.set_access(offset, len, if writable { ACCESS_READ | ACCESS_WRITE } else { ACCESS_READ });
        } else {
            log::error!("the host refused to show {len:#X} bytes at {offset:#010X} of a view");
            // What was there may be gone in part.
            self.unmap(offset, len);
        }
    }
    pub fn unmap(&self, offset: usize, len: usize) {
        assert!(offset + len <= self.access.len() * PAGE);
        self.set_access(offset, len, 0);
        // SAFETY: inside the reservation.
        unsafe { host::empty(self.base.as_ptr().add(offset), len) };
    }
}

impl Drop for View {
    fn drop(&mut self) {
        let size = self.access.len() * PAGE;
        // SAFETY: the whole reservation; the page table that owns the view is gone.
        unsafe { host::release(self.base.as_ptr().sub(self.guard), size + 2 * self.guard) };
    }
}

#[cfg(unix)]
mod host {
    use super::PAGE;
    use libc::{MAP_ANONYMOUS, MAP_FAILED, MAP_FIXED, MAP_NORESERVE, MAP_PRIVATE, MAP_SHARED};
    use libc::{PROT_NONE, PROT_READ, PROT_WRITE};
    use std::io;
    use std::ptr::{NonNull, null_mut};

    pub fn allocate(size: usize, with_descriptor: bool) -> io::Result<(NonNull<u8>, i32)> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if with_descriptor && let Some(made) = with_memfd(size) {
            return Ok(made);
        }
        // Shared, so that it can be mapped again, and of nothing that has a descriptor.
        // SAFETY: a new mapping at a place of the host's choice.
        let memory = unsafe { libc::mmap(null_mut(), size, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0) };
        if memory == MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok((NonNull::new(memory.cast()).ok_or(io::ErrorKind::OutOfMemory)?, -1))
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn with_memfd(size: usize) -> Option<(NonNull<u8>, i32)> {
        const CLOEXEC: libc::c_uint = 1;
        // SAFETY: the name is a C string; the descriptor is ours and closed on failure.
        unsafe {
            let fd = libc::syscall(libc::SYS_memfd_create, c"guest-memory".as_ptr(), CLOEXEC) as i32;
            if fd < 0 {
                return None;
            }
            if libc::ftruncate(fd, size as libc::off_t) == 0 {
                let memory = libc::mmap(null_mut(), size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
                if memory != MAP_FAILED {
                    return Some((NonNull::new(memory.cast())?, fd));
                }
            }
            libc::close(fd);
            None
        }
    }

    pub fn close(fd: i32) {
        // SAFETY: the caller owns the descriptor and gives it up.
        unsafe { libc::close(fd) };
    }
    pub unsafe fn free(base: NonNull<u8>, size: usize) {
        unsafe { libc::munmap(base.as_ptr().cast(), size) };
    }

    /// `size` bytes at a multiple of `size`, with `guard` bytes on either side.
    pub fn reserve(size: usize, guard: usize) -> Option<NonNull<u8>> {
        // Guest pages are mapped one by one, which a host with larger pages cannot do.
        if cfg!(not(any(target_os = "linux", target_os = "android")))
            || unsafe { libc::sysconf(libc::_SC_PAGESIZE) } != PAGE as libc::c_long
        {
            return None;
        }
        let wanted = size + 2 * guard;
        let asked = wanted + size - PAGE;
        // SAFETY: a new mapping without access; only parts of it are given back below.
        unsafe {
            let memory = libc::mmap(null_mut(), asked, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
            if memory == MAP_FAILED {
                return None;
            }
            let start = memory as usize;
            let base = (start + guard).next_multiple_of(size);
            // What is too much on either side goes back.
            let (before, end) = (base - guard - start, base - guard + wanted);
            if before != 0 {
                libc::munmap(memory, before);
            }
            if end != start + asked {
                libc::munmap(end as *mut _, start + asked - end);
            }
            NonNull::new(base as *mut u8)
        }
    }
    pub unsafe fn release(start: *mut u8, size: usize) {
        unsafe { libc::munmap(start.cast(), size) };
    }

    pub unsafe fn map_again(from: *mut u8, to: *mut u8, len: usize, writable: bool) -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        unsafe {
            const MREMAP_MAYMOVE: usize = 1;
            const MREMAP_FIXED: usize = 2;
            // Asked to move a mapping of no length, the host makes another mapping of the same shared
            // pages and leaves the first where it is. It replaces what was at the new place.
            let moved = libc::syscall(libc::SYS_mremap, from, 0usize, len, MREMAP_MAYMOVE | MREMAP_FIXED, to);
            // The new mapping is like the one it was made from, writable.
            moved != -1 && (writable || libc::mprotect(to.cast(), len, PROT_READ) == 0)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = (from, to, len, writable);
            false
        }
    }
    /// A mapping of nothing in place of what was there: the stretch stays reserved.
    pub unsafe fn empty(at: *mut u8, len: usize) {
        let flags = MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE | MAP_FIXED;
        unsafe { libc::mmap(at.cast(), len, PROT_NONE, flags, -1, 0) };
    }
}

/// The PC has plain memory and no views: only the arm64 JIT uses them.
#[cfg(windows)]
mod host {
    use std::io;
    use std::ptr::{NonNull, null};
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };

    pub fn allocate(size: usize, _with_descriptor: bool) -> io::Result<(NonNull<u8>, i32)> {
        // SAFETY: a new allocation at a place of the host's choice.
        let memory = unsafe { VirtualAlloc(null(), size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        NonNull::new(memory.cast()).map(|base| (base, -1)).ok_or_else(io::Error::last_os_error)
    }
    pub fn close(_fd: i32) {}
    pub unsafe fn free(base: NonNull<u8>, _size: usize) {
        unsafe { VirtualFree(base.as_ptr().cast(), 0, MEM_RELEASE) };
    }
    pub fn reserve(_size: usize, _guard: usize) -> Option<NonNull<u8>> {
        None
    }
    pub unsafe fn release(_start: *mut u8, _size: usize) {}
    pub unsafe fn map_again(_from: *mut u8, _to: *mut u8, _len: usize, _writable: bool) -> bool {
        false
    }
    pub unsafe fn empty(_at: *mut u8, _len: usize) {}
}
