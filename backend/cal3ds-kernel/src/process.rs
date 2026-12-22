// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/kernel (memory, vm_manager, process, shared_memory, config_mem, shared_page).
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `kernel-memory-process`: Kernel memory: FCRAM regions, VMA manager, process, shared memory, config and shared pages.
//!
//! Processes, their virtual memory, the memory regions, and the two pages the kernel shows to all.
//!
//! What this module does for others:
//!
//! - Boot: [`Kernel::init_memory`] with the time from [`initial_time`]; once there is a machine and the kernel's events
//!   are registered, [`Machine::start_shared_page`].
//! - A program starts: [`Kernel::create_process`], its header into [`Kernel::parse_kernel_caps`] and the fields of
//!   [`Process`], its `resource_limit`, then [`Machine::run_process`].
//! - After each SVC and whatever else changes memory, before a core runs again: [`Machine::pass_on_memory_changes`].

mod pages;
mod regions;
mod shared;
#[cfg(test)]
mod tests;
mod vm;

pub use pages::initial_time;
pub use regions::MemoryRegion;
pub use shared::SharedMemory;
pub use vm::VmManager;

use crate::Machine;
use crate::errors::{
    INVALID_ADDRESS, INVALID_ADDRESS_STATE, INVALID_HANDLE, MISALIGNED_ADDRESS, MISALIGNED_SIZE, OUT_OF_HEAP_MEMORY,
    OUT_OF_MEMORY,
};
use crate::kernel::Kernel;
use crate::objects::{HandleTable, LimitCategory, LimitType, MAX_HANDLES, ResourceLimit, unschedule};
use crate::timing::Timing;
use cal3ds_api::regions::*;
use cal3ds_api::{KRef, KResult, ObjId, PAddr, VAddr};
use cal3ds_common::bit_fields;
use cal3ds_mem::PageTable;
use regions::{add_block, remove_block};
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum RegionId {
    #[default]
    Application = 1,
    System = 2,
    Base = 3,
}
/// `APPMEMTYPE`, the layout of main memory, as the console numbers it. A title asks for one of an Old 3DS; the console
/// runs in one of its own kind, `Kernel::memory.mode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum MemoryMode {
    #[default]
    Prod = 0,
    Dev1 = 2,
    Dev2 = 3,
    Dev3 = 4,
    Dev4 = 5,
    /// New 3DS, 124 MB for the application.
    NewProd = 6,
    /// New 3DS, 178 MB for the application.
    NewDev1 = 7,
}
impl MemoryMode {
    /// `None` for a number that does not exist.
    pub fn from_raw(raw: u8) -> Option<Self> {
        let all = [Self::Prod, Self::Dev1, Self::Dev2, Self::Dev3, Self::Dev4, Self::NewProd, Self::NewDev1];
        all.into_iter().find(|mode| *mode as u8 == raw)
    }
    pub fn is_new_3ds(self) -> bool {
        matches!(self, Self::NewProd | Self::NewDev1)
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum New3dsMemoryMode {
    #[default]
    Legacy = 0,
    Prod = 1,
    Dev1 = 2,
    Dev2 = 3,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct New3dsCapabilities {
    pub l2_cache: bool,
    pub clock_804mhz: bool,
    pub memory_mode: New3dsMemoryMode,
}

bit_fields! {
    pub struct ProcessFlags: u16 {
        allow_debug, set_allow_debug: 0, 1;
        force_debug, set_force_debug: 1, 1;
        allow_nonalphanum, set_allow_nonalphanum: 2, 1;
        shared_page_writable, set_shared_page_writable: 3, 1;
        privileged_priority, set_privileged_priority: 4, 1;
        allow_main_args, set_allow_main_args: 5, 1;
        shared_device_mem, set_shared_device_mem: 6, 1;
        runnable_on_sleep, set_runnable_on_sleep: 7, 1;
        /// [`RegionId`].
        memory_region, set_memory_region: 8, 4;
        loaded_high, set_loaded_high: 12, 1;
    }
}

/// Permission bits as the kernel numbers them.
pub mod perm {
    pub const NONE: u32 = 0;
    pub const READ: u32 = 1;
    pub const WRITE: u32 = 2;
    pub const EXECUTE: u32 = 4;
    pub const ALL: u32 = READ | WRITE | EXECUTE;
    pub const DONT_CARE: u32 = 0x1000_0000;
}

/// `MemoryState` that `svcQueryMemory` reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum VmaState {
    #[default]
    Free = 0,
    Reserved = 1,
    Io = 2,
    Static = 3,
    Code = 4,
    Private = 5,
    Shared = 6,
    Continuous = 7,
    Aliased = 8,
    Alias = 9,
    AliasCode = 10,
    Locked = 11,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vma {
    pub base: VAddr,
    pub size: u32,
    /// `None` is free. The C++ `MemoryRef`.
    pub backing: Option<PAddr>,
    pub permissions: u32,
    pub state: VmaState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Segment {
    pub offset: usize,
    pub addr: VAddr,
    pub size: u32,
}
/// Program image that a loader makes and `Kernel::start_process` maps.
#[derive(Clone, Debug, Default)]
pub struct CodeSet {
    pub name: String,
    pub program_id: u64,
    /// Code, read-only data, data.
    pub segments: [Segment; 3],
    pub entry: VAddr,
    pub memory: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressMapping {
    pub address: VAddr,
    pub size: u32,
    pub read_only: bool,
    pub unknown: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessStatus {
    #[default]
    Created,
    Running,
    Exited,
}

/// In [`Machine::ext`], it holds the next program that is not one of the console's modules back at its start, for the
/// debugger (`SetDebugNextProcessFlag`). It is gone after that. Only to be put there while a debugger can connect.
pub struct DebugNextProcess;

pub struct Process {
    pub id: u32,
    pub status: ProcessStatus,
    pub code_set: KRef,
    pub resource_limit: Option<KRef>,
    pub handles: HandleTable,
    /// A bit for each SVC it may call.
    pub svc_access: u128,
    /// What its header asks for. The table always has [`MAX_HANDLES`].
    pub handle_table_size: u32,
    /// Device memory that it sees, 8 at most.
    pub address_mappings: Vec<AddressMapping>,
    pub flags: ProcessFlags,
    /// 3DSX and plugin hosts may create threads on any core.
    pub no_thread_restrictions: bool,
    pub kernel_version: u16,
    pub ideal_processor: u8,
    pub creation_ticks: i64,
    pub vm: VmManager,
    pub memory_used: u32,
    /// Where its memory comes from. Set from `flags` at the start.
    pub region: RegionId,
    /// Physical ranges it owns: normal and thread-local storage.
    pub holding: Vec<(PAddr, u32)>,
    pub holding_tls: Vec<(PAddr, u32)>,
    /// By page, a bit for each of the 8 threads whose storage is there.
    pub tls_slots: Vec<u8>,
}

impl Process {
    /// Since system version 8.0.0 there is a new area for the linear heap, with room for all memory of a New 3DS.
    pub fn linear_area(&self) -> u32 {
        if self.kernel_version < 0x22C { LINEAR_HEAP_VADDR } else { NEW_LINEAR_HEAP_VADDR }
    }
}

/// What the kernel knows of memory besides the processes.
pub struct MemoryState {
    /// Application, system, base.
    pub regions: [MemoryRegion; 3],
    /// The one of the console, not of the title.
    pub mode: MemoryMode,
    pub config_page: PAddr,
    pub shared_page: PAddr,
    pub processes: Vec<KRef>,
    /// Id of the last process that was made.
    pub next_process_id: u32,
    /// Hold the main thread back until the console's own modules are up.
    pub extended_sleep: bool,
}

/// Most entries of [`Process::address_mappings`].
const MAX_ADDRESS_MAPPINGS: usize = 8;

/// Its life.
impl Kernel {
    pub fn create_process(&mut self, timing: &Timing, code: CodeSet) -> KRef {
        // Before anything is mapped, so that the table shows the marks of pages.
        let table = new_page_table();
        self.mem.register_table(&table);
        let vm = VmManager::new(self.mem.space(&table));
        let code_set = self.insert(code);
        let mut flags = ProcessFlags::default();
        flags.set_memory_region(RegionId::Application as u16);
        self.memory.next_process_id += 1;
        let process = self.insert(Process {
            id: self.memory.next_process_id,
            status: ProcessStatus::Created,
            code_set,
            resource_limit: None,
            handles: HandleTable::new(MAX_HANDLES),
            svc_access: 0,
            handle_table_size: 0x200,
            address_mappings: Vec::new(),
            flags,
            no_thread_restrictions: false,
            kernel_version: 0,
            ideal_processor: 0,
            creation_ticks: timing.ticks(),
            vm,
            memory_used: 0,
            region: RegionId::Application,
            holding: Vec::new(),
            holding_tls: Vec::new(),
            tls_slots: Vec::new(),
        });
        self.memory.processes.push(process.clone());
        process
    }
    /// Applies the kernel capabilities of the program's extended header.
    pub fn parse_kernel_caps(&mut self, process: ObjId, caps: &[u32]) {
        let Some(process) = self.get_mut::<Process>(process) else { return };
        let mut caps = caps.iter().copied().peekable();
        while let Some(cap) = caps.next() {
            // The number of ones at the top is the kind. In a range the bit after the 0 that ends them is not used.
            let is_range = |cap: &u32| cap >> 21 == 0x7FC;
            match cap.leading_ones() {
                32 => {}
                3 => log::warn!("ExHeader allowed interrupts list ignored"),
                4 => {
                    // 24 of the SVCs. It sets them up to the last one allowed, so an earlier entry for the same ones
                    // keeps those above.
                    let first = (cap >> 24 & 7) * 24;
                    let allowed = cap & 0xFF_FFFF;
                    let known = u32::BITS - allowed.leading_zeros();
                    let bits = |bits: u32| u128::from(bits).checked_shl(first).unwrap_or(0);
                    process.svc_access = process.svc_access & !bits((1 << known) - 1) | bits(allowed);
                }
                6 => {
                    process.kernel_version = cap as u16;
                    log::info!("ExHeader kernel version: {}.{}", cap >> 8 & 0xFF, cap & 0xFF);
                }
                7 => process.handle_table_size = cap & 0x3FF,
                8 => process.flags = ProcessFlags(cap as u16),
                9 if is_range(&cap) => {
                    let Some(end) = caps.next_if(is_range) else {
                        log::warn!("Incomplete exheader memory range descriptor ignored.");
                        continue;
                    };
                    let address = VAddr(cap << 12);
                    let size = (end << 12).saturating_sub(address.0);
                    let (read_only, unknown) = (cap >> 20 & 1 != 0, end >> 20 & 1 != 0);
                    process.add_mapping(AddressMapping { address, size, read_only, unknown });
                }
                11 => {
                    let address = VAddr(cap << 12);
                    process.add_mapping(AddressMapping { address, size: PAGE_SIZE, read_only: false, unknown: false });
                }
                _ => log::error!("Unhandled kernel caps descriptor: {cap:#010X}"),
            }
        }
    }
    /// What a program without an extended header gets.
    pub fn set_3dsx_kernel_caps(&mut self, process: ObjId) {
        let Some(process) = self.get_mut::<Process>(process) else { return };
        process.svc_access = u128::MAX;
        // Two parts of DSP memory and all of VRAM.
        process.address_mappings =
            [(0x1FF5_0000, 0x8000, true), (0x1FF7_0000, 0x8000, true), (VRAM_VADDR, VRAM_SIZE, false)]
                .map(|(address, size, read_only)| AddressMapping {
                    address: VAddr(address),
                    size,
                    read_only,
                    unknown: false,
                })
                .into();
        // A recent one, as Rosalina does: 11.17.0, like the configuration page.
        process.kernel_version = 0x23A;
    }

    /// Maps the image, stack and pages, and creates the main thread. Call `Machine::run_process`, which
    /// also runs the hooks.
    pub fn start_process(&mut self, timing: &mut Timing, process: ObjId, priority: i32, stack: u32) -> KResult<KRef> {
        self.map_program(process, stack)?;
        self.start_main_thread(timing, process, priority)
    }
    /// Memory that cannot be had is logged, and the program starts without it, as in the C++.
    fn map_program(&mut self, id: ObjId, stack: u32) -> KResult {
        let process = self.get_mut::<Process>(id).ok_or(INVALID_HANDLE)?;
        process.region = match process.flags.memory_region() {
            2 => RegionId::System,
            3 => RegionId::Base,
            other => {
                if other != RegionId::Application as u16 {
                    log::error!("Process {} asks for unknown memory region {other}", process.id);
                }
                RegionId::Application
            }
        };
        let (space, code_id, mappings) =
            (process.vm.space.clone(), process.code_set.id(), process.address_mappings.clone());

        let segments = self.get::<CodeSet>(code_id).ok_or(INVALID_HANDLE)?.segments;
        let kinds = [
            (perm::READ | perm::EXECUTE, VmaState::Code),
            (perm::READ, VmaState::Code),
            (perm::READ | perm::WRITE, VmaState::Private),
        ];
        for (segment, (permissions, state)) in segments.into_iter().zip(kinds).filter(|(segment, _)| segment.size != 0)
        {
            if let Err(code) = self.heap_allocate(id, segment.addr, segment.size, permissions, state, true) {
                log::error!("No memory for {segment:X?} of the program: {code:?}");
                continue;
            }
            let image = self.get::<CodeSet>(code_id).and_then(|code| code.memory.get(segment.offset..)).unwrap_or(&[]);
            space.write_block(segment.addr, &image[..image.len().min(segment.size as usize)]);
        }
        let stack_end = HEAP_VADDR_END;
        let stack_start = VAddr(stack_end.saturating_sub(stack));
        if let Err(code) = self.heap_allocate(id, stack_start, stack, perm::READ | perm::WRITE, VmaState::Locked, true)
        {
            log::error!("No memory for {stack:#X} bytes of stack: {code:?}");
        }

        let pages = [(CONFIG_MEMORY_VADDR, self.memory.config_page), (SHARED_PAGE_VADDR, self.memory.shared_page)];
        let vm = &mut self.get_mut::<Process>(id).ok_or(INVALID_HANDLE)?.vm;
        for (address, page) in pages {
            vm.map(VAddr(address), page, PAGE_SIZE, perm::READ, VmaState::Shared)?;
        }
        mappings.iter().for_each(|mapping| map_device_memory(vm, mapping));
        Ok(())
    }
    fn start_main_thread(&mut self, timing: &mut Timing, id: ObjId, priority: i32) -> KResult<KRef> {
        let process = self.get_mut::<Process>(id).ok_or(INVALID_HANDLE)?;
        process.status = ProcessStatus::Running;
        process.vm.log_layout(log::Level::Debug);
        let (code, limit) = (process.code_set.id(), process.resource_limit.as_ref().map(KRef::id));
        let entry = self.get::<CodeSet>(code).ok_or(INVALID_HANDLE)?.entry;
        // The console gives 0xC860180C if the limit has no room for a thread.
        limit.map(|limit| self.reserve(limit, LimitType::Thread, 1));
        // A negative one is out of range as well.
        let thread = self.create_main_thread(timing, id, entry, priority as u32);
        if let (Err(_), Some(limit)) = (&thread, limit) {
            self.release(limit, LimitType::Thread, 1);
        }
        thread
    }

    /// Ends its threads and frees its memory and handles.
    pub fn terminate_process(&mut self, timing: &mut Timing, process: ObjId) {
        if self.stop_process(timing, process) {
            self.release_process(process);
        }
    }
    /// `false` if there is nothing to stop.
    fn stop_process(&mut self, timing: &mut Timing, id: ObjId) -> bool {
        let Some(process) = self.get_mut::<Process>(id) else { return false };
        if process.status == ProcessStatus::Exited {
            log::error!("Process {} has already exited", process.id);
            return false;
        }
        log::info!("Process {} exiting", process.id);
        process.status = ProcessStatus::Exited;
        let code = process.code_set.id();
        self.exit_threads_of(timing, id);
        let title_id = self.get::<CodeSet>(code).map_or(0, |code| code.program_id);
        self.restore_memory_layout(title_id);
        true
    }
    /// The C++ does this when the last reference to the process goes, which a handle to itself in its own table puts
    /// off for ever. Its pages stay mapped until then, for work that still knows them.
    /// Async work that writes to a [`crate::ipc::MappedBuffer`] of this process has to end before: the memory may have
    /// a new owner afterwards.
    // TODO of the C++: threads and shared memory of this process that others still refer to live on.
    fn release_process(&mut self, id: ObjId) {
        self.memory.processes.retain(|process| process.id() != id);
        let Some(process) = self.get_mut::<Process>(id) else { return };
        // What it owns can then still give back to it.
        process.handles.clear();
        process.tls_slots.clear();
        let (memory, tls) = (std::mem::take(&mut process.holding), std::mem::take(&mut process.holding_tls));
        let sum = |blocks: &[(PAddr, u32)]| blocks.iter().map(|(_, size)| size).sum::<u32>();
        let committed = sum(&memory);
        process.memory_used = process.memory_used.wrapping_sub(committed + sum(&tls));
        // Some shared memory that is not the application's leaves a little here.
        log::debug!("Memory used after process cleanup: {:#010X}", process.memory_used);
        let (region, limit) = (process.region, process.resource_limit.as_ref().map(KRef::id));
        memory.iter().for_each(|&(addr, size)| self.region_mut(region).free(addr, size));
        tls.iter().for_each(|&(addr, size)| self.region_mut(RegionId::Base).free(addr, size));
        if let Some(limit) = limit {
            self.release(limit, LimitType::Commit, committed as i32);
        }
    }

    /// Of the core whose turn it is.
    pub fn current_process(&self) -> Option<ObjId> {
        self.process_on(self.running_core())
    }
    /// One that has not ended.
    pub fn process_by_id(&self, id: u32) -> Option<ObjId> {
        let mut processes = self.memory.processes.iter().map(KRef::id);
        processes.find(|process| self.get::<Process>(*process).is_some_and(|process| process.id == id))
    }

    /// Moves changes of code to `Kernel::code_changes`, and returns the processes whose memory changed since the last
    /// call. For [`Machine::pass_on_memory_changes`].
    fn take_memory_changes(&mut self) -> Vec<ObjId> {
        let mut changed: Vec<ObjId> = self.memory.processes.iter().map(KRef::id).collect();
        changed.retain(|id| {
            let Some(process) = self.get_mut::<Process>(*id) else { return false };
            let (code, changed) = (process.vm.take_code_changes(), process.vm.take_changed());
            self.code_changes.extend(code);
            changed
        });
        changed
    }
}

impl Process {
    fn add_mapping(&mut self, mapping: AddressMapping) {
        if self.address_mappings.len() < MAX_ADDRESS_MAPPINGS {
            self.address_mappings.push(mapping);
        } else {
            log::error!("More than {MAX_ADDRESS_MAPPINGS} address mappings: {mapping:X?} ignored");
        }
    }
}

/// `HandleSpecialMapping`: device memory that the program's header asks for.
fn map_device_memory(vm: &mut VmManager, mapping: &AddressMapping) {
    // VRAM first, because the IO area overlaps it.
    const AREAS: [(u32, u32, u32); 4] = [
        (VRAM_VADDR, VRAM_PADDR, VRAM_SIZE),
        (IO_AREA_VADDR, IO_AREA_PADDR, IO_AREA_SIZE),
        (DSP_RAM_VADDR, DSP_RAM_PADDR, DSP_RAM_SIZE),
        (N3DS_EXTRA_RAM_VADDR, N3DS_EXTRA_RAM_PADDR, N3DS_EXTRA_RAM_SIZE - 0x2_0000),
    ];
    let start = mapping.address.0;
    let Some(end) = start.checked_add(mapping.size) else {
        log::error!("Mapping size overflowed: {mapping:X?}");
        return;
    };
    let Some((virt, phys, _)) = AREAS.into_iter().find(|(virt, _, size)| start >= *virt && end <= virt + size) else {
        log::error!("Unhandled special mapping: {mapping:X?}");
        return;
    };
    let backing = PAddr(phys + (start - virt));
    if phys == IO_AREA_PADDR {
        log::error!("MMIO mappings are not supported yet: {backing:?}");
        return;
    }
    // The flag seems to do something else too.
    let state = if mapping.unknown { VmaState::Static } else { VmaState::Io };
    let permissions = if mapping.read_only { perm::READ } else { perm::READ | perm::WRITE };
    if let Err(code) = vm.map(mapping.address, backing, mapping.size, permissions, state) {
        log::error!("Special mapping {mapping:X?} failed: {code:?}");
    }
}

/// Maps physical ranges one after the other, from `target` on. The caller has seen that it is free.
fn map_blocks(
    vm: &mut VmManager,
    target: VAddr,
    blocks: &[(PAddr, u32)],
    permissions: u32,
    state: VmaState,
) -> KResult {
    let mut at = target;
    for &(addr, size) in blocks {
        vm.map(at, addr, size, permissions, state)?;
        at = at.offset(size);
    }
    Ok(())
}

/// Its memory.
impl Kernel {
    fn process_mut(&mut self, id: ObjId) -> KResult<&mut Process> {
        self.get_mut(id).ok_or(INVALID_HANDLE)
    }
    /// Fills newly allocated memory with zeroes. The GPU's caches hear of it first, because surfaces of the memory's
    /// last owner may still be there, and so does Run-Ahead.
    fn clear_phys(&self, addr: PAddr, size: u32) {
        if let Some(mut write) = self.mem.begin_write(addr, size) {
            // SAFETY: `begin_write` gives memory that is good for the size.
            unsafe { write.as_mut_ptr().write_bytes(0, size as usize) };
        }
    }
    /// Addresses of the linear heap: the part of its area where the region of the process is.
    pub fn linear_heap(&self, process: ObjId) -> Range<u32> {
        let Some(process) = self.get::<Process>(process) else { return 0..0 };
        let region = &self.memory.regions[process.region as usize - 1];
        let start = process.linear_area() + (region.base.0.wrapping_sub(FCRAM_PADDR));
        start..start + region.size
    }
    /// Books memory that the process got.
    fn hold(&mut self, id: ObjId, blocks: &[(PAddr, u32)], size: u32) {
        let Some(process) = self.get_mut::<Process>(id) else { return };
        blocks.iter().for_each(|&(addr, len)| add_block(&mut process.holding, addr, len));
        process.memory_used = process.memory_used.wrapping_add(size);
        if let Some(limit) = process.resource_limit.as_ref().map(KRef::id) {
            self.reserve(limit, LimitType::Commit, size as i32);
        }
    }
    /// Gives memory of the process back to its region.
    fn let_go(&mut self, id: ObjId, blocks: &[(PAddr, u32)], size: u32) {
        let Some(process) = self.get_mut::<Process>(id) else { return };
        blocks.iter().for_each(|&(addr, len)| remove_block(&mut process.holding, addr, len));
        process.memory_used = process.memory_used.wrapping_sub(size);
        let (region, limit) = (process.region, process.resource_limit.as_ref().map(KRef::id));
        blocks.iter().for_each(|&(addr, len)| self.region_mut(region).free(addr, len));
        if let Some(limit) = limit {
            self.release(limit, LimitType::Commit, size as i32);
        }
    }

    /// Returns `target`.
    pub fn heap_allocate(
        &mut self,
        process: ObjId,
        target: VAddr,
        size: u32,
        permissions: u32,
        state: VmaState,
        skip_range_check: bool,
    ) -> KResult<VAddr> {
        log::debug!("Allocate heap target={target:?}, size={size:#X}");
        if !skip_range_check && !is_heap(target, size) {
            log::error!("Invalid heap address");
            return Err(INVALID_ADDRESS);
        }
        check_alignment(target, size)?;
        let owner = self.process_mut(process)?;
        if !owner.vm.is_free(target, size) {
            log::error!("Trying to allocate already allocated memory");
            return Err(INVALID_ADDRESS_STATE);
        }
        let region = owner.region;
        let blocks = self.region_mut(region).allocate_heap(size);
        if blocks.is_empty() {
            log::error!("Not enough space");
            return Err(OUT_OF_HEAP_MEMORY);
        }
        blocks.iter().for_each(|&(addr, len)| self.clear_phys(addr, len));
        self.hold(process, &blocks, size);
        map_blocks(&mut self.process_mut(process)?.vm, target, &blocks, permissions, state)?;
        Ok(target)
    }
    pub fn heap_free(&mut self, process: ObjId, target: VAddr, size: u32) -> KResult {
        log::debug!("Free heap target={target:?}, size={size:#X}");
        if !is_heap(target, size) {
            log::error!("Invalid heap address");
            return Err(INVALID_ADDRESS);
        }
        if size == 0 {
            return Ok(());
        }
        let vm = &mut self.process_mut(process)?.vm;
        let blocks = vm.backing_blocks(target, size)?;
        vm.unmap(target, size)?;
        self.let_go(process, &blocks, size);
        Ok(())
    }
    /// `target` 0 lets the kernel choose.
    pub fn linear_allocate(&mut self, process: ObjId, target: VAddr, size: u32, permissions: u32) -> KResult<VAddr> {
        log::debug!("Allocate linear heap target={target:?}, size={size:#X}");
        check_alignment(target, size)?;
        if size == 0 {
            return Err(OUT_OF_HEAP_MEMORY);
        }
        let heap = self.linear_heap(process);
        let owner = self.process_mut(process)?;
        let (area, region) = (owner.linear_area(), owner.region);
        let addr = if target.is_null() {
            self.region_mut(region).allocate_linear_any(size).ok_or_else(|| {
                log::error!("Not enough space");
                OUT_OF_HEAP_MEMORY
            })?
        } else {
            if !contains(&heap, target, size) {
                log::error!("Invalid linear heap address");
                return Err(INVALID_ADDRESS);
            }
            // The console seems to want the place right behind the linear heap, or a whole hole in it. That is not
            // clear and not checked: games only ever let the kernel choose.
            let offset = target.0 - area;
            if !self.region_mut(region).allocate_linear(offset, size) {
                log::error!("Trying to allocate already allocated memory");
                return Err(INVALID_ADDRESS_STATE);
            }
            PAddr(FCRAM_PADDR + offset)
        };
        let target = VAddr(addr.0 - FCRAM_PADDR + area);
        self.clear_phys(addr, size);
        if let Err(code) = self.process_mut(process)?.vm.map(target, addr, size, permissions, VmaState::Continuous) {
            // Something else is mapped there, such as shared memory of another region. The C++ ends the program.
            log::error!("Linear memory cannot be mapped at {target:?}: {code:?}");
            self.region_mut(region).free(addr, size);
            return Err(code);
        }
        self.hold(process, &[(addr, size)], size);
        Ok(target)
    }
    pub fn linear_free(&mut self, process: ObjId, target: VAddr, size: u32) -> KResult {
        log::debug!("Free linear heap target={target:?}, size={size:#X}");
        if !contains(&self.linear_heap(process), target, size) {
            log::error!("Invalid linear heap address");
            return Err(INVALID_ADDRESS);
        }
        if size == 0 {
            return Ok(());
        }
        let owner = self.process_mut(process)?;
        owner.vm.unmap(target, size)?;
        let addr = PAddr(target.0 - owner.linear_area() + FCRAM_PADDR);
        self.let_go(process, &[(addr, size)], size);
        Ok(())
    }

    /// 0x200 bytes for a thread, zeroed: the first free place of 8 in each page. Pages come from the base region.
    pub fn allocate_tls(&mut self, process: ObjId) -> KResult<VAddr> {
        let owner = self.process_mut(process)?;
        let page = match owner.tls_slots.iter().position(|slots| *slots != u8::MAX) {
            Some(page) => page,
            None => {
                let page = owner.tls_slots.len();
                let at = tls_address(page, 0);
                let Some(addr) = self.region_mut(RegionId::Base).allocate_linear_any(PAGE_SIZE) else {
                    log::error!("Not enough space in the base region to allocate a new TLS page");
                    return Err(OUT_OF_MEMORY);
                };
                let owner = self.process_mut(process)?;
                if let Err(code) = owner.vm.map(at, addr, PAGE_SIZE, perm::READ | perm::WRITE, VmaState::Locked) {
                    self.region_mut(RegionId::Base).free(addr, PAGE_SIZE);
                    return Err(code);
                }
                add_block(&mut owner.holding_tls, addr, PAGE_SIZE);
                owner.memory_used = owner.memory_used.wrapping_add(PAGE_SIZE);
                owner.tls_slots.push(0);
                page
            }
        };
        let owner = self.process_mut(process)?;
        let slot = owner.tls_slots[page].trailing_ones();
        owner.tls_slots[page] |= 1 << slot;
        let address = tls_address(page, slot);
        owner.vm.space.zero_block(address, TLS_ENTRY_SIZE);
        Ok(address)
    }
    pub fn free_tls(&mut self, process: ObjId, tls: VAddr) {
        let offset = tls.0.wrapping_sub(TLS_AREA_VADDR);
        let slot = (offset & PAGE_MASK) / TLS_ENTRY_SIZE;
        let process = self.get_mut::<Process>(process);
        if let Some(slots) = process.and_then(|process| process.tls_slots.get_mut((offset >> PAGE_BITS) as usize)) {
            *slots &= !(1 << slot);
        }
    }

    /// `svcControlMemory`-style alias inside one process: `target` shows the memory of `source` too, which has to be
    /// plain memory. With `privileged`, as for `svcControlProcessMemory`, `target` is code, and the process cannot use
    /// `source` until the alias is gone.
    // TODO of the C++: the target address may be limited to the heap as well, here and in `unmap_alias`.
    pub fn map_alias(
        &mut self,
        process: ObjId,
        target: VAddr,
        source: VAddr,
        size: u32,
        permissions: u32,
        privileged: bool,
    ) -> KResult {
        log::debug!("Map memory target={target:?}, source={source:?}, size={size:#X}, permissions={permissions:X}");
        let plain = (VmaState::Private, perm::READ | perm::WRITE);
        let vm = &mut self.process_mut(process)?.vm;
        if is_same_range(target, source, size, privileged)? {
            return vm.change_state(source, size, plain, (VmaState::AliasCode, permissions));
        }
        if !vm.is_free(target, size) {
            log::error!("Trying to map to already allocated memory");
            return Err(INVALID_ADDRESS_STATE);
        }
        check_alignment(target, size)?;
        let (used_source, state) = if privileged {
            ((VmaState::Locked, perm::NONE), VmaState::AliasCode)
        } else {
            ((VmaState::Aliased, perm::READ | perm::WRITE), VmaState::Alias)
        };
        vm.change_state(source, size, plain, used_source)?;
        let blocks = vm.backing_blocks(source, size)?;
        map_blocks(vm, target, &blocks, permissions, state)
    }
    /// Undoes [`Self::map_alias`]; `source` gets `permissions`.
    // TODO of the C++: that the two are such a pair is not checked. The console gives 0xD8E007F5 if they are not.
    pub fn unmap_alias(
        &mut self,
        process: ObjId,
        target: VAddr,
        source: VAddr,
        size: u32,
        permissions: u32,
        privileged: bool,
    ) -> KResult {
        log::debug!("Unmap memory target={target:?}, source={source:?}, size={size:#X}, permissions={permissions:X}");
        let plain = (VmaState::Private, permissions);
        let vm = &mut self.process_mut(process)?.vm;
        if is_same_range(target, source, size, privileged)? {
            return vm.change_state(source, size, (VmaState::AliasCode, perm::NONE), plain);
        }
        let used_source = if privileged { VmaState::Locked } else { VmaState::Aliased };
        vm.unmap(target, size)?;
        vm.change_state(source, size, (used_source, perm::NONE), plain)
    }
}

/// The checks of source and target that both directions of an alias share. `true` if they are one range, which only a
/// privileged caller may ask for: it changes state and permissions of the memory where it is.
fn is_same_range(target: VAddr, source: VAddr, size: u32, privileged: bool) -> KResult<bool> {
    if !privileged && !is_heap(source, size) {
        log::error!("Invalid source address");
        return Err(INVALID_ADDRESS);
    }
    let overlap = source.0.wrapping_sub(target.0) < size || target.0.wrapping_sub(source.0) < size;
    match (overlap, privileged) {
        (false, _) => Ok(false),
        (true, true) if source == target => Ok(true),
        (true, true) => Err(INVALID_ADDRESS),
        (true, false) => Err(INVALID_ADDRESS_STATE),
    }
}
fn contains(range: &Range<u32>, addr: VAddr, size: u32) -> bool {
    addr.0 >= range.start && u64::from(addr.0) + u64::from(size) <= u64::from(range.end)
}
fn is_heap(addr: VAddr, size: u32) -> bool {
    contains(&(HEAP_VADDR..HEAP_VADDR_END), addr, size)
}
/// The SVCs check this first. The C++ ends the program if anyone else does not.
fn check_alignment(addr: VAddr, size: u32) -> KResult {
    match (addr.0 & PAGE_MASK, size & PAGE_MASK) {
        (0, 0) => Ok(()),
        (0, _) => Err(MISALIGNED_SIZE),
        _ => Err(MISALIGNED_ADDRESS),
    }
}
fn tls_address(page: usize, slot: u32) -> VAddr {
    VAddr(TLS_AREA_VADDR + page as u32 * PAGE_SIZE + slot * TLS_ENTRY_SIZE)
}

impl Machine {
    /// `Kernel::start_process` and the `process_run` hooks. Those run once the program is mapped and before its thread
    /// is there: the plugin loader maps and changes things.
    pub fn run_process(&mut self, process: ObjId, priority: i32, stack: u32) -> KResult<KRef> {
        self.kernel.map_program(process, stack)?;
        for hook in self.hooks.process_run.clone() {
            hook(self, process);
        }
        let thread = self.kernel.start_main_thread(&mut self.timing, process, priority)?;
        let limit = self.kernel.get::<Process>(process).and_then(|process| process.resource_limit.as_ref());
        let limit = limit.and_then(|limit| self.kernel.get::<ResourceLimit>(limit.id()));
        if limit.is_some_and(|limit| limit.category != LimitCategory::Other)
            && self.ext.take::<DebugNextProcess>().is_some()
        {
            log::info!("Pausing process {process:?} at start");
            self.kernel.set_unscheduled(process, unschedule::DEBUGGER, true, &[]);
        }
        self.pass_on_memory_changes();
        Ok(thread)
    }
    /// `Kernel::terminate_process` and the `process_exit` hooks, which find the process stopped but its memory still
    /// there.
    pub fn exit_process(&mut self, process: ObjId) {
        if self.kernel.stop_process(&mut self.timing, process) {
            for hook in self.hooks.process_exit.clone() {
                hook(self, process);
            }
            self.kernel.release_process(process);
        }
    }
    /// Moves changes of code to `Kernel::code_changes`, and calls the `memory_changed` hooks for each process with areas
    /// that changed. Before a core runs again after anything that may have changed memory, so after each SVC. Once for
    /// all changes since the last call, where the C++ tells the plugin loader of each.
    pub fn pass_on_memory_changes(&mut self) {
        for process in self.kernel.take_memory_changes() {
            for hook in self.hooks.memory_changed.clone() {
                hook(self, process);
            }
        }
    }
}

pub fn new_page_table() -> Arc<PageTable> {
    PageTable::new()
}
