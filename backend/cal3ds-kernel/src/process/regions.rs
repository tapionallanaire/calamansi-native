// SPDX-License-Identifier: GPL-3.0-or-later
//! The three regions of main memory and who gets which part of them (`memory.cpp`).

use super::{MemoryMode, New3dsCapabilities, New3dsMemoryMode, RegionId};
use crate::kernel::Kernel;
use cal3ds_api::PAddr;
use cal3ds_api::regions::{FCRAM_N3DS_SIZE, FCRAM_PADDR, FCRAM_SIZE};

/// Sizes of the application, system and base region, by layout as the console numbers them. 1 is not used.
const LAYOUTS: [[u32; 3]; 8] = [
    // Old 3DS
    [0x0400_0000, 0x02C0_0000, 0x0140_0000],
    [0; 3],
    [0x0600_0000, 0x00C0_0000, 0x0140_0000],
    [0x0500_0000, 0x01C0_0000, 0x0140_0000],
    [0x0480_0000, 0x0240_0000, 0x0140_0000],
    [0x0200_0000, 0x04C0_0000, 0x0140_0000],
    // New 3DS
    [0x07C0_0000, 0x0640_0000, 0x0200_0000],
    [0x0B20_0000, 0x02E0_0000, 0x0200_0000],
];
const NEW_PROD: usize = 6;
const NEW_DEV1: usize = 7;

/// Physical ranges in order, none of which touches another.
pub(super) type Blocks = Vec<(PAddr, u32)>;

pub(super) fn add_block(blocks: &mut Blocks, addr: PAddr, size: u32) {
    if size == 0 {
        return;
    }
    let (mut start, mut end) = (addr.0, addr.0 + size);
    blocks.retain(|&(PAddr(other), len)| {
        let apart = other > end || other + len < start;
        if !apart {
            start = start.min(other);
            end = end.max(other + len);
        }
        apart
    });
    let at = blocks.partition_point(|(other, _)| other.0 < start);
    blocks.insert(at, (PAddr(start), end - start));
}
pub(super) fn remove_block(blocks: &mut Blocks, addr: PAddr, size: u32) {
    let (start, end) = (addr.0, addr.0 + size);
    let parts = |(PAddr(other), len): (PAddr, u32)| {
        let other_end = other + len;
        let below = (other, start.clamp(other, other_end));
        let above = (end.clamp(below.1, other_end), other_end);
        [below, above].into_iter().filter(|(from, to)| from < to).map(|(from, to)| (PAddr(from), to - from))
    };
    if size != 0 {
        *blocks = std::mem::take(blocks).into_iter().flat_map(parts).collect();
    }
}

/// One of the three regions of FCRAM.
#[derive(Clone, Debug, Default)]
pub struct MemoryRegion {
    pub base: PAddr,
    pub size: u32,
    /// `free` counts it down again. A state keeps the free blocks as what `allocate_heap(size - used)` gives on a copy.
    pub used: u32,
    free: Blocks,
}
impl MemoryRegion {
    /// All of it is free.
    pub fn new(base: PAddr, size: u32) -> Self {
        Self { base, size, used: 0, free: vec![(base, size)] }
    }
    fn take(&mut self, addr: PAddr, size: u32) {
        remove_block(&mut self.free, addr, size);
        self.used += size;
    }
    /// Memory from the top of the region, in several blocks if need be. They come in the order of their addresses,
    /// which is the order in which a heap shows them. Empty if there is not enough.
    pub fn allocate_heap(&mut self, size: u32) -> Vec<(PAddr, u32)> {
        let mut rest = size;
        let mut blocks = Vec::new();
        for &(addr, len) in self.free.iter().rev() {
            if rest == 0 {
                break;
            }
            let part = len.min(rest);
            blocks.push((addr.offset(len - part), part));
            rest -= part;
        }
        if rest != 0 {
            return Vec::new();
        }
        blocks.iter().for_each(|&(addr, len)| self.take(addr, len));
        blocks.reverse();
        blocks
    }
    /// The given place, `offset` bytes from the start of FCRAM. `false` if any of it is taken.
    pub fn allocate_linear(&mut self, offset: u32, size: u32) -> bool {
        let start = u64::from(FCRAM_PADDR) + u64::from(offset);
        let is_inside = |&(addr, len): &(PAddr, u32)| {
            u64::from(addr.0) <= start && start + u64::from(size) <= u64::from(addr.0) + u64::from(len)
        };
        let free = size == 0 || self.free.iter().any(is_inside);
        if free {
            self.take(PAddr(start as u32), size);
        }
        free
    }
    /// The lowest place that is large enough.
    pub fn allocate_linear_any(&mut self, size: u32) -> Option<PAddr> {
        let addr = self.free.iter().find(|(_, len)| *len >= size)?.0;
        self.take(addr, size);
        Some(addr)
    }
    /// The highest place that is large enough (`RLinearAllocate`), for the plugin loader.
    pub fn allocate_linear_top(&mut self, size: u32) -> Option<PAddr> {
        let (addr, len) = *self.free.iter().rev().find(|(_, len)| *len >= size)?;
        let addr = addr.offset(len - size);
        self.take(addr, size);
        Some(addr)
    }
    /// Gives back what was allocated in any of these ways. A range that is not allocated here is logged and left alone.
    pub fn free(&mut self, addr: PAddr, size: u32) {
        let (start, end) = (u64::from(addr.0), u64::from(addr.0) + u64::from(size));
        let (low, high) = (u64::from(self.base.0), u64::from(self.base.0) + u64::from(self.size));
        let is_free = |(other, len): &(PAddr, u32)| {
            start < u64::from(other.0) + u64::from(*len) && u64::from(other.0) < end && size != 0
        };
        if start < low || end > high || self.free.iter().any(is_free) {
            log::error!("{size:#X} bytes at {addr:?} are not allocated in their memory region");
            return;
        }
        add_block(&mut self.free, addr, size);
        self.used = self.used.wrapping_sub(size);
    }
}

impl Kernel {
    /// The regions, and the configuration page and shared page with what they say at the start.
    ///
    /// A New 3DS has two layouts, whose names are those of [`New3dsMemoryMode`]: `Dev1` with 178 MB for the application,
    /// and 124 MB for any other `mode`. `init_time` is what the console's clock shows, in seconds since 2000, from
    /// [`super::initial_time`]; `None` is the clock of the host.
    pub fn init_memory(&mut self, mode: MemoryMode, new_3ds: bool, init_time: Option<u64>) {
        let layout = match (new_3ds, mode) {
            (false, _) => mode as usize,
            (true, MemoryMode::Dev1) => NEW_DEV1,
            (true, _) => NEW_PROD,
        };
        let sizes = LAYOUTS[layout];
        assert_eq!(sizes.iter().sum::<u32>(), if new_3ds { FCRAM_N3DS_SIZE } else { FCRAM_SIZE });
        let mut base = PAddr(FCRAM_PADDR);
        self.memory.regions = sizes.map(|size| {
            let region = MemoryRegion::new(base, size);
            base = base.offset(size);
            region
        });
        self.memory.mode = mode;
        self.init_config_page(layout as u8, sizes);
        self.init_shared_page(init_time);
    }
    /// The layout as the console numbers it (`APPMEMTYPE`): 0 to 5 on an Old 3DS, 6 and 7 on a New one.
    pub fn memory_layout(&self) -> u8 {
        let new_3ds = self.memory.regions.iter().map(|region| region.size).sum::<u32>() > FCRAM_SIZE;
        match (new_3ds, self.memory.mode) {
            (false, mode) => mode as u8,
            (true, MemoryMode::Dev1) => NEW_DEV1 as u8,
            (true, _) => NEW_PROD as u8,
        }
    }

    /// A New 3DS tells a title made for the Old one that it has as much memory as it would have there. On the console
    /// the process manager does this, with `svcSetResourceLimitLimitValues`; `restore_memory_layout` undoes it. The
    /// caller sets the clock with `set_running_804mhz`, which needs the timing.
    pub fn apply_memory_layout(&mut self, title_id: u64, mode: MemoryMode, caps: New3dsCapabilities) {
        if is_application(title_id)
            && usize::from(self.memory_layout()) == NEW_PROD
            && caps.memory_mode == New3dsMemoryMode::Legacy
        {
            self.set_reported_app_memory(LAYOUTS[mode as usize][0]);
        }
    }
    pub fn restore_memory_layout(&mut self, title_id: u64) {
        if is_application(title_id) && usize::from(self.memory_layout()) == NEW_PROD {
            self.set_reported_app_memory(LAYOUTS[NEW_PROD][0]);
        }
    }
    pub fn region_mut(&mut self, id: RegionId) -> &mut MemoryRegion {
        &mut self.memory.regions[id as usize - 1]
    }
}

/// The process manager leaves applets and modules alone. Going by the title id is not right, but close enough.
fn is_application(title_id: u64) -> bool {
    !matches!(title_id >> 32, 0x0004_0030 | 0x0004_0130)
}
