// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/run_ahead_controller.cpp and run_ahead_checkpoint_context.cpp. Copyright Citra / Azahar
// Emulator Project contributors.
//! Unit `core-root-run-ahead`: Run-Ahead: input policy, RAM undo log, checkpoints and controller.
//!
//! Shows a frame of the future: runs it with the input of now, and rolls back if the input turns out different.
//! RAM comes back through `cal3ds_mem::run_ahead_ram`, the rest through a state in `StateMode::RunAhead`.
//!
//! Two things are taken out of the kernel while such a state is written or read, and put back after. The state would
//! hold the code of the title a second time, some 10 MiB each frame. And it would map all memory anew: the caches of the
//! GPU would drop what only they have, and the recompiler all its code.
//!
//! Where the C++ differs:
//! - It rolls back with code still translated from memory that is no longer there. Here such code goes as well.
//! - It writes over memory of a second process without a trace. Here a title with more than one does not run ahead.
//! - A hidden frame restarts the updates of HID as each other frame does. The C++ does not, so the times at which a game
//!   sees input depend on the rollbacks there.
//! - The GPU has finished before what a frame wrote is closed for changes; the C++ can miss its last writes.

use cal3ds_api::gpu::GpuWait;
use cal3ds_api::host::InputState;
use cal3ds_api::regions::PAGE_SIZE;
use cal3ds_api::settings::AudioEmulation;
use cal3ds_api::{ObjId, PAddr, StateMode, VAddr};
use cal3ds_common::speculation;
use cal3ds_hle::apt::Apt;
use cal3ds_hle::bundled_mods::BundledMods;
use cal3ds_hle::fs::Fs;
use cal3ds_hle::gsp::HiddenFrames;
use cal3ds_hle::hid::Hid;
use cal3ds_hle::ir::Ir;
use cal3ds_hle::movie::{Movie, PlayMode};
use cal3ds_kernel::process::{CodeSet, Process, VmManager, Vma, new_page_table, perm};
use cal3ds_kernel::{Kernel, Machine};
use cal3ds_mem::run_ahead_ram::{RamDelta, SLOTS};
use cal3ds_net::room_member::RoomMember;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::run_ahead_policy::{Action, FrameInput, InputSnapshot, MAX_FRAMES, RunAheadPolicy};
use crate::system::Backend;

/// Of the pad. Sticks are compared as the games see them.
const STICK_MAX: f32 = 154.0;
/// If the time of a frame is not known.
const FRAME_BUDGET_US: i64 = 16_667;
const TELEMETRY_PERIOD: u32 = 300;

/// What the frame is that has just ended, or that runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// A real one that is shown.
    #[default]
    Idle,
    /// The real one after a rollback. Nobody sees or hears it.
    Replay,
    /// One ahead that is not shown, because another follows.
    Priming,
    /// The one ahead that is shown.
    Running,
}

/// Memory areas of a process at a checkpoint, with [`VmManager::changes`].
struct Areas {
    process: ObjId,
    changes: u64,
    areas: Vec<Vma>,
}
#[derive(Default)]
struct Checkpoint {
    state: Vec<u8>,
    areas: Vec<Areas>,
}

/// Sums since the last report.
#[derive(Default)]
struct Telemetry {
    frames: u32,
    checkpoints: u32,
    checkpoint_time: Duration,
    rollbacks: u32,
    rollback_time: Duration,
    steps: u32,
    dirty_pages: usize,
    faults: u32,
}

/// What the controller keeps between frames.
#[derive(Default)]
pub struct RunAhead {
    policy: RunAheadPolicy,
    phase: Phase,
    ram: Option<RamDelta>,
    /// Oldest first. As many are in use as `ram` has slots filled.
    checkpoints: [Checkpoint; SLOTS],
    /// Written before the oldest one is given up.
    spare: Checkpoint,
    /// Stands in for the memory of the process while a state is written or read. To make one takes 9 MiB each time.
    stand_in: Option<VmManager>,
    depth: u32,
    /// Frames that follow before one is shown.
    remaining: u32,
    defer_intermediate: bool,
    /// The one checkpoint is for two frames.
    coalesced: bool,
    muted: bool,
    audio_depth: u32,
    /// The process whose view the undo log protects, and its [`VmManager::changes`] at that time.
    protected: Option<(ObjId, u64)>,
    /// The recompiler was told of Run-Ahead.
    cores_know: bool,
    async_disengages: u64,
    telemetry: Telemetry,
}

impl RunAhead {
    /// The memory map changed or something else happened that a replay cannot repeat.
    pub fn abort_speculation(&mut self) {
        speculation::note_abort();
    }
    pub fn is_active(&self) -> bool {
        self.phase != Phase::Idle
    }
    /// Frames ahead of the real one.
    pub fn depth(&self) -> u32 {
        self.policy.depth()
    }
    fn filled(&self) -> usize {
        self.ram.as_ref().map_or(0, RamDelta::filled_slots)
    }

    /// The oldest frame ahead was the real one.
    fn commit(&mut self) {
        if let Some(ram) = &mut self.ram {
            ram.commit();
            self.checkpoints.rotate_left(1);
        }
    }
    fn holds_memory(&self) -> bool {
        self.ram.is_some()
            || self.stand_in.is_some()
            || self.checkpoints.iter().chain([&self.spare]).any(|checkpoint| checkpoint.state.capacity() != 0)
    }
    /// Some 64 MiB.
    fn release(&mut self) {
        self.ram = None;
        self.protected = None;
        self.checkpoints = Default::default();
        self.spare = Checkpoint::default();
        self.stand_in = None;
    }
}

/// What is kept out of a state of Run-Ahead.
struct SetAside {
    spaces: Vec<(ObjId, VmManager)>,
    images: Vec<(ObjId, Vec<u8>)>,
}

impl SetAside {
    fn take(kernel: &mut Kernel, stand_in: &mut Option<VmManager>) -> Self {
        let processes: Vec<ObjId> = kernel.all::<Process>().map(|(id, _)| id).collect();
        let codes: Vec<ObjId> = kernel.all::<CodeSet>().map(|(id, _)| id).collect();
        let mem = kernel.mem.clone();
        let mut take_space = |id| {
            let process = kernel.get_mut::<Process>(id)?;
            let empty = stand_in.take().unwrap_or_else(|| VmManager::new(mem.space(&new_page_table())));
            Some((id, std::mem::replace(&mut process.vm, empty)))
        };
        let spaces = processes.into_iter().filter_map(&mut take_space).collect();
        let mut take_image = |id| Some((id, std::mem::take(&mut kernel.get_mut::<CodeSet>(id)?.memory)));
        let images = codes.into_iter().filter_map(&mut take_image).collect();
        Self { spaces, images }
    }

    /// To what was there before, or was loaded since.
    fn put_back(self, kernel: &mut Kernel, stand_in: &mut Option<VmManager>) {
        for (id, memory) in self.images {
            if let Some(code) = kernel.get_mut::<CodeSet>(id) {
                code.memory = memory;
            }
        }
        let mem = kernel.mem.clone();
        for (id, space) in self.spaces {
            // The table of the empty space, or of a process that did not exist yet.
            match kernel.get_mut::<Process>(id) {
                Some(process) => {
                    let empty = std::mem::replace(&mut process.vm, space);
                    mem.unregister_table(&empty.space.table);
                    *stand_in = Some(empty);
                }
                None => mem.unregister_table(&space.space.table),
            }
        }
    }
}

fn snapshot(input: &InputState) -> InputSnapshot {
    let axes = |[x, y]: [f32; 2]| ((x * STICK_MAX).round() as i16, (y * STICK_MAX).round() as i16);
    InputSnapshot {
        buttons: input.buttons,
        circle: axes(input.circle),
        c_stick: axes(input.c_stick),
        touch: input.touch.map(|[x, y]| (x, y)),
    }
}

fn micros(time: Duration) -> i64 {
    time.as_micros().try_into().unwrap_or(i64::MAX)
}

impl Backend {
    /// At a VBlank: commits, replays or stops, as the policy says.
    pub(crate) fn run_ahead_boundary(&mut self) {
        if matches!(self.run_ahead.phase, Phase::Replay | Phase::Priming)
            && let Some(hook) = self.machine.hooks.frame_begin
        {
            // `Machine::end_frame` was not called for this one. Without it HID would count its period from another time.
            hook(&mut self.machine);
        }
        if self.is_settled() {
            match self.run_ahead.phase {
                Phase::Priming => self.after_hidden_frame_ahead(),
                Phase::Replay => self.after_replay(),
                Phase::Idle | Phase::Running => self.after_shown_frame(),
            }
        } else {
            // What is under way ends as an event of the timing, which must not go back before that.
            if self.run_ahead.is_active() {
                self.run_ahead.async_disengages += 1;
            }
            self.disengage(self.configured_frames() > 0);
        }
        let active = self.run_ahead.is_active();
        self.machine.with::<Fs, _>(|fs, _| fs.set_run_ahead(active));
        self.run_ahead_engaged = active || self.configured_frames() > 0 || self.has_run_ahead_leftovers();
    }

    /// Back to the real frame, before a state, a reset or a settings change.
    pub(crate) fn run_ahead_disengage(&mut self) {
        // A frame that only seemed to do its work must not become the real one.
        self.leave_run_ahead(speculation::take_abort());
    }
    /// A program stopped with an error. In a frame ahead that can be for what such a frame leaves out: a save that does not
    /// read back as it was written. So the last real frame comes back, and what follows it is played as real: an error
    /// that is one comes again. `false` if this was real, or cannot be taken back. (The C++ stops in both cases.)
    pub(crate) fn take_back_fault(&mut self) -> bool {
        let can = self.run_ahead.filled() != 0 && self.is_settled();
        if can {
            log::info!("[RUNAHEAD] A program stopped in a frame ahead, which is taken back");
            self.leave_run_ahead(true);
        }
        can
    }
    fn leave_run_ahead(&mut self, undo: bool) {
        self.stop_and_undo(undo, false);
        self.machine.with::<Fs, _>(|fs, _| fs.set_run_ahead(false));
        // The process may be gone when Run-Ahead starts again.
        if let Some(ram) = &mut self.run_ahead.ram {
            ram.forget_space();
        }
        self.run_ahead.protected = None;
        // If it is off from now on, the next boundary lets go of memory and tells the cores.
        self.run_ahead_engaged = self.has_run_ahead_leftovers();
    }

    /// Smallest work time to report to the scheduler of the device, so that a rollback finds the cores fast. Zero if there
    /// is none.
    pub fn run_ahead_work_floor(&self) -> Duration {
        Duration::from_micros(self.run_ahead.policy.work_floor_us().try_into().unwrap_or(0))
    }

    fn configured_frames(&self) -> u32 {
        self.machine.settings.run_ahead_frames.try_into().unwrap_or(0)
    }
    fn has_run_ahead_leftovers(&self) -> bool {
        self.run_ahead.cores_know || self.run_ahead.holds_memory()
    }

    /// Whether everything that the title uses can be taken back.
    fn can_run_ahead(&mut self) -> bool {
        let m = &mut self.machine;
        let is_native = self.cores.iter().any(|core| core.cpu.is_native());
        // Even one that only reads would see frames that do not count.
        let is_debugged = self.gdb.as_ref().is_some_and(|gdb| gdb.is_connected());
        let has_hle_dsp = !self.has_lle_dsp && m.settings.audio_emulation == AudioEmulation::Hle;
        let is_fast_forwarded = m.ext.get::<BundledMods>().is_some_and(|mods| mods.refresh_multiplier() > 1);
        let has_movie = m.ext.get::<Movie>().is_some_and(|movie| movie.mode() != PlayMode::None);
        let is_in_room = m.ext.get::<Arc<RoomMember>>().is_some_and(|room| room.is_connected());
        if is_native
            || is_debugged
            || !has_hle_dsp
            || is_fast_forwarded
            || has_movie
            || is_in_room
            || self.dumper.is_some()
            || m.kernel.async_pending != 0
            || m.kernel.all::<Process>().count() != 1
        {
            return false;
        }
        let has_applet = m.with::<Apt, _>(|apt, _| apt.manager().has_active_applet());
        has_applet != Some(true) && m.with::<Hid, _>(|_, _| ()).is_some()
    }

    fn sample_input(&mut self) -> InputState {
        self.machine.with::<Hid, _>(|hid, m| hid.sample(m)).unwrap_or_default()
    }
    fn freeze_input(&mut self, input: Option<InputState>) {
        self.machine.with::<Hid, _>(|hid, _| hid.freeze(input));
        self.machine.with::<Ir, _>(|ir, _| ir.freeze(input));
    }
    fn set_audio(&mut self, muted: bool, depth: u32) {
        (self.run_ahead.muted, self.run_ahead.audio_depth) = (muted, depth);
        self.machine.dsp.set_run_ahead(muted, depth);
        self.machine.perf.set_run_ahead_audio(depth > 0);
    }
    /// Neither seen nor heard from now on, or both again.
    fn hide(&mut self, hidden: bool) {
        self.set_audio(hidden, self.run_ahead.audio_depth);
        let m = &mut self.machine;
        m.gpu.set_run_ahead_suppressed(hidden);
        if hidden {
            m.ext.insert(HiddenFrames);
        } else {
            m.ext.take::<HiddenFrames>();
        }
    }
    /// The clock of the pacing goes on from here. Otherwise it would see no time pass, or that of two frames.
    fn sync_limiter(&mut self) {
        self.limiter.sync(self.machine.timing.global_time_us());
    }
    fn tell_cores(&mut self, on: bool) -> bool {
        self.run_ahead.cores_know = on;
        self.cores.iter_mut().fold(false, |rebuilt, core| core.cpu.set_run_ahead(on) || rebuilt)
    }

    /// The first of two frames ahead has ended. The other follows in the same period of the screen.
    fn after_hidden_frame_ahead(&mut self) {
        let keep_margin = self.configured_frames() > 0;
        if self.takes_no_commit() {
            self.stop_and_undo(true, keep_margin);
        } else if self.run_ahead.remaining == 0 || !self.can_run_ahead() {
            self.disengage(keep_margin);
        } else if self.run_ahead.defer_intermediate && self.run_ahead.remaining == 1 {
            // While the input changes all the time, a checkpoint between the two would never be used.
            self.sync_limiter();
            self.hide(false);
            let run_ahead = &mut self.run_ahead;
            run_ahead.remaining = 0;
            run_ahead.coalesced = true;
            run_ahead.phase = Phase::Running;
        } else {
            self.sync_limiter();
            self.play_ahead(0, self.run_ahead.remaining, keep_margin);
        }
    }

    /// The real frame after a rollback has ended. In the same period of the screen it goes ahead again.
    fn after_replay(&mut self) {
        let configured = self.configured_frames();
        let depth = configured.min(MAX_FRAMES).min(self.run_ahead.depth);
        if depth == 0 || !self.can_run_ahead() {
            return self.disengage(configured > 0);
        }
        let input = self.sample_input();
        self.freeze_input(Some(input));
        self.run_ahead.policy.set_input(snapshot(&input));
        self.sync_limiter();
        self.play_ahead(0, depth, configured > 0);
    }

    fn after_shown_frame(&mut self) {
        let configured = self.configured_frames();
        let eligible = configured > 0 && self.can_run_ahead();
        let aborted = self.takes_no_commit();
        let input = if eligible { self.sample_input() } else { InputState::default() };
        let (emulated, work, _) = self.limiter.last_interval();
        // Tests want the same decisions on a busy computer.
        let work = if cfg!(test) { Duration::ZERO } else { work };
        let budget = Some(micros(emulated)).filter(|budget| *budget > 1000).unwrap_or(FRAME_BUDGET_US);
        let decision = self.run_ahead.policy.decide(&FrameInput {
            configured_frames: configured,
            eligible,
            aborted,
            input: snapshot(&input),
            last_work_us: micros(work),
            frame_budget_us: budget,
            intermediate_deferred: self.run_ahead.coalesced,
        });
        let keep_margin = configured > 0;
        match decision.action {
            Action::Bypass | Action::DisengageAndBypass => {
                self.stop_and_undo(aborted && decision.action == Action::DisengageAndBypass, keep_margin);
                if configured == 0 {
                    self.tell_cores(false);
                    self.run_ahead.release();
                } else if decision.action == Action::Bypass && eligible {
                    // Now, while sound is still mixed ahead, and not in the first frame that is played ahead.
                    self.tell_cores(true);
                }
            }
            Action::Prime => {
                if self.tell_cores(true) {
                    // The next frame translates everything anew. It is not the one to measure or to play ahead.
                    self.run_ahead.policy.disengage();
                } else {
                    self.run_ahead.depth = decision.depth;
                    self.run_ahead.defer_intermediate = false;
                    self.set_audio(self.run_ahead.muted, decision.depth);
                    self.freeze_input(Some(input));
                    self.play_ahead(0, decision.depth, keep_margin);
                }
            }
            Action::CommitAndStep => {
                self.note_step();
                let filled = self.run_ahead.filled() as u32;
                let run_ahead = &mut self.run_ahead;
                run_ahead.depth = decision.depth;
                run_ahead.defer_intermediate = false;
                let (commits, needed) = if std::mem::take(&mut run_ahead.coalesced) {
                    // Two frames at once. One more now, and the depth is reached again with the next.
                    (1, 1)
                } else if decision.depth > filled {
                    // One frame further ahead, without a hidden one.
                    (0, decision.depth - filled)
                } else {
                    // One. Two when it goes from two frames ahead to one.
                    (filled + 1 - decision.depth, 1)
                };
                self.set_audio(self.run_ahead.muted, decision.depth);
                self.freeze_input(Some(input));
                self.play_ahead(commits, needed, keep_margin);
            }
            Action::RollbackAndReplay => {
                self.note_step();
                self.run_ahead.depth = decision.depth;
                self.run_ahead.defer_intermediate = decision.defer_intermediate;
                self.set_audio(self.run_ahead.muted, decision.depth);
                if self.roll_back_to_checkpoint(true) {
                    self.freeze_input(Some(input));
                    self.hide(true);
                    self.run_ahead.phase = Phase::Replay;
                } else {
                    self.disengage(keep_margin);
                }
            }
        }
        let budget = self.run_ahead.policy.work_budget_us(budget);
        self.limiter.set_run_ahead_budget(Duration::from_micros(budget.try_into().unwrap_or(0)));
        self.report_run_ahead();
    }

    /// Whether the frame ahead that ended cannot become the real one: it left something out, or wrote too much memory.
    fn takes_no_commit(&self) -> bool {
        speculation::take_abort() | self.run_ahead.ram.as_ref().is_some_and(RamDelta::overflowed)
    }

    /// Commits that many frames, takes a checkpoint and starts the first of `frames`, of which the last is shown.
    fn play_ahead(&mut self, commits: u32, frames: u32, keep_margin: bool) {
        self.hide(frames > 1);
        if self.take_checkpoint(commits) {
            self.run_ahead.remaining = frames - 1;
            self.run_ahead.phase = if frames > 1 { Phase::Priming } else { Phase::Running };
        } else {
            self.disengage(keep_margin);
        }
    }

    /// The frames to commit are closed only once the state is written: until then the thread that decodes commands may
    /// still write what the last one drew, and the log has to see that.
    fn take_checkpoint(&mut self, commits: u32) -> bool {
        let start = Instant::now();
        let m = &mut self.machine;
        // `write_state` does that too, but while it needs what is set aside.
        m.run_deferred();
        m.collect();
        let slot = self.run_ahead.filled() - commits as usize;
        let title = m.kernel.all::<Process>().next().map(|(id, process)| (id, process.vm.changes()));
        let Some(title) = title.filter(|_| slot < SLOTS && m.kernel.async_pending == 0) else { return false };

        let mut checkpoint = std::mem::take(&mut self.run_ahead.spare);
        let areas = |(process, it): (ObjId, &Process)| Areas {
            process,
            changes: it.vm.changes(),
            areas: it.vm.areas().copied().collect(),
        };
        checkpoint.areas.clear();
        checkpoint.areas.extend(m.kernel.all::<Process>().map(areas));
        checkpoint.state.clear();
        m.mem.set_checkpoint_mode(true);
        let set_aside = SetAside::take(&mut m.kernel, &mut self.run_ahead.stand_in);
        self.write_state(StateMode::RunAhead, &mut checkpoint.state);
        let (m, run_ahead) = (&mut self.machine, &mut self.run_ahead);
        set_aside.put_back(&mut m.kernel, &mut run_ahead.stand_in);
        m.mem.set_checkpoint_mode(false);
        debug_assert!(!m.gpu.has_pending(), "writing the state waits for it");
        (0..commits).for_each(|_| run_ahead.commit());
        run_ahead.spare = std::mem::replace(&mut run_ahead.checkpoints[slot], checkpoint);

        // Nothing may write between this and the state.
        let ram = run_ahead.ram.get_or_insert_with(|| RamDelta::new(m.mem.clone()));
        if slot == 0 {
            m.mem.set_write_log(Some(ram.write_log()));
        }
        if run_ahead.protected != Some(title) {
            ram.forget_space();
            run_ahead.protected = Some(title);
        }
        if let Some(process) = m.kernel.get::<Process>(title.0) {
            ram.set_space(&process.vm.space.table, &process.vm.space);
        }
        if !ram.begin() {
            return false;
        }
        speculation::set_active(true);
        run_ahead.telemetry.checkpoints += 1;
        run_ahead.telemetry.checkpoint_time += start.elapsed();
        true
    }

    /// To the oldest checkpoint, which is used up with all others. `false` if there is none, or if the title had to start
    /// again. `keep_armed`: another checkpoint follows soon.
    fn roll_back_to_checkpoint(&mut self, keep_armed: bool) -> bool {
        if self.run_ahead.filled() == 0 {
            return false;
        }
        let start = Instant::now();
        self.set_audio(true, self.run_ahead.audio_depth);
        speculation::set_active(false);
        let m = &mut self.machine;
        // What the thread that decodes commands still writes has to be taken back too.
        m.gpu.wait_idle(GpuWait::Other);
        m.mem.set_checkpoint_mode(true);
        let Some(ram) = &mut self.run_ahead.ram else { return false };
        let pages = ram.restore(keep_armed);
        m.gpu.invalidate_run_ahead_pages(&pages);
        let set_aside = SetAside::take(&mut m.kernel, &mut self.run_ahead.stand_in);
        let checkpoint = std::mem::take(&mut self.run_ahead.checkpoints[0]);
        let result = self.read_state(StateMode::RunAhead, &checkpoint.state);
        self.run_ahead.coalesced = false;
        if result.is_ok() {
            set_aside.put_back(&mut self.machine.kernel, &mut self.run_ahead.stand_in);
            for (addr, len) in restore_areas(&mut self.machine, &checkpoint.areas, &pages) {
                self.cores.iter_mut().for_each(|core| core.cpu.invalidate_code(addr, len));
            }
            // A program can switch the plugin loader, which is a setting and so is not rolled back.
            self.apply_plugin_settings();
        }
        self.machine.mem.set_checkpoint_mode(false);
        self.run_ahead.checkpoints[0] = checkpoint;
        if result.is_err() {
            // The title has started again, with another process.
            self.run_ahead.protected = None;
        }
        self.run_ahead.telemetry.rollbacks += 1;
        self.run_ahead.telemetry.rollback_time += start.elapsed();
        result.is_ok()
    }

    fn stop_and_undo(&mut self, undo: bool, keep_margin: bool) {
        if undo && self.is_settled() {
            self.roll_back_to_checkpoint(false);
        }
        self.disengage(keep_margin);
    }

    /// Goes on from here as the real frame. `keep_margin`: Run-Ahead only pauses. Then sound and pacing stay as they are, or
    /// a short pause would be heard, and the next picture would be handed over too early.
    fn disengage(&mut self, keep_margin: bool) {
        speculation::set_active(false);
        speculation::take_abort();
        let was_active = self.run_ahead.is_active() || self.run_ahead.filled() != 0;
        if !was_active {
            if !keep_margin {
                self.set_audio(false, 0);
            }
            return;
        }
        self.set_audio(false, if keep_margin { self.run_ahead.audio_depth } else { 0 });
        self.hide(false);
        self.freeze_input(None);
        // Its last writes would come after the log is closed, and a page they are kept from is missing in the next one.
        self.machine.gpu.wait_idle(GpuWait::Other);
        if let Some(ram) = &mut self.run_ahead.ram {
            ram.end();
        }
        self.machine.mem.set_write_log(None);
        self.sync_limiter();
        let run_ahead = &mut self.run_ahead;
        run_ahead.coalesced = false;
        run_ahead.defer_intermediate = false;
        (run_ahead.depth, run_ahead.remaining) = (0, 0);
        run_ahead.phase = Phase::Idle;
        run_ahead.policy.disengage();
        if !keep_margin {
            self.limiter.set_run_ahead_budget(Duration::ZERO);
        }
    }

    /// Before the frame is committed or taken back.
    fn note_step(&mut self) {
        let run_ahead = &mut self.run_ahead;
        run_ahead.telemetry.steps += 1;
        if let Some(ram) = &run_ahead.ram {
            run_ahead.telemetry.dirty_pages += ram.dirty_pages();
            run_ahead.telemetry.faults += ram.last_faults();
        }
    }
    fn report_run_ahead(&mut self) {
        let run_ahead = &mut self.run_ahead;
        run_ahead.telemetry.frames += 1;
        if run_ahead.telemetry.frames < TELEMETRY_PERIOD {
            return;
        }
        let sums = std::mem::take(&mut run_ahead.telemetry);
        let stats = run_ahead.policy.stats();
        let mean = |sum: f64, count: u32| sum / f64::from(count.max(1));
        let micros = |time: Duration| time.as_secs_f64() * 1e6;
        let all = (stats.committed + stats.rolled_back).max(1);
        log::info!(
            "[RUNAHEAD] depth={} commits={} ({:.1}%) rollbacks={} defer={} primes={} async={} aborts={} overload={} \
             stepdowns={} ckpt={:.0}us ({} KiB) rb={:.0}us dirty={:.0}pg hot={}pg faults={:.1}/f",
            run_ahead.policy.depth(),
            stats.committed,
            100.0 * stats.committed as f64 / all as f64,
            stats.rolled_back,
            stats.deferred,
            stats.primed,
            run_ahead.async_disengages,
            stats.aborted,
            stats.overloads,
            stats.step_downs,
            mean(micros(sums.checkpoint_time), sums.checkpoints),
            run_ahead.checkpoints[0].state.len() / 1024,
            mean(micros(sums.rollback_time), sums.rollbacks),
            mean(sums.dirty_pages as f64, sums.steps),
            run_ahead.ram.as_ref().map_or(0, RamDelta::hot_pages),
            mean(sums.faults.into(), sums.steps),
        );
    }
}

/// Maps what was mapped at the checkpoint, and returns where translated code may be of other memory than is there now.
/// `pages` were restored, and are in order.
fn restore_areas(m: &mut Machine, checkpoint: &[Areas], pages: &[PAddr]) -> Vec<(VAddr, u32)> {
    let is_code = |area: &&Vma| area.permissions & perm::EXECUTE != 0;
    let mut stale = Vec::new();
    for Areas { process, changes, areas } in checkpoint {
        let Some(process) = m.kernel.get_mut::<Process>(*process) else { continue };
        if process.vm.changes() != *changes {
            let gone = process.vm.areas().filter(is_code).filter(|area| !areas.contains(area));
            stale.extend(gone.map(|area| (area.base, area.size)));
            process.vm.restore(areas);
        }
        for area in areas.iter().filter(is_code) {
            let Some(backing) = area.backing else { continue };
            let first = pages.partition_point(|page| page.0 < backing.0);
            let inside = pages[first..].iter().take_while(|page| page.0 - backing.0 < area.size);
            stale.extend(inside.map(|page| (area.base.offset(page.0 - backing.0), PAGE_SIZE)));
        }
    }
    stale
}

#[cfg(test)]
mod tests;
