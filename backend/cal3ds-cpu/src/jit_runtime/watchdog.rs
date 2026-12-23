// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-runtime`: notices a program that does not come back.
//!
//! Translated code does not look at its time where it returns or calls, see `jit_direct::Config::entry_table`: a
//! program that makes up return addresses may go round for ever. All it does so by is a table, which is closed then.

use parking_lot::{Condvar, Mutex};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use std::time::Duration;

const INTERVAL: Duration = Duration::from_millis(100);
/// Seen in the same run this often, a program is taken to be stuck.
const TIMES: u32 = 3;

pub struct RunWatchdog(Arc<Watched>);

struct Watched {
    /// Odd: the program is running.
    runs: AtomicU32,
    on_stuck: Box<dyn Fn() + Send + Sync>,
}

/// One thread for all of them, which ends with the last.
struct Watcher {
    watched: Mutex<Vec<Weak<Watched>>>,
    changed: Condvar,
}
static WATCHER: Watcher = Watcher { watched: Mutex::new(Vec::new()), changed: Condvar::new() };

impl RunWatchdog {
    /// `on_stuck` is called on a thread of its own, again and again for as long as it takes.
    pub fn new(on_stuck: impl Fn() + Send + Sync + 'static) -> Self {
        let watched = Arc::new(Watched { runs: AtomicU32::new(0), on_stuck: Box::new(on_stuck) });
        let mut all = WATCHER.watched.lock();
        all.push(Arc::downgrade(&watched));
        if all.len() == 1 {
            let thread = std::thread::Builder::new().name("JIT watchdog".into()).spawn(watch);
            if let Err(error) = thread {
                log::error!("no thread to watch translated code: {error}");
                all.clear();
            }
        }
        Self(watched)
    }
    /// Around each run.
    pub fn begin(&self) {
        self.0.runs.fetch_add(1, Relaxed);
    }
    pub fn end(&self) {
        self.begin();
    }
}

impl Drop for RunWatchdog {
    fn drop(&mut self) {
        let mut all = WATCHER.watched.lock();
        // The thread leaves an empty list, or one without any left, by itself; it sees an entry that is gone as such.
        all.iter_mut().filter(|one| one.as_ptr() == Arc::as_ptr(&self.0)).for_each(|one| *one = Weak::new());
        WATCHER.changed.notify_all();
    }
}

fn watch() {
    /// What was seen of each, by its address.
    struct Seen {
        who: *const Watched,
        runs: u32,
        times: u32,
    }
    let mut seen: Vec<Seen> = Vec::new();
    let mut all = WATCHER.watched.lock();
    loop {
        all.retain(|one| one.strong_count() != 0);
        if all.is_empty() {
            return;
        }
        // A drop wakes it too, which must not shorten what counts as an interval.
        if !WATCHER.changed.wait_for(&mut all, INTERVAL).timed_out() {
            continue;
        }
        seen.retain(|seen| all.iter().any(|one| one.as_ptr() == seen.who));
        // The lock is held meanwhile, so that none of them goes while it is called.
        for one in all.iter() {
            let Some(watched) = one.upgrade() else { continue };
            let runs = watched.runs.load(Relaxed);
            let who = Arc::as_ptr(&watched);
            let at = seen.iter().position(|seen| seen.who == who).unwrap_or_else(|| {
                seen.push(Seen { who, runs: 0, times: 0 });
                seen.len() - 1
            });
            let seen = &mut seen[at];
            if runs != seen.runs || runs & 1 == 0 {
                (seen.runs, seen.times) = (runs, 0);
            } else {
                seen.times += 1;
                if seen.times >= TIMES {
                    (watched.on_stuck)();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn only_a_run_that_goes_on_is_stuck() {
        let make = || {
            let count = Arc::new(AtomicU32::new(0));
            let counted = count.clone();
            let count_up = move || {
                counted.fetch_add(1, Relaxed);
            };
            (RunWatchdog::new(count_up), count)
        };
        let ((idle, idle_count), (busy, busy_count), (stuck, stuck_count)) = (make(), make(), make());
        stuck.begin();
        let start = Instant::now();
        while stuck_count.load(Relaxed) < 2 {
            busy.begin();
            std::thread::sleep(Duration::from_millis(1));
            busy.end();
            assert!(start.elapsed() < Duration::from_secs(20));
        }
        assert!(start.elapsed() >= INTERVAL * TIMES);
        stuck.end();
        assert_eq!((idle_count.load(Relaxed), busy_count.load(Relaxed)), (0, 0));
        drop((idle, busy, stuck));
        // The one that is dropped is let go of.
        assert_eq!(Arc::strong_count(&stuck_count), 1);
    }
}
