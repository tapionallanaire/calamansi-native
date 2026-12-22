// SPDX-License-Identifier: GPL-3.0-or-later
//! Waiting, and the objects made for it (`wait_object`, `event`, `mutex`, `semaphore`, `timer`, `address_arbiter`).

use super::threads::{LOWEST_PRIORITY, Thread, ThreadStatus};
use super::{Deferred, Waiters};
use crate::errors::{INVALID_COMBINATION_KERNEL, INVALID_ENUM_VALUE_FND, OUT_OF_RANGE_KERNEL, TIMEOUT};
use crate::ipc::{ServerPort, ServerSession};
use crate::kernel::{KObject, Kernel};
use crate::machine::Machine;
use crate::process::Process;
use crate::timing::{Timing, ns_to_cycles};
use cal3ds_api::{ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, ResultCode, VAddr};
use cal3ds_mem::AddressSpace;

const WRONG_LOCKING_THREAD: ResultCode =
    ResultCode::new(31, ErrorModule::Kernel, ErrorSummary::InvalidArgument, ErrorLevel::Permanent);
const NOT_LOCKED: ResultCode = ResultCode::new(
    ErrorDescription::InvalidResultValue as u32,
    ErrorModule::Kernel,
    ErrorSummary::InvalidState,
    ErrorLevel::Permanent,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reset {
    /// One thread passes, then it is not signalled any more.
    OneShot,
    Sticky,
    /// Wakes who waits at that moment, then it is not signalled any more.
    Pulse,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeReason {
    Signal,
    Timeout,
}

/// What to write to a thread that wakes, instead of the C++ wakeup callback objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeAction {
    /// `svcWaitSynchronization1`: only the result.
    WaitOne,
    /// `svcWaitSynchronizationN`: the result, and the index unless it waited for `all`. The call itself writes the -1
    /// that stays there after a timeout.
    WaitMany { all: bool },
    /// Result and index; the request of the session comes with `Machine::run_deferred`.
    ReplyAndReceive,
    /// The arbiter's timeout result, which the call has written already.
    Arbiter,
    /// `Request` goes on in its module.
    Hle,
}

#[derive(Default)]
pub struct Event {
    pub name: String,
    pub reset: Option<Reset>,
    pub signalled: bool,
    pub waiters: Waiters,
    /// Counted there until the event is freed; `svcCreateEvent` sets it. The other objects have the same.
    pub limit: Option<KRef>,
    /// `SetHLENotifier`: called by `Machine::run_deferred` after each signal. Not in a state: `Module::loaded` sets
    /// it again. (Only the semaphore event of `dsp::DSP` has one.)
    pub notifier: Option<fn(&mut Machine)>,
}
#[derive(Default)]
pub struct Mutex {
    pub name: String,
    pub holder: Option<ObjId>,
    pub lock_count: u32,
    /// Highest priority of the waiters, which the holder inherits.
    pub priority: u32,
    pub waiters: Waiters,
    pub limit: Option<KRef>,
}
#[derive(Default)]
pub struct Semaphore {
    pub name: String,
    pub available: i32,
    pub max: i32,
    pub waiters: Waiters,
    pub limit: Option<KRef>,
}
#[derive(Default)]
pub struct Timer {
    pub name: String,
    pub reset: Option<Reset>,
    pub signalled: bool,
    pub initial_ns: i64,
    pub interval_ns: i64,
    pub waiters: Waiters,
    pub limit: Option<KRef>,
}
#[derive(Default)]
pub struct AddressArbiter {
    pub name: String,
    pub waiters: Waiters,
    pub limit: Option<KRef>,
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
impl TryFrom<u32> for ArbitrationType {
    type Error = ResultCode;

    fn try_from(raw: u32) -> KResult<Self> {
        Ok(match raw {
            0 => Self::Signal,
            1 => Self::WaitIfLessThan,
            2 => Self::DecrementAndWaitIfLessThan,
            3 => Self::WaitIfLessThanWithTimeout,
            4 => Self::DecrementAndWaitIfLessThanWithTimeout,
            _ => {
                log::error!("unknown arbitration type {raw}");
                return Err(INVALID_ENUM_VALUE_FND);
            }
        })
    }
}

/// Event argument of a timer: its id.
fn timer_key(id: ObjId) -> u64 {
    u64::from(id.generation) << 32 | u64::from(id.index)
}

fn waiters_of(object: &KObject) -> Option<&Waiters> {
    Some(match object {
        KObject::Event(event) => &event.waiters,
        KObject::Mutex(mutex) => &mutex.waiters,
        KObject::Semaphore(semaphore) => &semaphore.waiters,
        KObject::Timer(timer) => &timer.waiters,
        KObject::Thread(thread) => &thread.waiters,
        KObject::ServerPort(port) => &port.waiters,
        KObject::ServerSession(session) => &session.waiters,
        _ => return None,
    })
}
fn waiters_of_mut(object: &mut KObject) -> Option<&mut Waiters> {
    Some(match object {
        KObject::Event(event) => &mut event.waiters,
        KObject::Mutex(mutex) => &mut mutex.waiters,
        KObject::Semaphore(semaphore) => &mut semaphore.waiters,
        KObject::Timer(timer) => &mut timer.waiters,
        KObject::Thread(thread) => &mut thread.waiters,
        KObject::ServerPort(port) => &mut port.waiters,
        KObject::ServerSession(session) => &mut session.waiters,
        _ => return None,
    })
}

/// Waiting.
impl Kernel {
    /// Whether `thread` would have to wait for `object`.
    pub fn should_wait(&self, object: ObjId, thread: ObjId) -> bool {
        match self.object(object) {
            Some(KObject::Event(event)) => !event.signalled,
            Some(KObject::Timer(timer)) => !timer.signalled,
            Some(KObject::Semaphore(semaphore)) => semaphore.available <= 0,
            Some(KObject::Mutex(mutex)) => mutex.lock_count > 0 && mutex.holder != Some(thread),
            Some(KObject::Thread(awaited)) => awaited.status != ThreadStatus::Dead,
            Some(KObject::ServerPort(ServerPort { pending, .. })) => pending.is_empty(),
            // A closed session never waits: svcReplyAndReceive returns an error for it.
            Some(KObject::ServerSession(session)) => {
                session.client.is_some() && (session.pending.is_empty() || session.handling.is_some())
            }
            _ => true,
        }
    }
    /// Takes `object`, for which `thread` need not wait.
    pub fn acquire(&mut self, object: ObjId, thread: ObjId) {
        // A game can bring this about: it waits for all of a list that has the same object twice. The C++ stops there.
        if self.should_wait(object, thread) {
            log::error!("Object {object:?} is not available");
            return;
        }
        let priority = self.get::<Thread>(thread).map_or(LOWEST_PRIORITY, |thread| thread.priority);
        match self.objects.get_mut(object) {
            Some(KObject::Event(Event { reset, signalled, .. }) | KObject::Timer(Timer { reset, signalled, .. })) => {
                if *reset == Some(Reset::OneShot) {
                    *signalled = false;
                }
            }
            Some(KObject::Semaphore(semaphore)) => semaphore.available -= 1,
            Some(KObject::Mutex(mutex)) => {
                mutex.lock_count += 1;
                if mutex.lock_count > 1 {
                    return;
                }
                mutex.priority = priority;
                mutex.holder = Some(thread);
                if let Some(thread) = self.get_mut::<Thread>(thread) {
                    thread.held_mutexes.push(object);
                }
                self.update_thread_priority(thread);
                self.reschedule = true;
            }
            Some(KObject::ServerSession(ServerSession { client: Some(_), pending, handling, .. })) => {
                *handling = pending.pop();
            }
            // The rest has nothing to take, nor has a session whose client is gone: it lingers until the server
            // closes its handle.
            _ => {}
        }
    }

    /// Puts `thread` to sleep until one of `objects` is ready, or all with `ThreadStatus::WaitAll`. `on_wake` says
    /// what it finds in its registers then. -1 is no timeout. The caller has seen that it has to wait.
    pub fn wait_on(
        &mut self,
        timing: &mut Timing,
        thread: ObjId,
        objects: Vec<KRef>,
        status: ThreadStatus,
        on_wake: WakeAction,
        timeout_ns: i64,
    ) {
        debug_assert!(matches!(status, ThreadStatus::WaitAny | ThreadStatus::WaitAll | ThreadStatus::WaitHle));
        for object in &objects {
            self.add_waiter(object.id(), thread);
        }
        if let Some(thread) = self.get_mut::<Thread>(thread) {
            thread.wait_objects = objects;
            thread.on_wake = Some(on_wake);
        }
        self.sleep_thread(timing, thread, status, Some(timeout_ns));
    }

    fn add_waiter(&mut self, object: ObjId, thread: ObjId) {
        if let Some(waiters) = self.objects.get_mut(object).and_then(waiters_of_mut)
            && !waiters.contains(&thread)
        {
            waiters.push(thread);
        }
        if self.get::<Mutex>(object).is_some() {
            if let Some(thread) = self.get_mut::<Thread>(thread)
                && !thread.pending_mutexes.contains(&object)
            {
                thread.pending_mutexes.push(object);
            }
            self.update_mutex_priority(object);
        }
    }
    /// More than once for a thread that passed several handles to one object.
    fn remove_waiter(&mut self, object: ObjId, thread: ObjId) {
        if let Some(waiters) = self.objects.get_mut(object).and_then(waiters_of_mut) {
            waiters.retain(|waiter| *waiter != thread);
        }
        if self.get::<Mutex>(object).is_some() {
            if let Some(thread) = self.get_mut::<Thread>(thread) {
                thread.pending_mutexes.retain(|mutex| *mutex != object);
            }
            self.update_mutex_priority(object);
        }
    }

    /// The thread to wake first: the highest priority of those that can go on, and of these the first that came.
    fn best_waiter(&self, object: ObjId) -> Option<ObjId> {
        let mut best = None;
        let mut best_priority = LOWEST_PRIORITY + 1;
        for &id in self.object(object).and_then(waiters_of)? {
            let Some(thread) = self.get::<Thread>(id) else { continue };
            // One that ends while it waits for itself is still on its own list.
            if !matches!(thread.status, ThreadStatus::WaitAny | ThreadStatus::WaitAll | ThreadStatus::WaitHle) {
                continue;
            }
            if thread.priority >= best_priority || self.should_wait(object, id) {
                continue;
            }
            if thread.status == ThreadStatus::WaitAll
                && thread.wait_objects.iter().any(|other| self.should_wait(other.id(), id))
            {
                continue;
            }
            best = Some(id);
            best_priority = thread.priority;
        }
        best
    }
    /// Readies threads that wait for `object` and may go on now.
    pub fn wake_waiters(&mut self, _timing: &mut Timing, object: ObjId) {
        self.wake_all(object);
    }
    pub(super) fn wake_all(&mut self, object: ObjId) {
        while let Some(id) = self.best_waiter(object) {
            let thread = self.get::<Thread>(id).filter(|thread| thread.status == ThreadStatus::WaitAll);
            match thread.map(|thread| thread.wait_objects.clone()) {
                Some(all) => all.iter().for_each(|object| self.acquire(object.id(), id)),
                None => self.acquire(object, id),
            }
            self.end_wait(id, WakeReason::Signal, Some(object));
            self.ready_thread(id);
        }
        let reference = self.strong(object);
        match self.objects.get_mut(object) {
            Some(KObject::Event(event)) => {
                if event.reset == Some(Reset::Pulse) {
                    event.signalled = false;
                }
                if event.notifier.is_some() {
                    self.scheduler.deferred.extend(reference.map(Deferred::Notify));
                }
            }
            Some(KObject::Timer(timer)) if timer.reset == Some(Reset::Pulse) => timer.signalled = false,
            _ => {}
        }
    }

    /// Writes what the thread finds when it wakes, and takes it off every list.
    pub(super) fn end_wait(&mut self, id: ObjId, why: WakeReason, object: Option<ObjId>) {
        let session = object.filter(|object| self.get::<ServerSession>(*object).is_some());
        let (session, reference) = (session.and_then(|session| self.strong(session)), self.strong(id));
        let Some(thread) = self.get_mut::<Thread>(id) else { return };
        // The last place, if one object was passed more than once.
        let index = object.map(|object| {
            thread.wait_objects.iter().rposition(|other| other.id() == object).map_or(u32::MAX, |index| index as u32)
        });
        let result = if why == WakeReason::Timeout { TIMEOUT } else { ResultCode::SUCCESS };
        let action = thread.on_wake.take();
        match action {
            Some(WakeAction::WaitOne | WakeAction::WaitMany { all: true }) => thread.context.r[0] = result.0,
            Some(WakeAction::WaitMany { all: false } | WakeAction::ReplyAndReceive) => {
                thread.context.r[0] = result.0;
                if let Some(index) = index {
                    thread.context.r[1] = index;
                }
            }
            Some(WakeAction::Arbiter | WakeAction::Hle) | None => {}
        }
        let objects = std::mem::take(&mut thread.wait_objects);
        let arbiter = thread.arbiter.take();
        match action {
            Some(WakeAction::Hle) => self.wakes.push_back((id, why)),
            Some(WakeAction::ReplyAndReceive) => {
                if let (Some(session), Some(thread)) = (session, reference) {
                    self.scheduler.deferred.push_back(Deferred::Receive { session, thread });
                }
            }
            _ => {}
        }
        for object in objects {
            self.remove_waiter(object.id(), id);
        }
        if let Some(arbiter) = arbiter.and_then(|arbiter| self.get_mut::<AddressArbiter>(arbiter)) {
            arbiter.waiters.retain(|waiter| *waiter != id);
        }
    }
}

/// Events, mutexes, semaphores, timers.
impl Kernel {
    pub fn create_event(&mut self, reset: Reset, name: &str) -> KRef {
        self.insert(Event { name: name.into(), reset: Some(reset), ..Event::default() })
    }
    /// Signals an event. Services use `Machine::signal`.
    pub fn signal(&mut self, _timing: &mut Timing, event: ObjId) {
        if let Some(event) = self.get_mut::<Event>(event) {
            event.signalled = true;
        }
        self.wake_all(event);
    }
    /// An event or a timer.
    pub fn clear(&mut self, event: ObjId) {
        if let Some(KObject::Event(Event { signalled, .. }) | KObject::Timer(Timer { signalled, .. })) =
            self.objects.get_mut(event)
        {
            *signalled = false;
        }
    }

    pub fn create_mutex(&mut self, locked_by: Option<ObjId>, name: &str) -> KRef {
        let mutex = self.insert(Mutex { name: name.into(), ..Mutex::default() });
        if let Some(thread) = locked_by {
            self.acquire(mutex.id(), thread);
        }
        mutex
    }
    pub fn release_mutex(&mut self, _timing: &mut Timing, mutex: ObjId, thread: ObjId) -> KResult {
        let Some(held) = self.get_mut::<Mutex>(mutex) else { return Err(crate::errors::INVALID_HANDLE) };
        if held.holder != Some(thread) {
            if held.holder.is_some() {
                log::error!("Tried to release mutex '{}' from another thread than its holder", held.name);
            }
            return Err(WRONG_LOCKING_THREAD);
        }
        // Cannot happen with a holder, but the console checks it too.
        held.lock_count = held.lock_count.checked_sub(1).ok_or(NOT_LOCKED)?;
        if held.lock_count == 0 {
            held.holder = None;
            if let Some(thread) = self.get_mut::<Thread>(thread) {
                thread.held_mutexes.retain(|held| *held != mutex);
            }
            self.update_thread_priority(thread);
            self.wake_all(mutex);
            self.reschedule = true;
        }
        Ok(())
    }
    /// Of a thread that ends.
    pub(super) fn release_held_mutexes(&mut self, thread: ObjId) {
        let held = self.get_mut::<Thread>(thread).map(|thread| std::mem::take(&mut thread.held_mutexes));
        for id in held.unwrap_or_default() {
            if let Some(mutex) = self.get_mut::<Mutex>(id) {
                mutex.lock_count = 0;
                mutex.holder = None;
            }
            self.wake_all(id);
        }
    }
    /// Gives a mutex the best priority of those that wait for it, and its holder a part in that.
    pub(super) fn update_mutex_priority(&mut self, id: ObjId) {
        let Some(mutex) = self.get::<Mutex>(id) else { return };
        let Some(holder) = mutex.holder else { return };
        let priorities = mutex.waiters.iter().filter_map(|waiter| Some(self.get::<Thread>(*waiter)?.priority));
        let best = priorities.min().unwrap_or(LOWEST_PRIORITY);
        if best != mutex.priority {
            if let Some(mutex) = self.get_mut::<Mutex>(id) {
                mutex.priority = best;
            }
            self.update_thread_priority(holder);
        }
    }

    pub fn create_semaphore(&mut self, initial: i32, max: i32, name: &str) -> KResult<KRef> {
        if initial > max {
            return Err(INVALID_COMBINATION_KERNEL);
        }
        Ok(self.insert(Semaphore { name: name.into(), available: initial, max, ..Semaphore::default() }))
    }
    /// Returns what was available before.
    pub fn release_semaphore(&mut self, _timing: &mut Timing, semaphore: ObjId, count: i32) -> KResult<i32> {
        let Some(object) = self.get_mut::<Semaphore>(semaphore) else { return Err(crate::errors::INVALID_HANDLE) };
        let before = object.available;
        object.available = before.checked_add(count).filter(|sum| *sum <= object.max).ok_or(OUT_OF_RANGE_KERNEL)?;
        self.wake_all(semaphore);
        Ok(before)
    }

    pub fn create_timer(&mut self, reset: Reset, name: &str) -> KRef {
        self.insert(Timer { name: name.into(), reset: Some(reset), ..Timer::default() })
    }
    /// Fires after `initial_ns`, at once if that is 0, and then every `interval_ns` unless that is 0.
    pub fn set_timer(&mut self, timing: &mut Timing, timer: ObjId, initial_ns: i64, interval_ns: i64) {
        self.cancel_timer(timing, timer);
        let Some(object) = self.get_mut::<Timer>(timer) else { return };
        object.initial_ns = initial_ns;
        object.interval_ns = interval_ns;
        if initial_ns == 0 {
            self.fire_timer(timing, timer, 0);
        } else {
            timing.schedule(ns_to_cycles(initial_ns), self.scheduler.events().timer, timer_key(timer), None);
        }
    }
    pub fn cancel_timer(&mut self, timing: &mut Timing, timer: ObjId) {
        timing.unschedule(self.scheduler.events().timer, timer_key(timer));
    }
    fn fire_timer(&mut self, timing: &mut Timing, id: ObjId, late: i64) {
        let Some(timer) = self.get_mut::<Timer>(id) else {
            log::error!("Callback fired for invalid timer {id:?}");
            return;
        };
        timer.signalled = true;
        let interval = timer.interval_ns;
        self.wake_all(id);
        if interval != 0 {
            // An interval below a cycle would be due again for ever, and the C++ hangs on it.
            let cycles = match ns_to_cycles(interval) {
                0 => 1,
                cycles => cycles,
            };
            timing.schedule(cycles - late, self.scheduler.events().timer, timer_key(id), None);
        }
    }
    pub(super) fn timer_event(&mut self, timing: &mut Timing, key: u64, late: i64) {
        self.fire_timer(timing, ObjId { index: key as u32, generation: (key >> 32) as u32 }, late);
    }
}

/// Address arbiters.
impl Kernel {
    pub fn create_arbiter(&mut self, name: &str) -> KRef {
        self.insert(AddressArbiter { name: name.into(), ..AddressArbiter::default() })
    }
    /// `address` is in the process of `thread`.
    #[allow(clippy::too_many_arguments)]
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
        use ArbitrationType::*;
        let decrement = match kind {
            Signal => {
                self.arbiter_signal(timing, arbiter, thread, address, value);
                return Ok(());
            }
            WaitIfLessThan | WaitIfLessThanWithTimeout => false,
            DecrementAndWaitIfLessThan | DecrementAndWaitIfLessThanWithTimeout => true,
        };
        let timed = matches!(kind, WaitIfLessThanWithTimeout | DecrementAndWaitIfLessThanWithTimeout);
        let process = self.get::<Thread>(thread).and_then(|thread| self.get::<Process>(thread.owner));
        let space = process.map(|process| process.vm.space.clone()).ok_or(crate::errors::INVALID_HANDLE)?;
        self.arbiter_wait(timing, &space, arbiter, thread, address, value, decrement, timed.then_some(timeout_ns));
        // With a timeout the result is always this, even without a wait.
        if timed { Err(TIMEOUT) } else { Ok(()) }
    }

    /// Wakes `count` threads, or all if that is negative.
    pub(super) fn arbiter_signal(
        &mut self,
        timing: &mut Timing,
        arbiter: ObjId,
        thread: ObjId,
        address: VAddr,
        count: i32,
    ) {
        let mut woken = 0;
        while count < 0 || woken < count {
            let Some(arbiter) = self.get::<AddressArbiter>(arbiter) else { break };
            let waiters = arbiter.waiters.iter().filter_map(|id| Some((*id, self.get::<Thread>(*id)?)));
            let here = waiters.filter(|(_, thread)| thread.wait_address == address);
            // All of them wake in the order they came. Otherwise the best priority goes first, and of equal ones the
            // first that came, as in the console's kernel.
            let next = here.min_by_key(|(_, thread)| if count < 0 { 0 } else { thread.priority });
            let Some((id, _)) = next else { break };
            // Its `on_wake` is for the timeout alone; `end_wait` takes it off the list.
            self.end_wait(id, WakeReason::Signal, None);
            self.ready_thread(id);
            woken += 1;
        }
        // Prevents lag from low priority threads that spam svcArbitrateAddress and wake nobody. The tick count is from
        // the official kernel. The priority is one less than there, because the video threads that this is about do
        // not get to its 50.
        if woken == 0 && self.get::<Thread>(thread).is_some_and(|thread| thread.priority >= 49) {
            timing.add_instructions(1614);
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn arbiter_wait(
        &mut self,
        timing: &mut Timing,
        space: &AddressSpace,
        arbiter: ObjId,
        thread: ObjId,
        address: VAddr,
        value: i32,
        decrement: bool,
        timeout_ns: Option<u64>,
    ) {
        let current: i32 = space.read(address);
        if current >= value {
            return;
        }
        if decrement {
            // Only a thread that has to wait changes the value.
            space.write(address, current.wrapping_sub(1));
        }
        if let Some(arbiter) = self.get_mut::<AddressArbiter>(arbiter) {
            arbiter.waiters.push(thread);
        }
        if let Some(thread) = self.get_mut::<Thread>(thread) {
            thread.wait_address = address;
            thread.arbiter = Some(arbiter);
            thread.on_wake = timeout_ns.map(|_| WakeAction::Arbiter);
        }
        self.sleep_thread(timing, thread, ThreadStatus::WaitArbiter, timeout_ns.map(|ns| ns as i64));
    }
}
