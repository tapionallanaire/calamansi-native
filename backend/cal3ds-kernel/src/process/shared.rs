// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory that processes and services share (`shared_memory.cpp`). `Kernel::collect` gives it back.

use super::{Process, RegionId, VmaState, perm};
use crate::errors::{
    INVALID_ADDRESS, INVALID_ADDRESS_STATE, INVALID_COMBINATION, INVALID_HANDLE, OUT_OF_MEMORY, WRONG_PERMISSION,
};
use crate::kernel::Kernel;
use cal3ds_api::regions::{FCRAM_PADDR, HEAP_VADDR, LINEAR_HEAP_VADDR, SHARED_MEMORY_VADDR_END};
use cal3ds_api::{KRef, KResult, ObjId, PAddr, VAddr};

#[derive(Default)]
pub struct SharedMemory {
    pub name: String,
    pub owner: Option<ObjId>,
    /// Address in the owner when a process made it from its own memory. `blocks` stay that process's then. In any
    /// other case, so also without an owner or with a base of 0, they go back to their region with this object.
    pub base: VAddr,
    pub size: u32,
    pub permissions: u32,
    pub other_permissions: u32,
    pub blocks: Vec<(PAddr, u32)>,
}

impl SharedMemory {
    /// The parts of `offset..offset + len`: physical address, and where in the range it is.
    fn parts(&self, offset: u32, len: usize) -> Vec<(PAddr, std::ops::Range<usize>)> {
        let (start, end) = (u64::from(offset), u64::from(offset) + len as u64);
        if end > self.blocks.iter().map(|(_, len)| u64::from(*len)).sum() {
            log::error!("Access past the end of shared memory {}: {len:#X} bytes at {offset:#X}", self.name);
        }
        let mut block_start = 0;
        let mut parts = Vec::new();
        for &(addr, len) in &self.blocks {
            let block_end = block_start + u64::from(len);
            let (from, to) = (start.max(block_start), end.min(block_end));
            if from < to {
                parts.push((addr.offset((from - block_start) as u32), (from - start) as usize..(to - start) as usize));
            }
            block_start = block_end;
        }
        parts
    }
}

impl Kernel {
    /// With an `address` it is made from memory of `owner`, which cannot use it in another way meanwhile. With 0 it is
    /// new memory of `region`. The SVC counts it in the limit of the process.
    #[allow(clippy::too_many_arguments)]
    pub fn create_shared_memory(
        &mut self,
        owner: Option<ObjId>,
        size: u32,
        permissions: u32,
        other_permissions: u32,
        address: VAddr,
        region: RegionId,
        name: &str,
    ) -> KResult<KRef> {
        let blocks = if address.is_null() {
            let Some(addr) = self.region_mut(region).allocate_linear_any(size) else {
                log::error!("Not enough space in {region:?} to allocate shared memory {name}");
                return Err(OUT_OF_MEMORY);
            };
            self.clear_phys(addr, size);
            if let Some(process) = owner.and_then(|owner| self.get_mut::<Process>(owner)) {
                process.memory_used = process.memory_used.wrapping_add(size);
            }
            vec![(addr, size)]
        } else {
            let process = owner.and_then(|owner| self.get_mut::<Process>(owner)).ok_or(INVALID_ADDRESS)?;
            let locked = (VmaState::Locked, permissions & perm::ALL);
            process.vm.change_state(address, size, (VmaState::Private, perm::READ | perm::WRITE), locked)?;
            process.vm.backing_blocks(address, size)?
        };
        let name = name.into();
        Ok(self.insert(SharedMemory { name, owner, base: address, size, permissions, other_permissions, blocks }))
    }
    /// Part of the memory that applets share with the application. It has no owner.
    pub fn create_applet_shared_memory(
        &mut self,
        offset: u32,
        size: u32,
        permissions: u32,
        other_permissions: u32,
        name: &str,
    ) -> KRef {
        let blocks = self.region_mut(RegionId::System).allocate_heap(size);
        if blocks.is_empty() {
            log::error!("Not enough space in the system region to allocate shared memory {name}");
        }
        blocks.iter().for_each(|&(addr, len)| self.clear_phys(addr, len));
        let base = VAddr(HEAP_VADDR + offset);
        self.insert(SharedMemory { name: name.into(), owner: None, base, size, permissions, other_permissions, blocks })
    }

    /// `other` is what the process expects others to be allowed, or [`perm::DONT_CARE`].
    // TODO of the C++: the flag for shared device memory is not looked at, and a process may map memory that it made
    // from its own, for which the console gives 0xD900182C.
    pub fn map_shared_memory(
        &mut self,
        block: ObjId,
        process: ObjId,
        address: VAddr,
        permissions: u32,
        other: u32,
    ) -> KResult {
        let shared = self.get::<SharedMemory>(block).ok_or(INVALID_HANDLE)?;
        let refuse = |why: &str| log::error!("cannot map shared memory {} at {address:?}: {why}", shared.name);
        let allowed = if shared.owner == Some(process) { shared.permissions } else { shared.other_permissions };
        let is_kernels = shared.base.is_null();
        if is_kernels && other != perm::DONT_CARE {
            return Err(INVALID_COMBINATION);
        }
        if permissions & !allowed != 0 || !is_kernels && other == perm::DONT_CARE {
            refuse("permissions don't match");
            return Err(INVALID_COMBINATION);
        }
        if other != perm::DONT_CARE && shared.permissions & !other != 0 {
            refuse("its owner needs more permissions");
            return Err(WRONG_PERMISSION);
        }
        let end = u64::from(address.0) + u64::from(shared.size);
        if !address.is_null() && (address.0 < HEAP_VADDR || end >= u64::from(SHARED_MEMORY_VADDR_END)) {
            refuse("invalid address");
            return Err(INVALID_ADDRESS);
        }
        let target = match shared.blocks.first() {
            // The older linear heap also where the process has the newer one. The shared font needs that: see
            // APT:GetSharedFont.
            Some((addr, _)) if is_kernels && address.is_null() => VAddr(addr.0 - FCRAM_PADDR + LINEAR_HEAP_VADDR),
            _ => address,
        };
        if !self.get::<Process>(process).ok_or(INVALID_HANDLE)?.vm.is_free(target, shared.size) {
            refuse("already allocated memory");
            return Err(INVALID_ADDRESS_STATE);
        }
        let blocks = shared.blocks.clone();
        let vm = &mut self.get_mut::<Process>(process).ok_or(INVALID_HANDLE)?.vm;
        super::map_blocks(vm, target, &blocks, permissions & perm::ALL, VmaState::Shared)
    }
    // TODO of the C++: an address where something else is mapped is not refused.
    pub fn unmap_shared_memory(&mut self, block: ObjId, process: ObjId, address: VAddr) -> KResult {
        let size = self.get::<SharedMemory>(block).ok_or(INVALID_HANDLE)?.size;
        self.get_mut::<Process>(process).ok_or(INVALID_HANDLE)?.vm.unmap(address, size)
    }

    /// Host access to a shared memory block, for the service that made it. What does not fit is logged and left out.
    pub fn write_shared(&self, block: ObjId, offset: u32, data: &[u8]) {
        let Some(shared) = self.get::<SharedMemory>(block) else { return };
        for (addr, part) in shared.parts(offset, data.len()) {
            self.mem.write_phys(addr, &data[part]);
        }
    }
    pub fn read_shared(&self, block: ObjId, offset: u32, out: &mut [u8]) {
        let Some(shared) = self.get::<SharedMemory>(block) else { return };
        for (addr, part) in shared.parts(offset, out.len()) {
            if let Some(memory) = self.mem.phys(addr, part.len() as u32) {
                memory.copy_to(0, &mut out[part]);
            }
        }
    }
}
