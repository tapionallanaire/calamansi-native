// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/core.cpp (`ProcessPendingWork`). Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-system`: requests of a debugger or a script are answered while the limiter waits for the time of the
//! next frame, or each would take a frame.
//!
//! The C++ answers them inside the wait. Here the machine and the limiter are borrowed then, so the wait breaks off, and
//! [`Backend::finish_wait`] answers and waits for the rest once the slice is over. That is between two frames, where a
//! request may do anything to the console.

use cal3ds_common::hitch_tracker::{Category, ScopeMode, hitch_scope};
use parking_lot::{Condvar, Mutex};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use super::Backend;

/// `System::NotifyPendingWork`. The threads that listen for GDB and for scripts keep a clone of [`Backend::work`] and call
/// [`Self::notify`] for each request, after they put it into their queue.
#[derive(Default)]
pub(crate) struct PendingWork {
    is_there: Mutex<bool>,
    changed: Condvar,
    /// The end of a wait that broke off.
    rest: Mutex<Option<Instant>>,
}

impl PendingWork {
    pub fn notify(&self) {
        *self.is_there.lock() = true;
        self.changed.notify_one();
    }
    /// `false` if the time passed without any. Once it said `true`, only new work counts.
    pub fn wait_until(&self, deadline: Instant) -> bool {
        let mut is_there = self.is_there.lock();
        while !*is_there {
            if self.changed.wait_until(&mut is_there, deadline).timed_out() {
                break;
            }
        }
        std::mem::take(&mut *is_there)
    }
    /// In a wait of the limiter: breaks off if there is work, and notes until when it had to be.
    pub fn wait_for_rest(&self, deadline: Instant) {
        if self.wait_until(deadline) {
            *self.rest.lock() = Some(deadline);
        }
    }
}

impl Backend {
    /// Whether somebody may send requests.
    pub(super) fn has_listener(&self) -> bool {
        self.gdb.is_some() || self.rpc.is_some()
    }
    /// Without a listener the limiter just sleeps, which is more exact on some hosts.
    pub(super) fn listen_in_waits(&mut self) {
        let callback = self.has_listener().then(|| {
            let (work, advance) = (self.work.clone(), self.limiter.frame_advance());
            Box::new(move |deadline: Instant| {
                if advance.is_on() {
                    // These waits are short and come again until the user asks for the next frame. Work waits for that.
                    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                } else {
                    work.wait_for_rest(deadline);
                }
            }) as _
        });
        self.limiter.set_wait_callback(callback);
    }

    /// Answers what broke off the wait of the limiter, and waits for the rest of it.
    pub(super) fn finish_wait(&mut self) {
        let Some(deadline) = self.work.rest.lock().take() else { return };
        // As in the limiter: this is no hitch of the game.
        let _scope = hitch_scope(Category::Limiter, ScopeMode::Absorb);
        let work = self.work.clone();
        let time = self.machine.timing.global_time_us();
        loop {
            if self.rpc.is_some() {
                self.poll_rpc();
            }
            let stands_still = self.gdb.is_some() && !self.poll_gdb();
            if stands_still || self.over || self.paused || !work.wait_until(deadline) {
                break;
            }
        }
        // To the limiter this is a frame in which no time passed. Else the wait counted as work of the next one.
        if let Some(shown) = self.machine.perf.last_presented_us()
            // Not if a request put another console here.
            && self.machine.timing.global_time_us() == time
        {
            let pacing = self.machine.pacing.clone();
            let times = [&pacing.emulated_us, &pacing.work_us].map(|of_frame| (of_frame, of_frame.load(Relaxed)));
            self.limiter.limit(shown, self.machine.settings.frame_limit);
            // The renderer goes by those of the frame.
            times.into_iter().for_each(|(of_frame, time)| of_frame.store(time, Relaxed));
        }
        self.machine.perf.begin_system_frame();
    }
}
