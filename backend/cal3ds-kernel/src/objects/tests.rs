// SPDX-License-Identifier: GPL-3.0-or-later
//! The C++ has no tests of these files. Processes come with a later unit, so the threads here have none, and what
//! needs one (`create_thread`, handles by process) is tested at the part below it.

use super::*;
use crate::errors::*;
use crate::ipc::ServerPort;
use crate::timing::{Due, MAX_SLICE, ms_to_cycles, ns_to_cycles};
use cal3ds_api::regions::FCRAM_PADDR;
use cal3ds_api::{CpuState, ResultCode, State, StateError, StateMode, StateReader, StateWriter, ThreadContext, VAddr};
use cal3ds_mem::PageTable;

struct Rig {
    k: Kernel,
    t: Timing,
    cpu: Vec<CpuState>,
}

impl Rig {
    fn new() -> Self {
        let mut rig = Self {
            k: Kernel::new(GuestMemory::new(false).unwrap(), 2),
            t: Timing::new(2, 100, 1_000_000),
            cpu: vec![CpuState::default(); 2],
        };
        let events = threads::Events::register(2, |name, _| rig.t.register(name));
        rig.k.scheduler.events = Some(events);
        rig.k.init_resource_limits();
        rig
    }
    fn thread_in(&mut self, core: usize, priority: u32, category: LimitCategory) -> ObjId {
        let new = NewThread {
            name: "test".into(),
            entry: VAddr(0x10_0000),
            priority,
            arg: 7,
            processor: core as i32,
            stack_top: VAddr(0x1000_0000),
            owner: ObjId::default(),
            ready: true,
        };
        let tls = VAddr(0x1FF8_2000 + 0x200 * self.k.scheduler.next_thread_id);
        self.k.add_thread(&self.t, new, core, category, tls).id()
    }
    fn thread(&mut self, priority: u32) -> ObjId {
        self.thread_in(0, priority, LimitCategory::Application)
    }
    fn get(&self, id: ObjId) -> &Thread {
        self.k.get(id).unwrap()
    }
    fn status(&self, id: ObjId) -> ThreadStatus {
        self.get(id).status
    }
    fn switch(&mut self, core: usize) -> Option<ObjId> {
        self.k.set_running_core(&mut self.t, core);
        self.k.reschedule(&mut self.t, core, &mut self.cpu[core]);
        self.k.thread_on(core)
    }
    fn wait(&mut self, thread: ObjId, objects: &[&KRef], status: ThreadStatus, action: WakeAction, ns: i64) {
        let objects = objects.iter().map(|object| (*object).clone()).collect();
        self.k.wait_on(&mut self.t, thread, objects, status, action, ns);
    }
    /// Makes a thread that waits for the object.
    fn waiter(&mut self, priority: u32, object: &KRef) -> ObjId {
        let thread = self.thread(priority);
        self.k.scheduler.cores[0].ready.remove(priority, thread);
        self.wait(thread, &[object], ThreadStatus::WaitAny, WakeAction::WaitOne, -1);
        thread
    }
    fn signal(&mut self, event: &KRef) {
        self.k.signal(&mut self.t, event.id());
    }
    fn events(&mut self, core: usize) {
        while let Some(Due { event, user, late }) = self.t.pop_due(core) {
            let events = self.k.scheduler.events();
            if events.wakeup.contains(&event) {
                self.k.wakeup_event(&mut self.t, user);
            } else if events.timer == event {
                self.k.timer_event(&mut self.t, user, late);
            } else {
                assert!(events.limiter.contains(&event));
                self.k.limiter_event(&mut self.t, late);
            }
        }
    }
    /// Lets time pass on `core` and runs what is due, each event `late` cycles after its time.
    fn pass(&mut self, core: usize, cycles: i64, late: i64) {
        self.k.set_running_core(&mut self.t, core);
        let end = self.t.ticks_of(core) + cycles;
        self.events(core);
        while self.t.ticks_of(core) < end {
            self.t.begin_slice(core, MAX_SLICE.min(end - self.t.ticks_of(core)));
            self.t.add_instructions((self.t.downcount() + late) as u64);
            self.events(core);
        }
    }
    fn save(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut w = StateWriter::new(&mut out, StateMode::SaveState);
        self.k.save(&mut w);
        self.t.save(&mut w);
        out
    }
    fn load(&mut self, state: &[u8]) -> Result<(), StateError> {
        let mut r = StateReader::new(state, StateMode::SaveState);
        self.k.load(&mut r)?;
        self.t.load(&mut r)?;
        self.k.after_load(&mut self.t);
        Ok(())
    }
    /// What has to be true at any time between two calls.
    fn check(&self) {
        for (core, queue) in self.k.scheduler.cores.iter().enumerate() {
            let ready: Vec<_> = queue.ready.iter().collect();
            for (id, thread) in self.k.threads().filter(|(_, thread)| thread.core == core) {
                let places = ready.iter().filter(|(_, other)| *other == id).count();
                assert_eq!(places, usize::from(thread.status == ThreadStatus::Ready), "{:?}", thread.status);
                assert_eq!(thread.status == ThreadStatus::Running, self.k.thread_on(core) == Some(id));
            }
            assert!(ready.iter().all(|(priority, id)| self.get(*id).priority == *priority));
        }
        for (id, thread) in self.k.threads() {
            let waits = matches!(thread.status, ThreadStatus::WaitAny | ThreadStatus::WaitAll);
            assert_eq!(waits, !thread.wait_objects.is_empty());
            let held = thread.held_mutexes.iter().map(|mutex| self.k.get::<Mutex>(*mutex).unwrap());
            let best = held.inspect(|mutex| assert_eq!(mutex.holder, Some(id))).map(|mutex| mutex.priority).min();
            assert_eq!(thread.priority, best.unwrap_or(LOWEST_PRIORITY).min(thread.nominal_priority));
        }
    }
}

fn reference(index: u32) -> KRef {
    KRef::new(ObjId { index, generation: 1 })
}

#[test]
fn a_handle_has_slot_and_generation() {
    let mut table = HandleTable::new(MAX_HANDLES);
    let handles: Vec<_> = (0..3).map(|i| table.create(reference(i)).unwrap()).collect();
    assert_eq!(handles, [0x0001, 0x8002, 0x1_0003]);
    assert_eq!(table.get(0x8002), Some(&reference(1)));
    assert_eq!([0, 0x8001, 0x1_8004, 0x2_0000].map(|handle| table.get(handle)), [None; 4]);

    let epoch = table.epoch();
    assert_eq!(table.close(0x0001), Ok(()));
    assert_eq!(table.close(0x8002), Ok(()));
    assert!(table.epoch() > epoch);
    assert_eq!(table.close(0x8002), Err(INVALID_HANDLE));
    // The slot that was freed last goes first, and the old handle does not name what is in it now.
    assert_eq!(table.create(reference(5)), Ok(0x8004));
    assert_eq!(table.create(reference(6)), Ok(0x0005));
    assert_eq!(table.create(reference(7)), Ok(0x1_8006));
    assert_eq!(table.get(0x8002), None);
    assert_eq!(table.iter().map(|(handle, _)| handle).collect::<Vec<_>>(), [0x0005, 0x8004, 0x1_0003, 0x1_8006]);
}

#[test]
fn handle_generations_skip_0_and_the_table_fills_up() {
    let mut table = HandleTable::new(MAX_HANDLES);
    for expected in (1..0x8000).chain([1, 2]) {
        let handle = table.create(reference(0)).unwrap();
        assert_eq!(handle, expected);
        table.close(handle).unwrap();
    }
    for _ in 0..MAX_HANDLES {
        table.create(reference(0)).unwrap();
    }
    assert_eq!(table.create(reference(0)), Err(OUT_OF_HANDLES));
    assert_eq!(OUT_OF_HANDLES, ResultCode(0xD860_0413));
    table.clear();
    assert_eq!(table.iter().count(), 0);
    assert_eq!(table.create(reference(0)).unwrap() >> 15, 0);
}

#[test]
fn handle_table_state() {
    let mut table = HandleTable::new(MAX_HANDLES);
    let handles: Vec<_> = (0..4).map(|i| table.create(reference(i)).unwrap()).collect();
    table.close(handles[1]).unwrap();
    let mut out = Vec::new();
    table.save(&mut StateWriter::new(&mut out, StateMode::RunAhead));
    let mut loaded = HandleTable::new(0);
    let mut r = StateReader::new(&out, StateMode::RunAhead);
    r.set_objects((0..4).map(|i| Some(reference(i))).collect());
    loaded.load(&mut r).unwrap();
    assert_eq!(loaded.iter().collect::<Vec<_>>(), table.iter().collect::<Vec<_>>());
    assert_ne!(loaded.epoch(), table.epoch());
    for i in 0..3 {
        assert_eq!(loaded.create(reference(i)), table.create(reference(i)));
    }
}

#[test]
fn objects_are_freed_once_nobody_refers_to_them() {
    let mut rig = Rig::new();
    let limit = rig.k.limit(LimitCategory::Application).unwrap();
    let event = rig.k.create_event(Reset::Sticky, "e");
    let id = event.id();
    assert!(rig.k.reserve(limit, LimitType::Event, 1));
    rig.k.get_mut::<Event>(id).unwrap().limit = rig.k.strong(limit);
    assert!(rig.k.get::<Mutex>(id).is_none());
    assert!(rig.k.collect(&mut rig.t).is_empty());
    assert!(rig.k.object(id).is_some());
    drop(event);
    rig.k.collect(&mut rig.t);
    assert!(rig.k.object(id).is_none());
    assert_eq!(rig.k.get::<ResourceLimit>(limit).unwrap().current[LimitType::Event as usize], 0);

    let next = rig.k.create_mutex(None, "m");
    assert_eq!(next.id(), ObjId { index: id.index, generation: id.generation + 1 });
    assert!(rig.k.object(id).is_none());
    assert!(rig.k.object(ObjId::default()).is_none());
}

#[test]
fn shared_memory_made_from_a_process_stays_with_the_process() {
    // Given back to the region here, the same pages would be free twice once the process ends.
    let mut rig = Rig::new();
    let region = &mut rig.k.memory.regions[0];
    (region.base, region.size, region.used) = (PAddr(FCRAM_PADDR), 0x10_0000, 0x2000);
    let block = rig.k.insert(SharedMemory {
        owner: Some(ObjId { index: 99, generation: 1 }),
        base: VAddr(0x0800_0000),
        size: 0x1000,
        blocks: vec![(PAddr(FCRAM_PADDR), 0x1000)],
        ..Default::default()
    });
    let id = block.id();
    drop(block);
    rig.k.collect(&mut rig.t);
    assert!(rig.k.object(id).is_none());
    assert_eq!(rig.k.memory.regions[0].used, 0x2000);
}

#[test]
fn events_wake_by_priority_then_arrival() {
    let mut rig = Rig::new();
    let event = rig.k.create_event(Reset::OneShot, "e");
    let waiters = [40, 30, 30, 50].map(|priority| rig.waiter(priority, &event));
    for expected in [1, 2, 0, 3] {
        rig.signal(&event);
        let awake: Vec<_> = (0..4).filter(|i| rig.status(waiters[*i]) == ThreadStatus::Ready).collect();
        assert_eq!(awake, [expected]);
        assert!(!rig.k.get::<Event>(event.id()).unwrap().signalled);
        rig.switch(0);
        rig.k.exit_thread(&mut rig.t, waiters[expected]);
        rig.check();
    }
    rig.signal(&event);
    assert!(rig.k.get::<Event>(event.id()).unwrap().signalled);
    rig.k.clear(event.id());
    assert!(!rig.k.get::<Event>(event.id()).unwrap().signalled);
}

#[test]
fn sticky_and_pulse_events_wake_all() {
    for (reset, stays) in [(Reset::Sticky, true), (Reset::Pulse, false)] {
        let mut rig = Rig::new();
        let event = rig.k.create_event(reset, "e");
        let waiters = [40, 30].map(|priority| rig.waiter(priority, &event));
        rig.signal(&event);
        assert_eq!(waiters.map(|id| rig.status(id)), [ThreadStatus::Ready; 2]);
        assert_eq!(rig.k.get::<Event>(event.id()).unwrap().signalled, stays);
    }
}

#[test]
fn waiting_for_all_takes_all_or_nothing() {
    let mut rig = Rig::new();
    let event = rig.k.create_event(Reset::OneShot, "e");
    let semaphore = rig.k.create_semaphore(0, 5, "s").unwrap();
    let thread = rig.thread(30);
    assert_eq!(rig.switch(0), Some(thread));
    rig.wait(thread, &[&event, &semaphore], ThreadStatus::WaitAll, WakeAction::WaitMany { all: true }, -1);
    assert_eq!(rig.switch(0), None);
    rig.k.get_mut::<Thread>(thread).unwrap().context.r[..2].copy_from_slice(&[9, 9]);
    rig.signal(&event);
    assert_eq!(rig.status(thread), ThreadStatus::WaitAll);
    assert!(rig.k.get::<Event>(event.id()).unwrap().signalled);
    assert_eq!(rig.k.release_semaphore(&mut rig.t, semaphore.id(), 2), Ok(0));
    assert_eq!(rig.status(thread), ThreadStatus::Ready);
    assert!(!rig.k.get::<Event>(event.id()).unwrap().signalled);
    assert_eq!(rig.k.get::<Semaphore>(semaphore.id()).unwrap().available, 1);
    // The result, but no index.
    assert_eq!(rig.get(thread).context.r[..2], [0, 9]);
    assert!(rig.k.get::<Event>(event.id()).unwrap().waiters.is_empty());
}

#[test]
fn waiting_for_all_with_one_object_twice_takes_it_once() {
    let mut rig = Rig::new();
    let event = rig.k.create_event(Reset::OneShot, "e");
    let thread = rig.thread(30);
    rig.switch(0);
    rig.wait(thread, &[&event, &event], ThreadStatus::WaitAll, WakeAction::WaitMany { all: true }, -1);
    rig.signal(&event);
    assert_eq!(rig.status(thread), ThreadStatus::Ready);
    assert!(!rig.k.get::<Event>(event.id()).unwrap().signalled);
}

#[test]
fn the_index_is_that_of_the_last_match() {
    let mut rig = Rig::new();
    let [a, b] = ["a", "b"].map(|name| rig.k.create_event(Reset::OneShot, name));
    let thread = rig.thread(30);
    rig.switch(0);
    rig.wait(thread, &[&a, &b, &a, &b, &a], ThreadStatus::WaitAny, WakeAction::WaitMany { all: false }, -1);
    rig.switch(0);
    assert_eq!(rig.k.get::<Event>(a.id()).unwrap().waiters, [thread]);
    rig.signal(&b);
    assert_eq!(rig.get(thread).context.r[..2], [0, 3]);
    assert!(rig.get(thread).wait_objects.is_empty());
    assert!(rig.k.get::<Event>(a.id()).unwrap().waiters.is_empty());
}

#[test]
fn a_wait_times_out_and_a_wakeup_that_is_not_needed_is_cancelled() {
    let mut rig = Rig::new();
    let event = rig.k.create_event(Reset::OneShot, "e");
    let thread = rig.thread(30);
    rig.switch(0);
    rig.pass(0, 1, 0);
    rig.wait(thread, &[&event], ThreadStatus::WaitAny, WakeAction::WaitOne, 1_000_000);
    rig.switch(0);
    rig.pass(0, ns_to_cycles(1_000_000) - 1, 0);
    assert_eq!(rig.status(thread), ThreadStatus::WaitAny);
    rig.pass(0, 1, 0);
    assert_eq!(rig.status(thread), ThreadStatus::Ready);
    assert_eq!(rig.switch(0), Some(thread));
    assert_eq!(rig.cpu[0].ctx.r[0], TIMEOUT.0);
    assert!(rig.k.get::<Event>(event.id()).unwrap().waiters.is_empty());

    // Signalled before its time. Were the wakeup left, it would end the next wait.
    rig.wait(thread, &[&event], ThreadStatus::WaitAny, WakeAction::WaitOne, 1_000_000);
    rig.switch(0);
    rig.signal(&event);
    assert_eq!(rig.switch(0), Some(thread));
    assert_eq!(rig.cpu[0].ctx.r[0], 0);
    rig.wait(thread, &[&event], ThreadStatus::WaitAny, WakeAction::WaitOne, -1);
    rig.switch(0);
    rig.pass(0, ms_to_cycles(50), 0);
    assert_eq!(rig.status(thread), ThreadStatus::WaitAny);
}

#[test]
fn a_mutex_counts_and_belongs_to_its_thread() {
    let mut rig = Rig::new();
    let [a, b] = [30, 31].map(|priority| rig.thread(priority));
    let mutex = rig.k.create_mutex(Some(a), "m");
    rig.k.acquire(mutex.id(), a);
    assert!(!rig.k.should_wait(mutex.id(), a));
    assert!(rig.k.should_wait(mutex.id(), b));
    let wrong = Err(ResultCode(0xD8E0_041F));
    assert_eq!(rig.k.release_mutex(&mut rig.t, mutex.id(), b), wrong);
    assert_eq!(rig.k.release_mutex(&mut rig.t, mutex.id(), a), Ok(()));
    assert!(rig.k.should_wait(mutex.id(), b));
    assert_eq!(rig.k.release_mutex(&mut rig.t, mutex.id(), a), Ok(()));
    assert!(!rig.k.should_wait(mutex.id(), b));
    assert_eq!(rig.k.release_mutex(&mut rig.t, mutex.id(), a), wrong);
}

#[test]
fn a_mutex_passes_priority_on_to_its_holder() {
    let mut rig = Rig::new();
    let holder = rig.thread(50);
    let first = rig.k.create_mutex(Some(holder), "first");
    let second = rig.k.create_mutex(Some(holder), "second");
    let a = rig.waiter(40, &first);
    assert_eq!(rig.get(holder).priority, 40);
    let b = rig.waiter(20, &second);
    assert_eq!(rig.get(holder).priority, 20);
    rig.check();
    // A waiter that changes its priority takes the holder along.
    rig.k.set_priority(b, 45);
    assert_eq!(rig.get(holder).priority, 40);
    rig.k.set_priority(b, 10);
    assert_eq!((rig.get(holder).priority, rig.get(holder).nominal_priority), (10, 50));

    rig.k.release_mutex(&mut rig.t, second.id(), holder).unwrap();
    assert_eq!(rig.get(holder).priority, 40);
    assert_eq!(rig.k.get::<Mutex>(second.id()).unwrap().holder, Some(b));
    assert_eq!((rig.status(a), rig.status(b)), (ThreadStatus::WaitAny, ThreadStatus::Ready));
    rig.check();

    // The death of a holder hands the mutex on.
    rig.k.exit_thread(&mut rig.t, holder);
    assert_eq!(rig.k.get::<Mutex>(first.id()).unwrap().holder, Some(a));
    assert_eq!(rig.k.get::<Mutex>(first.id()).unwrap().lock_count, 1);
    assert_eq!(rig.status(a), ThreadStatus::Ready);
    rig.check();
}

#[test]
fn priority_goes_one_mutex_far() {
    // As in the C++: a boost of a thread that itself waits is seen by the next holder only when that mutex is looked
    // at again.
    let mut rig = Rig::new();
    let [low, middle] = [50, 40].map(|priority| rig.thread(priority));
    let far = rig.k.create_mutex(Some(low), "far");
    let near = rig.k.create_mutex(Some(middle), "near");
    rig.k.scheduler.cores[0].ready.remove(40, middle);
    rig.wait(middle, &[&far], ThreadStatus::WaitAny, WakeAction::WaitOne, -1);
    rig.waiter(10, &near);
    assert_eq!((rig.get(middle).priority, rig.get(low).priority), (10, 40));
}

#[test]
fn a_held_mutex_outlives_its_handles() {
    let mut rig = Rig::new();
    let holder = rig.thread(50);
    let mutex = rig.k.create_mutex(Some(holder), "m");
    let id = mutex.id();
    drop(mutex);
    rig.k.collect(&mut rig.t);
    assert!(rig.k.object(id).is_some());
    rig.k.exit_thread(&mut rig.t, holder);
    rig.k.collect(&mut rig.t);
    assert!(rig.k.object(id).is_none());
}

#[test]
fn semaphores() {
    let mut rig = Rig::new();
    assert_eq!(rig.k.create_semaphore(3, 2, "s").err(), Some(ResultCode(0xD900_07EE)));
    let semaphore = rig.k.create_semaphore(1, 3, "s").unwrap();
    assert_eq!(rig.k.release_semaphore(&mut rig.t, semaphore.id(), 3), Err(ResultCode(0xD8E0_07FD)));
    assert_eq!(rig.k.release_semaphore(&mut rig.t, semaphore.id(), i32::MAX), Err(OUT_OF_RANGE_KERNEL));
    assert_eq!(rig.k.release_semaphore(&mut rig.t, semaphore.id(), 2), Ok(1));
    let thread = rig.thread(30);
    (0..3).for_each(|_| rig.k.acquire(semaphore.id(), thread));
    assert!(rig.k.should_wait(semaphore.id(), thread));
    let waiters = [40, 40, 30].map(|priority| rig.waiter(priority, &semaphore));
    assert_eq!(rig.k.release_semaphore(&mut rig.t, semaphore.id(), 2), Ok(0));
    use ThreadStatus::{Ready, WaitAny};
    assert_eq!(waiters.map(|id| rig.status(id)), [Ready, WaitAny, Ready]);
    assert_eq!(rig.k.get::<Semaphore>(semaphore.id()).unwrap().available, 0);
}

#[test]
fn timers_fire_and_keep_their_beat() {
    let mut rig = Rig::new();
    let timer = rig.k.create_timer(Reset::Sticky, "t");
    let id = timer.id();
    let fired = |rig: &mut Rig| {
        let fired = rig.k.get::<Timer>(id).unwrap().signalled;
        rig.k.clear(id);
        fired
    };
    let events = |rig: &Rig| {
        rig.t.time_left(rig.k.scheduler.events().timer, u64::from(id.generation) << 32 | u64::from(id.index))
    };
    rig.k.set_timer(&mut rig.t, id, 0, 0);
    assert!(fired(&mut rig));
    assert_eq!(events(&rig), None);

    rig.pass(0, 1, 0);
    rig.k.set_timer(&mut rig.t, id, 1_000_000, 2_000_000);
    assert_eq!(events(&rig), Some(ns_to_cycles(1_000_000)));
    // Set again: only the new times count.
    rig.k.set_timer(&mut rig.t, id, 3_000_000, 2_000_000);
    let start = rig.t.ticks();
    rig.pass(0, ns_to_cycles(3_000_000), 7);
    assert!(fired(&mut rig));
    // It was late, and the next time does not move because of that.
    let next = start + ns_to_cycles(3_000_000) + ns_to_cycles(2_000_000);
    assert_eq!(events(&rig), Some(next - rig.t.ticks()));
    rig.k.cancel_timer(&mut rig.t, id);
    assert_eq!(events(&rig), None);
    assert!(!fired(&mut rig));

    rig.k.set_timer(&mut rig.t, id, 1_000_000, 0);
    drop(timer);
    rig.k.collect(&mut rig.t);
    assert_eq!(events(&rig), None);
}

#[test]
fn timers_reset_like_events_and_a_tiny_interval_does_not_hang() {
    let mut rig = Rig::new();
    let once = rig.k.create_timer(Reset::OneShot, "once");
    let waiters = [30, 31].map(|priority| rig.waiter(priority, &once));
    rig.k.set_timer(&mut rig.t, once.id(), 0, 0);
    assert_eq!(waiters.map(|id| rig.status(id)), [ThreadStatus::Ready, ThreadStatus::WaitAny]);
    assert!(!rig.k.get::<Timer>(once.id()).unwrap().signalled);
    let pulse = rig.k.create_timer(Reset::Pulse, "pulse");
    rig.k.set_timer(&mut rig.t, pulse.id(), 0, 1);
    assert!(!rig.k.get::<Timer>(pulse.id()).unwrap().signalled);
    rig.pass(0, 100, 0);
}

fn arbiter_rig() -> (Rig, AddressSpace, ObjId) {
    let mut rig = Rig::new();
    let space = rig.k.mem.space(&PageTable::new());
    space.map(VAddr(0x10_0000), 0x1000, PAddr(FCRAM_PADDR));
    let arbiter = rig.k.create_arbiter("a");
    // Kept by the list of named ports, which is as good as a handle.
    rig.k.services.named_ports.insert("arbiter".into(), arbiter.clone());
    (rig, space, arbiter.id())
}
use cal3ds_mem::AddressSpace;
const AT: VAddr = VAddr(0x10_0010);

impl Rig {
    fn arbiter_waiter(&mut self, space: &AddressSpace, arbiter: ObjId, priority: u32, at: VAddr) -> ObjId {
        let thread = self.thread(priority);
        self.k.scheduler.cores[0].ready.remove(priority, thread);
        self.k.arbiter_wait(&mut self.t, space, arbiter, thread, at, 1, false, None);
        thread
    }
}

#[test]
fn an_arbiter_wakes_by_priority_at_its_address() {
    let (mut rig, space, arbiter) = arbiter_rig();
    let caller = rig.thread(20);
    let other = rig.arbiter_waiter(&space, arbiter, 10, AT.offset(4));
    let waiters = [40, 30, 30, 50, 60].map(|priority| rig.arbiter_waiter(&space, arbiter, priority, AT));
    rig.k.arbiter_signal(&mut rig.t, arbiter, caller, AT, 0);
    let awake = |rig: &Rig| -> Vec<_> { (0..5).filter(|i| rig.status(waiters[*i]) == ThreadStatus::Ready).collect() };
    assert!(awake(&rig).is_empty());
    rig.k.arbiter_signal(&mut rig.t, arbiter, caller, AT, 1);
    assert_eq!(awake(&rig), [1]);
    rig.k.arbiter_signal(&mut rig.t, arbiter, caller, AT, 2);
    assert_eq!(awake(&rig), [0, 1, 2]);
    rig.k.arbiter_signal(&mut rig.t, arbiter, caller, AT, -1);
    assert_eq!(awake(&rig), [0, 1, 2, 3, 4]);
    assert_eq!(rig.k.get::<AddressArbiter>(arbiter).unwrap().waiters, [other]);
    // More than there are.
    rig.k.arbiter_signal(&mut rig.t, arbiter, caller, AT.offset(4), i32::MAX);
    assert_eq!(rig.status(other), ThreadStatus::Ready);
    rig.check();
}

#[test]
fn an_arbiter_waits_below_the_value_only() {
    let (mut rig, space, arbiter) = arbiter_rig();
    let thread = rig.thread(20);
    rig.switch(0);
    let wait = |rig: &mut Rig, memory: i32, value: i32, decrement: bool, timeout: Option<u64>| {
        space.write(AT, memory);
        rig.k.arbiter_wait(&mut rig.t, &space, arbiter, thread, AT, value, decrement, timeout);
        (rig.status(thread) == ThreadStatus::WaitArbiter, space.read::<i32>(AT))
    };
    assert_eq!(wait(&mut rig, 5, 5, true, None), (false, 5));
    assert_eq!(wait(&mut rig, -3, -2, true, Some(1000)), (true, -4));
    rig.switch(0);
    rig.pass(0, ns_to_cycles(1000) + 1, 0);
    assert!(rig.k.get::<AddressArbiter>(arbiter).unwrap().waiters.is_empty());
    assert_eq!(rig.switch(0), Some(thread));
    // The console would take one away from the lowest value too.
    assert_eq!(wait(&mut rig, i32::MIN, 0, true, None), (true, i32::MAX));
    // A thread that ends leaves the list.
    rig.k.exit_thread(&mut rig.t, thread);
    assert!(rig.k.get::<AddressArbiter>(arbiter).unwrap().waiters.is_empty());
}

#[test]
fn a_signal_for_nobody_costs_a_low_thread_time() {
    let (mut rig, _, arbiter) = arbiter_rig();
    let [low, high] = [49, 48].map(|priority| rig.thread(priority));
    rig.pass(0, 1, 0);
    rig.t.begin_slice(0, 10_000);
    let mut cost = |thread, count| {
        let before = rig.t.ticks();
        rig.k.arbiter_signal(&mut rig.t, arbiter, thread, AT, count);
        rig.t.ticks() - before
    };
    assert_eq!([cost(low, 1), cost(low, -1), cost(low, 0), cost(high, 1)], [1614, 1614, 1614, 0]);
}

#[test]
fn arbitration_types() {
    assert_eq!(ArbitrationType::try_from(4), Ok(ArbitrationType::DecrementAndWaitIfLessThanWithTimeout));
    assert_eq!(ArbitrationType::try_from(5), Err(ResultCode(0xD8E0_93ED)));
}

#[test]
fn a_new_thread_starts_at_its_entry() {
    let mut rig = Rig::new();
    let mut create = |entry| {
        let new = NewThread {
            name: "t".into(),
            entry: VAddr(entry),
            priority: 30,
            arg: 0xABCD,
            processor: 1,
            stack_top: VAddr(0x0FFF_0000),
            owner: ObjId::default(),
            ready: false,
        };
        let id = rig.k.add_thread(&rig.t, new, 1, LimitCategory::Other, VAddr(0x1FF8_2000)).id();
        let thread = rig.k.get::<Thread>(id).unwrap();
        assert_eq!((thread.status, thread.core), (ThreadStatus::Dormant, 1));
        assert_eq!(thread.command_buffer(), VAddr(0x1FF8_2080));
        (thread.id, thread.context)
    };
    let mut expected = ThreadContext { cpsr: 0x10, fpscr: 0x03C0_0000, ..Default::default() };
    expected.r[0] = 0xABCD;
    expected.r[13] = 0x0FFF_0000;
    expected.r[15] = 0x0010_0100;
    assert_eq!(create(0x0010_0100), (1, expected));
    expected.cpsr = 0x30;
    assert_eq!(create(0x0010_0101), (2, expected));
}

#[test]
fn a_thread_loses_its_core_to_a_better_priority_only_and_goes_on_first() {
    let mut rig = Rig::new();
    let [a, b] = [30, 30].map(|priority| rig.thread(priority));
    assert_eq!(rig.switch(0), Some(a));
    assert_eq!(rig.cpu[0].tls, rig.get(a).tls.0);
    // An equal one waits.
    assert_eq!(rig.k.reschedule(&mut rig.t, 0, &mut rig.cpu[0]), Some(false));
    let c = rig.thread(29);
    rig.cpu[0].ctx.r[4] = 44;
    assert_eq!(rig.k.reschedule(&mut rig.t, 0, &mut rig.cpu[0]), Some(true));
    assert_eq!(rig.k.thread_on(0), Some(c));
    assert_eq!((rig.get(a).context.r[4], rig.cpu[0].ctx.r[4]), (44, 0));
    // `a` was interrupted, so it goes on before `b`.
    rig.k.sleep_thread(&mut rig.t, c, ThreadStatus::WaitSleep, None);
    assert_eq!(rig.switch(0), Some(a));
    assert_eq!(rig.cpu[0].ctx.r[4], 44);
    // One that slept goes to the end.
    rig.k.sleep_thread(&mut rig.t, a, ThreadStatus::WaitSleep, None);
    rig.k.resume_thread(&mut rig.t, a, WakeReason::Signal);
    assert_eq!(rig.switch(0), Some(b));
    rig.k.sleep_thread(&mut rig.t, b, ThreadStatus::WaitSleep, None);
    assert_eq!(rig.switch(0), Some(a));
    rig.k.sleep_thread(&mut rig.t, a, ThreadStatus::WaitSleep, None);
    assert_eq!(rig.k.reschedule(&mut rig.t, 0, &mut rig.cpu[0]), None);
    assert_eq!(rig.k.reschedule(&mut rig.t, 0, &mut rig.cpu[0]), None);
    rig.check();
}

#[test]
fn a_thread_that_is_woken_before_the_switch_runs_on() {
    // The C++ takes it out of the queue here and forgets to mark it as running, after which it never runs again.
    let mut rig = Rig::new();
    let a = rig.thread(30);
    rig.switch(0);
    rig.k.sleep_thread(&mut rig.t, a, ThreadStatus::WaitSleep, None);
    rig.k.resume_thread(&mut rig.t, a, WakeReason::Signal);
    for _ in 0..2 {
        assert_eq!(rig.k.reschedule(&mut rig.t, 0, &mut rig.cpu[0]), Some(false));
        assert_eq!(rig.status(a), ThreadStatus::Running);
        rig.check();
    }
}

#[test]
fn threads_that_are_held_back_keep_their_place() {
    let mut rig = Rig::new();
    let threads = [30, 30, 30, 31].map(|priority| rig.thread(priority));
    let owner = ObjId::default();
    let ids = threads.map(|id| rig.get(id).id);
    rig.k.set_unscheduled(owner, unschedule::DEBUGGER, true, &ids[..2]);
    rig.k.set_unscheduled(owner, unschedule::FRONTEND, true, &ids[..1]);
    assert_eq!(rig.switch(0), Some(threads[2]));
    // The one that runs is held back as well.
    rig.k.set_unscheduled(owner, unschedule::DEBUGGER, true, &ids[2..3]);
    assert_eq!(rig.switch(0), Some(threads[3]));
    rig.k.reschedule = false;
    rig.k.set_unscheduled(owner, unschedule::DEBUGGER, false, &[]);
    assert!(rig.k.reschedule);
    assert_eq!(rig.switch(0), Some(threads[2]));
    rig.k.sleep_thread(&mut rig.t, threads[2], ThreadStatus::WaitSleep, None);
    assert_eq!(rig.switch(0), Some(threads[1]));
    rig.k.set_unscheduled(owner, unschedule::DEBUGGER, true, &[]);
    assert_eq!(rig.switch(0), None);
    rig.k.set_unscheduled(owner, unschedule::DEBUGGER | unschedule::FRONTEND, false, &[]);
    assert_eq!(rig.switch(0), Some(threads[1]));
    rig.k.exit_thread(&mut rig.t, threads[1]);
    assert_eq!(rig.switch(0), Some(threads[0]));
    rig.check();
}

#[test]
fn waiting_for_a_thread_ends_with_it() {
    static mut WAITED: u32 = 0;
    let mut rig = Rig::new();
    // SAFETY: only this test touches it, on one thread.
    rig.k.scheduler.on_thread_waits = Some(|id| unsafe { WAITED = id });
    let [a, b] = [30, 31].map(|priority| rig.thread(priority));
    let handle = rig.k.strong(b).unwrap();
    rig.switch(0);
    rig.wait(a, &[&handle], ThreadStatus::WaitAny, WakeAction::WaitOne, -1);
    assert_eq!(rig.switch(0), Some(b));
    assert_eq!(unsafe { WAITED }, rig.get(a).id);
    rig.k.exit_threads_of(&mut rig.t, ObjId { index: 99, generation: 1 });
    assert_eq!(rig.status(b), ThreadStatus::Running);
    rig.k.exit_thread(&mut rig.t, b);
    assert_eq!(rig.status(a), ThreadStatus::Ready);
    // Still the current one until the switch, although the table of threads does not have it.
    assert_eq!((rig.k.current_thread(), rig.k.thread_by_id(2)), (Some(b), None));
    assert_eq!(rig.k.scheduler.deferred, [Deferred::Exited(handle.clone())]);
    rig.k.scheduler.deferred.clear();
    assert_eq!(rig.switch(0), Some(a));
    assert_eq!(rig.cpu[0].ctx.r[0], 0);
    drop(handle);
    rig.k.collect(&mut rig.t);
    assert!(rig.k.object(b).is_none());

    // One that waits for itself.
    let own = rig.k.strong(a).unwrap();
    rig.wait(a, &[&own], ThreadStatus::WaitAny, WakeAction::WaitOne, -1);
    rig.k.exit_threads_of(&mut rig.t, ObjId::default());
    assert_eq!(rig.k.threads().count(), 0);
    assert_eq!(rig.switch(0), None);
}

#[test]
fn an_hle_sleep_ends_in_the_list_of_wakes() {
    let mut rig = Rig::new();
    let event = rig.k.create_event(Reset::OneShot, "HLE Pause Event");
    let [a, b] = [30, 30].map(|priority| rig.thread(priority));
    for (thread, timeout) in [(a, -1), (b, 1000)] {
        assert_eq!(rig.switch(0), Some(thread));
        rig.wait(thread, &[&event], ThreadStatus::WaitHle, WakeAction::Hle, timeout);
    }
    rig.switch(0);
    rig.signal(&event);
    rig.pass(0, 1000, 0);
    assert_eq!(rig.k.wakes, [(a, WakeReason::Signal), (b, WakeReason::Timeout)]);
    rig.k.exit_thread(&mut rig.t, a);
    assert_eq!(rig.k.wakes, [(b, WakeReason::Timeout)]);
}

#[test]
fn core_1_takes_turns() {
    let mut rig = Rig::new();
    let limit = rig.k.limit(LimitCategory::Application).unwrap();
    let app = rig.thread_in(1, 20, LimitCategory::Application);
    let module = rig.thread_in(1, 40, LimitCategory::Other);
    let applet = rig.thread_in(1, 50, LimitCategory::SysApplet);
    let set = |rig: &mut Rig, percent| {
        rig.k.get_mut::<ResourceLimit>(limit).unwrap().current[LimitType::CpuTime as usize] = percent;
        rig.k.update_core1_app_limit(&mut rig.t);
    };
    rig.pass(1, 1, 0);
    rig.k.set_core1_mode(&mut rig.t, Core1Mode::Multi);
    // No share, no turns.
    assert_eq!(rig.switch(1), Some(app));
    let tick = rig.k.scheduler.events().limiter[0];
    assert_eq!(rig.t.time_left(tick, 0), None);

    set(&mut rig, 30);
    let whole = ns_to_cycles(2_000_000);
    assert_eq!(whole, 536_223);
    rig.pass(1, 0, 0);
    assert_eq!(rig.t.time_left(tick, 0), Some(whole - 160_866));
    // The modules begin, although the application has a better priority and is running.
    assert_eq!(rig.switch(1), Some(module));
    assert_eq!(rig.status(app), ThreadStatus::WaitSleep);
    rig.k.sleep_thread(&mut rig.t, module, ThreadStatus::WaitSleep, Some(10));
    assert_eq!(rig.switch(1), Some(applet));
    rig.pass(1, whole - 160_866, 0);
    assert_eq!(rig.t.time_left(tick, 0), Some(160_866));
    assert_eq!(rig.switch(1), Some(app));
    rig.k.sleep_thread(&mut rig.t, app, ThreadStatus::WaitSleep, None);
    assert_eq!(rig.switch(1), Some(applet));
    assert_eq!(rig.status(module), ThreadStatus::WaitSleep);
    rig.pass(1, 160_866, 6);
    assert_eq!(rig.t.time_left(tick, 0), Some(whole - 160_866 - 6));
    assert_eq!(rig.switch(1), Some(module));

    // A value of 90 or more changes nothing; 0 ends the turns.
    set(&mut rig, 90);
    assert_eq!(rig.k.scheduler.limiters[0].app_percent, 30);
    rig.k.resume_thread(&mut rig.t, app, WakeReason::Signal);
    assert_eq!(rig.switch(1), Some(module));
    assert_eq!(rig.status(app), ThreadStatus::WaitSleep);
    set(&mut rig, 0);
    assert_eq!(rig.t.time_left(tick, 0), None);
    assert_eq!(rig.switch(1), Some(app));

    set(&mut rig, 50);
    rig.switch(1);
    rig.k.set_core1_mode(&mut rig.t, Core1Mode::Single);
    assert_eq!(rig.t.time_left(tick, 0), None);
    assert_eq!(rig.switch(1), Some(app));
}

#[test]
fn limits_of_both_consoles() {
    let mut rig = Rig::new();
    let max = |rig: &Rig, category| rig.k.get::<ResourceLimit>(rig.k.limit(category).unwrap()).unwrap().max;
    assert_eq!(max(&rig, LimitCategory::Other)[LimitType::Thread as usize], 0xCA);
    for (region, size) in rig.k.memory.regions.iter_mut().zip([0x07C0_0000, 0x0640_0000, 0x0200_0000]) {
        region.size = size;
    }
    rig.k.init_resource_limits();
    assert_eq!(max(&rig, LimitCategory::Other)[LimitType::Thread as usize], 0xE1);
    assert_eq!(max(&rig, LimitCategory::Application)[LimitType::Commit as usize], 0x07C0_0000);

    // Passing a limit is only logged.
    let limit = rig.k.limit(LimitCategory::Application).unwrap();
    assert!(rig.k.reserve(limit, LimitType::Semaphore, 9));
    rig.k.release(limit, LimitType::Semaphore, 10);
    assert_eq!(rig.k.get::<ResourceLimit>(limit).unwrap().current[LimitType::Semaphore as usize], -1);
    assert_eq!(LimitType::from_raw(9), Some(LimitType::CpuTime));
    assert_eq!(LimitType::from_raw(10), None);
}

#[test]
fn application_share_of_core_1() {
    use Core1Mode::{Multi, Single};
    use limits::app_cpu_time;
    assert_eq!(app_cpu_time(0x0004_0000_0003_3500, 0, 0), (Single, 80, 30));
    assert_eq!(app_cpu_time(0x0004_0000_0003_0400, 0, 0), (Single, 80, 10000));
    assert_eq!(app_cpu_time(0x0004_0000_0011_2233, 0, 0), (Single, 80, 25));
    assert_eq!(app_cpu_time(0x0004_0000_0003_3500, 1, 89), (Multi, 89, 0));
    assert_eq!(app_cpu_time(0x0004_0000_0003_3500, 0, 50), (Single, 50, 0));
}

/// A port with one session: server port, client port, server session, client session.
fn connection(rig: &mut Rig, hle: Option<Target>) -> [KRef; 4] {
    let server_port = rig.k.insert(ServerPort { hle, ..Default::default() });
    let client_port = rig.k.insert(ClientPort {
        server: server_port.id(),
        max_sessions: 1,
        active_sessions: 1,
        ..Default::default()
    });
    let server = rig.k.insert(ServerSession { hle, ..Default::default() });
    let client = rig.k.insert(ClientSession {
        server: Some(server.id()),
        port: Some(client_port.clone()),
        ..Default::default()
    });
    rig.k.get_mut::<ServerSession>(server.id()).unwrap().client = Some(client.id());
    [server_port, client_port, server, client]
}

#[test]
fn a_service_keeps_its_sessions_until_the_client_closes() {
    let mut rig = Rig::new();
    let target = Target { module: crate::ModuleId(3), port: 1, object: 0 };
    let [server_port, client_port, server, client] = connection(&mut rig, Some(target));
    let ids = [&server_port, &server].map(KRef::id);
    drop((server_port, server));
    assert!(rig.k.collect(&mut rig.t).is_empty());
    assert!(ids.iter().all(|id| rig.k.object(*id).is_some()));
    drop(client);
    assert_eq!(rig.k.collect(&mut rig.t), [(target, ids[1])]);
    assert!(rig.k.object(ids[1]).is_none());
    assert_eq!(rig.k.get::<ClientPort>(client_port.id()).unwrap().active_sessions, 0);
    assert!(rig.k.object(ids[0]).is_some());
    drop(client_port);
    rig.k.collect(&mut rig.t);
    assert!(rig.k.object(ids[0]).is_none());
}

#[test]
fn a_server_process_hears_that_its_client_is_gone() {
    let mut rig = Rig::new();
    let [_server_port, client_port, server, client] = connection(&mut rig, None);
    let active = |rig: &Rig| rig.k.get::<ClientPort>(client_port.id()).unwrap().active_sessions;
    let thread = rig.thread(30);
    rig.switch(0);
    assert!(rig.k.should_wait(server.id(), thread));
    rig.wait(thread, &[&server], ThreadStatus::WaitAny, WakeAction::ReplyAndReceive, -1);
    rig.switch(0);
    drop(client);
    assert!(rig.k.collect(&mut rig.t).is_empty());
    assert_eq!(rig.status(thread), ThreadStatus::Ready);
    assert_eq!(rig.get(thread).context.r[..2], [0, 0]);
    // `Machine::run_deferred` finds the session closed then.
    let reference = rig.k.strong(thread).unwrap();
    assert_eq!(rig.k.scheduler.deferred, [Deferred::Receive { session: server.clone(), thread: reference }]);
    rig.k.scheduler.deferred.clear();
    // The connection counts until the server lets go of its end.
    assert_eq!(active(&rig), 1);
    drop(server);
    rig.k.collect(&mut rig.t);
    assert_eq!(active(&rig), 0);

    // The other way round.
    let [_port, client_port, server, client] = connection(&mut rig, None);
    drop(server);
    rig.k.collect(&mut rig.t);
    assert_eq!(rig.k.get::<ClientSession>(client.id()).unwrap().server, None);
    assert_eq!(rig.k.get::<ClientPort>(client_port.id()).unwrap().active_sessions, 0);
    drop(client);
    rig.k.collect(&mut rig.t);
    assert_eq!(rig.k.get::<ClientPort>(client_port.id()).unwrap().active_sessions, 0);
}

#[test]
fn a_session_takes_its_newest_request() {
    let mut rig = Rig::new();
    let [_, _, server, _client] = connection(&mut rig, None);
    let [a, b, receiver] = [30, 31, 32].map(|priority| rig.thread(priority));
    rig.k.get_mut::<ServerSession>(server.id()).unwrap().pending = vec![a, b];
    assert!(!rig.k.should_wait(server.id(), receiver));
    rig.k.acquire(server.id(), receiver);
    let session = rig.k.get::<ServerSession>(server.id()).unwrap();
    assert_eq!((session.handling, &session.pending[..]), (Some(b), &[a][..]));
    // Busy with one, so the next one waits.
    assert!(rig.k.should_wait(server.id(), receiver));
}

/// Same results as a machine that keeps the threads in one sorted list.
#[test]
fn the_ready_queue_agrees_with_a_sorted_list() {
    let mut random = Random(1);
    let mut queue = threads::ReadyQueue::default();
    let mut model: Vec<(u32, ObjId)> = Vec::new();
    for step in 0..20_000 {
        let priority = random.below(8) * 9;
        let id = ObjId { index: step, generation: 1 };
        match random.below(5) {
            0 => {
                queue.push_front(priority, id);
                model.insert(model.iter().position(|(p, _)| *p >= priority).unwrap_or(model.len()), (priority, id));
            }
            1 | 2 => {
                queue.push_back(priority, id);
                model.insert(model.iter().position(|(p, _)| *p > priority).unwrap_or(model.len()), (priority, id));
            }
            3 => {
                let than = (random.below(2) == 0).then_some(priority);
                let best = model.first().is_some_and(|(p, _)| than.is_none_or(|than| *p < than));
                assert_eq!(queue.pop(than), best.then(|| model.remove(0)));
            }
            _ if !model.is_empty() => {
                let (priority, id) = model.remove(random.below(model.len() as u32) as usize);
                queue.remove(priority, id);
            }
            _ => {}
        }
        assert_eq!(queue.is_empty(), model.is_empty());
    }
    assert_eq!(queue.iter().collect::<Vec<_>>(), model);
}

struct Random(u64);
impl Random {
    fn below(&mut self, end: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as u32 % end
    }
}

/// Threads that lock, wait, sleep and end at random. In between the kernel is saved and loaded into another one, which
/// has to go on in the same way.
#[test]
fn random_work_keeps_the_books_and_survives_a_state() {
    for seed in 1..30 {
        let mut random = Random(seed * 7919);
        let mut rig = Rig::new();
        let mut twin = Rig::new();
        let mut objects = vec![
            rig.k.create_event(Reset::OneShot, "one shot"),
            rig.k.create_event(Reset::Sticky, "sticky"),
            rig.k.create_event(Reset::Pulse, "pulse"),
            rig.k.create_timer(Reset::OneShot, "timer"),
            rig.k.create_semaphore(1, 4, "semaphore").unwrap(),
        ];
        (0..3).for_each(|_| objects.push(rig.k.create_mutex(None, "mutex")));
        for object in &objects {
            // So that a state keeps them.
            rig.k.services.services.insert(format!("{:?}", object.id()), object.clone());
        }
        let ids: Vec<ObjId> = objects.iter().map(KRef::id).collect();
        drop(objects);
        for _ in 0..8 {
            let core = random.below(2) as usize;
            rig.thread_in(core, 20 + random.below(6), LimitCategory::Application);
        }
        for step in 0..400 {
            let actions: Vec<u32> = (0..10).map(|_| random.below(1 << 16)).collect();
            random_step(&mut rig, &ids, &actions);
            rig.check();
            if step % 40 == 20 {
                let state = rig.save();
                twin.load(&state).unwrap();
                twin.cpu = rig.cpu.clone();
                assert_eq!(twin.save(), state);
            } else if step > 20 {
                random_step(&mut twin, &ids, &actions);
                assert!(twin.save() == rig.save(), "seed {seed}, step {step}");
            }
        }
    }
}

fn random_step(rig: &mut Rig, ids: &[ObjId], random: &[u32]) {
    let core = random[0] as usize % 2;
    let pick = |n: u32| ids[n as usize % ids.len()];
    rig.pass(core, i64::from(random[1]), i64::from(random[2] % 3));
    let Some(thread) = rig.switch(core) else {
        rig.signal(&rig.k.strong(ids[0]).unwrap());
        return;
    };
    match random[3] % 12 {
        0..5 => {
            let all = random[4].is_multiple_of(2);
            let objects: Vec<_> = (0..1 + random[5] % 3).map(|i| pick(random[6 + i as usize])).collect();
            let free = |rig: &Rig, id: &ObjId| !rig.k.should_wait(*id, thread);
            if all && objects.iter().all(|id| free(rig, id)) {
                // The same object twice may be gone at the second time; the SVC does not look again either.
                objects.iter().for_each(|id| {
                    if free(rig, id) {
                        rig.k.acquire(*id, thread);
                    }
                });
            } else if let (false, Some(id)) = (all, objects.iter().find(|id| free(rig, id))) {
                rig.k.acquire(*id, thread);
            } else {
                let mut objects = objects;
                objects.dedup();
                objects.sort();
                objects.dedup();
                let objects = objects.iter().map(|id| rig.k.strong(*id).unwrap()).collect();
                let status = if all { ThreadStatus::WaitAll } else { ThreadStatus::WaitAny };
                let timeout = if random[9].is_multiple_of(3) { -1 } else { i64::from(random[9]) * 10 };
                rig.k.wait_on(&mut rig.t, thread, objects, status, WakeAction::WaitMany { all }, timeout);
            }
        }
        5..8 => {
            if let Some(mutex) = rig.get(thread).held_mutexes.first().copied() {
                rig.k.release_mutex(&mut rig.t, mutex, thread).unwrap();
            }
        }
        8 => _ = rig.k.release_semaphore(&mut rig.t, ids[4], 1),
        9 => rig.k.set_timer(&mut rig.t, ids[3], i64::from(random[4]) * 10, i64::from(random[5]) * 40),
        10 => rig.k.set_priority(thread, 20 + random[4] % 6),
        _ if rig.k.threads().count() > 4 => rig.k.exit_thread(&mut rig.t, thread),
        _ => rig.k.sleep_thread(&mut rig.t, thread, ThreadStatus::WaitSleep, Some(i64::from(random[4]))),
    }
    rig.signal(&rig.k.strong(ids[random[8] as usize % 3]).unwrap());
    rig.k.scheduler.deferred.clear();
    rig.switch(core);
    rig.k.collect(&mut rig.t);
}

#[test]
fn a_state_has_every_kind_of_object_here_and_a_bad_one_changes_nothing() {
    let mut rig = Rig::new();
    let target = Target { module: crate::ModuleId(3), port: 1, object: 9 };
    let [server_port, client_port, server, client] = connection(&mut rig, Some(target));
    let code =
        rig.k.insert(crate::process::CodeSet { name: "code".into(), memory: vec![1, 2, 3], ..Default::default() });
    let block =
        rig.k.insert(SharedMemory { size: 0x1000, blocks: vec![(PAddr(0x2000_0000), 0x1000)], ..Default::default() });
    let arbiter = rig.k.create_arbiter("arbiter");
    for (name, object) in ["a", "b", "c", "d", "e", "f", "g"].into_iter().zip([
        &server_port,
        &client_port,
        &server,
        &client,
        &code,
        &block,
        &arbiter,
    ]) {
        rig.k.services.named_ports.insert(name.into(), object.clone());
    }
    let thread = rig.thread(30);
    rig.switch(0);
    rig.k.set_running_core(&mut rig.t, 1);
    rig.k.set_running_804mhz(&mut rig.t, true);
    rig.k.scheduler.deferred.push_back(Deferred::Notify(arbiter.clone()));
    rig.k.wakes.push_back((thread, WakeReason::Timeout));
    let state = rig.save();

    let mut other = Rig::new();
    let extra = other.thread(20);
    let before = other.save();
    let mut timing = Vec::new();
    rig.t.save(&mut StateWriter::new(&mut timing, StateMode::SaveState));
    for len in 0..state.len() - timing.len() {
        assert!(other.k.load(&mut StateReader::new(&state[..len], StateMode::SaveState)).is_err());
    }
    assert!(other.save() == before);
    let kernel_events = other.k.scheduler.events().wakeup.clone();
    other.load(&state).unwrap();
    assert!(other.save() == state);
    assert_eq!(other.k.scheduler.events().wakeup, kernel_events);
    assert_eq!((other.k.running_core(), other.t.current_core()), (1, 1));
    assert_eq!(other.t.clock_scale(0), 1.0 / 3.0);
    assert_ne!(other.k.get::<Thread>(extra).map(|thread| thread.priority), Some(20));
    assert_eq!(other.k.get::<crate::process::CodeSet>(code.id()).unwrap().memory, [1, 2, 3]);
    assert_eq!(other.k.get::<ServerSession>(server.id()).unwrap().hle, Some(target));
}

mod machine {
    use super::*;
    use crate::machine::{Machine, MachineParts};
    use crate::perf::PerfStats;
    use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, StereoFrame};
    use cal3ds_api::gpu::*;
    use cal3ds_api::host::{Display, Host, HostEvent, InputState, NativeWindow};
    use cal3ds_api::{KResult, Settings};

    /// GPU, DSP and frontend that do nothing.
    struct Nothing;
    #[rustfmt::skip]
    impl RasterizerHooks for Nothing {
        fn flush(&self, _: PAddr, _: u32) {}
        fn invalidate(&self, _: PAddr, _: u32) {}
        fn flush_and_invalidate(&self, _: PAddr, _: u32) {}
        fn has_pending(&self) -> bool { false }
        fn wait_idle(&self, _: GpuWait) {}
        fn note_access(&self, _: GpuWait) {}
        fn note_game_access(&self, _: PAddr, _: u32, _: bool) {}
        fn read_reg(&self, _: VAddr) -> u32 { 0 }
        fn write_reg(&self, _: VAddr, _: u32) {}
    }
    #[rustfmt::skip]
    impl GpuPort for Nothing {
        fn submit(&self, _: i64, _: &GxCommand) -> KResult { Ok(()) }
        fn set_buffer_swap(&self, _: u32, _: &FramebufferInfo) {}
        fn set_color_fill(&self, _: u32) {}
        fn vblank(&self, _: i64) {}
        fn completes_early(&self) -> bool { false }
        fn take_interrupts(&self, _: &mut Vec<RaisedInterrupt>) {}
        fn switch_disk_resources(&self, _: u64) {}
        fn disk_resources_load_crashed(&self) -> bool { false }
        fn apply_settings(&self, _: &Arc<Settings>, _: u64) {}
        fn reset_heuristics(&self, _: ResetReason) {}
        fn set_window(&self, _: Display, _: Option<NativeWindow>) {}
        fn resize(&self, _: Display, _: u32, _: u32, _: bool) {}
        fn set_visible(&self, _: Display, _: bool) {}
        fn redraw(&self) {}
        fn screenshot(&self) -> Option<Screenshot> { None }
        fn set_free_camera(&self, _: &[f32; 16], _: bool) {}
        fn last_gpu_time(&self) -> Option<u64> { None }
        fn want_gpu_time(&self, _: bool) {}
        fn set_run_ahead_suppressed(&self, _: bool) {}
        fn invalidate_run_ahead_pages(&self, _: &[PAddr]) {}
        fn save(&self, _: &mut StateWriter<'_>) {}
        fn load(&self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
        fn sync_next_vblank(&self, _: i64) {}
    }
    #[rustfmt::skip]
    impl State for Nothing {
        fn save(&self, _: &mut StateWriter<'_>) {}
        fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
    }
    #[rustfmt::skip]
    impl DspPort for Nothing {
        fn load_component(&mut self, _: &[u8]) {}
        fn unload_component(&mut self) {}
        fn recv_ready(&self, _: u32) -> bool { false }
        fn recv(&mut self, _: u32) -> u16 { 0 }
        fn set_semaphore(&mut self, _: u16) {}
        fn pipe_read(&mut self, _: DspPipe, _: usize) -> Vec<u8> { Vec::new() }
        fn pipe_readable(&self, _: DspPipe) -> usize { 0 }
        fn pipe_write(&mut self, _: DspPipe, _: &[u8]) {}
        fn tick(&mut self, _: f64) -> i64 { 0 }
        fn take_events(&mut self, _: &mut Vec<DspEvent>) {}
        fn output_csnd_frame(&mut self, _: &StereoFrame) {}
        fn set_run_ahead(&mut self, _: bool, _: u32) {}
        fn allow_mix_ahead(&mut self, _: bool) {}
        fn set_recording(&mut self, _: Option<cal3ds_api::dsp::Record>) {}
        fn apply_settings(&mut self, _: &Settings) {}
    }
    #[rustfmt::skip]
    impl Host for Nothing {
        fn input(&self) -> InputState { InputState::default() }
        fn event(&self, _: HostEvent) {}
    }

    #[test]
    fn events_notifiers_and_hooks_reach_their_places() {
        let mem = GuestMemory::new(false).unwrap();
        let parts = MachineParts {
            kernel: Kernel::new(mem.clone(), 2),
            mem,
            gpu: Arc::new(Nothing),
            dsp: Box::new(Nothing),
            host: Arc::new(Nothing),
            settings: Arc::default(),
            pacing: Arc::default(),
            dirs: cal3ds_common::files::UserDirs::new(std::path::PathBuf::new()),
        };
        let mut m = Machine::new(parts, Timing::new(2, 100, 0), PerfStats::new(0, Arc::default()));
        m.register_kernel_events();
        m.kernel.init_resource_limits();

        let new = NewThread {
            name: "t".into(),
            entry: VAddr(0x10_0000),
            priority: 30,
            arg: 0,
            processor: 1,
            stack_top: VAddr(0),
            owner: ObjId::default(),
            ready: false,
        };
        let thread = m.kernel.add_thread(&m.timing, new, 1, LimitCategory::Application, VAddr(0));
        m.run_events(1);
        m.kernel.set_running_core(&mut m.timing, 1);
        m.kernel.sleep_thread(&mut m.timing, thread.id(), ThreadStatus::WaitSleep, Some(1000));
        let timer = m.kernel.create_timer(Reset::Sticky, "timer");
        m.kernel.set_timer(&mut m.timing, timer.id(), 1000, 0);
        m.timing.begin_slice(1, 1000);
        m.timing.idle();
        m.run_events(1);
        assert_eq!(m.kernel.get::<Thread>(thread.id()).unwrap().status, ThreadStatus::Ready);
        assert!(m.kernel.get::<Timer>(timer.id()).unwrap().signalled);

        let event = m.kernel.create_event(Reset::OneShot, "DSP_DSP::semaphore_event");
        m.kernel.get_mut::<Event>(event.id()).unwrap().notifier = Some(|m| m.title_id += 1);
        m.hooks.thread_exit.push(|m, _| m.title_id += 100);
        m.signal(event.id());
        m.kernel.exit_thread(&mut m.timing, thread.id());
        assert_eq!(m.title_id, 0);
        m.run_deferred();
        assert_eq!(m.title_id, 101);
        assert_eq!(m.receive_request(ObjId::default(), thread.id()), Err(SESSION_CLOSED));
    }
}
