// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/video_core/gpu.cpp, gpu.h, gpu_impl.h and right_eye_disabler.*. Copyright Citra / Azahar
// Emulator Project contributors.
//! Unit `video-root-gpu`: GPU front end: GX command execution, decoder thread, interrupts, VBlank and Run-Ahead hooks.
//!
//! [`Gpu`] is shared by the emulation thread, the decoder thread and the window thread. What draws is in [`GpuCore`],
//! behind one lock. The emulation thread first waits for the queue and then takes the lock; the decoder takes it for one
//! command at a time.
//!
//! With [`Decoder::Early`] the game is told that a command is done when it hands it over (design B of the C++). What the
//! command reads must not change before the decoder has read it, and what it writes must not be looked at before it is
//! written. So a list is taken along with the lists it jumps to, and `GpuGuard` holds or copies the pages of the rest.
//! What the game is told, and with what delay, is what the same command raised the last time.
//!
//! What the C++ does with the machine is done by who has it:
//!
//! - The copy of a `GxCommand::Dma` goes between addresses of a process. Before `submit` the caller waits
//!   ([`RasterizerHooks::wait_idle`] with [`GpuWait::Command`]: a fill that is still waiting would otherwise clear what
//!   the copy puts there), then uses `flush_gpu`, `invalidate_gpu` and `copy_block` of the address space. `submit` raises
//!   the interrupt.
//! - `vblank` is called at the time that is due by [`Gpu::vblank_period`], and is given that time.
//! - The save state of the GPU comes before that of the memory, as saving writes back what surfaces hold.

mod borrow;
mod commands;
mod decoder;
mod ranges;
mod report;
#[cfg(test)]
mod tests;
mod verify;

use crate::eye_rules::{repeated_eye, repeated_run, twin_pass_with_copy};
use crate::frame_liveness::FrameLiveness;
use crate::frame_output::{EmulationTimes, FrameFigures, software_renderer};
use crate::layout::FramebufferLayout;
use crate::policies::RenderPacing;
use crate::renderer::Renderer;
use crate::work_rules::{RuleVerify, WorkRules};
use borrow::lend;
use cal3ds_api::gpu::{
    FRAME_TICKS, FramebufferInfo, GpuPort, GpuWait, GspInterrupt, GxCommand, RaisedInterrupt, RasterizerHooks,
    ResetReason, Screenshot,
};
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_api::pacing::Pacing;
use cal3ds_api::settings::GraphicsApi;
use cal3ds_api::{KResult, PAddr, Settings, State, StateError, StateMode, StateReader, StateWriter, VAddr};
use cal3ds_common::checked_role;
use cal3ds_common::logging::{Experiment, PROFILING, trace_markers};
use cal3ds_common::settings::{Hack, HackMode, hack_mode, with_hack};
use cal3ds_mem::{ArmRequest, GuestMemory};
use cal3ds_pica::core::Luts;
use cal3ds_pica::facts::DrawJudge;
use cal3ds_pica::list_handover::{LIST_SLACK, ListScanState, take_called_lists};
use cal3ds_pica::rasterizer::LoadProgress;
use cal3ds_pica::regs::DirtyRegs;
use cal3ds_pica::software::Blitter;
use cal3ds_pica::{PicaCore, frame_state};
use commands::{ListCopy, Work, carry_out_pixel_copy, hold};
use decoder::{Command, Job, Queue, Raised, Spare, kind_of, used};
use parking_lot::{Condvar, Mutex};
use report::{Figures, MeasuredLists, TakenLists};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, OnceLock, Weak, mpsc};
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};

const CLOCK_HZ: i128 = 268_111_856;
/// 59.83 Hz.
const REFRESH_RATE: f64 = CLOCK_HZ as f64 / FRAME_TICKS as f64;

fn ns_of(cycles: i64) -> u64 {
    (i128::from(cycles) * 1_000_000_000 / CLOCK_HZ).clamp(0, u64::MAX.into()) as u64
}

/// Whether the commands of a game are decoded on a thread of their own while the game goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoder {
    /// Where the game hands them over.
    Off,
    /// On the thread. The game is told that a command is done when it is.
    On,
    /// The same, and the game is told when it hands the command over. The thread also composes the images.
    Early,
}
impl Decoder {
    /// The way it is done where it has run, Android on arm64; elsewhere not until it has been tried there.
    pub fn of(settings: &Settings) -> Self {
        if !cfg!(all(target_os = "android", target_arch = "aarch64")) {
            Self::Off
        } else if settings.graphics_api == GraphicsApi::Vulkan && !Experiment::LateGpuCompletion.on() {
            Self::Early
        } else if settings.deterministic_async_operations {
            // When the thread is done depends on the host.
            Self::Off
        } else {
            Self::On
        }
    }
}

pub struct Gpu {
    front: Arc<Front>,
    thread: Option<JoinHandle<()>>,
}

/// Fields are separate so that a draw can borrow registers, renderer and rules at once.
pub struct GpuCore {
    pub pica: PicaCore,
    pub renderer: Box<dyn Renderer>,
    pub blitter: Blitter,
    pub rules: WorkRules,
    pub right_eye: RightEyeDisabler,

    memory: Arc<GuestMemory>,
    liveness: Arc<FrameLiveness>,
    settings: Arc<Settings>,
    title_id: u64,
    /// `FrameFacts::second_eye_rules`.
    second_eye_rules: bool,
    /// On Android the second window is there also while its display is hidden.
    second_window_visible: bool,
    wide_factor: f32,
    measured: MeasuredLists,
}

/// `disable_right_eye_render`: leaves out command lists and transfers that only serve the right eye.
#[derive(Default)]
pub struct RightEyeDisabler {
    pub enabled: bool,
}

/// What both threads use.
struct Front {
    decoder: Decoder,
    memory: Arc<GuestMemory>,
    liveness: Arc<FrameLiveness>,
    pacing: Arc<Pacing>,
    /// Taken before all the others but `emulation`.
    core: Mutex<GpuCore>,
    pace: Mutex<RenderPacing>,

    queue: Mutex<Queue>,
    /// Something was put into the queue.
    wake: Condvar,
    /// The queue is empty, or an image was composed.
    idle: Condvar,
    has_pending: AtomicBool,
    /// Something is in the queue. The decoder looks at this before it sleeps.
    has_queued: AtomicBool,
    has_late: AtomicBool,
    /// Number of the last job that is done.
    done_seq: AtomicU64,
    presents_done: AtomicU64,
    decoder_id: OnceLock<ThreadId>,
    died: AtomicBool,
    spare: Spare,
    figures: Figures,

    emulation: Mutex<Emulation>,
    suppressed: AtomicBool,
    /// Guest cycles, as last told by the emulation thread.
    now: AtomicI64,
    next_vblank: AtomicI64,
    /// For the game, with [`Self::pace_completion`] applied.
    outbox: Mutex<Vec<RaisedInterrupt>>,

    /// Copies for who must not wait for the core: rows of the top screen, ns between two images of the host's display,
    /// and what the renderer says of itself.
    top_height: AtomicU32,
    refresh_period: AtomicU64,
    frame_figures: Mutex<Option<Arc<FrameFigures>>>,
}

/// Of the emulation thread.
struct Emulation {
    queued_seq: u64,
    presents_queued: u64,
    /// Commands handed over since the game last swapped the top screen.
    ordinal: usize,

    /// What the lists handed over leave in the registers that a list's jumps go by.
    scan: ListScanState,
    /// Whether the registers in it that say where draws read their vertices are as the lists handed over leave them:
    /// looked up with nothing left to decode, and followed in every list since.
    draws_known: bool,
    /// The most lists and bytes that a hand-over took along lately: room is made for as many at once.
    room: [usize; 2],
    taken: TakenLists,

    asked_multiplier: u32,
    multiplier: u32,
    /// One of how many VBlanks has its image presented.
    present_every: u32,
    vblanks: u64,
    /// Since the last report.
    vblanks_to_report: u32,
    /// Images presented so far.
    images: u64,
    /// The last of them, if its frame has not ended.
    to_end: Option<u64>,
}

/// For [`GuestMemory::bind_rasterizer`]. The memory outlives its hooks only if they do not own it, and [`Gpu`] does.
struct Hooks(Weak<Gpu>);

fn core_of(
    memory: &Arc<GuestMemory>,
    liveness: &Arc<FrameLiveness>,
    renderer: Box<dyn Renderer>,
    settings: &Arc<Settings>,
    title_id: u64,
) -> GpuCore {
    // The rules that find work that need not be done. This is the one place they are named: a new rule is a `WorkRule`
    // and a line here. Their order does not matter, each is told of everything and votes.
    let mut rules = WorkRules::default();
    // Only a profiling build has the switch of the checks. In any other the rules are given nobody to ask.
    let verify = || PROFILING.then(|| Box::new(verify::TargetCheck::new(memory.clone())) as Box<dyn RuleVerify>);
    rules.add(liveness.rule());
    rules.add(repeated_eye(verify()));
    rules.add(repeated_run(verify()));
    let (copied, blitter) = (memory.clone(), Blitter::new(memory.clone()));
    rules.add(twin_pass_with_copy(Box::new(move |copy| carry_out_pixel_copy(&copied, &blitter, copy)), verify()));

    let mut core = GpuCore {
        pica: PicaCore::new(memory.clone()),
        renderer,
        blitter: Blitter::new(memory.clone()),
        rules,
        right_eye: RightEyeDisabler::default(),
        memory: memory.clone(),
        liveness: liveness.clone(),
        settings: settings.clone(),
        title_id,
        second_eye_rules: false,
        second_window_visible: true,
        wide_factor: 1.0,
        measured: MeasuredLists::default(),
    };
    core.apply_settings(settings);
    core.pica.load_wide_patch(title_id);
    liveness.note_screens(&core.pica.state.regs.screens);
    core
}

impl GpuCore {
    fn apply_settings(&mut self, settings: &Arc<Settings>) {
        self.settings = settings.clone();
        self.second_eye_rules = settings.disable_right_eye_render;
        self.right_eye.enabled = hack_mode(Hack::RightEyeDisable, self.title_id) != HackMode::Disallow;
        self.liveness.set_allowed(self.right_eye.enabled);
        self.liveness.apply_settings(settings);
        self.pica.apply_settings(settings);
        self.renderer.apply_settings(settings);
        let accurate_mul = with_hack(Hack::AccurateMultiplication, self.title_id, settings.shaders_accurate_mul);
        let rasterizer = self.renderer.rasterizer();
        rasterizer.apply_settings(settings);
        rasterizer.set_accurate_mul(accurate_mul);
        self.note_screen_changed();
    }
    fn reset_heuristics(&mut self, pace: &Mutex<RenderPacing>, reason: ResetReason) {
        let rasterizer = self.renderer.rasterizer();
        self.pica.reset_heuristics(rasterizer, reason == ResetReason::TitleSwitch);
        rasterizer.reset_heuristics();
        if reason != ResetReason::ClearAll {
            pace.lock().reset_transient();
        }
        if matches!(reason, ResetReason::StateLoad | ResetReason::TitleSwitch) {
            lend(rasterizer, |_| self.rules.other_work());
            self.liveness.reset_run_ahead_skip();
        }
    }
}

impl Front {
    fn is_decoder(&self) -> bool {
        self.decoder_id.get() == Some(&std::thread::current().id())
    }
    fn game_frame(&self) -> i64 {
        self.pacing.game_frames.load(Relaxed) as i64
    }
    fn times(&self) -> EmulationTimes {
        EmulationTimes::of(&self.pacing)
    }
    fn note_refresh_period(&self, core: &GpuCore) {
        self.refresh_period.store(core.renderer.refresh_period().as_nanos() as u64, Relaxed);
    }
    fn note_registers(&self, core: &GpuCore) {
        self.top_height.store(core.pica.state.regs.screens[0].height(), Relaxed);
    }

    // Interrupts.

    /// Of what is raised close before a VBlank the model of the console's GPU time is not left to make the game miss it.
    fn pace_completion(&self, id: GspInterrupt, delay: u64, now: i64) -> u64 {
        /// The service adds its own time to a completion's, and the game's thread has to come round to it: this much
        /// before the VBlank.
        const GUARD_NS: u64 = 1_500_000;
        let of_work = matches!(id, GspInterrupt::P3d | GspInterrupt::Ppf | GspInterrupt::Psc0 | GspInterrupt::Psc1);
        let next_vblank = self.next_vblank.load(Relaxed);
        let costs_frames = || self.frame_figures.lock().as_ref().is_some_and(|f| f.modelled_gpu_costs_frames());
        if delay == 0 || !of_work || next_vblank <= now || costs_frames() {
            return delay;
        }
        let left = ns_of(next_vblank - now);
        if delay + GUARD_NS <= left { delay } else { left.saturating_sub(GUARD_NS) }
    }
    /// The emulated GPU would have taken `delay` from when the command was handed over. Of that, what the game has run
    /// through in the meantime is gone already.
    fn deliver(&self, (id, delay): Raised, submitted: i64) {
        let now = self.now.load(Relaxed);
        let left = delay.saturating_sub(ns_of(now.saturating_sub(submitted)));
        let delay_ns = self.pace_completion(id, left, now);
        self.outbox.lock().push(RaisedInterrupt { id, submitted: now, delay_ns });
    }
    fn deliver_now(&self, raised: impl IntoIterator<Item = Raised>) {
        let now = self.now.load(Relaxed);
        raised.into_iter().for_each(|raised| self.deliver(raised, now));
    }
    /// What the decoder raised.
    fn deliver_late(&self) {
        if self.has_late.load(SeqCst) {
            let late = {
                let mut queue = self.queue.lock();
                self.has_late.store(false, SeqCst);
                std::mem::take(&mut queue.late)
            };
            late.into_iter().for_each(|(raised, submitted)| self.deliver(raised, submitted));
        }
    }
    fn finish_held_transfer(&self) {
        let held = self.pace.lock().release_held();
        self.deliver_now(held.map(|delay| (GspInterrupt::Ppf, delay)));
    }

    /// Something that the decoder must not be in the middle of.
    fn idle<R>(&self, why: GpuWait, work: impl FnOnce(&mut GpuCore) -> R) -> R {
        self.wait_idle(why);
        let mut core = self.core.lock();
        work(&mut core)
    }
    /// Commands on this thread. The decoder has nothing to do.
    fn here<R>(&self, work: impl FnOnce(&mut GpuCore, &mut Work<'_>) -> R) -> R {
        let mut context = Work { pace: &self.pace, told_at_hand_over: false, list: None, raised: Vec::new() };
        let mut core = self.core.lock();
        let result = work(&mut core, &mut context);
        self.note_registers(&core);
        drop(core);
        self.deliver_now(context.raised);
        result
    }

    // Commands.

    fn submit(&self, now: i64, command: &GxCommand) -> KResult {
        self.now.store(now, Relaxed);
        match *command {
            // Where the decoder works behind the game's back, what is left touches nothing of the emulated GPU itself:
            // the memory asks for the decoder page by page.
            GxCommand::Dma { src, dst, len } => {
                if self.decoder != Decoder::Early || !Experiment::UnheldCommandRanges.on() {
                    self.wait_idle(GpuWait::Command);
                }
                let delay = ranges::dma_delay(ranges::is_vram(src), ranges::is_vram(dst), len);
                self.deliver_now([(GspInterrupt::Dma, delay)]);
                return Ok(());
            }
            GxCommand::CacheFlush(_) => {
                if self.decoder != Decoder::Early {
                    self.wait_idle(GpuWait::Command);
                }
                return Ok(());
            }
            _ if self.decoder == Decoder::Off => return self.here(|core, work| core.execute(work, command)),
            GxCommand::Fill(units) => {
                // Looked at here, so that the caller still gets the error.
                let is_valid = |start: VAddr, end: VAddr| {
                    start.is_null() || start < end && ranges::translate(&self.memory, start, end.0 - start.0).is_some()
                };
                if !units.iter().all(|unit| is_valid(unit.start, unit.end)) {
                    self.wait_idle(GpuWait::Command);
                    return self.here(|core, work| core.execute(work, command));
                }
            }
            _ => {}
        }
        self.hand_over(now, command);
        Ok(())
    }

    fn hand_over(&self, now: i64, command: &GxCommand) {
        checked_role!(Emulation, "Gpu::submit");
        let mut emulation = self.emulation.lock();
        let emulation = &mut *emulation;
        let mut job = Command {
            command: *command,
            submitted: now,
            told: Vec::new(),
            list: None,
            snapshot: None,
            suppressed: self.suppressed.load(Relaxed),
            ordinal: emulation.ordinal,
        };
        emulation.ordinal += 1;
        let kind = kind_of(command);
        if self.decoder == Decoder::Early && self.hold_memory(emulation, &mut job) {
            job.told = self.queue.lock().learnt.expect(job.ordinal, kind);
        }
        let mut told = job.told.clone();
        emulation.queued_seq += 1;
        self.queue_job(emulation.queued_seq, Job::Command(Box::new(job)));

        if self.decoder == Decoder::Early
            && let Some((output, extent)) = ranges::output_of(&self.memory, command)
        {
            // The pacing of a game that renders ahead of the display, see `GpuCore::transfer`: the copy that completes a
            // second image for the top screen within one VBlank period is not reported as done until the VBlank.
            let mut pace = self.pace.lock();
            let buffer_size = pace.stride.wrapping_mul(self.top_height.load(Relaxed));
            let target = pace.shown_target(output, extent, buffer_size);
            match told.first() {
                Some(&(_, delay)) if hold(&mut pace, target, delay) => told.clear(),
                Some(_) => {}
                None => pace.note_filled(target),
            }
        }
        self.deliver_now(told);
    }

    /// Before the game is told that a command is done which the decoder has not begun with: takes along what the game may
    /// change, and holds the rest. `false` if that cannot be done, and the game goes on when the command is done.
    ///
    /// What a transfer or copy reads is named by the command: held from here on. (It was held only once the decoder had
    /// read from those pages, which for data a game puts into video memory by a copy is one time too late: the game
    /// refilled its buffer the moment it was told the copy was done, and the copy carried what came after.) And so is what
    /// a fill, a transfer or a copy writes: closed to the game from here on, so that what the game puts there afterwards
    /// comes after it. What a list draws into, as its registers name it, is closed as well. (Only pages the decoder had
    /// written before were: the first draw into a buffer of the game's memory went unguarded, and a game that reused the
    /// memory the moment it was told the list was done had what it put there overwritten later by what the list drew.
    /// Mario Kart 7, its menu's first frame.)
    fn hold_memory(&self, emulation: &mut Emulation, job: &mut Command) -> bool {
        let is_list = matches!(job.command, GxCommand::CommandList { .. });
        let is_transfer = matches!(job.command, GxCommand::DisplayTransfer { .. } | GxCommand::TextureCopy { .. });
        // On suppressed Run-Ahead frames where `FrameLiveness` leaves out draws that are proven to be for the display
        // only, the lists jumped to are still copied (else their pages would turn volatile), but nothing is done for the
        // draws.
        let light = is_list && job.suppressed && self.liveness.skips_suppressed_handover();

        let mut may_tell = true;
        let mut source = None;
        let mut written = Vec::new();
        // Whether the list's draws were followed, so that only the pages they read of those the game keeps writing are
        // copied for it.
        let mut draws_followed = false;
        if let GxCommand::CommandList { addr, len, .. } = job.command {
            job.list = self.copy_list(addr, len);
            match &mut job.list {
                Some(list) if !Experiment::LiveCalledLists.on() => {
                    (may_tell, draws_followed) = self.follow_list(emulation, list, len, light);
                    if !light {
                        written.extend(list.called.targets.iter().copied().filter_map(used));
                    }
                }
                Some(_) => emulation.draws_known = false,
                None => {
                    emulation.draws_known = false;
                    may_tell = false;
                }
            }
        } else if !Experiment::UnheldCommandRanges.on() {
            let read = if is_transfer { ranges::source_of(&self.memory, &job.command) } else { Some((PAddr(0), 0)) };
            match (read, ranges::targets_of(&self.memory, &job.command)) {
                (Some(read), Some(targets)) => {
                    source = used(read);
                    written.extend(targets.into_iter().filter_map(used));
                }
                // Not known before the registers are as the lists before it leave them.
                _ => may_tell = false,
            }
        }
        let armed = self.memory.guard.arm(&ArmRequest {
            serial: emulation.queued_seq + 1,
            for_list: is_list && !light,
            for_transfer: is_transfer,
            queued_before: emulation.queued_seq,
            done: self.done_seq.load(SeqCst),
            source,
            written: &written,
            narrow: draws_followed,
        });
        job.snapshot = armed.snapshot;
        may_tell
    }
    /// A list with what follows it in memory, as far as its last command may read. Nothing but zeroes where the memory
    /// ends before that.
    fn copy_list(&self, addr: VAddr, len: u32) -> Option<ListCopy> {
        let start = ranges::translate(&self.memory, addr, len).filter(|_| len != 0)?;
        self.memory.phys(start, len)?;
        let readable = self.memory.phys_len_from(start).min(len + LIST_SLACK);
        let mut list = self.spare.take();
        list.readable = readable as usize;
        list.bytes.resize((len + LIST_SLACK) as usize, 0);
        self.memory.phys(start, readable)?.copy_to(0, &mut list.bytes[..readable as usize]);
        Some(list)
    }
    /// Takes the lists along that a list jumps to. Where they are is in registers that the lists before it may have
    /// written, which the decoder may not have got to yet: followed here from list to list, and looked up whenever
    /// nothing is left to decode.
    ///
    /// Where its draws read their vertices and indices is followed as well while the game keeps writing pages of such
    /// data: those are copied for the list, the others of that kind are not. The registers that takes are known from the
    /// last look at them on, as long as every list is followed.
    ///
    /// Whether all of them were taken, and whether the draws were followed.
    fn follow_list(&self, emulation: &mut Emulation, list: &mut ListCopy, len: u32, light: bool) -> (bool, bool) {
        let nothing_pending = self.done_seq.load(SeqCst) == emulation.queued_seq;
        if nothing_pending {
            emulation.scan = self.core.lock().pica.scan_state();
        }
        emulation.draws_known =
            !light && self.memory.guard.begin_wanted_copies() && (nothing_pending || emulation.draws_known);

        let start = Instant::now();
        let ListCopy { bytes, readable, called } = list;
        called.lists.reserve(emulation.room[0]);
        called.bytes.reserve(emulation.room[1]);
        let all = take_called_lists(
            &self.memory,
            &bytes[..*readable],
            len,
            &mut emulation.scan,
            emulation.draws_known,
            called,
        );
        if !all {
            // Too many to take along: the game goes on when they are decoded. And the draws behind them were not seen.
            emulation.taken.not_all += 1;
            emulation.draws_known = false;
        }
        if emulation.draws_known {
            self.memory.guard.note_draws_followed(std::mem::take(&mut emulation.scan.draws_followed));
        }
        let taken = &mut emulation.taken;
        taken.time += start.elapsed();
        taken.lists += called.lists.len() as u64;
        taken.bytes += called.bytes.len() as u64;
        // Shrinks slowly, so that one command with few does not undo it.
        let [lists, room_bytes] = emulation.room;
        emulation.room = [called.lists.len().max(lists * 15 / 16), called.bytes.len().max(room_bytes * 15 / 16)];
        (all, emulation.draws_known)
    }

    fn set_buffer_swap(&self, screen: u32, info: &FramebufferInfo) {
        let suppressed = self.suppressed.load(Relaxed);
        if self.decoder == Decoder::Early {
            let mut emulation = self.emulation.lock();
            // What the pacing goes by is kept where the game is told "done": here.
            if screen == 0 {
                if let Some(left) = ranges::translate(&self.memory, info.left, info.stride) {
                    let mut pace = self.pace.lock();
                    pace.note_shown(left);
                    pace.stride = info.stride;
                }
                // The game's frame ends here, whenever the decoder gets to it. `gsp` counts it.
                emulation.ordinal = 0;
            }
            // The transfer that fills the buffer may still be on its way through the decoder: the swap keeps its place
            // behind it.
            emulation.queued_seq += 1;
            self.queue_job(emulation.queued_seq, Job::Swap { screen, info: *info, suppressed });
            return;
        }
        let shown = self.idle(GpuWait::BufferSwap, |core| core.swap(screen, info, self.game_frame()));
        if let Some(left) = shown.filter(|_| screen == 0) {
            self.pace.lock().note_shown(left);
            self.emulation.lock().ordinal = 0;
        }
    }

    // VBlank.

    fn vblank(&self, now: i64) {
        self.now.store(now, Relaxed);
        let mut emulation = self.emulation.lock();
        let emulation = &mut *emulation;
        self.set_refresh(emulation);
        let suppressed = self.suppressed.load(Relaxed);
        emulation.vblanks += 1;
        let presents = emulation.vblanks.is_multiple_of(emulation.present_every.into()) && !suppressed;
        self.next_vblank.store(now + emulation.period(), Relaxed);

        let early = self.decoder == Decoder::Early;
        if early {
            // The decoder works behind the game: at a VBlank it may still be on what was handed over since the VBlank
            // before, and on no more than that. Its composing of the image goes into the queue in its place, and the
            // frame ends here for the emulation only.
            self.wait_for_present(emulation.presents_queued);
            self.deliver_late();
        } else {
            self.wait_idle(GpuWait::VBlank);
        }
        emulation.vblanks_to_report += u32::from(self.decoder != Decoder::Off);
        self.memory.guard.apply_late_writes(&self.memory);
        self.deliver_now([(GspInterrupt::Pdc0, 0), (GspInterrupt::Pdc1, 0)]);

        // The image whose completion was held for this VBlank is the first of the new period.
        let held = {
            let mut pace = self.pace.lock();
            pace.end_period();
            let held = pace.release_held();
            if held.is_none() {
                pace.clear_filled();
            }
            held
        };
        self.deliver_now(held.map(|delay| (GspInterrupt::Ppf, delay)));

        if !presents {
            if suppressed && early {
                emulation.queued_seq += 1;
                self.queue_job(emulation.queued_seq, Job::SuppressedPresent);
            } else if suppressed {
                let _core = self.core.lock();
                self.liveness.note_suppressed_vblank();
            }
            return;
        }
        let vblank = emulation.images;
        emulation.images += 1;
        let report = (emulation.vblanks_to_report >= report::VBLANKS).then(|| {
            emulation.vblanks_to_report = 0;
            std::mem::take(&mut emulation.taken)
        });
        if early {
            emulation.presents_queued += 1;
            emulation.queued_seq += 1;
            self.queue_job(emulation.queued_seq, Job::Present { vblank, queued: Instant::now(), report });
            return;
        }
        let mut core = self.core.lock();
        core.present(vblank);
        self.note_refresh_period(&core);
        if let Some(taken) = report {
            self.report(&mut core, taken);
        }
        emulation.to_end = Some(vblank);
    }
    /// The emulated display may refresh several times as often as the 3DS's (for a frame rate patch in use; the property
    /// of a profiling build raises it for tests): the game sees all of those VBlanks, and as many images are presented as
    /// the host display refreshes: every one on a 120 Hz screen, every other one on a 60 Hz screen.
    fn set_refresh(&self, emulation: &mut Emulation) {
        let multiplier = emulation.asked_multiplier.max(trace_markers::refresh_multiplier()).max(1);
        // The game at a fraction of its speed.
        let every_image = multiplier > 1 && trace_markers::present_every_image();
        let present_every = match self.refresh_period.load(Relaxed) {
            _ if every_image => 1,
            0 => multiplier,
            period => {
                let (emulated_hz, host_hz) = (REFRESH_RATE * f64::from(multiplier), 1e9 / period as f64);
                ((emulated_hz / host_hz).round() as u32).clamp(1, multiplier)
            }
        };
        if (multiplier, present_every) == (emulation.multiplier, emulation.present_every) {
            return;
        }
        (emulation.multiplier, emulation.present_every) = (multiplier, present_every);
        let vblanks = if every_image { 1.0 } else { f64::from(present_every) / f64::from(multiplier) };
        self.core.lock().renderer.set_image_period(Duration::from_secs_f64(vblanks / REFRESH_RATE));
        log::info!(
            target: "HW.GPU",
            "Emulated display at {:.0} Hz, one of {present_every} of its images presented{}",
            REFRESH_RATE * f64::from(multiplier),
            if every_image { ", at 60 Hz" } else { "" }
        );
    }
    fn report(&self, core: &mut GpuCore, taken: TakenLists) {
        for line in report::report(&self.figures, taken, &self.memory.guard.take_figures(), &core.take_repeats()) {
            log::info!(target: "HW.GPU", "{line}");
        }
        let errors = report::take_errors(&self.figures);
        if errors != 0 {
            log::error!(
                target: "HW.GPU",
                "Decoder thread: {errors} queued commands returned errors in the last {} vblanks",
                report::VBLANKS
            );
        }
    }
}
impl Emulation {
    fn period(&self) -> i64 {
        (FRAME_TICKS / u64::from(self.multiplier)) as i64
    }
}

impl Gpu {
    /// The caller binds [`Self::hooks`] to `memory` with `bind_rasterizer`.
    ///
    /// For a renderer that does not ask for a [`FrameLiveness`]. One that does has to have the same as the GPU: see
    /// [`Self::with_decoder`].
    pub fn new(
        memory: Arc<GuestMemory>,
        renderer: Box<dyn Renderer>,
        settings: Arc<Settings>,
        pacing: Arc<Pacing>,
        title_id: u64,
    ) -> Arc<Self> {
        let decoder = Decoder::of(&settings);
        Self::with_decoder(memory, renderer, settings, pacing, title_id, decoder, Arc::default())
    }
    /// `liveness` is the one that `renderer` was made with.
    pub fn with_decoder(
        memory: Arc<GuestMemory>,
        renderer: Box<dyn Renderer>,
        settings: Arc<Settings>,
        pacing: Arc<Pacing>,
        title_id: u64,
        decoder: Decoder,
        liveness: Arc<FrameLiveness>,
    ) -> Arc<Self> {
        let mut core = core_of(&memory, &liveness, renderer, &settings, title_id);
        let frame_figures = core.renderer.frame_state().map(|state| state.figures());
        let emulation = Emulation {
            queued_seq: 0,
            presents_queued: 0,
            ordinal: 0,
            scan: core.pica.scan_state(),
            draws_known: false,
            room: [0; 2],
            taken: TakenLists::default(),
            asked_multiplier: 1,
            multiplier: 1,
            present_every: 1,
            vblanks: 0,
            vblanks_to_report: 0,
            images: 0,
            to_end: None,
        };
        let front = Arc::new(Front {
            decoder,
            top_height: AtomicU32::new(core.pica.state.regs.screens[0].height()),
            refresh_period: AtomicU64::new(core.renderer.refresh_period().as_nanos() as u64),
            core: Mutex::new(core),
            memory,
            liveness,
            pacing,
            pace: Mutex::default(),
            queue: Mutex::default(),
            wake: Condvar::new(),
            idle: Condvar::new(),
            has_pending: AtomicBool::new(false),
            has_queued: AtomicBool::new(false),
            has_late: AtomicBool::new(false),
            done_seq: AtomicU64::new(0),
            presents_done: AtomicU64::new(0),
            decoder_id: OnceLock::new(),
            died: AtomicBool::new(false),
            spare: Spare::default(),
            figures: Figures::default(),
            emulation: Mutex::new(emulation),
            suppressed: AtomicBool::new(false),
            now: AtomicI64::new(0),
            next_vblank: AtomicI64::new(FRAME_TICKS as i64),
            outbox: Mutex::default(),
            frame_figures: Mutex::new(frame_figures),
        });
        frame_state::on_game_start();

        let thread = (decoder != Decoder::Off).then(|| {
            log::info!(target: "HW.GPU", "Commands are decoded on a thread of their own");
            if decoder == Decoder::Early {
                log::info!(target: "HW.GPU", "The game is told a command is done when it hands it over");
                front.memory.guard.track_references(true);
            }
            let front = front.clone();
            let thread = std::thread::Builder::new().name("GpuDecoder".into());
            thread.spawn(move || front.run_decoder()).expect("no thread for the GPU decoder")
        });
        Arc::new(Self { front, thread })
    }
    /// What memory is to be given. It does not keep the GPU alive, which owns the memory.
    pub fn hooks(self: &Arc<Self>) -> Arc<dyn RasterizerHooks> {
        Arc::new(Hooks(Arc::downgrade(self)))
    }

    /// Runs `work` with the core, once the decoder has nothing left to do: for the debugger, videos and the loading of
    /// the disk cache.
    pub fn with_core<R>(&self, work: impl FnOnce(&mut GpuCore) -> R) -> R {
        self.front.idle(GpuWait::Other, work)
    }
    /// The user's `load` folder, for the wide screen patch of the title.
    pub fn set_load_dir(&self, folder: PathBuf) {
        self.with_core(|core| {
            core.pica.set_load_dir(folder);
            core.pica.load_wide_patch(core.title_id);
        });
    }
    /// VBlanks per frame of the console that a frame rate patch in use asks for (`BundledMods::RefreshMultiplier`).
    /// The one before it.
    pub fn set_refresh_multiplier(&self, multiplier: u32) -> u32 {
        std::mem::replace(&mut self.front.emulation.lock().asked_multiplier, multiplier)
    }
    /// Guest cycles from the last VBlank to the next.
    pub fn vblank_period(&self) -> i64 {
        self.front.emulation.lock().period()
    }
    /// Drops the surfaces of the host GPU, written back to memory first if `flush` is set.
    pub fn clear_all(&self, flush: bool) {
        self.with_core(|core| {
            // The state may be about to be written out, page tables and all.
            core.memory.guard.disarm_all();
            let rasterizer = core.renderer.rasterizer();
            if flush {
                // While the surfaces it would be made between are still there.
                lend(rasterizer, |_| core.rules.settle());
            }
            rasterizer.clear_all(flush);
            // What was learnt of surfaces that are gone.
            core.reset_heuristics(&self.front.pace, ResetReason::ClearAll);
        });
    }
    /// Builds what the title used before, so that the game does not wait for it. That is long the first time after an update
    /// of the driver: `stop` ends it, and the rest comes while the game runs. Without this, `gsp` has it done when the title
    /// starts to draw.
    pub fn load_disk_resources(&self, stop: &AtomicBool, progress: LoadProgress<'_>) {
        self.with_core(|core| {
            if core.settings.use_disk_shader_cache {
                core.renderer.rasterizer().load_disk_resources(stop, progress);
            }
        });
    }
    /// Another renderer for the same game (`RecreateRenderer`). The old one is gone when this returns. `make` runs in
    /// between, for a surface that only one of them can have.
    pub fn replace_renderer(&self, make: impl FnOnce(&Arc<FrameLiveness>) -> Box<dyn Renderer>) {
        {
            // Works out the time between two images anew at the next VBlank, which the new one has not been told.
            let mut emulation = self.front.emulation.lock();
            if emulation.multiplier != 1 {
                emulation.present_every = 0;
            }
        }
        self.with_core(|core| {
            core.renderer = software_renderer(core.memory.clone(), &core.settings);
            core.renderer = make(&self.front.liveness);
            *self.front.frame_figures.lock() = core.renderer.frame_state().map(|state| state.figures());
            self.front.note_refresh_period(core);
            core.reset_heuristics(&self.front.pace, ResetReason::RendererReset);
            core.reset_heuristics(&self.front.pace, ResetReason::TitleSwitch);
            core.apply_settings(&core.settings.clone());
            core.pica.load_wide_patch(core.title_id);
            if core.settings.use_disk_shader_cache {
                core.renderer.rasterizer().load_disk_resources(&AtomicBool::new(false), &|_, _, _, _| {});
            }
            // All of the state goes to the new one, and what the old one compiled is of no use.
            let state = &mut core.pica.state;
            state.dirty = DirtyRegs::ALL;
            state.luts.dirty = Luts::new().dirty;
            for setup in [&mut state.vs, &mut state.gs] {
                setup.uniforms_dirty = true;
                setup.cached_shader = None;
            }
        });
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.front.stop_decoder();
            // It has logged why, if it panicked.
            let _ = thread.join();
        }
    }
}

impl RasterizerHooks for Gpu {
    fn flush(&self, addr: PAddr, len: u32) {
        self.front.idle(GpuWait::Other, |core| core.renderer.rasterizer().flush(addr, len));
    }
    fn invalidate(&self, addr: PAddr, len: u32) {
        self.front.idle(GpuWait::Other, |core| core.renderer.rasterizer().invalidate(addr, len));
    }
    fn flush_and_invalidate(&self, addr: PAddr, len: u32) {
        self.front.idle(GpuWait::Other, |core| core.renderer.rasterizer().flush_and_invalidate(addr, len));
    }
    fn has_pending(&self) -> bool {
        self.front.has_pending.load(SeqCst)
    }
    fn wait_idle(&self, why: GpuWait) {
        self.front.wait_idle(why);
    }
    fn note_access(&self, why: GpuWait) {
        self.front.figures.touch(why);
    }
    fn note_game_access(&self, addr: PAddr, len: u32, write: bool) {
        // The decoder's own reads are not the game's, and the rules are at work while it runs.
        if self.front.is_decoder() {
            return;
        }
        let core = &mut *self.front.core.lock();
        lend(core.renderer.rasterizer(), |_| core.rules.game_access(addr, addr.offset(len), write));
    }
    /// 0 for a register that does not exist. The C++ stops there.
    fn read_reg(&self, addr: VAddr) -> u32 {
        self.front.idle(GpuWait::Register, |core| core.read_reg(addr))
    }
    /// What it starts counts as handed over at the time last told to `submit` or `vblank`.
    fn write_reg(&self, addr: VAddr, value: u32) {
        self.front.wait_idle(GpuWait::Register);
        self.front.here(|core, work| core.write_reg(work, addr, value));
    }
}

impl GpuPort for Gpu {
    fn submit(&self, now: i64, command: &GxCommand) -> KResult {
        self.front.submit(now, command)
    }
    fn set_buffer_swap(&self, screen: u32, info: &FramebufferInfo) {
        self.front.set_buffer_swap(screen, info);
    }
    fn set_color_fill(&self, fill: u32) {
        self.front.idle(GpuWait::BufferSwap, |core| core.color_fill(fill));
    }
    /// `now` is the time the VBlank was due, also where the emulation comes to it a little later.
    fn vblank(&self, now: i64) {
        self.front.vblank(now);
    }
    fn end_frame(&self) {
        let ended = self.front.emulation.lock().to_end.take();
        if let Some(vblank) = ended {
            self.front.core.lock().end_image(vblank, &self.front.times());
        }
    }
    fn completes_early(&self) -> bool {
        self.front.decoder == Decoder::Early
    }
    fn take_interrupts(&self, out: &mut Vec<RaisedInterrupt>) {
        self.front.deliver_late();
        out.append(&mut self.front.outbox.lock());
    }

    fn switch_disk_resources(&self, title_id: u64) {
        self.with_core(|core| core.renderer.rasterizer().switch_disk_resources(title_id));
    }
    fn disk_resources_load_crashed(&self) -> bool {
        let mut core = self.front.core.lock();
        let title_id = core.title_id;
        core.renderer.rasterizer().disk_resources_load_crashed(title_id)
    }
    fn apply_settings(&self, settings: &Arc<Settings>, title_id: u64) {
        self.with_core(|core| {
            if core.title_id != title_id {
                core.title_id = title_id;
                core.reset_heuristics(&self.front.pace, ResetReason::TitleSwitch);
                core.pica.load_wide_patch(title_id);
                core.renderer.set_title(title_id);
            }
            core.apply_settings(settings);
        });
    }
    fn reset_heuristics(&self, reason: ResetReason) {
        self.with_core(|core| core.reset_heuristics(&self.front.pace, reason));
    }

    fn set_window(&self, display: Display, window: Option<NativeWindow>) {
        let mut core = self.front.core.lock();
        core.renderer.set_window(display, window);
        core.note_screen_changed();
        self.front.note_refresh_period(&core);
    }
    fn resize(&self, display: Display, width: u32, height: u32, portrait: bool) {
        let mut core = self.front.core.lock();
        core.renderer.resize(display, width, height, portrait);
        core.note_screen_changed();
    }
    fn set_visible(&self, display: Display, visible: bool) {
        let mut core = self.front.core.lock();
        if display == Display::Secondary {
            core.second_window_visible = visible;
        }
        core.renderer.set_visible(display, visible);
        core.note_screen_changed();
    }
    fn redraw(&self) {
        let mut core = self.front.core.lock();
        core.note_screen_changed();
        core.renderer.redraw(Display::Primary);
        if core.second_window_visible {
            core.renderer.redraw(Display::Secondary);
        }
    }
    /// At the size of the main window, or of the console's screens if there is none. A renderer that takes the picture
    /// with its next image has the last frame drawn again for it.
    fn screenshot(&self) -> Option<Screenshot> {
        const PATIENCE: Duration = Duration::from_millis(500);
        let (sender, picture) = mpsc::channel();
        {
            let mut core = self.front.core.lock();
            let window = core.renderer.frame_state().and_then(|state| state.layouts[0]);
            let layout = window.unwrap_or_else(|| FramebufferLayout::from_scale(1, false, false, &core.settings));
            let done = Box::new(move |shot| drop(sender.send(shot)));
            core.renderer.screenshot(layout.width, layout.height, done);
            if let Ok(shot) = picture.try_recv() {
                return Some(shot);
            }
            core.renderer.redraw(Display::Primary);
        }
        picture.recv_timeout(PATIENCE).ok()
    }
    fn set_free_camera(&self, matrix: &[f32; 16], skip_2d: bool) {
        self.with_core(|core| core.renderer.rasterizer().set_free_camera(matrix, skip_2d));
    }
    fn last_gpu_time(&self) -> Option<u64> {
        let figures = self.front.frame_figures.lock().clone();
        let time =
            figures.map_or_else(|| self.front.core.lock().renderer.last_gpu_time(), |figures| figures.last_gpu_time());
        (!time.is_zero()).then_some(time.as_nanos() as u64)
    }
    fn want_gpu_time(&self, on: bool) {
        if let Some(figures) = &*self.front.frame_figures.lock() {
            return figures.want_gpu_time(on);
        }
        self.front.core.lock().renderer.want_gpu_time(on);
    }

    fn set_run_ahead_suppressed(&self, suppressed: bool) {
        self.front.suppressed.store(suppressed, Relaxed);
        // The decoder is told with each piece of work.
        if self.front.decoder == Decoder::Off {
            let mut core = self.front.core.lock();
            core.liveness.set_run_ahead_suppressed(suppressed);
            core.pica.set_run_ahead_suppressed(suppressed);
        }
    }
    /// Pages next to each other are taken together, for fewer lookups in the cache.
    fn invalidate_run_ahead_pages(&self, pages: &[PAddr]) {
        const PAGE: u32 = cal3ds_api::regions::PAGE_SIZE;
        if pages.is_empty() {
            return;
        }
        self.with_core(|core| {
            let rasterizer = core.renderer.rasterizer();
            for run in pages.chunk_by(|page, next| !page.is_null() && page.offset(PAGE) == *next) {
                if !run[0].is_null() {
                    rasterizer.invalidate(run[0], PAGE * run.len() as u32);
                }
            }
        });
    }

    /// With what is on its way to the game: interrupts that are not taken yet are in the state, and stay for the game that
    /// goes on. So the order to the state of the kernel does not matter, but a save state has to have the memory after
    /// this.
    fn save(&self, w: &mut StateWriter<'_>) {
        if w.mode() == StateMode::SaveState {
            self.clear_all(true);
        }
        self.front.wait_idle(GpuWait::Other);
        // Some of it is not registers but on its way: the end of a transfer would be lost.
        self.front.finish_held_transfer();
        w.section(*b"GPU ", 1, |w| {
            self.front.core.lock().pica.save(w);
            w.pod(&self.front.now.load(Relaxed));
            let outbox = self.front.outbox.lock();
            w.pod(&(outbox.len() as u32));
            for raised in &*outbox {
                w.pod(&(raised.id as u8));
                w.pod(&raised.submitted);
                w.pod(&raised.delay_ns);
            }
        });
    }
    /// A Run-Ahead checkpoint keeps what was learnt of the commands, so that the game goes on being told early.
    fn load(&self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let front = &*self.front;
        let saved = r.mode() == StateMode::SaveState;
        if saved {
            self.clear_all(false);
        }
        front.wait_idle(GpuWait::Other);
        {
            let mut emulation = front.emulation.lock();
            emulation.ordinal = 0;
            emulation.to_end = None;
            let mut queue = front.queue.lock();
            queue.late.clear();
            front.has_late.store(false, SeqCst);
            if saved {
                emulation.vblanks = 0;
                (emulation.multiplier, emulation.present_every) = (1, 1);
                emulation.draws_known = false;
                queue.learnt = Default::default();
            }
        }
        {
            let mut pace = front.pace.lock();
            pace.release_held();
            pace.clear_filled();
        }
        front.outbox.lock().clear();
        if saved {
            front.next_vblank.store(0, Relaxed);
        }

        r.section(*b"GPU ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let mut core = front.core.lock();
            core.pica.load(r)?;
            front.now.store(r.pod()?, Relaxed);
            let mut outbox = front.outbox.lock();
            for _ in 0..r.pod::<u32>()? {
                let id = interrupt_of(r.pod()?).ok_or(StateError::Invalid("GPU interrupt"))?;
                outbox.push(RaisedInterrupt { id, submitted: r.pod()?, delay_ns: r.pod()? });
            }
            core.liveness.note_screens(&core.pica.state.regs.screens);
            core.note_screen_changed();
            front.note_registers(&core);
            if saved {
                core.reset_heuristics(&front.pace, ResetReason::StateLoad);
                frame_state::on_game_start();
            }
            Ok(())
        })?;
        self.track_references();
        Ok(())
    }
    fn sync_next_vblank(&self, ticks: i64) {
        self.front.next_vblank.store(ticks, Relaxed);
        // The loading of the memory's state ends it.
        self.track_references();
    }
}
impl Gpu {
    fn track_references(&self) {
        if self.front.decoder == Decoder::Early {
            self.front.memory.guard.track_references(true);
        }
    }
}
fn interrupt_of(id: u8) -> Option<GspInterrupt> {
    use GspInterrupt::*;
    [Psc0, Psc1, Pdc0, Pdc1, Ppf, P3d, Dma].get(usize::from(id)).copied()
}

impl RasterizerHooks for Hooks {
    fn flush(&self, addr: PAddr, len: u32) {
        self.with((), |gpu| gpu.flush(addr, len));
    }
    fn invalidate(&self, addr: PAddr, len: u32) {
        self.with((), |gpu| gpu.invalidate(addr, len));
    }
    fn flush_and_invalidate(&self, addr: PAddr, len: u32) {
        self.with((), |gpu| gpu.flush_and_invalidate(addr, len));
    }
    fn has_pending(&self) -> bool {
        self.with(false, |gpu| gpu.has_pending())
    }
    fn wait_idle(&self, why: GpuWait) {
        self.with((), |gpu| gpu.wait_idle(why));
    }
    fn note_access(&self, why: GpuWait) {
        self.with((), |gpu| gpu.note_access(why));
    }
    fn note_game_access(&self, addr: PAddr, len: u32, write: bool) {
        self.with((), |gpu| gpu.note_game_access(addr, len, write));
    }
    fn read_reg(&self, addr: VAddr) -> u32 {
        self.with(0, |gpu| gpu.read_reg(addr))
    }
    fn write_reg(&self, addr: VAddr, value: u32) {
        self.with((), |gpu| gpu.write_reg(addr, value));
    }
}
impl Hooks {
    /// `otherwise` once the GPU is gone.
    fn with<R>(&self, otherwise: R, work: impl FnOnce(&Gpu) -> R) -> R {
        self.0.upgrade().map_or(otherwise, |gpu| work(&gpu))
    }
}
