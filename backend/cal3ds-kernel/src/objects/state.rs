// SPDX-License-Identifier: GPL-3.0-or-later
//! The kernel in a save state or Run-Ahead checkpoint.
//!
//! First which slots have an object, then the objects, then the rest: an object may refer to any other. Not in it:
//! timing event numbers, notifiers and hooks (the new run sets them), the call log of the debugger, and page tables,
//! which are made again from the areas of each process.
//!
//! `load` makes everything new, so what a Run-Ahead replay created is dropped whole, cycles of handles included
//! (`PrepareForRunAheadRestore`).

use super::handles::HandleTable;
use super::limits::{LimitCategory, ResourceLimit, ResourceLimits};
use super::sync::{AddressArbiter, Event, Mutex, Reset, Semaphore, Timer, WakeAction, WakeReason};
use super::threads::{Core1Mode, CoreQueue, CpuLimiter, LOWEST_PRIORITY, Scheduler, Thread, ThreadStatus};
use super::{Deferred, ObjectTable, Slot};
use crate::framework::{ModuleId, ServiceRegistry, Target};
use crate::ipc::{ClientPort, ClientSession, MappedContext, Request, ServerPort, ServerSession};
use crate::kernel::{KObject, KRefMap, Kernel, Kind};
use crate::process::{
    AddressMapping, CodeSet, MemoryMode, MemoryRegion, MemoryState, Process, ProcessStatus, RegionId, SharedMemory,
    VmManager, Vma, VmaState,
};
use cal3ds_api::{KRef, ObjId, PAddr, State, StateError, StateReader, StateWriter};
use cal3ds_mem::{GuestMemory, PageTable};
use std::sync::Arc;

const SECTION: [u8; 4] = *b"KERN";
const VERSION: u16 = 1;

type Reader<'a, 'b> = &'a mut StateReader<'b>;
type Loaded<T> = Result<T, StateError>;

/// Slot number that stands for none.
const NO_ID: ObjId = ObjId { index: u32::MAX, generation: 0 };

const RESETS: [Option<Reset>; 4] = [None, Some(Reset::OneShot), Some(Reset::Sticky), Some(Reset::Pulse)];
const REASONS: [WakeReason; 2] = [WakeReason::Signal, WakeReason::Timeout];
const ACTIONS: [Option<WakeAction>; 7] = [
    None,
    Some(WakeAction::WaitOne),
    Some(WakeAction::WaitMany { all: false }),
    Some(WakeAction::WaitMany { all: true }),
    Some(WakeAction::ReplyAndReceive),
    Some(WakeAction::Arbiter),
    Some(WakeAction::Hle),
];
const STATUSES: [ThreadStatus; 10] = [
    ThreadStatus::Running,
    ThreadStatus::Ready,
    ThreadStatus::WaitArbiter,
    ThreadStatus::WaitSleep,
    ThreadStatus::WaitIpc,
    ThreadStatus::WaitAny,
    ThreadStatus::WaitAll,
    ThreadStatus::WaitHle,
    ThreadStatus::Dormant,
    ThreadStatus::Dead,
];
const CORE1_MODES: [Core1Mode; 2] = [Core1Mode::Multi, Core1Mode::Single];
const PROCESS_STATUSES: [ProcessStatus; 3] = [ProcessStatus::Created, ProcessStatus::Running, ProcessStatus::Exited];
const REGIONS: [RegionId; 3] = [RegionId::Application, RegionId::System, RegionId::Base];
const MODES: [MemoryMode; 5] =
    [MemoryMode::Prod, MemoryMode::Dev1, MemoryMode::Dev2, MemoryMode::Dev3, MemoryMode::Dev4];
const VMA_STATES: [VmaState; 12] = [
    VmaState::Free,
    VmaState::Reserved,
    VmaState::Io,
    VmaState::Static,
    VmaState::Code,
    VmaState::Private,
    VmaState::Shared,
    VmaState::Continuous,
    VmaState::Aliased,
    VmaState::Alias,
    VmaState::AliasCode,
    VmaState::Locked,
];

/// Does not compile once one of these gets a value that its list above does not have.
#[allow(clippy::type_complexity)]
const _: fn(ProcessStatus, RegionId, MemoryMode, VmaState) = |status, region, mode, vma| {
    match status {
        ProcessStatus::Created | ProcessStatus::Running | ProcessStatus::Exited => {}
    }
    match region {
        RegionId::Application | RegionId::System | RegionId::Base => {}
    }
    match mode {
        MemoryMode::Prod | MemoryMode::Dev1 | MemoryMode::Dev2 | MemoryMode::Dev3 | MemoryMode::Dev4 => {}
    }
    match vma {
        VmaState::Free | VmaState::Reserved | VmaState::Io | VmaState::Static | VmaState::Code => {}
        VmaState::Private | VmaState::Shared | VmaState::Continuous | VmaState::Aliased => {}
        VmaState::Alias | VmaState::AliasCode | VmaState::Locked => {}
    }
};

/// Writes the place of `value` in `all`.
fn put<T: PartialEq>(w: &mut StateWriter<'_>, all: &[T], value: T) {
    let place = all.iter().position(|other| *other == value).expect("the list has every value");
    w.pod(&(place as u8));
}
fn pick<T: Copy>(r: Reader, all: &[T]) -> Loaded<T> {
    all.get(usize::from(r.pod::<u8>()?)).copied().ok_or(StateError::Invalid("unknown value in the kernel's state"))
}
fn put_id(w: &mut StateWriter<'_>, id: Option<ObjId>) {
    w.pod(&id.unwrap_or(NO_ID));
}
fn get_id(r: Reader) -> Loaded<Option<ObjId>> {
    Ok(Some(r.pod()?).filter(|id| *id != NO_ID))
}
fn put_list<T>(w: &mut StateWriter<'_>, list: &[T], mut each: impl FnMut(&mut StateWriter<'_>, &T)) {
    w.pod(&(list.len() as u32));
    list.iter().for_each(|item| each(w, item));
}
fn get_list<T>(r: Reader, mut each: impl FnMut(Reader) -> Loaded<T>) -> Loaded<Vec<T>> {
    (0..r.pod::<u32>()?).map(|_| each(r)).collect()
}
fn put_refs(w: &mut StateWriter<'_>, refs: &[KRef]) {
    put_list(w, refs, |w, object| w.object(Some(object)));
}
fn get_ref(r: Reader) -> Loaded<KRef> {
    r.object()?.ok_or(StateError::Invalid("a kernel object is missing"))
}
fn get_refs(r: Reader) -> Loaded<Vec<KRef>> {
    get_list(r, get_ref)
}
/// Physical ranges.
fn put_blocks(w: &mut StateWriter<'_>, blocks: &[(PAddr, u32)]) {
    put_list(w, blocks, |w, (addr, len)| w.pod(&[addr.0, *len]));
}
fn get_blocks(r: Reader) -> Loaded<Vec<(PAddr, u32)>> {
    get_list(r, |r| r.pod::<[u32; 2]>().map(|[addr, len]| (PAddr(addr), len)))
}
fn put_target(w: &mut StateWriter<'_>, target: Option<Target>) {
    w.flag(target.is_some());
    if let Some(Target { module, port, object }) = target {
        w.pod(&[module.0, port]);
        w.pod(&object);
    }
}
fn get_target(r: Reader) -> Loaded<Option<Target>> {
    if !r.flag()? {
        return Ok(None);
    }
    let [module, port] = r.pod()?;
    Ok(Some(Target { module: ModuleId(module), port, object: r.pod()? }))
}
fn put_map(w: &mut StateWriter<'_>, map: &KRefMap) {
    w.pod(&(map.len() as u32));
    for (name, object) in map {
        w.text(name);
        w.object(Some(object));
    }
}
fn get_map(r: Reader) -> Loaded<KRefMap> {
    Ok(get_list(r, |r| Ok((r.text()?, get_ref(r)?)))?.into_iter().collect())
}

/// Stands in for functions of the same names and arguments in `ipc.rs`, whose fields are private there. Once `Request`
/// has them they are called instead of these, because a type's own functions go first; then this can go.
trait RequestState: Sized {
    fn save_state(&self, w: &mut StateWriter<'_>);
    fn load_state(r: &mut StateReader<'_>, mem: &Arc<GuestMemory>) -> Result<Self, StateError>;
}
impl RequestState for Request {
    fn save_state(&self, _w: &mut StateWriter<'_>) {
        log::error!("The state has a sleeping HLE request, which cannot be saved yet");
    }
    fn load_state(_r: &mut StateReader<'_>, _mem: &Arc<GuestMemory>) -> Result<Self, StateError> {
        Err(StateError::Invalid("a sleeping HLE request was not saved"))
    }
}

fn put_object(w: &mut StateWriter<'_>, object: &KObject) {
    match object {
        KObject::Event(Event { name, reset, signalled, waiters, limit, notifier: _ }) => {
            w.pod(&0u8);
            w.text(name);
            put(w, &RESETS, *reset);
            w.flag(*signalled);
            w.slice(waiters);
            w.object(limit.as_ref());
        }
        KObject::Mutex(Mutex { name, holder, lock_count, priority, waiters, limit }) => {
            w.pod(&1u8);
            w.text(name);
            put_id(w, *holder);
            w.pod(&[*lock_count, *priority]);
            w.slice(waiters);
            w.object(limit.as_ref());
        }
        KObject::Semaphore(Semaphore { name, available, max, waiters, limit }) => {
            w.pod(&2u8);
            w.text(name);
            w.pod(&[*available, *max]);
            w.slice(waiters);
            w.object(limit.as_ref());
        }
        KObject::Timer(Timer { name, reset, signalled, initial_ns, interval_ns, waiters, limit }) => {
            w.pod(&3u8);
            w.text(name);
            put(w, &RESETS, *reset);
            w.flag(*signalled);
            w.pod(&[*initial_ns, *interval_ns]);
            w.slice(waiters);
            w.object(limit.as_ref());
        }
        KObject::Arbiter(AddressArbiter { name, waiters, limit }) => {
            w.pod(&4u8);
            w.text(name);
            w.slice(waiters);
            w.object(limit.as_ref());
        }
        KObject::SharedMemory(block) => {
            let SharedMemory { name, owner, base, size, permissions, other_permissions, blocks } = block;
            w.pod(&5u8);
            w.text(name);
            put_id(w, *owner);
            w.pod(&[base.0, *size, *permissions, *other_permissions]);
            put_blocks(w, blocks);
        }
        KObject::Thread(thread) => {
            w.pod(&6u8);
            put_thread(w, thread);
        }
        KObject::Process(process) => {
            w.pod(&7u8);
            put_process(w, process);
        }
        KObject::ResourceLimit(ResourceLimit { category, current, max }) => {
            w.pod(&8u8);
            put(w, &LimitCategory::ALL, *category);
            w.pod(current);
            w.pod(max);
        }
        KObject::CodeSet(code) => {
            let CodeSet { name, program_id, segments, entry, memory } = &**code;
            w.pod(&9u8);
            w.text(name);
            w.pod(program_id);
            for segment in segments {
                w.pod(&(segment.offset as u64));
                w.pod(&[segment.addr.0, segment.size]);
            }
            w.pod(entry);
            w.slice(memory);
        }
        KObject::ClientPort(ClientPort { name, server, max_sessions, active_sessions }) => {
            w.pod(&10u8);
            w.text(name);
            w.pod(server);
            w.pod(&[*max_sessions, *active_sessions]);
        }
        KObject::ServerPort(ServerPort { name, pending, hle, waiters }) => {
            w.pod(&11u8);
            w.text(name);
            put_refs(w, pending);
            put_target(w, *hle);
            w.slice(waiters);
        }
        KObject::ClientSession(ClientSession { name, server, port }) => {
            w.pod(&12u8);
            w.text(name);
            put_id(w, *server);
            w.object(port.as_ref());
        }
        KObject::ServerSession(ServerSession { name, client, hle, pending, handling, mapped, waiters }) => {
            w.pod(&13u8);
            w.text(name);
            put_id(w, *client);
            put_target(w, *hle);
            w.slice(pending);
            put_id(w, *handling);
            put_list(w, mapped, |w, m| w.pod(&[m.permissions, m.size, m.source.0, m.target.0]));
            w.slice(waiters);
        }
    }
}

/// Fields are read in the order in which they are written here.
fn get_object(r: Reader, mem: &Arc<GuestMemory>, tables: &mut Vec<Arc<PageTable>>) -> Loaded<KObject> {
    Ok(match r.pod::<u8>()? {
        0 => Event {
            name: r.text()?,
            reset: pick(r, &RESETS)?,
            signalled: r.flag()?,
            waiters: r.vec()?,
            limit: r.object()?,
            notifier: None,
        }
        .wrap(),
        1 => {
            let (name, holder) = (r.text()?, get_id(r)?);
            let [lock_count, priority] = r.pod()?;
            Mutex { name, holder, lock_count, priority, waiters: r.vec()?, limit: r.object()? }.wrap()
        }
        2 => {
            let name = r.text()?;
            let [available, max] = r.pod()?;
            Semaphore { name, available, max, waiters: r.vec()?, limit: r.object()? }.wrap()
        }
        3 => {
            let (name, reset, signalled) = (r.text()?, pick(r, &RESETS)?, r.flag()?);
            let [initial_ns, interval_ns] = r.pod()?;
            let (waiters, limit) = (r.vec()?, r.object()?);
            Timer { name, reset, signalled, initial_ns, interval_ns, waiters, limit }.wrap()
        }
        4 => AddressArbiter { name: r.text()?, waiters: r.vec()?, limit: r.object()? }.wrap(),
        5 => {
            let (name, owner) = (r.text()?, get_id(r)?);
            let [base, size, permissions, other_permissions] = r.pod()?;
            let base = cal3ds_api::VAddr(base);
            SharedMemory { name, owner, base, size, permissions, other_permissions, blocks: get_blocks(r)? }.wrap()
        }
        6 => get_thread(r, mem)?.wrap(),
        7 => get_process(r, mem, tables)?.wrap(),
        8 => ResourceLimit { category: pick(r, &LimitCategory::ALL)?, current: r.pod()?, max: r.pod()? }.wrap(),
        9 => {
            let mut code = CodeSet { name: r.text()?, program_id: r.pod()?, ..CodeSet::default() };
            for segment in &mut code.segments {
                segment.offset = r.pod::<u64>()? as usize;
                segment.addr = r.pod()?;
                segment.size = r.pod()?;
            }
            code.entry = r.pod()?;
            code.memory = r.vec()?;
            code.wrap()
        }
        10 => {
            let (name, server) = (r.text()?, r.pod()?);
            let [max_sessions, active_sessions] = r.pod()?;
            ClientPort { name, server, max_sessions, active_sessions }.wrap()
        }
        11 => ServerPort { name: r.text()?, pending: get_refs(r)?, hle: get_target(r)?, waiters: r.vec()? }.wrap(),
        12 => ClientSession { name: r.text()?, server: get_id(r)?, port: r.object()? }.wrap(),
        13 => ServerSession {
            name: r.text()?,
            client: get_id(r)?,
            hle: get_target(r)?,
            pending: r.vec()?,
            handling: get_id(r)?,
            mapped: get_list(r, |r| {
                Ok(MappedContext { permissions: r.pod()?, size: r.pod()?, source: r.pod()?, target: r.pod()? })
            })?,
            waiters: r.vec()?,
        }
        .wrap(),
        _ => return Err(StateError::Invalid("unknown kind of kernel object")),
    })
}

fn put_thread(w: &mut StateWriter<'_>, thread: &Thread) {
    let Thread {
        name,
        id,
        owner,
        status,
        context,
        entry,
        stack_top,
        tls,
        nominal_priority,
        priority,
        processor,
        core,
        last_running_ticks,
        unscheduled,
        limit_category,
        held_mutexes,
        pending_mutexes,
        wait_objects,
        wait_address,
        arbiter,
        on_wake,
        request,
        waiters,
        single_step: _,
        has_wakeup,
    } = thread;
    w.text(name);
    w.pod(id);
    w.pod(owner);
    put(w, &STATUSES, *status);
    w.pod(context);
    w.pod(&[entry.0, stack_top.0, tls.0, *nominal_priority, *priority, *processor as u32, *core as u32]);
    w.pod(last_running_ticks);
    w.pod(unscheduled);
    put(w, &LimitCategory::ALL, *limit_category);
    w.slice(held_mutexes);
    w.slice(pending_mutexes);
    put_refs(w, wait_objects);
    w.pod(wait_address);
    put_id(w, *arbiter);
    put(w, &ACTIONS, *on_wake);
    w.slice(waiters);
    w.flag(*has_wakeup);
    w.flag(request.is_some());
    if let Some(request) = request.as_deref() {
        request.save_state(w);
    }
}
fn get_thread(r: Reader, mem: &Arc<GuestMemory>) -> Loaded<Thread> {
    let (name, id, owner, status, context) = (r.text()?, r.pod()?, r.pod()?, pick(r, &STATUSES)?, r.pod()?);
    let [entry, stack_top, tls, nominal_priority, priority, processor, core] = r.pod::<[u32; 7]>()?;
    if nominal_priority.max(priority) > LOWEST_PRIORITY {
        return Err(StateError::Invalid("bad thread priority"));
    }
    Ok(Thread {
        name,
        id,
        owner,
        status,
        context,
        entry: cal3ds_api::VAddr(entry),
        stack_top: cal3ds_api::VAddr(stack_top),
        tls: cal3ds_api::VAddr(tls),
        nominal_priority,
        priority,
        processor: processor as i32,
        core: core as usize,
        last_running_ticks: r.pod()?,
        unscheduled: r.pod()?,
        limit_category: pick(r, &LimitCategory::ALL)?,
        held_mutexes: r.vec()?,
        pending_mutexes: r.vec()?,
        wait_objects: get_refs(r)?,
        wait_address: r.pod()?,
        arbiter: get_id(r)?,
        on_wake: pick(r, &ACTIONS)?,
        waiters: r.vec()?,
        has_wakeup: r.flag()?,
        request: if r.flag()? { Some(Box::new(Request::load_state(r, mem)?)) } else { None },
        single_step: false,
    })
}

fn put_process(w: &mut StateWriter<'_>, process: &Process) {
    let Process {
        id,
        status,
        code_set,
        resource_limit,
        handles,
        svc_access,
        handle_table_size,
        address_mappings,
        flags,
        no_thread_restrictions,
        kernel_version,
        ideal_processor,
        creation_ticks,
        vm,
        memory_used,
        region,
        holding,
        holding_tls,
        tls_slots,
    } = process;
    w.pod(id);
    put(w, &PROCESS_STATUSES, *status);
    w.object(Some(code_set));
    w.object(resource_limit.as_ref());
    handles.save(w);
    w.pod(svc_access);
    w.pod(handle_table_size);
    put_list(w, address_mappings, |w, mapping| {
        w.pod(&[mapping.address.0, mapping.size]);
        w.flag(mapping.read_only);
        w.flag(mapping.unknown);
    });
    w.pod(flags);
    w.flag(*no_thread_restrictions);
    w.pod(kernel_version);
    w.pod(ideal_processor);
    w.pod(creation_ticks);
    w.pod(memory_used);
    put(w, &REGIONS, *region);
    put_blocks(w, holding);
    put_blocks(w, holding_tls);
    w.slice(tls_slots);
    // Free areas are what is left.
    let areas: Vec<(&Vma, PAddr)> = vm.areas().filter_map(|area| Some((area, area.backing?))).collect();
    put_list(w, &areas, |w, (area, backing)| {
        w.pod(&[area.base.0, area.size, backing.0, area.permissions]);
        put(w, &VMA_STATES, area.state);
    });
}
fn get_process(r: Reader, mem: &Arc<GuestMemory>, tables: &mut Vec<Arc<PageTable>>) -> Loaded<Process> {
    // Before anything is mapped, so that the table shows the marks of pages.
    let table = PageTable::new();
    mem.register_table(&table);
    tables.push(table.clone());

    let (id, status, code_set, resource_limit) = (r.pod()?, pick(r, &PROCESS_STATUSES)?, get_ref(r)?, r.object()?);
    let mut handles = HandleTable::new(0);
    handles.load(r)?;
    let mut process = Process {
        id,
        status,
        code_set,
        resource_limit,
        handles,
        svc_access: r.pod()?,
        handle_table_size: r.pod()?,
        address_mappings: get_list(r, |r| {
            Ok(AddressMapping { address: r.pod()?, size: r.pod()?, read_only: r.flag()?, unknown: r.flag()? })
        })?,
        flags: r.pod()?,
        no_thread_restrictions: r.flag()?,
        kernel_version: r.pod()?,
        ideal_processor: r.pod()?,
        creation_ticks: r.pod()?,
        memory_used: r.pod()?,
        region: pick(r, &REGIONS)?,
        holding: get_blocks(r)?,
        holding_tls: get_blocks(r)?,
        tls_slots: r.vec()?,
        vm: VmManager::new(mem.space(&table)),
    };
    process.vm.set_locked(true);
    for _ in 0..r.pod::<u32>()? {
        let [base, size, backing, permissions] = r.pod()?;
        let state = pick(r, &VMA_STATES)?;
        let mapped = process.vm.map(cal3ds_api::VAddr(base), PAddr(backing), size, permissions, state);
        mapped.map_err(|_| StateError::Invalid("a memory area of a process cannot be mapped"))?;
    }
    process.vm.set_locked(false);
    Ok(process)
}

fn put_region(w: &mut StateWriter<'_>, region: &MemoryRegion) {
    // The list of free blocks is private, but allocating all that is free from a copy returns it.
    let left = region.size - region.used;
    let free = if left == 0 { Vec::new() } else { region.clone().allocate_heap(left) };
    w.pod(&[region.base.0, region.size]);
    put_blocks(w, &free);
}
fn get_region(r: Reader) -> Loaded<MemoryRegion> {
    let [base, size] = r.pod()?;
    let free = get_blocks(r)?;
    let mut region = MemoryRegion::default();
    region.base = PAddr(base);
    region.size = size;
    region.used = size;
    // Bounds first: what `free` does with a block outside the region is its own affair.
    for (addr, len) in free {
        let offset = addr.0.checked_sub(base).filter(|offset| u64::from(*offset) + u64::from(len) <= u64::from(size));
        if offset.is_none() || len > region.used {
            return Err(StateError::Invalid("a free block outside its memory region"));
        }
        region.free(addr, len);
    }
    Ok(region)
}

fn put_scheduler(w: &mut StateWriter<'_>, scheduler: &Scheduler) {
    put_list(w, &scheduler.cores, |w, core| {
        let ready: Vec<_> = core.ready.iter().collect();
        put_list(w, &ready, |w, (priority, thread)| {
            w.pod(priority);
            w.pod(thread);
        });
        w.object(core.running.as_ref());
        w.object(core.process.as_ref());
        put_refs(w, &core.threads);
    });
    w.pod(&[scheduler.next_thread_id, scheduler.current as u32]);
    w.flag(scheduler.running_804mhz);
    put(w, &CORE1_MODES, scheduler.core1_mode);
    for limiter in &scheduler.limiters {
        w.flag(limiter.ready);
        w.flag(limiter.active);
        w.pod(&limiter.app_percent);
        w.flag(limiter.modules_turn);
        w.slice(&limiter.sleeping.iter().copied().collect::<Vec<u32>>());
    }
    let deferred: Vec<_> = scheduler.deferred.iter().collect();
    put_list(w, &deferred, |w, work| {
        let (kind, objects) = match work {
            Deferred::Notify(event) => (0u8, [Some(event), None]),
            Deferred::Receive { session, thread } => (1, [Some(session), Some(thread)]),
            Deferred::Exited(thread) => (2, [Some(thread), None]),
        };
        w.pod(&kind);
        objects.iter().for_each(|object| w.object(*object));
    });
}
fn get_scheduler(r: Reader) -> Loaded<Scheduler> {
    let cores = get_list(r, |r| {
        let mut core = CoreQueue::default();
        for _ in 0..r.pod::<u32>()? {
            let priority: u32 = r.pod()?;
            if priority > LOWEST_PRIORITY {
                return Err(StateError::Invalid("bad thread priority"));
            }
            core.ready.push_back(priority, r.pod()?);
        }
        core.running = r.object()?;
        core.process = r.object()?;
        core.threads = get_refs(r)?;
        Ok(core)
    })?;
    let [next_thread_id, current] = r.pod::<[u32; 2]>()?;
    let running_804mhz = r.flag()?;
    let core1_mode = pick(r, &CORE1_MODES)?;
    let mut limiters = <[CpuLimiter; 2]>::default();
    for limiter in &mut limiters {
        *limiter = CpuLimiter {
            ready: r.flag()?,
            active: r.flag()?,
            app_percent: r.pod()?,
            modules_turn: r.flag()?,
            sleeping: r.vec::<u32>()?.into(),
        };
    }
    let deferred = get_list(r, |r| {
        Ok(match (r.pod::<u8>()?, r.object()?, r.object()?) {
            (0, Some(event), None) => Deferred::Notify(event),
            (1, Some(session), Some(thread)) => Deferred::Receive { session, thread },
            (2, Some(thread), None) => Deferred::Exited(thread),
            _ => return Err(StateError::Invalid("unknown work of the kernel")),
        })
    })?;
    Ok(Scheduler {
        cores,
        next_thread_id,
        current: current as usize,
        running_804mhz,
        core1_mode,
        limiters,
        deferred: deferred.into(),
        events: None,
        on_thread_waits: None,
    })
}

fn put_memory(w: &mut StateWriter<'_>, memory: &MemoryState) {
    let MemoryState { regions, mode, config_page, shared_page, processes, next_process_id, extended_sleep } = memory;
    regions.iter().for_each(|region| put_region(w, region));
    put(w, &MODES, *mode);
    w.pod(&[config_page.0, shared_page.0, *next_process_id]);
    put_refs(w, processes);
    w.flag(*extended_sleep);
}
fn get_memory(r: Reader) -> Loaded<MemoryState> {
    let regions = [get_region(r)?, get_region(r)?, get_region(r)?];
    let mode = pick(r, &MODES)?;
    let [config_page, shared_page, next_process_id] = r.pod()?;
    Ok(MemoryState {
        regions,
        mode,
        config_page: PAddr(config_page),
        shared_page: PAddr(shared_page),
        processes: get_refs(r)?,
        next_process_id,
        extended_sleep: r.flag()?,
    })
}

/// What `Kernel::load` replaces.
struct Parts {
    objects: ObjectTable,
    scheduler: Scheduler,
    limits: ResourceLimits,
    memory: MemoryState,
    services: ServiceRegistry,
    wakes: Vec<(ObjId, WakeReason)>,
    reschedule: bool,
}

fn get_parts(r: Reader, mem: &Arc<GuestMemory>, tables: &mut Vec<Arc<PageTable>>) -> Loaded<Parts> {
    let mut index = 0;
    let slots = get_list(r, |r| {
        let (generation, used, orphan) = (r.pod::<u32>()?, r.flag()?, r.flag()?);
        let id = ObjId { index, generation };
        index += 1;
        Ok((id, used.then(|| KRef::new(id)), orphan))
    })?;
    r.set_objects(slots.iter().map(|(_, object, _)| object.clone()).collect());
    let free: Vec<u32> = r.vec()?;
    if free.iter().any(|index| slots.get(*index as usize).is_none_or(|(_, object, _)| object.is_some())) {
        return Err(StateError::Invalid("a free slot has a kernel object"));
    }
    let ports_of_closed = get_list(r, |r| Ok((r.pod()?, get_ref(r)?)))?;
    let mut objects = ObjectTable { slots: Vec::with_capacity(slots.len()), free, ports_of_closed };
    for (id, reference, orphan) in slots {
        let object = match reference {
            Some(reference) => Some((reference, get_object(r, mem, tables)?)),
            None => None,
        };
        objects.slots.push(Slot { generation: id.generation, object, orphan });
    }
    Ok(Parts {
        objects,
        scheduler: get_scheduler(r)?,
        limits: ResourceLimits { categories: [r.object()?, r.object()?, r.object()?, r.object()?] },
        memory: get_memory(r)?,
        services: ServiceRegistry { services: get_map(r)?, named_ports: get_map(r)? },
        wakes: get_list(r, |r| Ok((r.pod()?, pick(r, &REASONS)?)))?,
        reschedule: r.flag()?,
    })
}

/// All objects first, bodies second: a body refers to other objects. `load` calls
/// `StateReader::set_objects` in between.
impl State for Kernel {
    /// Work of `async_pending` cannot be saved, so there is none.
    fn save(&self, w: &mut StateWriter<'_>) {
        debug_assert_eq!(self.async_pending, 0);
        w.section(SECTION, VERSION, |w| {
            let ObjectTable { slots, free, ports_of_closed } = &self.objects;
            put_list(w, slots, |w, slot| {
                w.pod(&slot.generation);
                w.flag(slot.object.is_some());
                w.flag(slot.orphan);
            });
            w.slice(free);
            put_list(w, ports_of_closed, |w, (server, port)| {
                w.pod(server);
                w.object(Some(port));
            });
            slots.iter().filter_map(|slot| slot.object.as_ref()).for_each(|(_, object)| put_object(w, object));
            put_scheduler(w, &self.scheduler);
            self.limits.categories.iter().for_each(|limit| w.object(limit.as_ref()));
            put_memory(w, &self.memory);
            put_map(w, &self.services.services);
            put_map(w, &self.services.named_ports);
            let wakes: Vec<_> = self.wakes.iter().copied().collect();
            put_list(w, &wakes, |w, (thread, why)| {
                w.pod(thread);
                put(w, &REASONS, *why);
            });
            w.flag(self.reschedule);
        });
    }

    /// Leaves everything as it was if it fails. [`Kernel::after_load`] comes once the timing is loaded too, and every
    /// core needs its page table again ([`Kernel::process_on`]).
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let mut tables = Vec::new();
        let parts = r.section(SECTION, |r, version| {
            if version != VERSION {
                return Err(StateError::Version { found: version, want: VERSION });
            }
            let parts = get_parts(r, &self.mem, &mut tables)?;
            let cores = self.scheduler.cores.len();
            let threads = parts.objects.slots.iter().filter_map(|slot| Thread::of(&slot.object.as_ref()?.1));
            if parts.scheduler.cores.len() != cores
                || parts.scheduler.current >= cores
                || threads.into_iter().any(|thread| thread.core >= cores)
            {
                return Err(StateError::Invalid("another number of cores"));
            }
            Ok(parts)
        });
        let Parts { objects, scheduler, limits, memory, services, wakes, reschedule } = match parts {
            Ok(parts) => parts,
            Err(error) => {
                tables.iter().for_each(|table| self.mem.unregister_table(table));
                return Err(error);
            }
        };
        for (_, object) in self.objects.slots.iter().filter_map(|slot| slot.object.as_ref()) {
            if let KObject::Process(process) = object {
                self.mem.unregister_table(&process.vm.space.table);
            }
        }
        let before = std::mem::replace(&mut self.scheduler, scheduler);
        self.scheduler.events = before.events;
        self.scheduler.on_thread_waits = before.on_thread_waits;
        self.objects = objects;
        self.limits = limits;
        self.memory = memory;
        self.services = services;
        self.wakes = wakes.into();
        self.reschedule = reschedule;
        // The cores drop all their code after a load.
        self.code_changes.clear();
        self.async_pending = 0;
        Ok(())
    }
}
