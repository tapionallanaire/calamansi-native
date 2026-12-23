// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-concurrency-host`: a queue of jobs with its own threads.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::thread::JoinHandle;

use parking_lot::{Condvar, Mutex};

use super::StopToken;

type Job = Box<dyn FnOnce() + Send>;

/// A fixed set of named threads that run jobs in the order they come.
///
/// Dropping it waits for the jobs that have begun. Those that have not are dropped without being run.
pub struct ThreadWorker {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    /// A job came, or `stopping` was set.
    work: Condvar,
    /// `unfinished` became 0, or a thread ended.
    idle: Condvar,
}

#[derive(Default)]
struct State {
    jobs: VecDeque<Job>,
    /// Jobs in the list and jobs being run.
    unfinished: usize,
    running_threads: usize,
    stopping: bool,
}

impl Shared {
    fn finish(&self, state: &mut State, count: usize) {
        state.unfinished -= count;
        if state.unfinished == 0 {
            self.idle.notify_all();
        }
    }

    fn stop(&self) {
        self.state.lock().stopping = true;
        self.work.notify_all();
    }

    fn run(&self) {
        let mut state = self.state.lock();
        loop {
            self.work.wait_while(&mut state, |s| !s.stopping && s.jobs.is_empty());
            if state.stopping {
                break;
            }
            let job = state.jobs.pop_front().expect("waited for it");
            drop(state);
            // The panic hook has reported it. Without this, `wait_idle` would never return.
            let _ = catch_unwind(AssertUnwindSafe(job));
            state = self.state.lock();
            self.finish(&mut state, 1);
        }
        state.running_threads -= 1;
        self.idle.notify_all();
    }
}

impl ThreadWorker {
    pub fn new(threads: usize, name: &'static str) -> Self {
        let shared = Arc::new(Shared::default());
        shared.state.lock().running_threads = threads;
        let spawn = |_| {
            let shared = shared.clone();
            let thread = std::thread::Builder::new().name(name.into()).spawn(move || shared.run());
            thread.expect("the host has no more threads")
        };
        let threads = (0..threads).map(spawn).collect();
        Self { shared, threads }
    }

    pub fn queue(&self, job: impl FnOnce() + Send + 'static) {
        let mut state = self.shared.state.lock();
        state.jobs.push_back(Box::new(job));
        state.unfinished += 1;
        drop(state);
        self.shared.work.notify_one();
    }

    /// Until every job queued before this call has run, and those that came since.
    pub fn wait_idle(&self) {
        let mut state = self.shared.state.lock();
        self.shared.idle.wait_while(&mut state, |s| s.unfinished != 0 && s.running_threads != 0);
    }

    /// The same, but a stop request ends the threads for good and leaves out what they have not begun.
    pub fn wait_idle_or_stop(&self, stop: &StopToken) {
        let shared = self.shared.clone();
        let _hook = stop.on_stop(move || shared.stop());
        self.wait_idle();
    }

    /// Takes off the list what no thread has begun, and returns how many jobs that were: for work that nothing
    /// depends on, when what it was for goes away. `wait_idle` then waits only for what is being run.
    pub fn drop_queued(&self) -> usize {
        let mut state = self.shared.state.lock();
        let dropped = std::mem::take(&mut state.jobs);
        self.shared.finish(&mut state, dropped.len());
        drop(state); // Before the jobs: what they own may take locks when it goes.
        dropped.len()
    }

    pub fn threads(&self) -> usize {
        self.threads.len()
    }
}

impl Drop for ThreadWorker {
    fn drop(&mut self) {
        self.shared.stop();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Event;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// A worker with one thread that is inside a job until the second event is set.
    fn busy_worker() -> (ThreadWorker, Arc<Event>) {
        let worker = ThreadWorker::new(1, "worker");
        let (begun, release) = (Arc::new(Event::new()), Arc::new(Event::new()));
        worker.queue({
            let (begun, release) = (begun.clone(), release.clone());
            move || {
                begun.set();
                release.wait();
            }
        });
        begun.wait();
        (worker, release)
    }

    #[test]
    fn jobs_run_in_order_and_wait_idle_waits_for_all() {
        let worker = ThreadWorker::new(1, "worker");
        let seen = Arc::new(Mutex::new(Vec::new()));
        for i in 0..100 {
            let seen = seen.clone();
            worker.queue(move || seen.lock().push(i));
        }
        worker.wait_idle();
        assert_eq!(*seen.lock(), (0..100).collect::<Vec<_>>());

        let many = ThreadWorker::new(4, "many");
        let count = Arc::new(AtomicUsize::new(0));
        for round in 1..=50 {
            for _ in 0..20 {
                let count = count.clone();
                many.queue(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                });
            }
            many.wait_idle();
            assert_eq!(count.load(Ordering::SeqCst), round * 20);
        }
        assert_eq!(many.threads(), 4);
    }

    #[test]
    fn drop_queued_counts_and_releases_a_waiter() {
        let (worker, release) = busy_worker();
        let ran = Arc::new(AtomicUsize::new(0));
        for _ in 0..3 {
            let ran = ran.clone();
            worker.queue(move || {
                ran.fetch_add(1, Ordering::SeqCst);
            });
        }
        std::thread::scope(|s| {
            let waiter = s.spawn(|| worker.wait_idle());
            std::thread::sleep(Duration::from_millis(20));
            assert_eq!(worker.drop_queued(), 3);
            std::thread::sleep(Duration::from_millis(20));
            assert!(!waiter.is_finished(), "a job is still being run");
            release.set();
        });
        assert_eq!(worker.drop_queued(), 0);
        assert_eq!(ran.load(Ordering::SeqCst), 0);
    }

    fn wait_until_stopping(shared: &Shared) {
        while !shared.state.lock().stopping {
            std::thread::yield_now();
        }
    }

    #[test]
    fn stop_and_drop_leave_out_what_has_not_begun() {
        let ran = Arc::new(AtomicUsize::new(0));
        let job = || {
            let ran = ran.clone();
            move || {
                ran.fetch_add(1, Ordering::SeqCst);
            }
        };
        let (worker, release) = busy_worker();
        worker.queue(job());
        let stop = StopToken::new();
        stop.stop();
        std::thread::scope(|s| {
            s.spawn(|| worker.wait_idle_or_stop(&stop));
            wait_until_stopping(&worker.shared);
            release.set();
        });
        worker.queue(job());
        worker.wait_idle(); // No thread is left that could run it.
        drop(worker);

        let (worker, release) = busy_worker();
        worker.queue(job());
        let shared = worker.shared.clone();
        std::thread::scope(|s| {
            s.spawn(|| {
                wait_until_stopping(&shared);
                release.set();
            });
            drop(worker);
        });
        drop(shared);
        assert_eq!(ran.load(Ordering::SeqCst), 0);
        assert_eq!(Arc::strong_count(&ran), 1, "the jobs were freed");
    }

    #[test]
    fn a_panic_in_a_job_does_not_hang_the_worker() {
        let worker = ThreadWorker::new(1, "worker");
        worker.queue(|| panic!("expected by the test"));
        worker.wait_idle();
        let ran = Arc::new(AtomicUsize::new(0));
        worker.queue({
            let ran = ran.clone();
            move || {
                ran.fetch_add(1, Ordering::SeqCst);
            }
        });
        worker.wait_idle();
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        ThreadWorker::new(0, "nobody").wait_idle();
    }
}
