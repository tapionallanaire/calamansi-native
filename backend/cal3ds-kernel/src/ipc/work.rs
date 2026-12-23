// SPDX-License-Identifier: GPL-3.0-or-later
//! Requests that do not end at once: work on other threads, and threads that wake (`HLERequestContext::RunAsync`,
//! `RunOnThreadWorker` and `ThreadCallback`).

use super::{MappedBuffer, Request};
use crate::Machine;
use crate::objects::{Thread, ThreadStatus};
use crate::process::{Process, perm};
use cal3ds_api::{KResult, ObjId, ResultCode};
use cal3ds_common::host::ThreadWorker;
use parking_lot::Mutex;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// Which worker runs async work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lane {
    /// One after the other, in order.
    Files,
    /// At once, each on a thread of its own: a `recv` may wait for what another thread of the game sends. What comes
    /// after its thread ended is dropped, so it cannot write to a [`MappedBuffer`]: that memory may have a new owner.
    /// It returns the data, and `done` writes it.
    Net,
    /// At once, each on a thread of its own, such as the installation of a title.
    Other,
}

pub(super) type Finish = Box<dyn FnOnce(&mut Machine, &mut Request) + Send>;

/// The emulation thread's end of async work. Whoever drops it before the work is done waits for it, as the `future` of
/// the C++ does: when a thread ends, its process may be next, and then its memory.
struct Pending<T> {
    result: Receiver<Option<T>>,
    /// Nobody waits for the result any more.
    dropped: Arc<Mutex<bool>>,
    waits: bool,
}
impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        *self.dropped.lock() = true;
        if self.waits {
            let _ = self.result.recv();
        }
    }
}

impl Request {
    /// `work` runs on a worker, `done` on the emulation thread after the guest delay that `work` returns. With
    /// `deterministic_async_operations`, or `inline`, `work` runs before this returns, and so does `done` unless there
    /// is a delay.
    pub fn run_async<T: Send + 'static>(
        &mut self,
        m: &mut Machine,
        lane: Lane,
        inline: bool,
        work: impl FnOnce(&[MappedBuffer]) -> (T, Duration) + Send + 'static,
        done: impl FnOnce(&mut Machine, &mut Request, T) -> KResult + Send + 'static,
    ) {
        if inline || m.settings.deterministic_async_operations {
            let (value, delay) = work(&self.mapped);
            if delay.is_zero() {
                let result = done(m, self, value);
                self.reply_error(result);
            } else {
                self.wait(m, Vec::new(), delay);
                self.finish = Some(Box::new(move |m, request| {
                    let result = done(m, request, value);
                    request.reply_error(result);
                }));
            }
            return;
        }

        self.wait(m, Vec::new(), Duration::ZERO);
        let Some((event, user, core)) = m.kernel.expect_wakeup(self.thread) else { return };
        let mut buffers = self.mapped.clone();
        for buffer in &mut buffers {
            if lane == Lane::Net {
                buffer.permissions &= perm::READ;
            }
            // Only this thread may tell the GPU. After that the pages are plain memory for the worker.
            if let Some(space) = buffer.space.as_ref().filter(|_| buffer.len != 0) {
                space.flush_gpu(buffer.address, buffer.len, buffer.permissions & perm::WRITE != 0);
            }
        }
        let (send, result) = channel();
        let pending = Pending { result, dropped: Arc::default(), waits: lane != Lane::Net };
        let (dropped, remote) = (pending.dropped.clone(), m.timing.remote());
        let job = move || {
            // A panic would leave the thread asleep for ever. The hook has reported it.
            let (value, delay) = match catch_unwind(AssertUnwindSafe(|| work(&buffers))) {
                Ok((value, delay)) => (Some(value), delay),
                Err(_) => (None, Duration::ZERO),
            };
            let dropped = dropped.lock();
            if !*dropped {
                // Before the result, so that a state which has the result has the wakeup too.
                remote.schedule(i64::try_from(delay.as_nanos()).unwrap_or(i64::MAX), event, user, core);
            }
            drop(dropped);
            let _ = send.send(value);
        };
        match lane {
            Lane::Files => m.kernel.ipc.files.get_or_insert_with(|| ThreadWorker::new(1, "HLE files")).queue(job),
            Lane::Net | Lane::Other => {
                std::thread::Builder::new().name("HLE async".into()).spawn(job).expect("the host has no more threads");
            }
        }
        self.finish = Some(Box::new(move |m, request| {
            let result = match pending.result.recv() {
                Ok(Some(value)) => done(m, request, value),
                _ => Err(ResultCode::UNKNOWN),
            };
            request.reply_error(result);
        }));
    }
}

impl Machine {
    /// Goes on with the requests in `Kernel::wakes`: async work first, then `Module::woken`. Before that and after each
    /// it does [`Machine::run_deferred`], so it takes its place in the run loop.
    pub fn deliver_wakes(&mut self) {
        loop {
            self.run_deferred();
            let Some((id, why)) = self.kernel.wakes.pop_front() else { break };
            let Some(mut request) = self.take_request(id) else { continue };
            if let Some(finish) = request.finish.take() {
                finish(self, &mut request);
            } else if let Some(wake) = request.sleeping.take() {
                let target = request.target;
                self.with_dyn(target.module, |module, m| module.woken(m, &mut request, wake, why));
            }
            // That may have ended the thread or its process, and then its memory may have a new owner.
            if !self.is_alive(id) {
                continue;
            }
            // Also if it wrote its reply before it slept.
            if let Err(code) = request.write_back(self)
                && let Some(thread) = self.kernel.get_mut::<Thread>(id)
            {
                log::error!("The reply to a thread that woke cannot be written: {code:?}");
                thread.context.r[0] = code.0;
            }
        }
        if self.kernel.async_pending != 0 {
            self.count_async();
        }
    }
    /// Blocks until no async work is left. Before a state is saved or loaded: a wakeup from before must not reach what
    /// was loaded.
    ///
    /// The replies are made now, and the threads get them when they wake at their time. Work of [`Lane::Net`] may take
    /// as long as the other side likes: who can go on with the game instead looks at `Kernel::async_pending` each frame
    /// and saves when it is 0, as the C++ does.
    pub fn finish_async(&mut self) {
        let threads: Vec<ObjId> = self.kernel.threads().map(|(id, _)| id).collect();
        for id in threads {
            let Some(mut request) = self.take_request(id) else { continue };
            if let Some(finish) = request.finish.take() {
                finish(self, &mut request);
            }
            // What finished may have ended it.
            if self.is_alive(id)
                && let Some(thread) = self.kernel.get_mut::<Thread>(id)
            {
                thread.request = Some(request);
            }
        }
        self.count_async();
    }
    fn is_alive(&self, thread: ObjId) -> bool {
        self.kernel.get::<Thread>(thread).is_some_and(|thread| thread.status != ThreadStatus::Dead)
    }
    /// Counts anew: a thread that ended took its work with it.
    fn count_async(&mut self) {
        let is_async = |thread: &Thread| thread.request.as_ref().is_some_and(|request| request.finish.is_some());
        self.kernel.async_pending = self.kernel.threads().filter(|(_, thread)| is_async(thread)).count() as u32;
    }
    fn take_request(&mut self, thread: ObjId) -> Option<Box<Request>> {
        let mut request = self.kernel.get_mut::<Thread>(thread)?.request.take()?;
        if request.mapped.iter().any(|buffer| buffer.space.is_none()) {
            let space = self.kernel.get::<Process>(request.process).map(|process| process.vm.space.clone());
            request.mapped.iter_mut().for_each(|buffer| buffer.space = space.clone());
        }
        Some(request)
    }
}
