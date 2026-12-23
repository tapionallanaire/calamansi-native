// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/kernel (kernel, object, handle_table, wait_object, thread, mutex, semaphore,
// event, timer, address_arbiter, resource_limit). Copyright Citra / Azahar Emulator Project contributors.
//! Unit `kernel-core-objects-scheduler`: Kernel core: result codes, objects, handle table, scheduler, sync objects, resource limits.
//!
//! Object table, handles, synchronization objects, threads and the scheduler.
//!
//! An object is freed by [`Kernel::collect`] and not when its last reference drops, because freeing one
//! may close sessions, and that calls into services.
//!
//! What this module does for others:
//!
//! - Boot: [`Kernel::new`], `init_memory`, [`Kernel::init_resource_limits`], then
//!   [`Machine::register_kernel_events`] before any service registers an event.
//! - A core gets its turn: [`Kernel::set_running_core`] first; [`Kernel::reschedule`] after its events, and again
//!   right after it ran, before any event. The switch saves the registers of a thread that began to wait, so
//!   results of a wakeup before it are lost, as in the C++.
//! - After each SVC and each round of events: [`Machine::run_deferred`]. What has to call into services or
//!   translate a command buffer waits there, since the kernel alone cannot do it.
//! - After a state was loaded: [`Kernel::after_load`].

mod handles;
mod limits;
mod state;
mod sync;
#[cfg(test)]
mod tests;
mod threads;

pub use handles::{CURRENT_PROCESS, CURRENT_THREAD, HandleTable, MAX_HANDLES};
pub use limits::{LimitCategory, LimitType, ResourceLimit, ResourceLimits, cpu_time};
pub use sync::{AddressArbiter, ArbitrationType, Event, Mutex, Reset, Semaphore, Timer, WakeAction, WakeReason};
pub use threads::{Core1Mode, LOWEST_PRIORITY, NewThread, Scheduler, Thread, ThreadStatus, unschedule};

use crate::errors::SESSION_CLOSED;
use crate::framework::{ServiceRegistry, Target};
use crate::ipc::{ClientPort, ClientSession, IpcState, ServerSession};
use crate::kernel::{KObject, Kernel, Kind};
use crate::machine::Machine;
use crate::process::{MemoryMode, MemoryState, Process, SharedMemory, VmaState, perm};
use crate::timing::Timing;
use cal3ds_api::{KRef, KResult, ObjId, PAddr};
use cal3ds_mem::GuestMemory;
use std::collections::VecDeque;
use std::sync::Arc;

/// Threads that wait for an object, in order of arrival. Waking picks the highest priority.
pub type Waiters = Vec<ObjId>;

/// Slab of objects. A slot's generation goes up when it is freed.
#[derive(Default)]
pub struct ObjectTable {
    slots: Vec<Slot>,
    free: Vec<u32>,
    /// Ports whose client session is gone while the server session still counts as a connection, by server
    /// session. The C++ keeps both in the `Session` that the two ends share.
    ports_of_closed: Vec<(ObjId, KRef)>,
}

#[derive(Default)]
struct Slot {
    /// From 1, so that `ObjId::default()` never names an object.
    generation: u32,
    object: Option<(KRef, KObject)>,
    /// A server port whose client port is gone. Until then the client port holds it.
    orphan: bool,
}

impl ObjectTable {
    fn insert(&mut self, object: KObject) -> KRef {
        let index = self.free.pop().unwrap_or_else(|| {
            self.slots.push(Slot { generation: 1, ..Slot::default() });
            self.slots.len() as u32 - 1
        });
        let slot = &mut self.slots[index as usize];
        let reference = KRef::new(ObjId { index, generation: slot.generation });
        slot.object = Some((reference.clone(), object));
        slot.orphan = false;
        reference
    }
    fn slot(&self, id: ObjId) -> Option<&(KRef, KObject)> {
        self.slots.get(id.index as usize).filter(|slot| slot.generation == id.generation)?.object.as_ref()
    }
    fn get(&self, id: ObjId) -> Option<&KObject> {
        self.slot(id).map(|(_, object)| object)
    }
    fn get_mut(&mut self, id: ObjId) -> Option<&mut KObject> {
        let slot = self.slots.get_mut(id.index as usize).filter(|slot| slot.generation == id.generation)?;
        slot.object.as_mut().map(|(_, object)| object)
    }
    fn remove(&mut self, id: ObjId) -> Option<KObject> {
        self.slot(id)?;
        let slot = &mut self.slots[id.index as usize];
        slot.generation = slot.generation.wrapping_add(1).max(1);
        self.free.push(id.index);
        slot.object.take().map(|(_, object)| object)
    }
    /// Only the table refers to it, and no rule keeps it. The rules stand for `shared_ptr`s of the C++ that
    /// are plain ids here.
    fn is_dead(&self, slot: &Slot) -> bool {
        let Some((reference, object)) = &slot.object else { return false };
        reference.count() == 1
            && match object {
                // The thread that holds it has a hold on it.
                KObject::Mutex(mutex) => mutex.holder.is_none(),
                KObject::ServerPort(_) => slot.orphan,
                // The handler of the service keeps a session until its client closes.
                KObject::ServerSession(session) => {
                    session.hle.is_none() || session.client.is_none_or(|client| self.get(client).is_none())
                }
                _ => true,
            }
    }
}

/// Work that needs the whole machine.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Deferred {
    /// `Event::notifier`.
    Notify(KRef),
    /// A thread woke in `svcReplyAndReceive`: give it the request of this session.
    Receive { session: KRef, thread: KRef },
    /// `Hooks::thread_exit`.
    Exited(KRef),
}

impl Kernel {
    /// `cores` is 2 on an Old 3DS and 4 on a New one.
    pub fn new(mem: Arc<GuestMemory>, cores: usize) -> Self {
        Self {
            mem,
            objects: ObjectTable::default(),
            scheduler: Scheduler::new(cores),
            limits: ResourceLimits::default(),
            memory: MemoryState {
                regions: Default::default(),
                mode: MemoryMode::default(),
                config_page: PAddr(0),
                shared_page: PAddr(0),
                processes: Vec::new(),
                // Lower ones are those of low-level services.
                next_process_id: 10,
                extended_sleep: false,
            },
            ipc: IpcState::default(),
            services: ServiceRegistry::default(),
            code_changes: Vec::new(),
            wakes: VecDeque::new(),
            async_pending: 0,
            reschedule: false,
        }
    }

    pub fn insert<T: Kind>(&mut self, object: T) -> KRef {
        self.objects.insert(object.wrap())
    }
    /// `None` if it was freed or is of another type.
    pub fn get<T: Kind>(&self, id: ObjId) -> Option<&T> {
        T::of(self.objects.get(id)?)
    }
    pub fn get_mut<T: Kind>(&mut self, id: ObjId) -> Option<&mut T> {
        T::of_mut(self.objects.get_mut(id)?)
    }
    /// Every object of a type.
    pub fn all<'a, T: Kind + 'a>(&'a self) -> impl Iterator<Item = (ObjId, &'a T)> {
        let objects = self.objects.slots.iter().filter_map(|slot| slot.object.as_ref());
        objects.filter_map(|(reference, object)| Some((reference.id(), T::of(object)?)))
    }
    pub fn object(&self, id: ObjId) -> Option<&KObject> {
        self.objects.get(id)
    }
    /// A strong reference to a live object.
    pub fn strong(&self, id: ObjId) -> Option<KRef> {
        self.objects.slot(id).map(|(reference, _)| reference.clone())
    }
    /// Whether a thread can wait on it.
    pub fn is_waitable(&self, id: ObjId) -> bool {
        matches!(
            self.object(id),
            Some(
                KObject::Event(_)
                    | KObject::Mutex(_)
                    | KObject::Thread(_)
                    | KObject::Semaphore(_)
                    | KObject::Timer(_)
                    | KObject::ServerPort(_)
                    | KObject::ServerSession(_)
            )
        )
    }

    /// Frees objects that nobody refers to, again until none is left. Returns the HLE sessions that
    /// closed, for `Machine::collect` to tell their modules.
    // ponytail: looks at every object each time. A few hundred exist; a list of candidates would need a hook in
    // `KRef::drop`.
    pub fn collect(&mut self, timing: &mut Timing) -> Vec<(Target, ObjId)> {
        let mut closed = Vec::new();
        loop {
            let slots = self.objects.slots.iter().enumerate();
            let dead: Vec<ObjId> = slots
                .filter(|(_, slot)| self.objects.is_dead(slot))
                .map(|(index, slot)| ObjId { index: index as u32, generation: slot.generation })
                .collect();
            if dead.is_empty() {
                return closed;
            }
            for id in dead {
                if let Some(object) = self.objects.remove(id) {
                    self.destroy(timing, id, object, &mut closed);
                }
            }
        }
    }

    /// The destructors of the C++. `object` is no longer in the table.
    fn destroy(&mut self, timing: &mut Timing, id: ObjId, object: KObject, closed: &mut Vec<(Target, ObjId)>) {
        let (limit, what) = match object {
            KObject::Event(event) => (event.limit, LimitType::Event),
            KObject::Mutex(mutex) => (mutex.limit, LimitType::Mutex),
            KObject::Semaphore(semaphore) => (semaphore.limit, LimitType::Semaphore),
            KObject::Arbiter(arbiter) => (arbiter.limit, LimitType::AddressArbiter),
            KObject::Timer(timer) => {
                self.cancel_timer(timing, id);
                (timer.limit, LimitType::Timer)
            }
            KObject::SharedMemory(block) => return self.destroy_shared_memory(block),
            KObject::ClientSession(session) => return self.destroy_client_session(timing, session, closed),
            KObject::ServerSession(session) => return self.destroy_server_session(id, session),
            KObject::ClientPort(port) => {
                if self.object(port.server).is_some() {
                    self.objects.slots[port.server.index as usize].orphan = true;
                }
                return;
            }
            KObject::Process(process) => return self.mem.unregister_table(&process.vm.space.table),
            _ => return,
        };
        if let Some(limit) = limit {
            self.release(limit.id(), what, 1);
        }
    }

    fn destroy_shared_memory(&mut self, block: SharedMemory) {
        // A block that a process made from its own memory still belongs to that process, which frees it itself.
        let from_process = block.owner.is_some() && !block.base.is_null();
        let own_blocks = if from_process { Vec::new() } else { block.blocks };
        for (addr, len) in own_blocks {
            let regions = &mut self.memory.regions;
            match regions.iter_mut().find(|region| addr.0.wrapping_sub(region.base.0) < region.size) {
                Some(region) => region.free(addr, len),
                None => log::error!("Shared memory at {addr:?} is in no region"),
            }
        }
        let Some(process) = block.owner.and_then(|owner| self.get_mut::<Process>(owner)) else { return };
        if block.base.is_null() {
            process.memory_used = process.memory_used.wrapping_sub(block.size);
        } else {
            let (locked, private) = ((VmaState::Locked, perm::NONE), (VmaState::Private, perm::READ | perm::WRITE));
            if let Err(code) = process.vm.change_state(block.base, block.size, locked, private) {
                log::error!("Cannot give shared memory back to its process: {code:?}");
            }
        }
        if let Some(limit) = process.resource_limit.clone() {
            self.release(limit.id(), LimitType::SharedMemory, 1);
        }
    }

    fn destroy_client_session(
        &mut self,
        timing: &mut Timing,
        session: ClientSession,
        closed: &mut Vec<(Target, ObjId)>,
    ) {
        let Some(id) = session.server else { return };
        let Some(server) = self.get_mut::<ServerSession>(id) else { return };
        closed.extend(server.hle.take().map(|target| (target, id)));
        // The threads with requests are of no use now that this end is closed.
        server.pending.clear();
        server.handling = None;
        server.client = None;
        if let Some(port) = session.port {
            self.objects.ports_of_closed.push((id, port));
        }
        // After `client` is gone, which tells who waits that the session is closed.
        self.wake_waiters(timing, id);
    }

    fn destroy_server_session(&mut self, id: ObjId, session: ServerSession) {
        let closed = &mut self.objects.ports_of_closed;
        let mut port = closed.iter().position(|(server, _)| *server == id).map(|at| closed.swap_remove(at).1);
        if let Some(client) = session.client.and_then(|client| self.get_mut::<ClientSession>(client)) {
            client.server = None;
            port = client.port.clone();
        }
        // TODO of the C++: threads that wait for a reply stay asleep; the console wakes them with 0xC920181A.
        if let Some(port) = port.and_then(|port| self.get_mut::<ClientPort>(port.id())) {
            debug_assert!(port.active_sessions > 0);
            port.active_sessions = port.active_sessions.saturating_sub(1);
        }
    }

    /// The clock of a New 3DS title: three times that of the Old 3DS, with timers as they are. A title made for
    /// that speed does not get its frames done in time with a third of it.
    pub fn set_running_804mhz(&mut self, timing: &mut Timing, on: bool) {
        self.scheduler.running_804mhz = on;
        log::info!("Processor clock: {} MHz", if on { 804 } else { 268 });
        timing.set_804mhz(on);
    }
    pub fn running_804mhz(&self) -> bool {
        self.scheduler.running_804mhz
    }

    /// After both the kernel and the timing were loaded from a state.
    pub fn after_load(&mut self, timing: &mut Timing) {
        timing.set_current_core(self.scheduler.current);
        // The clock of the processor is no part of the timing's own state.
        self.set_running_804mhz(timing, self.scheduler.running_804mhz);
    }
}

impl Machine {
    /// Once, before the services register theirs.
    pub fn register_kernel_events(&mut self) {
        let cores = self.kernel.scheduler.cores.len();
        let events = threads::Events::register(cores, |name, run| self.register_event(name, run));
        self.kernel.scheduler.events = Some(events);
    }

    /// Does what the kernel had to leave to the machine since the last call: notifiers of events, requests for
    /// threads that woke in `svcReplyAndReceive`, and the hooks for threads that ended. Before the scheduler
    /// picks a thread, because one that woke must find its request.
    pub fn run_deferred(&mut self) {
        while let Some(work) = self.kernel.scheduler.deferred.pop_front() {
            match work {
                Deferred::Notify(event) => {
                    if let Some(run) = self.kernel.get::<Event>(event.id()).and_then(|event| event.notifier) {
                        run(self);
                    }
                }
                Deferred::Receive { session, thread } => {
                    let result = self.receive_request(session.id(), thread.id());
                    if let Some(thread) = self.kernel.get_mut::<Thread>(thread.id()) {
                        thread.context.r[0] = cal3ds_api::code_of(&result).0;
                    }
                }
                Deferred::Exited(thread) => {
                    for hook in self.hooks.thread_exit.clone() {
                        hook(self, thread.id());
                    }
                }
            }
        }
    }

    /// Hands the request that `session` is handling to the server's `thread`. `SESSION_CLOSED` if its client is
    /// gone. For `svcReplyAndReceive`, whether it had to wait or not.
    pub fn receive_request(&mut self, session: ObjId, thread: ObjId) -> KResult {
        let server = self.kernel.get::<ServerSession>(session).filter(|server| server.client.is_some());
        let client = server.and_then(|server| server.handling).ok_or(SESSION_CLOSED)?;
        let result = self.translate_command_buffer(client, thread, session, false);
        if let Err(code) = result {
            // The client goes on at once, with this as the result of its request. The console would let the server
            // wait again; neither the C++ nor this does.
            log::error!("svcReplyAndReceive: the request could not be translated: {code:?}");
            if let Some(client) = self.kernel.get_mut::<Thread>(client) {
                client.context.r[0] = code.0;
            }
            self.kernel.resume_thread(&mut self.timing, client, WakeReason::Signal);
            if let Some(server) = self.kernel.get_mut::<ServerSession>(session) {
                server.handling = None;
            }
        }
        result
    }
}
