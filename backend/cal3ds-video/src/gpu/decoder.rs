// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-gpu`: the queue between the emulation thread and the decoder thread, and that thread.

use super::commands::{ListCopy, Work};
use super::report::TakenLists;
use super::{Decoder, Front};
use cal3ds_api::PAddr;
use cal3ds_api::gpu::{FramebufferInfo, GpuWait, GspInterrupt, GxCommand};
use cal3ds_common::checked;
use cal3ds_common::logging::Experiment;
use cal3ds_common::logging::checked::{Role, set_decoder_busy, set_role};
use cal3ds_mem::gpu_guard::GpuSnapshot;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering::{Acquire, Relaxed, SeqCst};
use std::time::{Duration, Instant};

/// How long either side of a hand-off looks for the other before it goes to sleep. Waking a sleeping thread takes the
/// kernel tens of microseconds and more, and a frame has dozens of hand-offs.
const SPIN: Duration = Duration::from_micros(150);

/// An interrupt and its delay in ns.
pub(super) type Raised = (GspInterrupt, u64);

/// A GX command on its way through the decoder.
pub(super) struct Command {
    pub command: GxCommand,
    /// Guest cycles.
    pub submitted: i64,
    /// What the game was told at hand-over. What of it the decoder raises for the command is not raised again.
    pub told: Vec<Raised>,
    pub list: Option<ListCopy>,
    /// Copies of the pages that the game keeps writing, as they were at hand-over.
    pub snapshot: Option<Arc<GpuSnapshot>>,
    /// Handed over while Run-Ahead shows nothing (a replay, or a frame between), so that work which is proven to be for
    /// the display only may be left out.
    pub suppressed: bool,
    /// Its place among the commands of the game's frame.
    pub ordinal: usize,
}
pub(super) enum Job {
    Command(Box<Command>),
    /// A buffer swap, in its place behind the transfer that fills the buffer.
    Swap {
        screen: u32,
        info: FramebufferInfo,
        suppressed: bool,
    },
    /// The composing of a VBlank's image, and a report with it when one is due.
    Present {
        vblank: u64,
        queued: Instant,
        report: Option<TakenLists>,
    },
    /// A VBlank whose image Run-Ahead does not show: `FrameLiveness` has to know of it, or it would leave out draws of
    /// the frames that are played again.
    SuppressedPresent,
}

/// What commands raised, which is what the game is told at the next hand-over of the same.
#[derive(Default)]
pub(super) struct Learnt {
    /// By [`kind_of`]: what one of the kind raised the last time.
    kinds: [Vec<Raised>; 32],
    /// The same, with the kind, for the command at each place of the game's frame. That is the better guess where a frame
    /// is the same commands as the one before: a list is told the delay of the list that stood where it stands.
    places: Vec<(u32, Vec<Raised>)>,
}
const MOST_PLACES: usize = 128;
impl Learnt {
    pub fn expect(&self, ordinal: usize, kind: u32) -> Vec<Raised> {
        match self.places.get(ordinal) {
            Some((there, raised)) if *there == kind => raised.clone(),
            _ => self.kinds[kind as usize].clone(),
        }
    }
    fn learn(&mut self, ordinal: usize, kind: u32, raised: &[Raised]) {
        self.kinds[kind as usize] = raised.to_vec();
        if ordinal < MOST_PLACES {
            if self.places.len() <= ordinal {
                self.places.resize(ordinal + 1, (u32::MAX, Vec::new()));
            }
            self.places[ordinal] = (kind, raised.to_vec());
        }
    }
}
/// Commands of a kind raise the same interrupts. A fill raises one for each of its two halves that is used.
pub(super) fn kind_of(command: &GxCommand) -> u32 {
    match command {
        GxCommand::Dma { .. } => 0,
        GxCommand::CommandList { .. } => 4,
        GxCommand::Fill([first, second]) => {
            8 | u32::from(!first.start.is_null()) | u32::from(!second.start.is_null()) << 1
        }
        GxCommand::DisplayTransfer { .. } => 12,
        GxCommand::TextureCopy { .. } => 16,
        GxCommand::CacheFlush(_) => 20,
    }
}

/// Buffers of lists that are done, for the lists to come. A list and what goes with it is tens to hundreds of kilobytes,
/// and memory of that size the allocator takes from the system and gives back each time: a hand-over then paid for the
/// mapping and for a fault at the first touch of every page, and the decoder for the unmapping (Xenoblade Chronicles: 3%
/// of the emulation thread's time and 4% of the decoder's, in the kernel).
#[derive(Default)]
pub(super) struct Spare(Mutex<Vec<ListCopy>>);
impl Spare {
    /// More than are ever on their way at once. What is beyond is freed.
    const MOST: usize = 64;

    pub fn take(&self) -> ListCopy {
        self.0.lock().pop().unwrap_or_default()
    }
    fn give(&self, mut list: ListCopy) {
        list.bytes.clear();
        list.called.lists.clear();
        list.called.bytes.clear();
        list.called.targets.clear();
        let mut lists = self.0.lock();
        if lists.len() < Self::MOST {
            lists.push(list);
        }
    }
}

/// What the two threads share under a lock.
#[derive(Default)]
pub(super) struct Queue {
    /// With the number among all that was handed over.
    jobs: VecDeque<(u64, Job)>,
    /// Those and the one being carried out.
    pending: u32,
    stop: bool,
    /// Raised by the decoder and not told to the game yet, with the time the command was handed over.
    pub late: Vec<(Raised, i64)>,
    pub learnt: Learnt,
}

impl Front {
    /// Hands a job over. `seq` is its number, one more than that of the last.
    pub(super) fn queue_job(&self, seq: u64, job: Job) {
        let mut queue = self.queue.lock();
        if matches!(job, Job::Command(_)) {
            set_decoder_busy(true);
        }
        queue.jobs.push_back((seq, job));
        queue.pending += 1;
        self.has_pending.store(true, SeqCst);
        self.has_queued.store(true, SeqCst);
        drop(queue);
        self.wake.notify_one();
    }
    pub(super) fn stop_decoder(&self) {
        self.queue.lock().stop = true;
        self.wake.notify_all();
    }

    fn spin_while(mut goes_on: impl FnMut() -> bool) {
        let until = Instant::now() + SPIN;
        while goes_on() && Instant::now() < until {
            std::hint::spin_loop();
        }
    }
    fn wait_until(&self, done: impl Fn() -> bool) {
        // What is left is mostly less than going to sleep and being woken takes.
        Self::spin_while(|| !done());
        if !done() {
            let mut queue = self.queue.lock();
            self.idle.wait_while(&mut queue, |_| !done() && !self.died.load(Relaxed));
        }
        assert!(!self.died.load(Relaxed), "the GPU decoder thread has died");
    }

    /// Returns when nothing is left to decode, and has what was raised meanwhile on its way to the game.
    pub(super) fn wait_idle(&self, why: GpuWait) {
        if self.decoder == Decoder::Off || self.is_decoder() {
            return;
        }
        self.figures.touch(why);
        if self.has_pending.load(SeqCst) {
            let start = Instant::now();
            self.wait_until(|| !self.has_pending.load(Acquire));
            self.figures.waited(why, start);
        }
        assert!(!self.died.load(Relaxed), "the GPU decoder thread has died");
        self.deliver_late();
    }
    /// Until the images handed over before are composed, which keeps the decoder no more than a VBlank behind.
    pub(super) fn wait_for_present(&self, queued: u64) {
        let done = || self.presents_done.load(SeqCst) >= queued;
        if !done() {
            let start = Instant::now();
            self.wait_until(done);
            self.figures.waited(GpuWait::VBlank, start);
        }
    }

    pub(super) fn run_decoder(&self) {
        set_role(Role::Decoder);
        let _ = self.decoder_id.set(std::thread::current().id());
        let _last_words = LastWords(self);
        while let Some((seq, job)) = self.next_job() {
            let is_present = matches!(job, Job::Present { .. });
            self.carry_out(seq, job);

            let mut queue = self.queue.lock();
            if is_present {
                self.presents_done.fetch_add(1, SeqCst);
            }
            queue.pending -= 1;
            let idle = queue.pending == 0;
            if idle {
                self.has_pending.store(false, SeqCst);
                set_decoder_busy(false);
            }
            if idle || is_present {
                self.idle.notify_all();
            }
        }
    }
    /// `None` when asked to stop, with nothing left.
    fn next_job(&self) -> Option<(u64, Job)> {
        // The game waits for this command to be done, and the next one mostly comes within the time it takes to go to
        // sleep and be woken: looked for a little while first. Where the game is told "done" at hand-over nothing waits
        // for the decoder, and looking was a tenth of this thread's time for nothing.
        if self.decoder != Decoder::Early {
            Self::spin_while(|| !self.has_queued.load(Acquire));
        }
        let mut queue = self.queue.lock();
        self.wake.wait_while(&mut queue, |queue| queue.jobs.is_empty() && !queue.stop);
        let next = queue.jobs.pop_front();
        if queue.jobs.is_empty() {
            self.has_queued.store(false, SeqCst);
        }
        next
    }

    fn carry_out(&self, seq: u64, job: Job) {
        match job {
            Job::Command(mut job) => {
                let start = Instant::now();
                let raised = self.carry_out_command(&job);
                self.figures.command(start);
                self.done_seq.store(seq, SeqCst);
                if let Some(list) = job.list.take() {
                    self.spare.give(list);
                }
                if self.decoder == Decoder::Early {
                    self.figures.told(&raised, &job.told);
                }
                let mut queue = self.queue.lock();
                // What it raised that the game was not told of at hand-over still has to reach the game.
                let untold = |&&(id, _): &&Raised| !job.told.iter().any(|&(told, _)| told == id);
                queue.late.extend(raised.iter().filter(untold).map(|&raised| (raised, job.submitted)));
                self.has_late.store(!queue.late.is_empty(), SeqCst);
                queue.learnt.learn(job.ordinal, kind_of(&job.command), &raised);
                return;
            }
            Job::Swap { screen, info, suppressed } => {
                let mut core = self.core.lock();
                self.liveness.set_run_ahead_suppressed(suppressed);
                core.swap(screen, &info, self.game_frame());
                self.liveness.set_run_ahead_suppressed(false);
            }
            Job::Present { vblank, queued, report } => {
                self.figures.composes(queued);
                let mut core = self.core.lock();
                core.present(vblank);
                core.end_image(vblank, &self.times());
                self.note_refresh_period(&core);
                if let Some(taken) = report {
                    self.report(&mut core, taken);
                }
            }
            Job::SuppressedPresent => {
                let _core = self.core.lock();
                self.liveness.note_suppressed_vblank();
            }
        }
        self.done_seq.store(seq, SeqCst);
    }
    fn carry_out_command(&self, job: &Command) -> Vec<Raised> {
        let mut core = self.core.lock();
        let core = &mut *core;
        let is_list = matches!(job.command, GxCommand::CommandList { .. });
        self.liveness.set_run_ahead_suppressed(job.suppressed);
        core.pica.set_run_ahead_suppressed(job.suppressed);
        let guard = &self.memory.guard;
        guard.set_reader_is_transfer(!is_list);
        guard.use_snapshot(job.snapshot.clone());
        if Experiment::SlowTransfers.on() && !is_list {
            std::thread::sleep(Duration::from_millis(3));
        }

        let mut work = Work {
            pace: &self.pace,
            told_at_hand_over: self.decoder == Decoder::Early,
            list: job.list.as_ref(),
            raised: Vec::new(),
        };
        if let Err(code) = core.execute(&mut work, &job.command) {
            if self.figures.error() < 8 {
                log::error!(target: "HW.GPU", "Queued GPU command {:?} returned error {code:?}", job.command);
            }
            checked!(false, "queued GPU command {:?} returned error {code:?}", job.command);
        }
        guard.use_snapshot(None);
        self.liveness.set_run_ahead_suppressed(false);
        core.pica.set_run_ahead_suppressed(false);
        if self.decoder == Decoder::Early && !job.suppressed && is_list {
            // The host GPU can start on this list's drawing now, while the rest of the frame is decoded: kept until the
            // image is composed, the whole frame's drawing would only begin then, and the image be ready that much later.
            core.renderer.rasterizer().submit_pending();
        }
        work.raised
    }
}

/// A thread that waits for the decoder would wait for ever if that panicked.
struct LastWords<'a>(&'a Front);
impl Drop for LastWords<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _queue = self.0.queue.lock();
            self.0.died.store(true, SeqCst);
            self.0.has_pending.store(false, SeqCst);
            set_decoder_busy(false);
            self.0.idle.notify_all();
        }
    }
}

/// A piece of memory with something in it, for the guard.
pub(super) fn used(range: (PAddr, u32)) -> Option<(PAddr, u32)> {
    (!range.0.is_null() && range.1 != 0).then_some(range)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::VAddr;
    use cal3ds_api::gpu::FillUnit;

    #[test]
    fn a_place_of_the_frame_tells_more_than_the_kind() {
        let list = kind_of(&GxCommand::CommandList { addr: VAddr(0), len: 0, flags: 0, flush: false });
        let unit = FillUnit { start: VAddr(8), ..FillUnit::default() };
        let fills = [[unit; 2], [unit, FillUnit::default()], [FillUnit::default(), unit]];
        assert_eq!((list, fills.map(|units| kind_of(&GxCommand::Fill(units)))), (4, [11, 9, 10]));
        assert_eq!(kind_of(&GxCommand::CacheFlush([(VAddr(0), 0); 3])), 20);

        let mut learnt = Learnt::default();
        let took = |delay| vec![(GspInterrupt::P3d, delay)];
        assert!(learnt.expect(3, list).is_empty());
        learnt.learn(3, list, &took(5));
        learnt.learn(200, list, &took(7));
        assert_eq!([3, 2, 4, 200].map(|place| learnt.expect(place, list)), [took(5), took(7), took(7), took(7)]);
        assert!(learnt.expect(3, 9).is_empty(), "another kind stands there now");
    }
}
