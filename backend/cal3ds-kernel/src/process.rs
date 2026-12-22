// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `kernel-memory-process`: Kernel memory: FCRAM regions, VMA manager, process, shared memory, config and shared pages.
//!
//! Processes, their virtual memory, the memory regions, and the two pages the kernel shows to all.

use crate::kernel::Kernel;
use crate::objects::HandleTable;
use crate::timing::Timing;
use cal3ds_api::{KRef, KResult, ObjId, PAddr, VAddr};
use cal3ds_common::bit_fields;
use cal3ds_mem::{AddressSpace, PageTable};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum RegionId {
    #[default]
    Application = 1,
    System = 2,
    Base = 3,
}
/// `appmemtype` of Old 3DS titles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum MemoryMode {
    #[default]
    Prod = 0,
    Dev1 = 2,
    Dev2 = 3,
    Dev3 = 4,
    Dev4 = 5,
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
    /// `None` is free. The C++ `MemoryRef`; IO areas have their physical address too.
    pub backing: Option<PAddr>,
    pub permissions: u32,
    pub state: VmaState,
}

/// The areas of an address space. Every change goes to the page table at once; a change of executable
/// memory is also added to `Kernel::code_changes`.
pub struct VmManager {
    pub space: AddressSpace,
    areas: BTreeMap<u32, Vma>,
    locked: bool,
}

impl VmManager {
    pub const MAX_ADDRESS: u32 = 0x4000_0000;

    pub fn new(space: AddressSpace) -> Self {
        todo!("kernel-memory-process")
    }
    pub fn find(&self, addr: VAddr) -> Option<&Vma> {
        todo!("kernel-memory-process")
    }
    pub fn areas(&self) -> impl Iterator<Item = &Vma> {
        self.areas.values()
    }
    /// First free range in `base..base + region_size`.
    pub fn map_to_free(
        &mut self,
        base: VAddr,
        region_size: u32,
        backing: PAddr,
        size: u32,
        state: VmaState,
    ) -> KResult<VAddr> {
        todo!("kernel-memory-process")
    }
    pub fn map(&mut self, target: VAddr, backing: PAddr, size: u32, permissions: u32, state: VmaState) -> KResult {
        todo!("kernel-memory-process")
    }
    /// Checks the old state and permissions of the range first.
    pub fn change_state(
        &mut self,
        target: VAddr,
        size: u32,
        expected: (VmaState, u32),
        new: (VmaState, u32),
    ) -> KResult {
        todo!("kernel-memory-process")
    }
    pub fn unmap(&mut self, target: VAddr, size: u32) -> KResult {
        todo!("kernel-memory-process")
    }
    pub fn reprotect(&mut self, target: VAddr, size: u32, permissions: u32) -> KResult {
        todo!("kernel-memory-process")
    }
    /// The physical ranges behind a virtual range.
    pub fn backing_blocks(&self, target: VAddr, size: u32) -> KResult<Vec<(PAddr, u32)>> {
        todo!("kernel-memory-process")
    }
    /// Pages do not change until it is unlocked; loading a state builds the page table in one go.
    pub fn set_locked(&mut self, locked: bool) {
        todo!("kernel-memory-process")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Segment {
    pub offset: usize,
    pub addr: VAddr,
    pub size: u32,
}
/// Program image that a loader makes and `Kernel::create_process` maps.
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

pub struct Process {
    pub id: u32,
    pub status: ProcessStatus,
    pub code_set: KRef,
    pub resource_limit: Option<KRef>,
    pub handles: HandleTable,
    pub svc_access: u128,
    pub handle_table_size: u32,
    pub address_mappings: Vec<AddressMapping>,
    pub flags: ProcessFlags,
    /// 3DSX and plugin hosts may create threads on any core.
    pub no_thread_restrictions: bool,
    pub kernel_version: u16,
    pub ideal_processor: u8,
    pub creation_ticks: i64,
    pub vm: VmManager,
    pub memory_used: u32,
    pub region: RegionId,
    /// Physical ranges it owns: normal and thread-local storage.
    pub holding: Vec<(PAddr, u32)>,
    pub holding_tls: Vec<(PAddr, u32)>,
    pub tls_slots: Vec<u8>,
}

/// One of the three regions of FCRAM.
#[derive(Clone, Debug, Default)]
pub struct MemoryRegion {
    pub base: PAddr,
    pub size: u32,
    /// `free` counts it down again. A state keeps the free blocks as what `allocate_heap(size - used)` gives on a copy.
    pub used: u32,
    free: BTreeMap<u32, u32>,
}
impl MemoryRegion {
    /// Blocks from the top down that add up to `size`; empty if there is not enough.
    pub fn allocate_heap(&mut self, size: u32) -> Vec<(PAddr, u32)> {
        todo!("kernel-memory-process")
    }
    pub fn allocate_linear(&mut self, offset: u32, size: u32) -> bool {
        todo!("kernel-memory-process")
    }
    pub fn allocate_linear_any(&mut self, size: u32) -> Option<PAddr> {
        todo!("kernel-memory-process")
    }
    pub fn free(&mut self, addr: PAddr, size: u32) {
        todo!("kernel-memory-process")
    }
}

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

/// What the kernel knows of memory besides the processes.
pub struct MemoryState {
    /// Application, system, base.
    pub regions: [MemoryRegion; 3],
    pub mode: MemoryMode,
    pub config_page: PAddr,
    pub shared_page: PAddr,
    pub processes: Vec<KRef>,
    /// Ids of processes made from now on.
    pub next_process_id: u32,
    /// Hold the main thread back until the console's own modules are up.
    pub extended_sleep: bool,
}

impl Kernel {
    /// Regions and the config and shared pages. `init_time` is seconds since 2000 when the user set it.
    pub fn init_memory(&mut self, mode: MemoryMode, new_3ds: bool, init_time: Option<u64>) {
        todo!("kernel-memory-process")
    }
    /// A launched title may ask for another layout; `restore_memory_layout` undoes it. The caller sets the clock with
    /// `set_running_804mhz`, which needs the timing.
    pub fn apply_memory_layout(&mut self, title_id: u64, mode: MemoryMode, caps: New3dsCapabilities) {
        todo!("kernel-memory-process")
    }
    pub fn restore_memory_layout(&mut self, title_id: u64) {
        todo!("kernel-memory-process")
    }
    pub fn region_mut(&mut self, id: RegionId) -> &mut MemoryRegion {
        todo!("kernel-memory-process")
    }

    pub fn create_process(&mut self, timing: &Timing, code: CodeSet) -> KRef {
        todo!("kernel-memory-process")
    }
    pub fn parse_kernel_caps(&mut self, process: ObjId, caps: &[u32]) {
        todo!("kernel-memory-process")
    }
    pub fn set_3dsx_kernel_caps(&mut self, process: ObjId) {
        todo!("kernel-memory-process")
    }
    /// Maps the image, stack and pages, and creates the main thread. Call `Machine::run_process`, which
    /// also runs the hooks.
    pub fn start_process(&mut self, timing: &mut Timing, process: ObjId, priority: i32, stack: u32) -> KResult<KRef> {
        todo!("kernel-memory-process")
    }
    /// Ends its threads and frees its memory and handles.
    pub fn terminate_process(&mut self, timing: &mut Timing, process: ObjId) {
        todo!("kernel-memory-process")
    }
    pub fn current_process(&self) -> Option<ObjId> {
        todo!("kernel-memory-process")
    }
    pub fn process_by_id(&self, id: u32) -> Option<ObjId> {
        todo!("kernel-memory-process")
    }

    pub fn heap_allocate(
        &mut self,
        process: ObjId,
        target: VAddr,
        size: u32,
        permissions: u32,
        state: VmaState,
        skip_range_check: bool,
    ) -> KResult<VAddr> {
        todo!("kernel-memory-process")
    }
    pub fn heap_free(&mut self, process: ObjId, target: VAddr, size: u32) -> KResult {
        todo!("kernel-memory-process")
    }
    /// `target` 0 lets the kernel choose.
    pub fn linear_allocate(&mut self, process: ObjId, target: VAddr, size: u32, permissions: u32) -> KResult<VAddr> {
        todo!("kernel-memory-process")
    }
    pub fn linear_free(&mut self, process: ObjId, target: VAddr, size: u32) -> KResult {
        todo!("kernel-memory-process")
    }
    pub fn allocate_tls(&mut self, process: ObjId) -> KResult<VAddr> {
        todo!("kernel-memory-process")
    }
    pub fn free_tls(&mut self, process: ObjId, tls: VAddr) {
        todo!("kernel-memory-process")
    }
    /// `svcMapProcessMemory`-style aliases inside one process.
    pub fn map_alias(
        &mut self,
        process: ObjId,
        target: VAddr,
        source: VAddr,
        size: u32,
        permissions: u32,
        privileged: bool,
    ) -> KResult {
        todo!("kernel-memory-process")
    }
    pub fn unmap_alias(
        &mut self,
        process: ObjId,
        target: VAddr,
        source: VAddr,
        size: u32,
        permissions: u32,
        privileged: bool,
    ) -> KResult {
        todo!("kernel-memory-process")
    }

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
        todo!("kernel-memory-process")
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
        todo!("kernel-memory-process")
    }
    pub fn map_shared_memory(
        &mut self,
        block: ObjId,
        process: ObjId,
        address: VAddr,
        permissions: u32,
        other: u32,
    ) -> KResult {
        todo!("kernel-memory-process")
    }
    pub fn unmap_shared_memory(&mut self, block: ObjId, process: ObjId, address: VAddr) -> KResult {
        todo!("kernel-memory-process")
    }
    /// Host access to a shared memory block, for the service that made it.
    pub fn write_shared(&self, block: ObjId, offset: u32, data: &[u8]) {
        todo!("kernel-memory-process")
    }
    pub fn read_shared(&self, block: ObjId, offset: u32, out: &mut [u8]) {
        todo!("kernel-memory-process")
    }
}

/// Fields of the shared page that services set.
impl Kernel {
    pub fn set_mac_address(&mut self, mac: [u8; 6]) {
        todo!("kernel-memory-process")
    }
    pub fn set_wifi_link_level(&mut self, level: u8) {
        todo!("kernel-memory-process")
    }
    pub fn set_wifi_state(&mut self, state: u8) {
        todo!("kernel-memory-process")
    }
    pub fn set_battery(&mut self, charging: bool, connected: bool, level: u8) {
        todo!("kernel-memory-process")
    }
    pub fn set_3d_slider(&mut self, value: f32, led: bool) {
        todo!("kernel-memory-process")
    }
    /// Milliseconds since 1900, from the emulated clock.
    pub fn console_time_ms(&self, timing: &Timing) -> u64 {
        todo!("kernel-memory-process")
    }
    /// The C++ timing event "SharedPage::UpdateTimeCallback". Registered by `init_memory`'s caller.
    pub fn update_time_page(&mut self, timing: &Timing) {
        todo!("kernel-memory-process")
    }
}

impl crate::Machine {
    /// `Kernel::start_process` and the `process_run` hooks.
    pub fn run_process(&mut self, process: ObjId, priority: i32, stack: u32) -> KResult<KRef> {
        todo!("kernel-memory-process")
    }
    pub fn exit_process(&mut self, process: ObjId) {
        todo!("kernel-memory-process")
    }
}

pub fn new_page_table() -> Arc<PageTable> {
    PageTable::new()
}
