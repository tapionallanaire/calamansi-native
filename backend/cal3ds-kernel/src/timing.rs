// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-timing-pacing`: Event scheduler, CPU clock governor, frame limiter and performance statistics.
//!
//! `Core::Timing`: one clock per core and one queue of events per core. Time is in cycles of the
//! 268 MHz clock; a core at 804 MHz counts its instructions faster.
//!
//! The run loop, per core: `Machine::run_events` commits the slice that ran and calls what is due, then
//! `begin_slice` starts the next one. An event that repeats schedules itself again, `period - late` ahead.

use crate::Machine;
use crate::perf::ClockGovernor;
use cal3ds_api::settings::InitTicks;
use cal3ds_api::{Settings, State, StateError, StateMode, StateReader, StateWriter};
use parking_lot::Mutex;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::time::Duration;

/// The console's is 268,111,855.956 Hz.
pub const CLOCK_HZ: u64 = 268_111_856;
/// 268111856 / 4481136: 59.83 Hz.
pub const REFRESH_HZ: f64 = CLOCK_HZ as f64 / 4_481_136.0;
/// Cycles that a core runs at most before the others get their turn. About the interval at which HID reads
/// the pad, the shortest one of an event that is always scheduled. Longer slices are faster, but the cores drift
/// apart, and an event inside the running slice would make them run short slices to meet again.
pub const MAX_SLICE: i64 = (CLOCK_HZ / 234) as i64;
/// Longest time whose product with the clock fits.
const MAX_FACTOR: i64 = i64::MAX / CLOCK_HZ as i64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventId(pub u16);

/// `late` is how far past its time the event runs, in cycles.
pub type EventFn = fn(&mut Machine, user: u64, late: i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    pub event: EventId,
    pub user: u64,
    pub late: i64,
}

/// The product is unsigned, as in the C++. A game sees that: `svcSleepThread` with a negative time other
/// than -1 sleeps for about 68 seconds.
const fn to_cycles(time: i64, per_second: u64) -> i64 {
    (CLOCK_HZ.wrapping_mul(time as u64) / per_second) as i64
}
/// Above 34 billion units only whole seconds count.
fn long_to_cycles(time: i64, per_second: i64) -> i64 {
    let seconds = time / per_second;
    if seconds > MAX_FACTOR {
        log::error!("{seconds} s do not fit into cycles");
        i64::MAX
    } else if time > MAX_FACTOR {
        CLOCK_HZ as i64 * seconds
    } else {
        to_cycles(time, per_second as u64)
    }
}

pub fn ns_to_cycles(ns: i64) -> i64 {
    long_to_cycles(ns, 1_000_000_000)
}
pub fn us_to_cycles(us: i64) -> i64 {
    long_to_cycles(us, 1_000_000)
}
pub const fn ms_to_cycles(ms: i64) -> i64 {
    to_cycles(ms, 1000)
}
/// Exact for every time. The C++ overflows after 34 seconds.
pub fn cycles_to_ns(cycles: i64) -> u64 {
    (cycles as i128 * 1_000_000_000 / CLOCK_HZ as i128) as u64
}
pub fn cycles_to_us(cycles: i64) -> i64 {
    (cycles as i128 * 1_000_000 / CLOCK_HZ as i128) as i64
}

/// Start value for [`Timing::new`]. Not zero: the console ran before the title started, and titles seed their
/// random numbers with it. 32 bits, so that the counter does not overflow.
pub fn initial_ticks(settings: &Settings) -> i64 {
    match settings.init_ticks_type {
        InitTicks::Fixed => settings.init_ticks_override,
        InitTicks::Random => i64::from(std::collections::hash_map::RandomState::new().build_hasher().finish() as u32),
    }
}

/// Sorted by time, then by the order in which they were added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Event {
    time: i64,
    order: u64,
    user: u64,
    id: EventId,
}

/// Events from other threads and other cores, until the core that owns the queue takes them.
struct Inbox {
    /// Time of the core at the start of its slice.
    now: AtomicI64,
    events: Mutex<Vec<Event>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Before the first slice.
    Boundary,
    /// Events are being called. What they schedule does not shorten a slice, as there is none.
    Events,
    /// The slice counts towards the time.
    Slice,
}

struct Timer {
    queue: BinaryHeap<Reverse<Event>>,
    next_order: u64,
    phase: Phase,
    slice: i64,
    downcount: i64,
    executed: i64,
    /// In the current slice.
    idled: i64,
    /// Cycles per instruction.
    scale: f64,
    /// Part of a cycle that instructions have taken and that is not yet counted.
    remainder: f64,
}

impl Timer {
    fn new(base_ticks: i64) -> Self {
        Self {
            queue: BinaryHeap::new(),
            next_order: 0,
            phase: Phase::Boundary,
            slice: MAX_SLICE,
            downcount: MAX_SLICE,
            executed: base_ticks,
            idled: 0,
            scale: 1.0,
            remainder: 0.0,
        }
    }
    fn ticks(&self) -> i64 {
        self.executed + if self.phase == Phase::Slice { self.slice - self.downcount } else { 0 }
    }
    fn push(&mut self, mut event: Event) {
        event.order = self.next_order;
        self.next_order += 1;
        self.queue.push(Reverse(event));
    }
    fn next(&self) -> Option<&Event> {
        self.queue.peek().map(|event| &event.0)
    }
    fn is_due(&self) -> bool {
        self.next().is_some_and(|event| event.time <= self.executed)
    }
    fn start_slice(&mut self, max: i64) {
        self.slice = self.next().map_or(max, |event| max.min(event.time - self.executed));
        self.downcount = self.slice;
    }
    fn shorten_slice(&mut self, cycles: i64) {
        let cycles = cycles.max(0);
        if self.downcount > cycles {
            self.slice -= self.downcount - cycles;
            self.downcount = cycles;
        }
    }
    fn idle(&mut self) {
        self.idled += self.downcount;
        self.downcount = 0;
    }
}

pub struct Timing {
    current: usize,
    timers: Vec<Timer>,
    inboxes: Arc<[Inbox]>,
    names: Vec<&'static str>,
    locked: bool,

    // Not part of a state: the first is a setting, the kernel sets the second again after a load.
    clock_percent: u32,
    multiplier: u32,
    /// What of `multiplier` the title gets at the moment.
    granted: f64,
    granted_logged: f64,
    governor: ClockGovernor,
}

impl Timing {
    /// `base_ticks` is the start value of `svcGetSystemTick`, see [`initial_ticks`].
    pub fn new(cores: usize, clock_percent: u32, base_ticks: i64) -> Self {
        let inbox = || Inbox { now: AtomicI64::new(base_ticks), events: Mutex::default() };
        let mut timing = Self {
            current: 0,
            timers: (0..cores).map(|_| Timer::new(base_ticks)).collect(),
            inboxes: (0..cores).map(|_| inbox()).collect(),
            names: Vec::new(),
            locked: false,
            clock_percent,
            multiplier: 1,
            granted: 1.0,
            granted_logged: 1.0,
            governor: ClockGovernor::default(),
        };
        timing.update_scale();
        timing
    }
    /// Use `Machine::register_event`, which also keeps the function. Names are unique, because a save state
    /// refers to them: a second registration returns the first number.
    pub(crate) fn register(&mut self, name: &'static str) -> EventId {
        let index = self.names.iter().position(|known| *known == name).unwrap_or_else(|| {
            self.names.push(name);
            self.names.len() - 1
        });
        EventId(u16::try_from(index).expect("too many timing events"))
    }
    /// On `core`, or on the current one. Events of equal time run in the order they were scheduled. An event for
    /// another core joins that core's queue at the start of its next slice.
    pub fn schedule(&mut self, cycles: i64, event: EventId, user: u64, core: Option<usize>) {
        if self.locked {
            return;
        }
        let core = core.unwrap_or(self.current);
        let timer = &mut self.timers[core];
        let event = Event { time: timer.ticks().saturating_add(cycles), order: 0, user, id: event };
        if core != self.current {
            self.inboxes[core].events.lock().push(event);
            return;
        }
        if timer.phase == Phase::Slice {
            // It may be due before the end of the slice.
            timer.shorten_slice(cycles);
        }
        timer.push(event);
    }
    /// All entries of `event` with `user`, on every core.
    pub fn unschedule(&mut self, event: EventId, user: u64) {
        self.remove(|e| e.id == event && e.user == user);
    }
    pub fn unschedule_all(&mut self, event: EventId) {
        self.remove(|e| e.id == event);
    }
    /// Also from the inboxes. There the C++ leaves them (a TODO), so that a wakeup which was taken back at once
    /// could still end a later wait.
    fn remove(&mut self, matches: impl Fn(&Event) -> bool) {
        if self.locked {
            return;
        }
        for (timer, inbox) in self.timers.iter_mut().zip(self.inboxes.iter()) {
            timer.queue.retain(|event| !matches(&event.0));
            inbox.events.lock().retain(|event| !matches(event));
        }
    }
    /// While locked, nothing can be scheduled or unscheduled: for a load that first takes down objects which still
    /// have events. `load` does not lock by itself.
    pub fn set_queue_locked(&mut self, locked: bool) {
        self.locked = locked;
    }
    /// Cycles until the first entry of `event` with `user`.
    pub fn time_left(&self, event: EventId, user: u64) -> Option<i64> {
        let left = |(timer, inbox): (&Timer, &Inbox)| {
            let matches = |e: &&Event| e.id == event && e.user == user;
            let inbox = inbox.events.lock();
            let queued = timer.queue.iter().map(|e| &e.0).chain(inbox.iter());
            queued.filter(matches).map(|e| e.time - timer.ticks()).min()
        };
        self.timers.iter().zip(self.inboxes.iter()).filter_map(left).min()
    }

    pub fn current_core(&self) -> usize {
        self.current
    }
    /// The kernel switches to `core` outside of a slice, to pick its next thread.
    pub fn set_current_core(&mut self, core: usize) {
        assert!(core < self.timers.len());
        self.current = core;
    }
    /// Time of the current core.
    pub fn ticks(&self) -> i64 {
        self.ticks_of(self.current)
    }
    pub fn ticks_of(&self, core: usize) -> i64 {
        self.timers[core].ticks()
    }
    /// Time of the core that is furthest ahead.
    pub fn global_ticks(&self) -> i64 {
        self.timers.iter().map(Timer::ticks).max().unwrap_or(0)
    }
    pub fn global_time_us(&self) -> i64 {
        cycles_to_us(self.global_ticks())
    }

    /// Makes `core` the current one and lets it run up to `max` cycles or its next event.
    pub fn begin_slice(&mut self, core: usize, max: i64) {
        self.current = core;
        self.timers[core].start_slice(max);
    }
    /// A slice of a core that has no thread to run. The current core stays. Returns the cycles that passed.
    pub fn idle_slice(&mut self, core: usize, max: i64) -> i64 {
        let timer = &mut self.timers[core];
        let start = timer.ticks();
        timer.start_slice(max);
        timer.idle();
        timer.ticks() - start
    }
    /// Cycles until the next event of `core`, whose due ones have run, or [`MAX_SLICE`] without one. It can
    /// be longer than [`MAX_SLICE`].
    pub fn max_slice(&self, core: usize) -> i64 {
        let timer = &self.timers[core];
        debug_assert!(!timer.is_due());
        timer.next().map_or(MAX_SLICE, |event| event.time - timer.executed)
    }
    /// Cycles left in the slice of the current core. Negative if it ran over.
    pub fn downcount(&self) -> i64 {
        self.timers[self.current].downcount
    }
    /// Instructions left in the slice: the fewest that use all of it up. That is the downcount only at the console's
    /// clock. At three times the clock, a program that was given the downcount came back with two thirds of its
    /// slice left, and went up to an event in a row of ever shorter runs.
    pub fn instructions_left(&self) -> u64 {
        let timer = &self.timers[self.current];
        if timer.downcount <= 0 {
            return 0;
        }
        if timer.scale == 1.0 {
            return timer.downcount as u64;
        }
        let downcount = timer.downcount as f64;
        let mut count = ((downcount - timer.remainder) / timer.scale).ceil() as u64;
        // For the rounding.
        while (count as f64) * timer.scale + timer.remainder < downcount {
            count += 1;
        }
        count
    }
    pub fn add_instructions(&mut self, count: u64) {
        let timer = &mut self.timers[self.current];
        if timer.scale == 1.0 {
            timer.downcount -= count as i64;
            return;
        }
        // What is left of a cycle counts with the next ones. Dropped, a loop of a few instructions would take no time
        // at a fast clock, and one that waits for an event would never see it come.
        let scaled = count as f64 * timer.scale + timer.remainder;
        let whole = scaled.trunc();
        timer.remainder = scaled - whole;
        timer.downcount -= whole as i64;
    }
    /// Cycles that one instruction takes on `core`.
    pub fn clock_scale(&self, core: usize) -> f64 {
        self.timers[core].scale
    }
    /// The core has no thread to run: skip to the end of the slice.
    pub fn idle(&mut self) {
        self.timers[self.current].idle();
    }
    /// Cycles of the slice of `core` that [`idle`](Self::idle) skipped.
    pub fn idle_ticks(&self, core: usize) -> i64 {
        self.timers[core].idled
    }
    /// End the slice after the current instruction.
    pub fn end_slice(&mut self) {
        self.shorten_slice(0);
    }
    /// End the slice of the current core in `cycles` at the latest.
    pub fn shorten_slice(&mut self, cycles: i64) {
        self.timers[self.current].shorten_slice(cycles);
    }
    /// How far the furthest core is ahead of `core`.
    pub fn behind(&self, core: usize) -> i64 {
        self.global_ticks() - self.ticks_of(core)
    }
    /// Name and time of what comes next on `core`, for reports.
    pub fn next_event(&self, core: usize) -> Option<(&'static str, i64)> {
        self.timers[core].next().map(|event| (self.names[event.id.0 as usize], event.time))
    }

    /// Counts what `core` ran and takes in the events from elsewhere. Returns whether one is due.
    fn commit_slice(&mut self, core: usize) -> bool {
        let timer = &mut self.timers[core];
        let inbox = &self.inboxes[core];
        inbox.events.lock().drain(..).for_each(|event| timer.push(event));
        timer.executed += timer.slice - timer.downcount;
        timer.slice = 0;
        timer.downcount = 0;
        timer.idled = 0;
        inbox.now.store(timer.executed, Relaxed);
        timer.is_due()
    }
    /// Next event of `core` whose time has come, removed from the queue. The first call after a slice counts that
    /// slice; the call that returns `None` ends the round. If something is due, `core` becomes the current one.
    pub fn pop_due(&mut self, core: usize) -> Option<Due> {
        let due =
            if self.timers[core].phase == Phase::Events { self.timers[core].is_due() } else { self.commit_slice(core) };
        let timer = &mut self.timers[core];
        if !due {
            timer.phase = Phase::Slice;
            return None;
        }
        timer.phase = Phase::Events;
        self.current = core;
        let Reverse(event) = timer.queue.pop()?;
        Some(Due { event: event.id, user: event.user, late: timer.executed - event.time })
    }

    /// 100 is the console. The New 3DS clock is a factor on top.
    pub fn set_clock_percent(&mut self, percent: u32) {
        self.clock_percent = percent;
        self.update_scale();
    }
    /// The processor of a New 3DS title runs at three times the clock. The console has one clock for all cores.
    ///
    /// The clock is not in the state: the kernel calls this again after a load, which ends any throttling, as the C++
    /// does.
    pub fn set_804mhz(&mut self, on: bool) {
        self.set_processor_multiplier(if on { 3 } else { 1 });
    }
    /// How many times the clock of the Old 3DS the processor has. Timers and `svcGetSystemTick` go on as before; the
    /// instructions take less of their time.
    pub fn set_processor_multiplier(&mut self, multiplier: u32) {
        self.multiplier = multiplier.max(1);
        self.granted = f64::from(self.multiplier);
        self.granted_logged = self.granted;
        self.governor.reset();
        self.update_scale();
    }
    /// Fits the processor clock to what the host can deliver. Once per VBlank, with
    /// [`FrameLimiter::last_interval`](crate::perf::FrameLimiter::last_interval) and the speed that the emulation is
    /// held to (1 is real time, 0 no limit).
    ///
    /// A title gets three times the instructions per VBlank at 804 MHz. One that uses them all whatever it gets (a
    /// thread that never sleeps, as in the opening video of Monster Hunter 4 Ultimate) costs the host three times the
    /// work, and where the host does not have that, everything ran slow: video at half speed, sound stretched.
    /// Such a title gets what the host manages in real time, and all of it again as soon as there is room.
    ///
    /// Down to the Old 3DS clock this goes by `work`, waits included. Below, for every title, by `cpu`, the time the
    /// thread itself ran: a host too slow even for that clock (Cortex-A73 class under Hyrule Warriors Legends) gives
    /// what it manages, down to two fifths. The title then does less per frame, as on a slower console, instead
    /// of running slow with its sound. Waits do not count there, because less work for the title does not make the GPU
    /// faster. Without `cpu` nothing goes below the console's clock.
    pub fn govern_clock(&mut self, emulated: Duration, work: Duration, cpu: Duration, speed_limit: f64) {
        let asked = f64::from(self.multiplier);
        let timers = &self.timers;
        let us = |time: Duration| time.as_micros() as i64;
        let granted = self.governor.step_vblank(
            self.granted,
            asked,
            [us(emulated), us(work), us(cpu)],
            speed_limit,
            false,
            timers.len(),
            |core| (timers[core].ticks() as u64, timers[core].idled as u64),
        );
        if granted == self.granted {
            return;
        }
        self.granted = granted;
        self.update_scale();
        // Said when it has moved by a good part, and when it is back to all that was asked for.
        let moved = (granted - self.granted_logged).abs();
        if moved >= f64::min(0.25, 0.15 * self.granted_logged) || (granted == asked && self.granted_logged != asked) {
            self.granted_logged = granted;
            log::info!(
                "Processor clock: {:.0} MHz of the {:.0} MHz asked for is what the host manages",
                268.0 * granted,
                268.0 * asked
            );
        }
    }
    fn update_scale(&mut self) {
        let scale = 100.0 / (f64::from(self.clock_percent.max(1)) * self.granted);
        self.timers.iter_mut().for_each(|timer| timer.scale = scale);
    }

    /// For the audio thread and workers.
    pub fn remote(&self) -> TimingRemote {
        TimingRemote { inboxes: self.inboxes.clone() }
    }
}

const SECTION: [u8; 4] = *b"TIME";

/// Events by number and time; a save state also has the names, so that a build with other events can read it.
/// The functions are registered again by the new run.
impl State for Timing {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(SECTION, 1, |w| {
            if w.mode() == StateMode::SaveState {
                w.pod(&(self.names.len() as u32));
                self.names.iter().for_each(|name| w.text(name));
            }
            w.pod(&(self.timers.len() as u32));
            w.pod(&(self.current as u32));
            for (timer, inbox) in self.timers.iter().zip(self.inboxes.iter()) {
                let mut events: Vec<Event> = timer.queue.iter().map(|event| event.0).collect();
                // As if the core had taken them in.
                let mut next_order = timer.next_order;
                for event in inbox.events.lock().iter() {
                    events.push(Event { order: next_order, ..*event });
                    next_order += 1;
                }
                events.sort_unstable();
                w.flag(timer.phase == Phase::Slice);
                w.pod(&next_order);
                w.pod(&[timer.slice, timer.downcount, timer.executed, timer.idled]);
                w.pod(&timer.remainder);
                w.pod(&(events.len() as u32));
                for event in &events {
                    w.pod(&event.time);
                    w.pod(&event.order);
                    w.pod(&event.user);
                    w.pod(&event.id.0);
                }
            }
        });
    }

    /// Leaves everything as it was if it fails.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let (current, timers) = r.section(SECTION, |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            // By number in the state.
            let mut ids: Vec<Option<EventId>> = (0..self.names.len()).map(|i| Some(EventId(i as u16))).collect();
            if r.mode() == StateMode::SaveState {
                ids.clear();
                for _ in 0..r.pod::<u32>()? {
                    let name = r.text()?;
                    let index = self.names.iter().position(|known| *known == name);
                    if index.is_none() {
                        log::error!("Event '{name}' of the state has no callback");
                    }
                    ids.push(index.map(|index| EventId(index as u16)));
                }
            }
            let cores = r.pod::<u32>()? as usize;
            let current = r.pod::<u32>()? as usize;
            if cores != self.timers.len() || current >= cores {
                return Err(StateError::Invalid("another number of cores"));
            }
            let mut timers = Vec::with_capacity(cores);
            for live in &self.timers {
                let phase = if r.flag()? { Phase::Slice } else { Phase::Boundary };
                let next_order = r.pod()?;
                let [slice, downcount, executed, idled] = r.pod()?;
                let remainder = r.pod()?;
                let mut queue = BinaryHeap::new();
                for _ in 0..r.pod::<u32>()? {
                    let (time, order, user) = (r.pod()?, r.pod()?, r.pod()?);
                    let id = ids.get(r.pod::<u16>()? as usize).ok_or(StateError::Invalid("unknown timing event"))?;
                    if let Some(id) = *id {
                        queue.push(Reverse(Event { time, order, user, id }));
                    }
                }
                let scale = live.scale;
                timers.push(Timer { queue, next_order, phase, slice, downcount, executed, idled, scale, remainder });
            }
            Ok((current, timers))
        })?;
        self.current = current;
        self.timers = timers;
        for (timer, inbox) in self.timers.iter().zip(self.inboxes.iter()) {
            inbox.events.lock().clear();
            inbox.now.store(timer.executed, Relaxed);
        }
        // Its counters stood at another time.
        self.governor.reset();
        Ok(())
    }
}

/// Schedules from another thread. The entry joins the queue at the start of the core's next slice.
#[derive(Clone)]
pub struct TimingRemote {
    inboxes: Arc<[Inbox]>,
}

impl TimingRemote {
    /// Such events follow work of the host that takes an unpredictable time, so they need not be exact. They come
    /// after two slices at the earliest: never before the core has seen them.
    pub fn schedule(&self, ns: i64, event: EventId, user: u64, core: usize) {
        let inbox = &self.inboxes[core];
        let cycles = ns_to_cycles(ns).max(MAX_SLICE * 2);
        let time = inbox.now.load(Relaxed).saturating_add(cycles);
        inbox.events.lock().push(Event { time, order: 0, user, id: event });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDS: [u64; 5] = [42, 144, 93, 1026, 0x00FF_FF7F_FFF7_FFFF];

    fn timing(cores: usize) -> (Timing, [EventId; 5]) {
        let mut timing = Timing::new(cores, 100, 1_000_000);
        let events = ["callbackA", "callbackB", "callbackC", "callbackD", "callbackE"].map(|n| timing.register(n));
        (timing, events)
    }
    fn round(timing: &mut Timing) -> Vec<Due> {
        let due = std::iter::from_fn(|| timing.pop_due(0)).collect();
        timing.begin_slice(0, MAX_SLICE);
        due
    }
    /// Runs the slice up, `over` cycles too far, and checks that event `index` alone runs.
    fn advance_and_check(timing: &mut Timing, index: usize, downcount: i64, late: i64) {
        timing.add_instructions((timing.downcount() + late) as u64);
        assert_eq!(round(timing), [Due { event: EventId(index as u16), user: IDS[index], late }]);
        assert_eq!(timing.downcount(), downcount);
    }

    #[test]
    fn basic_order() {
        let (mut t, e) = timing(1);
        round(&mut t);
        for (index, cycles, downcount) in [(0, 1000, 1000), (1, 500, 500), (2, 800, 500), (3, 100, 100), (4, 1200, 100)]
        {
            t.schedule(cycles, e[index], IDS[index], Some(0));
            assert_eq!(t.downcount(), downcount);
        }
        for (index, downcount) in [(3, 400), (1, 300), (2, 200), (0, 200), (4, MAX_SLICE)] {
            advance_and_check(&mut t, index, downcount, 0);
        }
    }

    #[test]
    fn shared_slot() {
        let (mut t, e) = timing(1);
        for index in 0..5 {
            t.schedule(1000, e[index], IDS[index], Some(0));
        }
        assert_eq!(round(&mut t), []);
        assert_eq!(t.downcount(), 1000);
        t.add_instructions(1000);
        assert_eq!(round(&mut t).iter().map(|due| due.user).collect::<Vec<_>>(), IDS);
        assert_eq!(t.downcount(), MAX_SLICE);
    }

    #[test]
    fn predictable_lateness() {
        let (mut t, e) = timing(1);
        round(&mut t);
        t.schedule(100, e[0], IDS[0], Some(0));
        t.schedule(200, e[1], IDS[1], Some(0));
        advance_and_check(&mut t, 0, 90, 10);
        advance_and_check(&mut t, 1, MAX_SLICE, 50);
    }

    #[test]
    fn chain_scheduling() {
        let (mut t, e) = timing(1);
        let again = t.register("callbackReschedule");
        round(&mut t);
        for (event, cycles) in [(e[0], 800), (e[1], 1000), (e[2], 2200), (again, 1000)] {
            t.schedule(cycles, event, 0, Some(0));
        }
        let mut left = 3;
        let mut step = |t: &mut Timing| {
            t.add_instructions(t.downcount() as u64);
            let mut ran = Vec::new();
            while let Some(due) = t.pop_due(0) {
                ran.push(due.event);
                if due.event == again {
                    left -= 1;
                    if left > 0 {
                        t.schedule(1000 - due.late, again, 0, None);
                    }
                }
            }
            t.begin_slice(0, MAX_SLICE);
            (ran, t.downcount())
        };
        assert_eq!(step(&mut t), (vec![e[0]], 200));
        assert_eq!(step(&mut t), (vec![e[1], again], 1000));
        assert_eq!(step(&mut t), (vec![again], 200));
        assert_eq!(step(&mut t), (vec![e[2]], 800));
        assert_eq!(step(&mut t), (vec![again], MAX_SLICE));
    }

    #[test]
    fn advance_partway_and_idle() {
        let (mut t, e) = timing(2);
        assert_eq!(t.pop_due(0), None);
        t.begin_slice(0, 1000);
        t.schedule(500, e[0], 0, Some(0));
        t.add_instructions(300);
        assert_eq!(t.pop_due(0), None);
        assert_eq!(t.max_slice(0), 200);
        t.begin_slice(0, 200);
        t.idle();
        assert_eq!(t.idle_ticks(0), 200);
        assert_eq!(t.pop_due(0), Some(Due { event: e[0], user: 0, late: 0 }));
        assert_eq!(t.idle_ticks(0), 0);
        assert_eq!(t.pop_due(0), None);
    }

    #[test]
    fn events_of_a_callback_run_in_the_same_round_without_a_slice() {
        let (mut t, e) = timing(1);
        t.schedule(0, e[0], 0, None);
        assert_eq!(t.pop_due(0).map(|due| due.event), Some(e[0]));
        t.schedule(0, e[1], 0, None);
        t.schedule(0, e[2], 0, None);
        t.schedule(7, e[3], 0, None);
        t.unschedule_all(e[1]);
        assert_eq!(t.pop_due(0).map(|due| due.event), Some(e[2]));
        assert_eq!(t.pop_due(0), None);
        assert_eq!(t.max_slice(0), 7);
    }

    #[test]
    fn cores_are_apart() {
        let (mut t, e) = timing(2);
        for core in 0..2 {
            assert_eq!(t.pop_due(core), None);
        }
        assert_eq!(t.idle_slice(1, 300), 300);
        assert_eq!(t.current_core(), 0);
        t.begin_slice(0, 1000);
        t.add_instructions(400);
        assert_eq!((t.ticks(), t.ticks_of(1), t.global_ticks()), (1_000_400, 1_000_300, 1_000_400));
        assert_eq!((t.behind(0), t.behind(1)), (0, 100));

        // For another core: waits in its inbox, and can be found and taken back there.
        t.schedule(50, e[0], 1, Some(1));
        t.schedule(50, e[0], 2, Some(1));
        assert_eq!(t.downcount(), 600);
        assert_eq!(t.time_left(e[0], 1), Some(50));
        t.unschedule(e[0], 1);
        assert_eq!(t.time_left(e[0], 1), None);
        assert_eq!(t.pop_due(1), None);
        assert_eq!(t.current_core(), 0);
        assert_eq!(t.next_event(1), Some(("callbackA", 1_000_350)));
        assert_eq!(t.idle_slice(1, MAX_SLICE), 50);
        assert_eq!(t.pop_due(1), Some(Due { event: e[0], user: 2, late: 0 }));
        assert_eq!(t.current_core(), 1);
    }

    #[test]
    fn slice_ends_early() {
        let (mut t, e) = timing(1);
        round(&mut t);
        t.add_instructions(100);
        t.shorten_slice(50);
        t.shorten_slice(80);
        assert_eq!((t.downcount(), t.ticks()), (50, 1_000_100));
        t.schedule(-5, e[0], 0, None);
        assert_eq!((t.downcount(), t.ticks()), (0, 1_000_100));
        assert_eq!(round(&mut t)[0].late, 5);
        t.end_slice();
        assert_eq!(t.instructions_left(), 0);
    }

    #[test]
    fn remote_events_come_after_two_slices() {
        let (mut t, e) = timing(2);
        round(&mut t);
        let remote = t.remote();
        std::thread::spawn(move || {
            remote.schedule(0, EventId(0), 7, 0);
            remote.schedule(1_000_000_000, EventId(1), 8, 0);
        })
        .join()
        .unwrap();
        assert_eq!(t.time_left(e[0], 7), Some(MAX_SLICE * 2));
        assert_eq!(t.time_left(e[1], 8), Some(CLOCK_HZ as i64));
        let mut slices = 0;
        while round(&mut t).is_empty() {
            t.idle();
            slices += 1;
        }
        assert_eq!(slices, 2);
    }

    #[test]
    fn fast_clock_counts_every_instruction() {
        for (percent, multiplier) in [(100, 3), (37, 1), (400, 3), (150, 3), (5, 1)] {
            let mut t = Timing::new(1, percent, 0);
            t.set_processor_multiplier(multiplier);
            assert_eq!(t.pop_due(0), None);
            t.begin_slice(0, MAX_SLICE);
            let rate = f64::from(percent * multiplier) / 100.0;
            for _ in 0..3000 {
                t.add_instructions(1);
            }
            assert!((t.ticks() as f64 - 3000.0 / rate).abs() < 1.01, "{percent}% x{multiplier}: {}", t.ticks());
            // Uses the slice up at once; one less leaves some of it.
            t.add_instructions(t.instructions_left());
            assert!(
                (-t.clock_scale(0).ceil() as i64..=0).contains(&t.downcount()),
                "{percent}% x{multiplier}: {}",
                t.downcount()
            );
            t.begin_slice(0, MAX_SLICE);
            t.add_instructions(t.instructions_left() - 1);
            assert!(t.downcount() > 0);
            t.add_instructions(t.instructions_left());
            assert!(t.downcount() <= 0);
        }
    }

    #[test]
    fn governor_throttles_and_gives_back() {
        let mut t = Timing::new(1, 100, 0);
        t.set_804mhz(true);
        assert_eq!(t.clock_scale(0), 1.0 / 3.0);
        let vblanks = |t: &mut Timing, work: u64, count: usize| {
            for _ in 0..count {
                t.pop_due(0);
                t.begin_slice(0, 4_481_136);
                t.add_instructions(t.instructions_left());
                let work = Duration::from_micros(work);
                t.govern_clock(Duration::from_micros(16_714), work, work, 1.0);
            }
        };
        // The first stretch only takes the counters.
        vblanks(&mut t, 25_000, 19);
        assert_eq!(t.granted, 3.0);
        vblanks(&mut t, 25_000, 1);
        assert!((t.granted - 3.0 * 0.85 * 16_714.0 / 25_000.0).abs() < 1e-9);
        assert_eq!(t.clock_scale(0), 1.0 / t.granted);
        vblanks(&mut t, 5_000, 100);
        assert_eq!(t.granted, 3.0);
        vblanks(&mut t, 60_000, 200);
        assert_eq!(t.granted, 0.4);
        // Without a limit there is nothing to fit to.
        t.govern_clock(Duration::ZERO, Duration::ZERO, Duration::ZERO, 0.0);
        assert_eq!(t.granted, 0.4);
        t.set_804mhz(false);
        assert_eq!(t.clock_scale(0), 1.0);
    }

    #[test]
    fn conversions() {
        assert_eq!(MAX_SLICE, 1_145_777);
        assert_eq!(ms_to_cycles(1000), CLOCK_HZ as i64);
        assert_eq!(ms_to_cycles(1), 268_111);
        assert_eq!(us_to_cycles(1_000_000), CLOCK_HZ as i64);
        assert_eq!(ns_to_cycles(2_000_000), 536_223);
        // Whole seconds above the limit.
        assert_eq!(MAX_FACTOR, 34_401_209_161);
        assert_eq!(ns_to_cycles(34_401_209_161), 9_223_372_036);
        assert_eq!(ns_to_cycles(34_999_999_999), 34 * CLOCK_HZ as i64);
        assert_eq!(us_to_cycles(i64::MAX), i64::MAX);
        assert_eq!(ns_to_cycles(-2), 18_446_744_073);
        assert_eq!(cycles_to_ns(CLOCK_HZ as i64 * 100), 100_000_000_000);
        assert_eq!(cycles_to_us(CLOCK_HZ as i64 * 3_600 * 48), 172_800_000_000);
    }

    #[test]
    fn initial_ticks_follow_the_settings() {
        let fixed = Settings { init_ticks_type: InitTicks::Fixed, init_ticks_override: 77, ..Default::default() };
        assert_eq!(initial_ticks(&fixed), 77);
        let random = Settings::default();
        assert_ne!(initial_ticks(&random), initial_ticks(&random));
        assert!((0..1 << 32).contains(&initial_ticks(&random)));
    }

    fn run_down(t: &mut Timing) -> Vec<(usize, Due, i64)> {
        let mut log = Vec::new();
        for _ in 0..20 {
            for core in 0..2 {
                while let Some(due) = t.pop_due(core) {
                    log.push((core, due, t.ticks()));
                }
                t.begin_slice(core, MAX_SLICE);
                t.add_instructions(1000);
                t.idle();
            }
        }
        log
    }

    #[test]
    fn state_round_trip_in_the_middle_of_a_slice() {
        for mode in [StateMode::SaveState, StateMode::RunAhead] {
            let (mut t, e) = timing(2);
            t.set_processor_multiplier(3);
            for core in 0..2 {
                assert_eq!(t.pop_due(core), None);
            }
            t.begin_slice(1, MAX_SLICE);
            t.add_instructions(1000);
            for index in 0..5 {
                t.schedule(5000, e[index], IDS[index], Some(index % 2));
            }
            let mut saved = Vec::new();
            t.save(&mut StateWriter::new(&mut saved, mode));
            let expected = (t.ticks_of(0), t.ticks_of(1), t.current_core());
            let ran = run_down(&mut t);
            assert_eq!(ran.len(), 5);

            t.schedule(1, e[0], 99, Some(0));
            t.load(&mut StateReader::new(&saved, mode)).unwrap();
            assert_eq!((t.ticks_of(0), t.ticks_of(1), t.current_core()), expected);
            let mut again = Vec::new();
            t.save(&mut StateWriter::new(&mut again, mode));
            assert_eq!(again, saved);
            assert_eq!(run_down(&mut t), ran);
        }
    }

    #[test]
    fn save_state_finds_events_by_name() {
        let (mut old, e) = timing(1);
        old.schedule(10, e[1], 1, None);
        old.schedule(20, e[2], 2, None);
        let mut saved = Vec::new();
        old.save(&mut StateWriter::new(&mut saved, StateMode::SaveState));

        let mut new = Timing::new(1, 100, 0);
        new.register("somethingNew");
        let c = new.register("callbackC");
        assert_eq!(new.register("callbackC"), c);
        new.load(&mut StateReader::new(&saved, StateMode::SaveState)).unwrap();
        assert_eq!(new.next_event(0), Some(("callbackC", 1_000_020)));
        assert_eq!(new.time_left(c, 2), Some(20));
    }

    #[test]
    fn bad_state_changes_nothing() {
        let (mut t, e) = timing(2);
        t.schedule(10, e[1], 1, None);
        let mut saved = Vec::new();
        t.save(&mut StateWriter::new(&mut saved, StateMode::SaveState));
        let mut one_core = timing(1).0;
        assert!(one_core.load(&mut StateReader::new(&saved, StateMode::SaveState)).is_err());
        assert_eq!(one_core.ticks(), 1_000_000);
        for len in 0..saved.len() {
            assert!(t.load(&mut StateReader::new(&saved[..len], StateMode::SaveState)).is_err());
        }
        assert_eq!(t.time_left(e[1], 1), Some(10));
    }

    #[test]
    fn locked_queue_stays_as_it_is() {
        let (mut t, e) = timing(1);
        t.schedule(10, e[0], 0, None);
        t.set_queue_locked(true);
        t.schedule(5, e[1], 0, None);
        t.unschedule_all(e[0]);
        t.set_queue_locked(false);
        assert_eq!(t.time_left(e[1], 0), None);
        assert_eq!(t.time_left(e[0], 0), Some(10));
    }
}
