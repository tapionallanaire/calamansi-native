// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-memory`: the host memory behind guest RAM, and the 4 GiB view of it.

use crate::gpu_guard::{EDGE_SLOTS, EdgeSlot, GUARD_WORDS};
use cal3ds_api::regions::*;
use cal3ds_common::host::{AddressSpaceView, SharedBacking};
use std::io;
use std::ptr::NonNull;
use std::sync::Arc;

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

/// Behind guest memory, for the native runner: which accesses it has to hand over.
pub(super) const GUARD_OFFSET: usize = region_offset(REGIONS.len());
pub(super) const GUARD_SIZE: usize = (GUARD_WORDS * size_of::<u64>()).next_multiple_of(PAGE);
/// And the same by the byte, for cells that a surface covers only in part.
pub(super) const EDGE_OFFSET: usize = GUARD_OFFSET + GUARD_SIZE;
const EDGE_SIZE: usize = (EDGE_SLOTS * size_of::<EdgeSlot>()).next_multiple_of(PAGE);
pub(super) const BACKING_SIZE: usize = EDGE_OFFSET + EDGE_SIZE;

/// Guest RAM as one piece of host memory. Where the host can show memory at a second place it is a
/// [`SharedBacking`], for [`view_of`].
pub(super) enum Backing {
    Shared(Arc<SharedBacking>),
    /// The PC, and hosts with pages larger than the guest's.
    Plain(memmap2::MmapRaw),
}

impl Backing {
    /// Starts out as zeroes. For what the descriptor is and when it has to be closed see [`SharedBacking::new`].
    pub fn new(size: usize, with_descriptor: bool) -> io::Result<Self> {
        Ok(match SharedBacking::new(size, with_descriptor) {
            Some(shared) => Self::Shared(Arc::new(shared)),
            None => Self::Plain(memmap2::MmapMut::map_anon(size)?.into()),
        })
    }
    pub fn base(&self) -> *mut u8 {
        match self {
            Self::Shared(shared) => shared.base().as_ptr(),
            Self::Plain(memory) => memory.as_mut_ptr(),
        }
    }
    pub fn pool(&self) -> (NonNull<u8>, usize) {
        let size = match self {
            Self::Shared(shared) => shared.size(),
            Self::Plain(memory) => memory.len(),
        };
        (NonNull::new(self.base()).expect("mapped memory"), size)
    }
    pub fn offset_of(&self, ptr: *const u8) -> Option<usize> {
        let (base, size) = self.pool();
        (ptr as usize).checked_sub(base.as_ptr() as usize).filter(|&offset| offset < size)
    }
    pub fn descriptor(&self) -> Option<i32> {
        match self {
            Self::Shared(shared) => shared.descriptor(),
            Self::Plain(_) => None,
        }
    }
    pub fn close_descriptor(&self) {
        if let Self::Shared(shared) = self {
            shared.close_descriptor();
        }
    }
}

const VIEW_SIZE: u64 = 1 << 32;
/// Reserved before a view and behind it and never filled. Code that moves host addresses instead of guest
/// ones (an index of a word of up to 31 bits and a sign, added to an address) faults where it has left the
/// address space, instead of reaching whatever the host has there.
const VIEW_GUARD: u64 = 1 << 33;
/// For hosts without room for that. It keeps accesses right that start in the last bytes.
const VIEW_SMALL_GUARD: u64 = 16 << 20;

/// A guest address space laid out in the host's own, so that the host's MMU translates addresses. It starts at a
/// multiple of 4 GiB: the lower half of a host address in it is the guest address. `None` if the host cannot show
/// memory twice or has no room.
pub(super) fn view_of(backing: &Backing) -> Option<AddressSpaceView> {
    let Backing::Shared(shared) = backing else { return None };
    let size = usize::try_from(VIEW_SIZE).ok()?;
    [VIEW_GUARD, VIEW_SMALL_GUARD]
        .into_iter()
        .find_map(|guard| AddressSpaceView::new(shared, size, usize::try_from(guard).ok()?, size))
}
