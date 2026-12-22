// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-concurrency-host`: stop requests, waits that a stop request ends, and threads that end with their owner.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex, MutexGuard};

/// A request to stop, shared by everyone who holds a clone. It cannot be taken back.
#[derive(Clone, Default)]
pub struct StopToken(Arc<StopState>);

#[derive(Default)]
struct StopState {
    stopped: AtomicBool,
    hooks: Mutex<Hooks>,
    changed: Condvar,
}

#[derive(Default)]
struct Hooks {
    next: u64,
    waiting: Vec<(u64, Box<dyn FnOnce() + Send>)>,
}

impl StopToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// `false` if someone else asked before.
    pub fn stop(&self) -> bool {
        let hooks = {
            let mut hooks = self.0.hooks.lock();
            if self.0.stopped.swap(true, Ordering::SeqCst) {
                return false;
            }
            self.0.changed.notify_all();
            std::mem::take(&mut hooks.waiting)
        };
        // Without the lock: a hook takes locks of its own, which a thread may hold that comes for this one.
        for (_, hook) in hooks {
            hook();
        }
        true
    }

    pub fn is_stopped(&self) -> bool {
        self.0.stopped.load(Ordering::SeqCst)
    }

    /// Sleeps. `false` if a stop request cut it short.
    pub fn sleep(&self, time: Duration) -> bool {
        let mut hooks = self.0.hooks.lock();
        self.0.changed.wait_while_for(&mut hooks, |_| !self.is_stopped(), time);
        !self.is_stopped()
    }

    /// Runs `hook` on the thread that asks to stop, or right now if that has happened. It is forgotten when
    /// the returned value goes away.
    #[must_use = "the hook is removed when this is dropped"]
    pub fn on_stop(&self, hook: impl FnOnce() + Send + 'static) -> StopHook<'_> {
        let mut hooks = self.0.hooks.lock();
        let id = hooks.next;
        hooks.next += 1;
        if self.is_stopped() {
            drop(hooks);
            hook();
        } else {
            hooks.waiting.push((id, Box::new(hook)));
        }
        StopHook { token: self, id }
    }
}

pub struct StopHook<'a> {
    token: &'a StopToken,
    id: u64,
}

impl Drop for StopHook<'_> {
    fn drop(&mut self) {
        let mut hooks = self.token.0.hooks.lock();
        let hook = hooks.waiting.iter().position(|(id, _)| *id == self.id).map(|i| hooks.waiting.remove(i));
        drop(hooks); // What the hook owns may take locks when it goes.
        drop(hook);
    }
}

/// Waits until `ready`, and gives the lock back with it. `None` once `stop` is asked for, even if it is ready.
///
/// Whoever makes `ready` true changes the value under the lock and notifies the condition variable.
/// The caller must not hold the lock.
pub fn wait_or_stop<'a, T: Send + 'static>(
    monitor: &'a Arc<(Mutex<T>, Condvar)>,
    stop: &StopToken,
    mut ready: impl FnMut(&mut T) -> bool,
) -> Option<MutexGuard<'a, T>> {
    let waker = monitor.clone();
    // The lock is taken in the hook so that it cannot run between the look at `stop` below and the wait.
    let _hook = stop.on_stop(move || {
        drop(waker.0.lock());
        waker.1.notify_all();
    });
    let mut value = monitor.0.lock();
    loop {
        if stop.is_stopped() {
            return None;
        }
        if ready(&mut value) {
            return Some(value);
        }
        monitor.1.wait(&mut value);
    }
}

/// A flag that one waiting thread takes: `wait` clears it.
#[derive(Default)]
pub struct Event {
    set: Mutex<bool>,
    changed: Condvar,
}

impl Event {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set(&self) {
        if !std::mem::replace(&mut *self.set.lock(), true) {
            self.changed.notify_one();
        }
    }
    pub fn wait(&self) {
        let mut set = self.set.lock();
        self.changed.wait_while(&mut set, |set| !*set);
        *set = false;
    }
    /// `false` if the time ran out first.
    pub fn wait_for(&self, time: Duration) -> bool {
        let mut set = self.set.lock();
        self.changed.wait_while_for(&mut set, |set| !*set, time);
        std::mem::take(&mut *set)
    }
    pub fn wait_until(&self, deadline: Instant) -> bool {
        self.wait_for(deadline.saturating_duration_since(Instant::now()))
    }
    pub fn reset(&self) {
        *self.set.lock() = false;
    }
    pub fn is_set(&self) -> bool {
        *self.set.lock()
    }
}

/// Lets `count` threads meet, again and again. `std::sync::Barrier` cannot be left when the others are gone.
pub struct Barrier {
    count: usize,
    state: Arc<(Mutex<BarrierState>, Condvar)>,
}

#[derive(Default)]
struct BarrierState {
    waiting: usize,
    generation: usize,
}

impl Barrier {
    pub fn new(count: usize) -> Self {
        Self { count, state: Arc::default() }
    }

    /// Returns when `count` threads have come. `false` on a stop request, after which the barrier is of no more
    /// use: the threads that left still count as waiting.
    pub fn sync(&self, stop: &StopToken) -> bool {
        let generation = {
            let mut state = self.state.0.lock();
            state.waiting += 1;
            if state.waiting == self.count {
                state.waiting = 0;
                state.generation = state.generation.wrapping_add(1);
                self.state.1.notify_all();
                return true;
            }
            state.generation
        };
        wait_or_stop(&self.state, stop, |state| state.generation != generation).is_some()
    }

    /// How often all threads have met.
    pub fn generation(&self) -> usize {
        self.state.0.lock().generation
    }
}

/// A thread that is asked to stop, and waited for, when this is dropped.
pub struct StopThread {
    stop: StopToken,
    thread: Option<JoinHandle<()>>,
}

impl StopThread {
    pub fn spawn(name: &str, body: impl FnOnce(StopToken) + Send + 'static) -> Self {
        let stop = StopToken::new();
        let token = stop.clone();
        // std cuts the name to what the system takes.
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || body(token));
        Self { stop, thread: Some(thread.expect("the host has no more threads")) }
    }
    pub fn stop_token(&self) -> &StopToken {
        &self.stop
    }
}

impl Drop for StopThread {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join(); // A panic was already reported by the thread.
        }
    }
}

static DETACHED: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// Runs a task whose result nobody waits for, except [`wait_detached`].
pub fn spawn_detached(name: &str, task: impl FnOnce() + Send + 'static) {
    struct Running;
    impl Drop for Running {
        fn drop(&mut self) {
            *DETACHED.0.lock() -= 1;
            DETACHED.1.notify_all();
        }
    }
    *DETACHED.0.lock() += 1;
    let running = Running;
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _running = running;
            task();
        })
        .expect("the host has no more threads");
}

/// Until every detached task is done. For the end of the program, which would cut them off.
pub fn wait_detached() {
    DETACHED.1.wait_while(&mut DETACHED.0.lock(), |running| *running != 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn stop_runs_hooks_once_and_only_those_still_there() {
        let stop = StopToken::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let add = |n| {
            let runs = runs.clone();
            move || {
                runs.fetch_add(n, Ordering::SeqCst);
            }
        };
        let _kept = stop.on_stop(add(1));
        drop(stop.on_stop(add(10)));
        assert!(!stop.is_stopped());
        assert!(stop.clone().stop());
        assert!(!stop.stop());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        let _late = stop.on_stop(add(100));
        assert_eq!(runs.load(Ordering::SeqCst), 101);
    }

    #[test]
    fn sleep_ends_early_on_stop() {
        let stop = StopToken::new();
        assert!(stop.sleep(Duration::from_millis(1)));
        let start = Instant::now();
        let thread = StopThread::spawn("a name longer than Linux takes", {
            let stop = stop.clone();
            move |own| {
                assert!(!own.sleep(Duration::from_secs(60)));
                stop.stop();
            }
        });
        drop(thread);
        assert!(!stop.sleep(Duration::MAX));
        assert!(start.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn stop_wins_over_ready_and_wakes_a_waiter() {
        let monitor = Arc::new((Mutex::new(false), Condvar::new()));
        // Many rounds, because a lost wakeup needs the stop to come just before the wait.
        for _ in 0..500 {
            let stop = StopToken::new();
            std::thread::scope(|s| {
                s.spawn(|| assert!(wait_or_stop(&monitor, &stop, |ready| *ready).is_none()));
                stop.stop();
            });
        }
        let stopped = StopToken::new();
        stopped.stop();
        assert!(wait_or_stop(&monitor, &stopped, |_| true).is_none());
        assert!(wait_or_stop(&monitor, &StopToken::new(), |_| true).is_some());
    }

    #[test]
    fn event_is_taken_by_the_wait() {
        let event = Event::new();
        assert!(!event.wait_for(Duration::from_millis(1)));
        event.set();
        event.set();
        assert!(event.is_set());
        event.wait();
        assert!(!event.wait_until(Instant::now()));
        event.set();
        event.reset();
        assert!(!event.is_set());
        std::thread::scope(|s| {
            s.spawn(|| event.wait());
            event.set();
        });
        assert!(!event.is_set());
    }

    #[test]
    fn barrier_keeps_threads_in_step_and_can_be_left() {
        let barrier = Barrier::new(2);
        let stop = StopToken::new();
        let steps = [AtomicUsize::new(0), AtomicUsize::new(0)];
        std::thread::scope(|s| {
            for me in 0..2 {
                let (barrier, stop, steps) = (&barrier, &stop, &steps);
                s.spawn(move || {
                    for step in 1..=200 {
                        steps[me].store(step, Ordering::SeqCst);
                        assert!(barrier.sync(stop));
                        assert_eq!(steps[1 - me].load(Ordering::SeqCst), step);
                        assert!(barrier.sync(stop));
                    }
                });
            }
        });
        assert_eq!(barrier.generation(), 400);
        std::thread::scope(|s| {
            s.spawn(|| assert!(!barrier.sync(&stop)));
            stop.stop();
        });
    }

    #[test]
    fn detached_tasks_are_waited_for() {
        let done = Arc::new(AtomicUsize::new(0));
        for _ in 0..4 {
            let done = done.clone();
            spawn_detached("detached", move || {
                std::thread::sleep(Duration::from_millis(5));
                done.fetch_add(1, Ordering::SeqCst);
            });
        }
        wait_detached();
        assert_eq!(done.load(Ordering::SeqCst), 4);
    }
}
