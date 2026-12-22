// SPDX-License-Identifier: GPL-3.0-or-later
//! Threads and the scheduler (`thread.cpp`, `thread_queue_list.h`).

use super::limits::{LimitCategory, LimitType, ResourceLimit, cpu_time};
use super::sync::{WakeAction, WakeReason};
use super::{Deferred, Waiters};
use crate::errors::{INVALID_HANDLE, OUT_OF_RANGE, OUT_OF_RANGE_KERNEL};
use crate::ipc::{COMMAND_OFFSET, Request};
use crate::kernel::Kernel;
use crate::process::{CodeSet, Process};
use crate::timing::{EventFn, EventId, Timing, ns_to_cycles};
use cal3ds_api::{
    CpuState, ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, ResultCode, ThreadContext,
    VAddr, regions,
};
use std::collections::VecDeque;

/// Priorities go from 0, the highest, to this.
pub const LOWEST_PRIORITY: u32 = 63;
const PRIORITIES: usize = LOWEST_PRIORITY as usize + 1;

/// Default NaN, flush to zero, round towards zero.
const FPSCR_CREATED: u32 = 0x03C0_0000;
/// And the inexact flag.
const FPSCR_MAIN: u32 = 0x03C0_0010;
const USER_MODE: u32 = 0x10;

const INVALID_ENTRY: ResultCode = ResultCode::new(
    ErrorDescription::InvalidAddress as u32,
    ErrorModule::Kernel,
    ErrorSummary::InvalidArgument,
    ErrorLevel::Permanent,
);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadStatus {
    Running,
    Ready,
    WaitArbiter,
    /// `svcSleepThread`, or held back by the limit of core 1.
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

/// Reasons why a ready thread is not scheduled. Not how the console works, but what fits this scheduler.
pub mod unschedule {
    /// `svcControlProcess`.
    pub const PLUGIN_LOADER: u8 = 1 << 0;
    pub const DEBUGGER: u8 = 1 << 1;
    pub const FRONTEND: u8 = 1 << 2;
}

#[derive(Default)]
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
    /// Core that it was created for.
    pub processor: i32,
    /// Core whose queue it is in.
    pub core: usize,
    pub last_running_ticks: i64,
    pub unscheduled: u8,
    pub limit_category: LimitCategory,
    /// They end their hold when it exits, and stay alive until then.
    pub held_mutexes: Vec<ObjId>,
    pub pending_mutexes: Vec<ObjId>,
    /// What it waits for; strong, so that a closed handle does not end the wait.
    pub wait_objects: Vec<KRef>,
    pub wait_address: VAddr,
    /// Whose list it is on while its status is `WaitArbiter`.
    pub arbiter: Option<ObjId>,
    /// Ends the wait: writes the result registers when it wakes.
    pub on_wake: Option<WakeAction>,
    /// HLE request it sleeps in.
    pub request: Option<Box<Request>>,
    /// Signalled when it ends.
    pub waiters: Waiters,
    /// The debugger wants one instruction run the next time it is scheduled. Not in a state.
    pub single_step: bool,
    /// A wakeup may be scheduled. Spares nearly every thread switch a search of the event queues.
    pub(super) has_wakeup: bool,
}

impl Thread {
    /// Its IPC command buffer.
    pub fn command_buffer(&self) -> VAddr {
        self.tls.offset(COMMAND_OFFSET)
    }
}

/// Threads by priority. A bit in `nonempty` stands for each queue with someone in it.
pub(super) struct ReadyQueue {
    queues: [VecDeque<ObjId>; PRIORITIES],
    nonempty: u64,
}
impl Default for ReadyQueue {
    fn default() -> Self {
        Self { queues: std::array::from_fn(|_| VecDeque::new()), nonempty: 0 }
    }
}
impl ReadyQueue {
    pub fn is_empty(&self) -> bool {
        self.nonempty == 0
    }
    pub fn push_front(&mut self, priority: u32, thread: ObjId) {
        self.queues[priority as usize].push_front(thread);
        self.nonempty |= 1 << priority;
    }
    pub fn push_back(&mut self, priority: u32, thread: ObjId) {
        self.queues[priority as usize].push_back(thread);
        self.nonempty |= 1 << priority;
    }
    /// The first of the best priority, which has to be better than `than` if that is given.
    pub fn pop(&mut self, than: Option<u32>) -> Option<(u32, ObjId)> {
        let mask = than.map_or(u64::MAX, |priority| (1 << priority) - 1) & self.nonempty;
        if mask == 0 {
            return None;
        }
        let priority = mask.trailing_zeros();
        let queue = &mut self.queues[priority as usize];
        let thread = queue.pop_front()?;
        if queue.is_empty() {
            self.nonempty &= !(1 << priority);
        }
        Some((priority, thread))
    }
    pub fn remove(&mut self, priority: u32, thread: ObjId) {
        let queue = &mut self.queues[priority as usize];
        queue.retain(|other| *other != thread);
        if queue.is_empty() {
            self.nonempty &= !(1 << priority);
        }
    }
    /// All, best first.
    pub fn iter(&self) -> impl Iterator<Item = (u32, ObjId)> {
        (0..).zip(&self.queues).flat_map(|(priority, queue)| queue.iter().map(move |thread| (priority, *thread)))
    }
}

/// How core 1 is shared between the application and the console's own modules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Core1Mode {
    /// Turns of 2 ms: the modules first, then the application, whose part is `CpuTime` percent.
    #[default]
    Multi,
    /// On the console: slices of 25 ms, of which the application gets `CpuTime` percent and modules
    /// 90 - `CpuTime`, with one application thread at most. The C++ does the same as for `Multi`, and so does this.
    Single,
}

/// `CpuLimiterMulti`. There is one per [`Core1Mode`].
#[derive(Clone, Debug, Default)]
pub(super) struct CpuLimiter {
    pub ready: bool,
    /// Takes turns. Off while the application has no share set.
    pub active: bool,
    pub app_percent: i32,
    /// The console's modules have their turn.
    pub modules_turn: bool,
    /// Ids of threads that wait for the next turn.
    pub sleeping: VecDeque<u32>,
}
const TURN_NS: i64 = 2_000_000;

pub(super) struct Events {
    /// By core of the thread.
    pub wakeup: Vec<EventId>,
    pub timer: EventId,
    /// By [`Core1Mode`].
    pub limiter: [EventId; 2],
}
impl Events {
    pub fn register(cores: usize, mut register: impl FnMut(&'static str, EventFn) -> EventId) -> Self {
        const WAKEUP: [&str; 4] =
            ["ThreadWakeupCallback_0", "ThreadWakeupCallback_1", "ThreadWakeupCallback_2", "ThreadWakeupCallback_3"];
        let limiter: EventFn = |m, _, late| m.kernel.limiter_event(&mut m.timing, late);
        Self {
            wakeup: WAKEUP[..cores]
                .iter()
                .map(|name| register(name, |m, thread, _| m.kernel.wakeup_event(&mut m.timing, thread)))
                .collect(),
            timer: register("TimerCallback", |m, timer, late| m.kernel.timer_event(&mut m.timing, timer, late)),
            limiter: [
                register("Kernel::CpuLimiterMulti::tick_event", limiter),
                register("Kernel::CpuLimiterSingle::tick_event", limiter),
            ],
        }
    }
}

/// Ready queues per core.
#[derive(Default)]
pub struct Scheduler {
    pub(super) cores: Vec<CoreQueue>,
    pub(super) next_thread_id: u32,
    /// Core whose turn it is.
    pub(super) current: usize,
    pub(super) running_804mhz: bool,
    pub(super) core1_mode: Core1Mode,
    /// By [`Core1Mode`].
    pub(super) limiters: [CpuLimiter; 2],
    pub(super) events: Option<Events>,
    pub(super) deferred: VecDeque<Deferred>,
    /// Told the id of a thread that gives up its core to wait for something, for the hitch tracker
    /// (`Hitches::NoteGuestThreadWaits`). `Backend` sets it. Not in a state.
    pub on_thread_waits: Option<fn(u32)>,
}
#[derive(Default)]
pub(super) struct CoreQueue {
    pub ready: ReadyQueue,
    /// Strong: one that ended is still the current thread until the next switch.
    pub running: Option<KRef>,
    /// Stays while the core has no thread to run.
    pub process: Option<KRef>,
    /// Every thread of the core that has not ended.
    pub threads: Vec<KRef>,
}

impl Scheduler {
    pub(super) fn new(cores: usize) -> Self {
        assert!((1..=4).contains(&cores));
        Self { cores: (0..cores).map(|_| CoreQueue::default()).collect(), next_thread_id: 1, ..Self::default() }
    }
    pub(super) fn events(&self) -> &Events {
        self.events.as_ref().expect("Machine::register_kernel_events comes first")
    }
    fn limiter(&mut self) -> &mut CpuLimiter {
        &mut self.limiters[self.core1_mode as usize]
    }
    fn limiter_id(&self) -> EventId {
        self.events().limiter[self.core1_mode as usize]
    }
}

/// Arguments of `svcCreateThread`.
pub struct NewThread {
    pub name: String,
    pub entry: VAddr,
    pub priority: u32,
    pub arg: u32,
    /// A core. The SVC resolves -1 (any) and -2 (the process's default) itself.
    pub processor: i32,
    pub stack_top: VAddr,
    pub owner: ObjId,
    pub ready: bool,
}

/// Threads.
impl Kernel {
    /// The caller counts the thread in the process's limit first; it is taken off when the thread ends. The FPSCR is
    /// that of `svcCreateThread`.
    pub fn create_thread(&mut self, timing: &mut Timing, new: NewThread) -> KResult<KRef> {
        if new.priority > LOWEST_PRIORITY {
            log::error!("Invalid thread priority: {}", new.priority);
            return Err(OUT_OF_RANGE);
        }
        let core = usize::try_from(new.processor).ok().filter(|core| *core < self.scheduler.cores.len());
        let Some(core) = core else {
            log::error!("Invalid processor id: {}", new.processor);
            return Err(OUT_OF_RANGE_KERNEL);
        };
        let process = self.get::<Process>(new.owner).ok_or(INVALID_HANDLE)?;
        if !process.vm.space.is_mapped(new.entry, 1) {
            log::error!("(name={}): invalid entry {:?}", new.name, new.entry);
            return Err(INVALID_ENTRY);
        }
        let limit = process.resource_limit.as_ref().and_then(|limit| self.get::<ResourceLimit>(limit.id()));
        let category = limit.map_or(LimitCategory::default(), |limit| limit.category);
        let tls = self.allocate_tls(new.owner)?;
        Ok(self.add_thread(timing, new, core, category, tls))
    }
    pub(super) fn add_thread(
        &mut self,
        timing: &Timing,
        new: NewThread,
        core: usize,
        limit_category: LimitCategory,
        tls: VAddr,
    ) -> KRef {
        let mut context = ThreadContext::default();
        context.r[0] = new.arg;
        context.r[13] = new.stack_top.0;
        // Bit 0 says that it starts in Thumb state. It is no part of the address.
        context.r[15] = new.entry.0 & !1;
        context.cpsr = USER_MODE | (new.entry.0 & 1) << 5;
        context.fpscr = FPSCR_CREATED;
        let id = self.scheduler.next_thread_id;
        self.scheduler.next_thread_id += 1;
        let thread = self.insert(Thread {
            name: new.name,
            id,
            owner: new.owner,
            context,
            entry: new.entry,
            stack_top: new.stack_top,
            tls,
            nominal_priority: new.priority,
            priority: new.priority,
            processor: new.processor,
            core,
            last_running_ticks: timing.ticks_of(core),
            limit_category,
            ..Thread::default()
        });
        self.scheduler.cores[core].threads.push(thread.clone());
        if new.ready {
            self.ready_thread(thread.id());
        }
        thread
    }
    /// `SetupMainThread`. Its stack ends at the end of the heap area.
    ///
    /// With `MemoryState::extended_sleep` the first program that is not one of the console's modules sleeps for a
    /// while: on the console the modules have long started when a game does, here they start with it. Whoever sets
    /// that asks for `Settings::delay_start_for_lle_modules` first.
    pub fn create_main_thread(
        &mut self,
        timing: &mut Timing,
        process: ObjId,
        entry: VAddr,
        priority: u32,
    ) -> KResult<KRef> {
        const SLEEP_NS: i64 = 2_600_000_000;
        const SYSTEM_MODULE: u64 = 0x0004_0130;
        let owner = self.get::<Process>(process).ok_or(INVALID_HANDLE)?;
        let code = self.get::<CodeSet>(owner.code_set.id()).ok_or(INVALID_HANDLE)?;
        let is_module = code.program_id >> 32 == SYSTEM_MODULE;
        let name = format!("{}-main", code.name);
        let processor = i32::from(owner.ideal_processor);
        let sleeps = !is_module && std::mem::take(&mut self.memory.extended_sleep);
        let stack_top = VAddr(regions::HEAP_VADDR_END);
        let new = NewThread { name, entry, priority, arg: 0, processor, stack_top, owner: process, ready: !sleeps };
        let thread = self.create_thread(timing, new)?;
        if let Some(thread) = self.get_mut::<Thread>(thread.id()) {
            thread.context.fpscr = FPSCR_MAIN;
        }
        if sleeps {
            self.sleep_thread(timing, thread.id(), ThreadStatus::WaitSleep, Some(SLEEP_NS));
        }
        Ok(thread)
    }

    /// Of the core whose turn it is.
    pub fn current_thread(&self) -> Option<ObjId> {
        self.thread_on(self.scheduler.current)
    }
    pub fn thread_on(&self, core: usize) -> Option<ObjId> {
        self.scheduler.cores[core].running.as_ref().map(KRef::id)
    }
    pub fn thread_by_id(&self, id: u32) -> Option<ObjId> {
        self.threads().find(|(_, thread)| thread.id == id).map(|(id, _)| id)
    }
    /// Those that have not ended.
    pub fn threads_of(&self, process: ObjId) -> Vec<ObjId> {
        self.threads().filter(|(_, thread)| thread.owner == process).map(|(id, _)| id).collect()
    }
    /// Every thread that has not ended, core by core.
    pub fn threads(&self) -> impl Iterator<Item = (ObjId, &Thread)> {
        let threads = self.scheduler.cores.iter().flat_map(|core| &core.threads);
        threads.filter_map(|thread| Some((thread.id(), self.get::<Thread>(thread.id())?)))
    }
    pub fn have_ready_threads(&self, core: usize) -> bool {
        !self.scheduler.cores[core].ready.is_empty()
    }

    /// Puts the thread to sleep until `resume` or the timeout. `None` and -1 are for ever.
    pub fn sleep_thread(&mut self, timing: &mut Timing, thread: ObjId, status: ThreadStatus, timeout_ns: Option<i64>) {
        let Some(sleeper) = self.get_mut::<Thread>(thread) else { return };
        sleeper.status = status;
        self.reschedule = true;
        if let Some(ns) = timeout_ns.filter(|ns| *ns != -1)
            && let Some((event, user, _)) = self.expect_wakeup(thread)
        {
            timing.schedule(ns_to_cycles(ns), event, user, None);
        }
    }
    /// Notes that the thread will be woken by a timing event, and returns that event, its argument and the thread's
    /// core. For work on another thread, which schedules it with `TimingRemote`; [`Kernel::sleep_thread`] does it
    /// by itself.
    pub fn expect_wakeup(&mut self, thread: ObjId) -> Option<(EventId, u64, usize)> {
        let thread = self.get_mut::<Thread>(thread)?;
        thread.has_wakeup = true;
        let (id, core) = (thread.id, thread.core);
        Some((self.scheduler.events().wakeup[core], u64::from(id), core))
    }
    fn cancel_wakeup(&mut self, timing: &mut Timing, thread: ObjId) {
        let Some(thread) = self.get_mut::<Thread>(thread) else { return };
        if std::mem::take(&mut thread.has_wakeup) {
            let (id, core) = (thread.id, thread.core);
            timing.unschedule(self.scheduler.events().wakeup[core], u64::from(id));
        }
    }
    pub(super) fn wakeup_event(&mut self, timing: &mut Timing, thread_id: u64) {
        match self.thread_by_id(thread_id as u32) {
            Some(thread) => self.resume_thread(timing, thread, WakeReason::Timeout),
            None => log::error!("Callback fired for invalid thread {thread_id:08X}"),
        }
    }
    /// Ends whatever the thread waits for. Does nothing to one that is ready or runs.
    pub fn resume_thread(&mut self, _timing: &mut Timing, thread: ObjId, why: WakeReason) {
        use ThreadStatus::*;
        let status = self.get::<Thread>(thread).map(|thread| thread.status);
        if matches!(status, Some(WaitAny | WaitAll | WaitHle | WaitArbiter)) {
            self.end_wait(thread, why, None);
        }
        self.ready_thread(thread);
    }
    /// `Thread::ResumeFromWait`.
    pub(super) fn ready_thread(&mut self, id: ObjId) {
        let Some(thread) = self.get_mut::<Thread>(id) else { return };
        match thread.status {
            // It may be woken more than once before it runs.
            ThreadStatus::Ready => return,
            ThreadStatus::Running | ThreadStatus::Dead => {
                debug_assert!(false, "thread {} cannot be resumed: {:?}", thread.id, thread.status);
                return;
            }
            _ => {}
        }
        thread.on_wake = None;
        thread.status = ThreadStatus::Ready;
        let (priority, core) = (thread.priority, thread.core);
        self.scheduler.cores[core].ready.push_back(priority, id);
        self.reschedule = true;
    }

    /// Ends a thread, the running one or any other. Wakes who waits for it, gives back its mutexes, its thread-local
    /// storage and its place in the limit.
    pub fn exit_thread(&mut self, timing: &mut Timing, id: ObjId) {
        let Some(reference) = self.strong(id) else { return };
        self.cancel_wakeup(timing, id);
        let Some(thread) = self.get_mut::<Thread>(id).filter(|thread| thread.status != ThreadStatus::Dead) else {
            return;
        };
        let was_ready = thread.status == ThreadStatus::Ready;
        thread.status = ThreadStatus::Dead;
        thread.on_wake = None;
        thread.request = None;
        let (priority, core, owner, tls) = (thread.priority, thread.core, thread.owner, thread.tls);
        let queue = &mut self.scheduler.cores[core];
        if was_ready {
            queue.ready.remove(priority, id);
        }
        queue.threads.retain(|thread| thread.id() != id);
        self.wake_all(id);
        // Off the lists of what it waited for.
        self.end_wait(id, WakeReason::Signal, None);
        self.wakes.retain(|(thread, _)| *thread != id);
        self.release_held_mutexes(id);
        if let Some(process) = self.get::<Process>(owner) {
            let limit = process.resource_limit.clone();
            self.free_tls(owner, tls);
            if let Some(limit) = limit {
                self.release(limit.id(), LimitType::Thread, 1);
            }
        }
        self.scheduler.deferred.push_back(Deferred::Exited(reference));
        self.reschedule = true;
    }
    /// `TerminateProcessThreads` for every core. The thread that runs on a core goes last there.
    pub fn exit_threads_of(&mut self, timing: &mut Timing, process: ObjId) {
        for core in 0..self.scheduler.cores.len() {
            let running = self.thread_on(core);
            let mut threads = self.threads_of(process);
            threads.retain(|id| self.get::<Thread>(*id).is_some_and(|thread| thread.core == core));
            // `false` comes first, and the sort is stable.
            threads.sort_by_key(|id| Some(*id) == running);
            for id in threads {
                let thread = self.get::<Thread>(id).filter(|_| Some(id) != running);
                if let Some(thread) = thread
                    && !matches!(thread.status, ThreadStatus::WaitAny | ThreadStatus::WaitAll)
                {
                    log::warn!("Terminating non-waiting thread {}", thread.id);
                }
                self.exit_thread(timing, id);
            }
        }
    }

    /// `svcSetThreadPriority`. Mutexes that the thread holds may still give it a better one, and those it waits for
    /// pass its new one on.
    pub fn set_priority(&mut self, thread: ObjId, priority: u32) {
        assert!(priority <= LOWEST_PRIORITY);
        let Some(changed) = self.get_mut::<Thread>(thread) else { return };
        changed.nominal_priority = priority;
        self.update_thread_priority(thread);
        let pending = self.get::<Thread>(thread).map(|thread| thread.pending_mutexes.clone());
        pending.unwrap_or_default().into_iter().for_each(|mutex| self.update_mutex_priority(mutex));
        self.reschedule = true;
    }
    /// The best of its own priority and those of the mutexes it holds.
    pub(super) fn update_thread_priority(&mut self, id: ObjId) {
        let Some(thread) = self.get::<Thread>(id) else { return };
        let held = thread.held_mutexes.iter().filter_map(|mutex| Some(self.get::<super::Mutex>(*mutex)?.priority));
        let best = held.fold(thread.nominal_priority, u32::min);
        self.boost_priority(id, best);
    }
    fn boost_priority(&mut self, id: ObjId, priority: u32) {
        let Some(thread) = self.get_mut::<Thread>(id) else { return };
        let before = std::mem::replace(&mut thread.priority, priority);
        let core = thread.core;
        if thread.status == ThreadStatus::Ready {
            // To the end of the queue, even if it is the same one.
            let ready = &mut self.scheduler.cores[core].ready;
            ready.remove(before, id);
            ready.push_back(priority, id);
        }
    }

    /// Keeps the threads of a process from being scheduled for `reason`, or lets them again. `only` names threads by
    /// id; empty means all. If anything changed, every core has to reschedule (`Kernel::reschedule`).
    pub fn set_unscheduled(&mut self, process: ObjId, reason: u8, on: bool, only: &[u32]) {
        for id in self.threads_of(process) {
            let named = self.get::<Thread>(id).is_some_and(|thread| only.is_empty() || only.contains(&thread.id));
            if named && self.set_thread_unscheduled(id, reason, on) {
                self.reschedule = true;
            }
        }
    }
    /// The same for one thread. Returns whether that changed anything.
    pub fn set_thread_unscheduled(&mut self, thread: ObjId, reason: u8, on: bool) -> bool {
        let Some(thread) = self.get_mut::<Thread>(thread) else { return false };
        let before = thread.unscheduled;
        thread.unscheduled = if on { before | reason } else { before & !reason };
        thread.unscheduled != before
    }
}

/// The scheduler.
impl Kernel {
    /// The core whose turn it is.
    pub fn running_core(&self) -> usize {
        self.scheduler.current
    }
    /// `SetRunningCPU`: gives `core` its turn, before its events and before its slice.
    pub fn set_running_core(&mut self, timing: &mut Timing, core: usize) {
        assert!(core < self.scheduler.cores.len());
        self.scheduler.current = core;
        timing.set_current_core(core);
    }
    /// Process whose memory `core` shows. The run loop gives the core that page table.
    pub fn process_on(&self, core: usize) -> Option<ObjId> {
        self.scheduler.cores[core].process.as_ref().map(KRef::id)
    }
    /// `SetCurrentProcess`: before the first thread of a program runs.
    pub fn set_process_on(&mut self, core: usize, process: KRef) {
        self.scheduler.cores[core].process = Some(process);
    }

    /// Picks the thread that `core` runs next: saves the registers of the last one, loads the new one's.
    /// `None` if there is none to run; otherwise whether it is another thread than before, so that the run loop asks
    /// [`Kernel::process_on`] whether the core needs another page table.
    ///
    /// After every call the run loop clears the exclusive reservation of `core`, also for the same thread. On the
    /// console taking and leaving an exception does that. Without it the `strex` of a thread that was preempted after
    /// its `ldrex` could succeed by mistake, and locks of the game break.
    pub fn reschedule(&mut self, timing: &mut Timing, core: usize, state: &mut CpuState) -> Option<bool> {
        let previous = self.thread_on(core);
        let next = self.pick_next(core);
        let now = timing.ticks_of(core);
        let mut left_process = None;
        if let Some(id) = previous
            && let Some(thread) = self.get_mut::<Thread>(id)
        {
            thread.last_running_ticks = now;
            if next == previous && thread.status == ThreadStatus::Running {
                // The same one goes on. This is by far the most common case, and saving and loading all registers for
                // it cost time.
                self.cancel_wakeup(timing, id);
                return Some(false);
            }
            thread.context = state.ctx;
            left_process = Some(thread.owner);
            let (status, priority, thread_id) = (thread.status, thread.priority, thread.id);
            if status == ThreadStatus::Running {
                // It did not give up the core: an event came, or its turn is over.
                thread.status = ThreadStatus::Ready;
                self.scheduler.cores[core].ready.push_front(priority, id);
            } else if status != ThreadStatus::WaitIpc
                && let Some(waits) = self.scheduler.on_thread_waits
            {
                // The wait for a service does not count: that is emulated in no time.
                waits(thread_id);
            }
        }
        let Some(id) = next else {
            // The process stays: it did not change, its threads only pause.
            self.scheduler.cores[core].running = None;
            return None;
        };
        self.cancel_wakeup(timing, id);
        let running = self.strong(id);
        let thread = self.get_mut::<Thread>(id)?;
        debug_assert_eq!(thread.status, ThreadStatus::Ready);
        thread.status = ThreadStatus::Running;
        state.ctx = thread.context;
        state.tls = thread.tls.0;
        let owner = thread.owner;
        self.scheduler.cores[core].running = running;
        if left_process != Some(owner)
            && let Some(process) = self.strong(owner)
        {
            self.set_process_on(core, process);
        }
        Some(next != previous)
    }

    /// `PopNextReadyThread`. A thread that is returned is out of the queue, or the one that runs and goes on.
    fn pick_next(&mut self, core: usize) -> Option<ObjId> {
        let running = self.thread_on(core);
        loop {
            let current = running.and_then(|id| self.get::<Thread>(id));
            let current = current.filter(|thread| thread.status == ThreadStatus::Running && thread.unscheduled == 0);
            // Only a better priority takes the core from it.
            let than = current.map(|thread| thread.priority);
            let mut skipped = Vec::new();
            let next = loop {
                match self.scheduler.cores[core].ready.pop(than) {
                    None => break than.and(running),
                    Some((_, id)) if self.get::<Thread>(id).is_some_and(|thread| thread.unscheduled == 0) => {
                        break Some(id);
                    }
                    Some(held_back) => skipped.push(held_back),
                }
            };
            for (priority, id) in skipped.into_iter().rev() {
                self.scheduler.cores[core].ready.push_front(priority, id);
            }
            // One that has to wait for its turn sleeps now, so look for the next.
            if core == 1 && next.is_some_and(|id| self.has_to_wait_for_turn(id)) {
                continue;
            }
            return next;
        }
    }
}

/// The share of the application in core 1.
impl Kernel {
    pub fn set_core1_mode(&mut self, timing: &mut Timing, mode: Core1Mode) {
        // End of the old limiter.
        if self.scheduler.limiter().ready {
            let limiter = self.scheduler.limiter();
            limiter.ready = false;
            limiter.active = false;
            timing.unschedule(self.scheduler.limiter_id(), 0);
            self.wake_for_turn();
        }
        self.scheduler.core1_mode = mode;
        if mode == Core1Mode::Single {
            log::warn!("Core 1 schedule mode \"Single\" works like \"Multi\"");
        }
        let limiter = self.scheduler.limiter();
        limiter.ready = true;
        limiter.active = false;
        // The first change gives the turn to the modules.
        limiter.modules_turn = false;
        limiter.app_percent = cpu_time::PREEMPTION_DISABLED;
    }
    /// After the application's `CpuTime` was set (`pm:app`).
    pub fn update_core1_app_limit(&mut self, timing: &mut Timing) {
        let limit = self.limit(LimitCategory::Application).and_then(|limit| self.get::<ResourceLimit>(limit));
        let percent = limit.map_or(cpu_time::PREEMPTION_DISABLED, |l| l.current[LimitType::CpuTime as usize]);
        let event = self.scheduler.limiter_id();
        let limiter = self.scheduler.limiter();
        if !limiter.ready || percent >= 90 {
            return;
        }
        limiter.app_percent = percent;
        limiter.active = percent != cpu_time::PREEMPTION_DISABLED;
        // Also if it goes on: the next turn may end sooner with the new value.
        let active = limiter.active;
        timing.unschedule(event, 0);
        if active {
            self.change_turn(timing, 0);
        } else {
            self.wake_for_turn();
        }
    }
    pub(super) fn limiter_event(&mut self, timing: &mut Timing, late: i64) {
        self.wake_for_turn();
        self.change_turn(timing, late);
    }
    fn change_turn(&mut self, timing: &mut Timing, late: i64) {
        let event = self.scheduler.limiter_id();
        let limiter = self.scheduler.limiter();
        limiter.modules_turn = !limiter.modules_turn;
        let whole = ns_to_cycles(TURN_NS);
        let app = (whole as f32 * (limiter.app_percent as f32 / 100.0)) as i64;
        let mut turn = if limiter.modules_turn { whole - app } else { app };
        if turn > late {
            turn -= late;
        }
        timing.schedule(turn, event, 0, Some(1));
    }
    /// Puts the thread to sleep if it is not the turn of its kind.
    ///
    /// The console knows this by a `KPreemptionTimer`, and the kind by the value of the limit. This is close enough.
    fn has_to_wait_for_turn(&mut self, id: ObjId) -> bool {
        let limiter = self.scheduler.limiter();
        if !limiter.ready || !limiter.active {
            return false;
        }
        let other_turn = if limiter.modules_turn { LimitCategory::Application } else { LimitCategory::Other };
        let Some(thread) = self.get::<Thread>(id) else { return false };
        let limit = self.limit(thread.limit_category).and_then(|limit| self.get::<ResourceLimit>(limit));
        let exempt = limit.is_some_and(|l| l.max[LimitType::CpuTime as usize] == cpu_time::PREEMPTION_EXEMPTED);
        if exempt || thread.limit_category != other_turn {
            return false;
        }
        let thread_id = thread.id;
        if let Some(thread) = self.get_mut::<Thread>(id) {
            thread.status = ThreadStatus::WaitSleep;
        }
        self.scheduler.limiter().sleeping.push_back(thread_id);
        true
    }
    fn wake_for_turn(&mut self) {
        for thread_id in std::mem::take(&mut self.scheduler.limiter().sleeping) {
            let sleeper = self.scheduler.cores[1].threads.iter().map(KRef::id).find(|id| {
                self.get::<Thread>(*id)
                    .is_some_and(|thread| thread.id == thread_id && thread.status == ThreadStatus::WaitSleep)
            });
            if let Some(id) = sleeper {
                self.ready_thread(id);
            }
        }
    }
}
