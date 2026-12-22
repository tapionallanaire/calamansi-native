// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether this thread emulates a frame that Run-Ahead may throw away.
//!
//! Files on the host, page tables and services that nobody uses are not in a checkpoint. Who changes one of them during
//! such a frame calls [`note_abort`], and Run-Ahead then goes back and emulates the frame again as the real one. The state
//! is one per emulation thread; it needs no `Machine`, which a file does not have.
//!
//! `fs` closes files on a worker, whose own state is never active. What may be called there keeps a [`Handle`] from the
//! emulation thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct Frame {
    active: AtomicBool,
    aborted: AtomicBool,
}
thread_local! {
    static FRAME: Handle = Handle(Arc::default());
}

/// The state of one emulation thread, for use on another.
#[derive(Clone)]
pub struct Handle(Arc<Frame>);
impl Handle {
    /// Of the thread that calls this.
    pub fn current() -> Self {
        FRAME.with(Self::clone)
    }
    /// Does nothing in a real frame.
    pub fn note_abort(&self) {
        if self.0.active.load(Ordering::Acquire) {
            self.0.aborted.store(true, Ordering::Release);
        }
    }
}

/// Run-Ahead says when such a frame starts and ends. A start forgets an old abort.
pub fn set_active(active: bool) {
    FRAME.with(|Handle(frame)| {
        if active {
            frame.aborted.store(false, Ordering::Relaxed);
        }
        frame.active.store(active, Ordering::Release);
    });
}
pub fn is_active() -> bool {
    FRAME.with(|Handle(frame)| frame.active.load(Ordering::Relaxed))
}
/// [`Handle::note_abort`] for the emulation thread itself.
pub fn note_abort() {
    FRAME.with(Handle::note_abort);
}
/// Whether the frame has to be emulated again. Asking resets it.
pub fn take_abort() -> bool {
    FRAME.with(|Handle(frame)| frame.aborted.swap(false, Ordering::AcqRel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speculation_is_only_aborted_while_it_runs() {
        note_abort();
        assert!(!take_abort());
        set_active(true);
        assert!(!take_abort());
        note_abort();
        set_active(false);
        assert!(take_abort());
        assert!(!take_abort());
    }

    #[test]
    fn a_worker_aborts_through_a_handle() {
        let handle = Handle::current();
        let on_worker = |work: &(dyn Fn() + Sync)| std::thread::scope(|scope| scope.spawn(work).join().unwrap());
        on_worker(&|| handle.note_abort());
        assert!(!take_abort());
        set_active(true);
        // The worker is not the thread that emulates.
        on_worker(&|| assert!(!is_active()));
        on_worker(&|| handle.note_abort());
        assert!(take_abort());
        set_active(false);
    }
}
