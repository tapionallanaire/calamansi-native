// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory: heaps, shared memory, areas, caches, and what plugins do with the memory of processes.

use super::{Call, MemoryChangedHandle};
use crate::errors::*;
use crate::objects::{CURRENT_PROCESS, LimitType, Thread, unschedule};
use crate::process::{Process, RegionId, SharedMemory, Vma, VmaState, perm};
use cal3ds_api::regions::SHARED_MEMORY_VADDR_END;
use cal3ds_api::regions::{HEAP_VADDR, HEAP_VADDR_END, PAGE_MASK, PAGE_SIZE, PROCESS_IMAGE_VADDR};
use cal3ds_api::{Handle, KResult, VAddr};

/// `svcControlMemory`
mod operation {
    pub const FREE: u32 = 1;
    pub const COMMIT: u32 = 3;
    pub const MAP: u32 = 4;
    pub const UNMAP: u32 = 5;
    pub const PROTECT: u32 = 6;
    pub const MASK: u32 = 0xFF;
    pub const REGION_MASK: u32 = 0xF00;
    pub const LINEAR: u32 = 0x1_0000;
}

/// Allocates, frees and maps memory of the application's heaps.
pub fn control_memory(c: &mut Call<'_>) -> KResult {
    let [operation, addr0, addr1, size, permissions] = c.args([0, 1, 2, 3, 4]);
    log::debug!(
        "ControlMemory operation={operation:#010X}, addr0={addr0:#010X}, addr1={addr1:#010X}, size={size:#X}, \
         permissions={permissions:#010X}"
    );
    if (addr0 | addr1) & PAGE_MASK != 0 {
        return Err(MISALIGNED_ADDRESS);
    }
    if size & PAGE_MASK != 0 {
        return Err(MISALIGNED_SIZE);
    }
    let region = operation & operation::REGION_MASK;
    if region != 0 {
        log::warn!("ControlMemory with specified region not supported, region={region:X}");
    }
    if permissions & !(perm::READ | perm::WRITE) != 0 {
        return Err(INVALID_COMBINATION);
    }

    let (process, kernel) = (c.process, &mut c.m.kernel);
    let (target, source) = (VAddr(addr0), VAddr(addr1));
    let address = match operation & operation::MASK {
        operation::FREE => {
            // TODO of the C++: what happens to shared memory that is made of this?
            if (HEAP_VADDR..HEAP_VADDR_END).contains(&addr0) {
                kernel.heap_free(process, target, size)?;
            } else if kernel.linear_heap(process).contains(&addr0) {
                kernel.linear_free(process, target, size)?;
            } else {
                return Err(INVALID_ADDRESS);
            }
            target
        }
        operation::COMMIT if operation & operation::LINEAR != 0 => {
            kernel.linear_allocate(process, target, size, permissions)?
        }
        operation::COMMIT => kernel.heap_allocate(process, target, size, permissions, VmaState::Private, false)?,
        // These have no address to return. r1 has the target still.
        operation::MAP => return kernel.map_alias(process, target, source, size, permissions, false),
        operation::UNMAP => return kernel.unmap_alias(process, target, source, size, permissions, false),
        operation::PROTECT => {
            let process = kernel.get_mut::<Process>(process).ok_or(INVALID_HANDLE)?;
            return process.vm.reprotect(target, size, permissions);
        }
        _ => {
            log::error!("unknown operation={operation:#010X}");
            return Err(INVALID_COMBINATION);
        }
    };
    c.set(1, address.0);
    Ok(())
}

pub fn map_memory_block(c: &mut Call<'_>) -> KResult {
    let [handle, address, permissions, other] = c.args([0, 1, 2, 3]);
    log::trace!("MapMemoryBlock {handle:#010X} at {address:#010X}, permissions {permissions:#010X}, others {other:#X}");
    let block = c.find::<SharedMemory>(handle)?.id();
    // Any but none.
    if !matches!(permissions, 1..=perm::ALL | perm::DONT_CARE) {
        log::error!("unknown permissions={permissions:#010X}");
        return Err(INVALID_COMBINATION);
    }
    c.m.kernel.map_shared_memory(block, c.process, VAddr(address), permissions, other)
}
// TODO of the C++: 0xE0A01BF5 if the address is not in the heap of the application.
pub fn unmap_memory_block(c: &mut Call<'_>) -> KResult {
    let [handle, address] = c.args([0, 1]);
    log::trace!("UnmapMemoryBlock {handle:#010X} at {address:#010X}");
    let block = c.find::<SharedMemory>(handle)?.id();
    c.m.kernel.unmap_shared_memory(block, c.process, VAddr(address))
}
pub fn create_memory_block(c: &mut Call<'_>) -> KResult {
    let [other, address, size, own] = c.args([0, 1, 2, 3]);
    if size & PAGE_MASK != 0 {
        return Err(MISALIGNED_SIZE);
    }
    // Not to be executed.
    let is_allowed = |permissions| matches!(permissions, 0..=3 | perm::DONT_CARE);
    if !is_allowed(own) || !is_allowed(other) {
        return Err(INVALID_COMBINATION);
    }
    // TODO of the C++: an application may not make a block with the address 0. It should get 0xD92007EA.
    let is_inside =
        address >= PROCESS_IMAGE_VADDR && u64::from(address) + u64::from(size) <= u64::from(SHARED_MEMORY_VADDR_END);
    if address != 0 && !is_inside {
        return Err(INVALID_ADDRESS);
    }
    c.create(LimitType::SharedMemory, |c, _| {
        // With address 0 it is new memory: of the region of the process if its header has the flag for shared device
        // memory.
        let process = c.this_process();
        let is_device = address == 0 && process.flags.shared_device_mem() != 0;
        let region = if is_device { process.region } else { RegionId::Base };
        c.m.kernel.create_shared_memory(Some(c.process), size, own, other, VAddr(address), region, "")
    })
}

pub fn query_memory(c: &mut Call<'_>) -> KResult {
    let [address] = c.args([2]);
    query(c, CURRENT_PROCESS, address)
}
pub fn query_process_memory(c: &mut Call<'_>) -> KResult {
    let [process, address] = c.args([2, 3]);
    query(c, process, address)
}
/// Neighbours with the same state and permissions count as one area, wherever their memory is.
fn query(c: &mut Call<'_>, process: Handle, address: u32) -> KResult {
    log::trace!("QueryMemory process={process:#010X} addr={address:#010X}");
    let process = c.find_process(process)?;
    let vm = &c.m.kernel.get::<Process>(process).ok_or(INVALID_HANDLE)?.vm;
    let &Vma { permissions, state, .. } = vm.find(VAddr(address)).ok_or(INVALID_ADDRESS)?;
    let (mut start, mut end) = (0, 0);
    for area in vm.areas() {
        if (area.permissions, area.state) != (permissions, state) {
            if area.base.0 > address {
                break;
            }
            start = area.base.0 + area.size;
        }
        end = area.base.0 + area.size;
    }
    // The last is the flags of the page.
    for (register, value) in (1..).zip([start, end - start, permissions, state as u32, 0]) {
        c.set(register, value);
    }
    Ok(())
}

/// For `svcInvalidateProcessDataCache`, `svcStoreProcessDataCache` and `svcFlushProcessDataCache`: there is no cache.
pub fn data_cache(c: &mut Call<'_>) -> KResult {
    let [process, address, size] = c.args([0, 1, 2]);
    c.find_process(process)?;
    log::debug!("data cache of process {process:#010X}: address={address:#010X}, size={size:#010X}");
    Ok(())
}
pub fn invalidate_instruction_cache_range(c: &mut Call<'_>) -> KResult {
    let [address, size] = c.args([0, 1]);
    if size != 0 {
        c.m.kernel.code_changes.push((VAddr(address), size));
    }
    Ok(())
}
pub fn invalidate_entire_instruction_cache(c: &mut Call<'_>) -> KResult {
    c.m.kernel.code_changes.push((VAddr(0), u32::MAX));
    Ok(())
}

/// Physical address, or 0 where nothing is mapped.
pub fn convert_va_to_pa(c: &mut Call<'_>) {
    let [address] = c.args([0]);
    let area = c.this_process().vm.find(VAddr(address));
    let physical = area.and_then(|area| Some(area.backing?.offset(address - area.base.0)));
    c.set(0, physical.map_or(0, |physical| physical.0));
}

/// Shows memory of one process to another.
// TODO of the C++: fix this call. Only memory in one piece can be mapped.
pub fn map_process_memory_ex(c: &mut Call<'_>) -> KResult {
    /// In place of the first handle, which comes last then. Only this version has flags.
    const VERSION_2: u32 = 0xFFFF_FFF2;
    const PRIVATE: u32 = 1;
    let [first, target, source_process, source, size, flags, last] = c.args([0, 1, 2, 3, 4, 5, 6]);
    let (target_process, flags) = if first == VERSION_2 { (last, flags) } else { (first, 0) };
    let state = if flags & PRIVATE != 0 { VmaState::Private } else { VmaState::Shared };

    let (target_process, source_process) = (c.find_process(target_process)?, c.find_process(source_process)?);
    let size = whole_pages(size).ok_or(INVALID_ADDRESS)?;
    let source_vm = &c.m.kernel.get::<Process>(source_process).ok_or(INVALID_HANDLE)?.vm;
    let area = source_vm.find(VAddr(source)).ok_or(INVALID_ADDRESS)?;
    let backing = area.backing.ok_or(INVALID_ADDRESS)?;
    let offset = source - area.base.0;
    if size > area.size - offset {
        return Err(INVALID_ADDRESS);
    }
    let (backing, target) = (backing.offset(offset), VAddr(target));
    let target_vm = &mut c.m.kernel.get_mut::<Process>(target_process).ok_or(INVALID_HANDLE)?.vm;
    target_vm.map(target, backing, size, perm::ALL, state).map_err(|_| INVALID_ADDRESS_STATE)
}
pub fn unmap_process_memory_ex(c: &mut Call<'_>) -> KResult {
    let [process, address, size] = c.args([0, 1, 2]);
    let process = c.find_process(process)?;
    let vm = &mut c.m.kernel.get_mut::<Process>(process).ok_or(INVALID_HANDLE)?.vm;
    if vm.find(VAddr(address)).is_none_or(|area| area.backing.is_none()) {
        return Err(INVALID_ADDRESS);
    }
    // Says that it worked in any case.
    let result = whole_pages(size).ok_or(INVALID_ADDRESS).and_then(|size| vm.unmap(VAddr(address), size));
    if let Err(code) = result {
        log::error!("UnmapProcessMemoryEx {address:#010X}, {size:#X} bytes: {code:?}");
    }
    Ok(())
}
fn whole_pages(size: u32) -> Option<u32> {
    size.checked_next_multiple_of(PAGE_SIZE)
}

/// Of Luma3DS, for plugins.
pub fn control_process(c: &mut Call<'_>) -> KResult {
    const SET_MMU_TO_RWX: u32 = 1;
    const GET_ON_MEMORY_CHANGE_EVENT: u32 = 2;
    const SCHEDULE_THREADS_WITHOUT_TLS_MAGIC: u32 = 6;
    const DISABLE_CREATE_THREAD_RESTRICTIONS: u32 = 7;
    let [process, operation, arg2, arg3] = c.args([0, 1, 2, 3]);
    let id = c.find_process(process)?;
    let process = c.m.kernel.get_mut::<Process>(id).ok_or(INVALID_HANDLE)?;
    match operation {
        SET_MMU_TO_RWX => {
            let used = process.vm.areas().filter(|area| area.state != VmaState::Free);
            let used: Vec<_> = used.map(|area| (area.base, area.size)).collect();
            used.into_iter().try_for_each(|(base, size)| process.vm.reprotect(base, size, perm::ALL))
        }
        GET_ON_MEMORY_CHANGE_EVENT => {
            let MemoryChangedHandle(get) = *c.m.ext.get::<MemoryChangedHandle>().ok_or(NOT_FOUND)?;
            let handle = get(c.m)?;
            c.space().write(VAddr(arg2), handle);
            Ok(())
        }
        // All but the one that calls, and those whose storage starts with the number in the last argument.
        SCHEDULE_THREADS_WITHOUT_TLS_MAGIC => {
            // The C++ reads the storage through the memory of the caller, which plugins make for their own process.
            let (space, kernel) = (process.vm.space.clone(), &mut c.m.kernel);
            for thread in kernel.threads_of(id) {
                let tls = kernel.get::<Thread>(thread).map(|thread| thread.tls);
                if thread != c.thread
                    && tls.is_some_and(|tls| space.read::<u32>(tls) != arg3)
                    && kernel.set_thread_unscheduled(thread, unschedule::PLUGIN_LOADER, arg2 != 0)
                {
                    kernel.reschedule = true;
                }
            }
            Ok(())
        }
        DISABLE_CREATE_THREAD_RESTRICTIONS => {
            process.no_thread_restrictions = arg2 == 1;
            Ok(())
        }
        // Handles of the process, a signal at its end, physical addresses, threads by a function of the caller.
        _ => {
            log::error!("Unknown ControlProcessOp type={operation}");
            Err(NOT_IMPLEMENTED)
        }
    }
}
