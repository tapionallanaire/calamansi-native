// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `kernel-core-objects-scheduler`: Kernel core: result codes, objects, handle table, scheduler, sync objects, resource limits.
//!
//! Object table, handles, synchronization objects, threads and the scheduler.
//!
//! An object is freed by [`Kernel::collect`] and not when its last reference drops, because freeing one
//! may close sessions, and that calls into services.

use crate::framework::Target;
use crate::ipc::Request;
use crate::kernel::{KObject, Kernel, Kind};
use crate::timing::Timing;
use cal3ds_api::{
    CpuState, Handle, KRef, KResult, ObjId, State, StateError, StateReader, StateWriter, ThreadContext, VAddr,
};

/// Slab of objects. A slot's generation goes up when it is freed.
#[derive(Default)]
pub struct ObjectTable {
    slots: Vec<Slot>,
    free: Vec<u32>,
}

#[derive(Default)]
struct Slot {
    generation: u32,
    object: Option<(KRef, KObject)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reset {
    /// One thread passes, then it is not signalled any more.
    OneShot,
    Sticky,
    Pulse,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeReason {
    Signal,
    Timeout,
}

/// Threads that wait for an object, in order of arrival. Waking picks the highest priority.
pub type Waiters = Vec<ObjId>;

#[derive(Default)]
pub struct Event {
    pub name: String,
    pub reset: Option<Reset>,
    pub signalled: bool,
    pub waiters: Waiters,
}
#[derive(Default)]
pub struct Mutex {
    pub name: String,
    pub holder: Option<ObjId>,
    pub lock_count: u32,
    /// Highest priority of the waiters, which the holder inherits.
    pub priority: u32,
    pub waiters: Waiters,
}
#[derive(Default)]
pub struct Semaphore {
    pub name: String,
    pub available: i32,
    pub max: i32,
    pub waiters: Waiters,
}
#[derive(Default)]
pub struct Timer {
    pub name: String,
    pub reset: Option<Reset>,
    pub signalled: bool,
    pub initial_ns: i64,
    pub interval_ns: i64,
    pub waiters: Waiters,
}
#[derive(Default)]
pub struct AddressArbiter {
    pub name: String,
    pub waiters: Waiters,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ArbitrationType {
    Signal = 0,
    WaitIfLessThan = 1,
    DecrementAndWaitIfLessThan = 2,
    WaitIfLessThanWithTimeout = 3,
    DecrementAndWaitIfLessThanWithTimeout = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum LimitCategory {
    Application = 0,
    SysApplet = 1,
    LibApplet = 2,
    Other = 3,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum LimitType {
    Priority = 0,
    Commit = 1,
    Thread = 2,
    Event = 3,
    Mutex = 4,
    Semaphore = 5,
    Timer = 6,
    SharedMemory = 7,
    AddressArbiter = 8,
    CpuTime = 9,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceLimit {
    pub current: [i32; 10],
    pub max: [i32; 10],
}
/// The four limits of the system, by [`LimitCategory`].
#[derive(Clone, Default)]
pub struct ResourceLimits {
    pub categories: [Option<KRef>; 4],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadStatus {
    Running,
    Ready,
    WaitArbiter,
    WaitSleep,
    WaitIpc,
    WaitAny,
    WaitAll,
    /// Asleep in an HLE request.
    WaitHle,
    #[default]
    Dormant,
    Dead,
}

/// Reasons why a ready thread is not scheduled (plugin loader, debugger, core 1 limit).
pub mod unschedule {
    pub const PLUGIN_LOADER: u8 = 1 << 0;
    pub const DEBUGGER: u8 = 1 << 1;
}

pub struct Thread {
    pub name: String,
    pub id: u32,
    pub owner: ObjId,
    pub status: ThreadStatus,
    pub context: ThreadContext,
    pub entry: VAddr,
    pub stack_top: VAddr,
    pub tls: VAddr,
    pub nominal_priority: u32,
    pub priority: u32,
    /// Core, or -1 any, -2 the process's default.
    pub processor: i32,
    /// Core whose queue it is in.
    pub core: usize,
    pub last_running_ticks: i64,
    pub unscheduled: u8,
    pub held_mutexes: Vec<ObjId>,
    pub pending_mutexes: Vec<ObjId>,
    /// What it waits for; strong, so that a closed handle does not end the wait.
    pub wait_objects: Vec<KRef>,
    pub wait_address: VAddr,
    /// Ends the wait: writes the result registers when it wakes.
    pub on_wake: Option<WakeAction>,
    /// HLE request it sleeps in.
    pub request: Option<Box<Request>>,
    /// Signalled when it ends.
    pub waiters: Waiters,
}

/// What to write to a thread that wakes, instead of the C++ wakeup callback objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeAction {
    /// `svcWaitSynchronization1`: only the result.
    WaitOne,
    /// `svcWaitSynchronizationN` and `ReplyAndReceive`: result and index.
    WaitMany {
        all: bool,
    },
    ReplyAndReceive,
    /// The arbiter's timeout result.
    Arbiter,
    /// `Request` goes on in its module.
    Hle,
}

/// Ready queues per core.
#[derive(Default)]
pub struct Scheduler {
    pub(crate) cores: Vec<CoreQueue>,
    next_thread_id: u32,
}
#[derive(Default)]
pub(crate) struct CoreQueue {
    /// By priority, 0 (the highest) first.
    pub ready: std::collections::BTreeMap<u32, std::collections::VecDeque<ObjId>>,
    pub running: Option<ObjId>,
    pub process: Option<ObjId>,
}

/// Arguments of `svcCreateThread`.
pub struct NewThread {
    pub name: String,
    pub entry: VAddr,
    pub priority: u32,
    pub arg: u32,
    pub processor: i32,
    pub stack_top: VAddr,
    pub owner: ObjId,
    pub ready: bool,
}

/// `CURRENT_THREAD` and `CURRENT_PROCESS` pseudo handles are resolved by `resolve`.
pub const CURRENT_THREAD: Handle = 0xFFFF_8000;
pub const CURRENT_PROCESS: Handle = 0xFFFF_8001;

/// Handles of a process: an index, a generation and the object.
pub struct HandleTable {
    entries: Vec<(u16, Option<KRef>)>,
    next_generation: u16,
}
impl HandleTable {
    pub fn new(size: usize) -> Self {
        todo!("kernel-core-objects-scheduler")
    }
}

impl Kernel {
    pub fn insert<T: Kind>(&mut self, object: T) -> KRef {
        todo!("kernel-core-objects-scheduler")
    }
    /// `None` if it was freed or is of another type.
    pub fn get<T: Kind>(&self, id: ObjId) -> Option<&T> {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn get_mut<T: Kind>(&mut self, id: ObjId) -> Option<&mut T> {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn object(&self, id: ObjId) -> Option<&KObject> {
        todo!("kernel-core-objects-scheduler")
    }
    /// A strong reference to a live object.
    pub fn strong(&self, id: ObjId) -> Option<KRef> {
        todo!("kernel-core-objects-scheduler")
    }
    /// Frees objects that nobody refers to, again until none is left. Returns the HLE sessions that
    /// closed, for `Machine::collect` to tell their modules.
    pub fn collect(&mut self, timing: &mut Timing) -> Vec<(Target, ObjId)> {
        todo!("kernel-core-objects-scheduler")
    }

    pub fn open_handle(&mut self, process: ObjId, object: KRef) -> KResult<Handle> {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn duplicate_handle(&mut self, process: ObjId, handle: Handle) -> KResult<Handle> {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn resolve(&self, process: ObjId, handle: Handle) -> KResult<KRef> {
        todo!("kernel-core-objects-scheduler")
    }
    /// The object if the handle is good and of type `T`.
    pub fn resolve_as<T: Kind>(&self, process: ObjId, handle: Handle) -> KResult<KRef> {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn close_handle(&mut self, process: ObjId, handle: Handle) -> KResult {
        todo!("kernel-core-objects-scheduler")
    }

    pub fn create_event(&mut self, reset: Reset, name: &str) -> KRef {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn create_mutex(&mut self, locked_by: Option<ObjId>, name: &str) -> KRef {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn create_semaphore(&mut self, initial: i32, max: i32, name: &str) -> KResult<KRef> {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn create_timer(&mut self, reset: Reset, name: &str) -> KRef {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn create_arbiter(&mut self, name: &str) -> KRef {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn create_thread(&mut self, timing: &mut Timing, new: NewThread) -> KResult<KRef> {
        todo!("kernel-core-objects-scheduler")
    }

    /// Signals an event. Services use `Machine::signal`.
    pub fn signal(&mut self, timing: &mut Timing, event: ObjId) {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn clear(&mut self, event: ObjId) {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn release_mutex(&mut self, timing: &mut Timing, mutex: ObjId, thread: ObjId) -> KResult {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn release_semaphore(&mut self, timing: &mut Timing, semaphore: ObjId, count: i32) -> KResult<i32> {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn set_timer(&mut self, timing: &mut Timing, timer: ObjId, initial_ns: i64, interval_ns: i64) {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn cancel_timer(&mut self, timing: &mut Timing, timer: ObjId) {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn arbitrate(
        &mut self,
        timing: &mut Timing,
        arbiter: ObjId,
        thread: ObjId,
        kind: ArbitrationType,
        address: VAddr,
        value: i32,
        timeout_ns: u64,
    ) -> KResult {
        todo!("kernel-core-objects-scheduler")
    }
    /// Whether `thread` would have to wait for `object`, and taking it if not.
    pub fn should_wait(&self, object: ObjId, thread: ObjId) -> bool {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn acquire(&mut self, object: ObjId, thread: ObjId) {
        todo!("kernel-core-objects-scheduler")
    }
    /// Readies threads that wait for `object` and may go on now.
    pub fn wake_waiters(&mut self, timing: &mut Timing, object: ObjId) {
        todo!("kernel-core-objects-scheduler")
    }

    pub fn current_thread(&self) -> Option<ObjId> {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn thread_on(&self, core: usize) -> Option<ObjId> {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn thread_by_id(&self, id: u32) -> Option<ObjId> {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn threads_of(&self, process: ObjId) -> Vec<ObjId> {
        todo!("kernel-core-objects-scheduler")
    }
    /// Puts the thread to sleep until `resume` or the timeout.
    pub fn sleep_thread(&mut self, timing: &mut Timing, thread: ObjId, status: ThreadStatus, timeout_ns: Option<i64>) {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn resume_thread(&mut self, timing: &mut Timing, thread: ObjId, why: WakeReason) {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn exit_thread(&mut self, timing: &mut Timing, thread: ObjId) {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn set_priority(&mut self, thread: ObjId, priority: u32) {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn set_unscheduled(&mut self, process: ObjId, reason: u8, on: bool, only: &[u32]) {
        todo!("kernel-core-objects-scheduler")
    }
    /// Picks the thread that `core` runs next: saves the registers of the last one, loads the new one's.
    /// `None` if there is none to run; otherwise whether it is another thread than before, so that the
    /// run loop clears the core's exclusive reservation, and tells the core of a new process.
    pub fn reschedule(&mut self, timing: &mut Timing, core: usize, state: &mut CpuState) -> Option<bool> {
        todo!("kernel-core-objects-scheduler")
    }

    /// Creates the four categories for the memory layout.
    pub fn init_resource_limits(&mut self) {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn limit(&self, category: LimitCategory) -> Option<ObjId> {
        todo!("kernel-core-objects-scheduler")
    }
    /// `false` if the limit would be passed; nothing is taken then.
    pub fn reserve(&mut self, limit: ObjId, what: LimitType, amount: i32) -> bool {
        todo!("kernel-core-objects-scheduler")
    }
    pub fn release(&mut self, limit: ObjId, what: LimitType, amount: i32) {
        todo!("kernel-core-objects-scheduler")
    }
}

/// All objects first, bodies second: a body refers to other objects. `load` calls
/// `StateReader::set_objects` in between.
impl State for Kernel {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("kernel-core-objects-scheduler")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("kernel-core-objects-scheduler")
    }
}
