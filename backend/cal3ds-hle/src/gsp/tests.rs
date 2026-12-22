// SPDX-License-Identifier: GPL-3.0-or-later
//! `gsp::Gpu` as a program sees it: commands over IPC and the block of shared memory, with a GPU that writes down what it
//! is asked for.

use super::*;
use crate::services::testing::Rig;
use cal3ds_api::gpu::{FramebufferInfo, GpuPort, RasterizerHooks, ResetReason, Screenshot};
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_api::regions::{SHARED_MEMORY_VADDR, VRAM_VADDR};
use cal3ds_api::{Settings, StateMode};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{copy_handles, header, static_buffer};
use cal3ds_kernel::objects::{NewThread, Reset, ThreadStatus};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

const TITLE: u64 = 0x0004_0000_1234_5600;
/// Super Mario 3D Land, which needs slow texture copies.
const SLOW_COPY_TITLE: u64 = 0x0004_0000_0005_4000;

#[derive(Default)]
struct Seen {
    regs: HashMap<u32, u32>,
    writes: Vec<(u32, u32)>,
    commands: Vec<GxCommand>,
    /// Given to the next command in place of success.
    results: VecDeque<ResultCode>,
    raised: Vec<RaisedInterrupt>,
    /// Raised by the next write of a register.
    raised_by_write: Vec<RaisedInterrupt>,
    swaps: Vec<(u32, FramebufferInfo)>,
    fills: Vec<u32>,
    /// Titles of `apply_settings` and `switch_disk_resources`.
    applied: Vec<u64>,
    switched: Vec<u64>,
    crashed: bool,
}
#[derive(Default)]
struct FakeGpu(Mutex<Seen>);
impl FakeGpu {
    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.0.lock().unwrap()
    }
}
#[rustfmt::skip]
impl RasterizerHooks for FakeGpu {
    fn flush(&self, _: PAddr, _: u32) {}
    fn invalidate(&self, _: PAddr, _: u32) {}
    fn flush_and_invalidate(&self, _: PAddr, _: u32) {}
    fn has_pending(&self) -> bool { false }
    fn wait_idle(&self, _: GpuWait) {}
    fn note_access(&self, _: GpuWait) {}
    fn note_game_access(&self, _: PAddr, _: u32, _: bool) {}
    fn read_reg(&self, addr: VAddr) -> u32 { self.seen().regs.get(&addr.0).copied().unwrap_or(0) }
    fn write_reg(&self, addr: VAddr, value: u32) {
        let mut seen = self.seen();
        seen.regs.insert(addr.0, value);
        seen.writes.push((addr.0, value));
        let mut raised = std::mem::take(&mut seen.raised_by_write);
        seen.raised.append(&mut raised);
    }
}
#[rustfmt::skip]
impl GpuPort for FakeGpu {
    fn submit(&self, _: i64, command: &GxCommand) -> KResult {
        let mut seen = self.seen();
        seen.commands.push(*command);
        seen.results.pop_front().map_or(Ok(()), Err)
    }
    fn set_buffer_swap(&self, screen: u32, info: &FramebufferInfo) { self.seen().swaps.push((screen, *info)); }
    fn set_color_fill(&self, fill: u32) { self.seen().fills.push(fill); }
    fn vblank(&self, _: i64) {}
    fn end_frame(&self) {}
    fn completes_early(&self) -> bool { false }
    fn take_interrupts(&self, out: &mut Vec<RaisedInterrupt>) { out.append(&mut self.seen().raised); }
    fn switch_disk_resources(&self, title: u64) { self.seen().switched.push(title); }
    fn disk_resources_load_crashed(&self) -> bool { self.seen().crashed }
    fn apply_settings(&self, _: &Arc<Settings>, title: u64) { self.seen().applied.push(title); }
    fn reset_heuristics(&self, _: ResetReason) {}
    fn set_window(&self, _: Display, _: Option<NativeWindow>) {}
    fn resize(&self, _: Display, _: u32, _: u32, _: bool) {}
    fn set_visible(&self, _: Display, _: bool) {}
    fn redraw(&self) {}
    fn screenshot(&self) -> Option<Screenshot> { None }
    fn set_free_camera(&self, _: &[f32; 16], _: bool) {}
    fn last_gpu_time(&self) -> Option<u64> { None }
    fn want_gpu_time(&self, _: bool) {}
    fn set_run_ahead_suppressed(&self, _: bool) {}
    fn invalidate_run_ahead_pages(&self, _: &[PAddr]) {}
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
    fn sync_next_vblank(&self, _: i64) {}
}

struct Bench {
    rig: Rig,
    gpu: Arc<FakeGpu>,
}
/// A session, and the event of its interrupts once it registered.
struct Peer {
    session: KRef,
    event: KRef,
}

impl Bench {
    fn new() -> Self {
        Self::with(TITLE, |_| {})
    }
    fn with(title: u64, change: impl FnOnce(&mut Settings)) -> Self {
        let mut rig = Rig::new();
        let gpu = Arc::new(FakeGpu::default());
        rig.m.gpu = gpu.clone();
        change(Arc::make_mut(&mut rig.m.settings));
        let code_set = rig.m.kernel.get::<Process>(rig.process).unwrap().code_set.id();
        rig.m.kernel.get_mut::<CodeSet>(code_set).unwrap().program_id = title;
        install::<Gsp>(&mut rig.m);
        Self { rig, gpu }
    }
    fn gsp<R>(&mut self, f: impl FnOnce(&mut Gsp, &mut Machine) -> R) -> R {
        self.rig.m.with::<Gsp, R>(f).unwrap()
    }
    fn block(&mut self) -> ObjId {
        self.gsp(|gsp, _| gsp.shared_memory.id())
    }
    /// Shared memory through the mapping of the program.
    fn at(&self, offset: u32) -> VAddr {
        VAddr(SHARED_MEMORY_VADDR + offset)
    }
    fn peek<T: Pod>(&self, offset: u32) -> T {
        self.rig.space().read(self.at(offset))
    }
    fn poke<T: Pod>(&self, offset: u32, value: T) {
        self.rig.space().write(self.at(offset), value);
    }
    /// Maps shared memory, as the program does with the first handle that it gets.
    fn map(&mut self) {
        let (block, process) = (self.block(), self.rig.process);
        let rw = perm::READ | perm::WRITE;
        self.rig.m.kernel.map_shared_memory(block, process, self.at(0), rw, perm::DONT_CARE).unwrap();
    }
    fn connect(&mut self) -> Peer {
        let session = self.rig.connect("gsp::Gpu").unwrap();
        Peer { session, event: self.rig.m.kernel.create_event(Reset::OneShot, "test") }
    }
    /// Returns result and thread index.
    fn register(&mut self, peer: &Peer, flags: u32) -> [u32; 2] {
        let event = self.rig.give(&peer.event);
        let reply = self.rig.call(&peer.session, &[header(0x13, 1, 2), flags, copy_handles(1), event]);
        assert_eq!((reply[0], reply[3]), (header(0x13, 2, 2), copy_handles(1)));
        let block = self.rig.m.kernel.resolve(self.rig.process, reply[4]).unwrap();
        assert_eq!(block.id(), self.block());
        [reply[1], reply[2]]
    }
    /// The plain start of a program: connected, registered, and with the right.
    fn start(title: u64, flags: u32, change: impl FnOnce(&mut Settings)) -> (Self, Peer) {
        let mut bench = Self::with(title, change);
        bench.map();
        let peer = bench.connect();
        assert_eq!(bench.register(&peer, flags), [0x2A07, 0]);
        assert_eq!(bench.acquire(&peer, false), 0);
        (bench, peer)
    }
    fn result(&mut self, peer: &Peer, command: &[u32]) -> u32 {
        self.rig.call(&peer.session, command)[1]
    }
    fn acquire_command(&mut self, force: bool) -> [u32; 4] {
        let process = self.rig.m.kernel.strong(self.rig.process).unwrap();
        [header(0x16, 1, 2), force.into(), copy_handles(1), self.rig.give(&process)]
    }
    fn acquire(&mut self, peer: &Peer, force: bool) -> u32 {
        let command = self.acquire_command(force);
        self.result(peer, &command)
    }
    fn try_acquire(&mut self, peer: &Peer) -> u32 {
        let [_, _, handles, process] = self.acquire_command(false);
        self.result(peer, &[header(0x15, 0, 2), handles, process])
    }
    fn release(&mut self, peer: &Peer) {
        assert_eq!(self.result(peer, &[header(0x17, 0, 0)]), 0);
    }
    fn raise(&mut self, id: GspInterrupt) {
        let submitted = self.rig.m.timing.global_ticks();
        self.gpu.seen().raised.push(RaisedInterrupt { id, submitted, delay_ns: 0 });
        self.rig.m.pump_ports();
        self.rig.m.deliver_wakes();
    }
    fn relay(&self, client: usize) -> RelayQueue {
        self.peek(RelayQueue::at(client))
    }
    /// Whether the event is signalled; clears it.
    fn take_signal(&mut self, peer: &Peer) -> bool {
        let signalled = self.rig.m.kernel.get::<Event>(peer.event.id()).unwrap().signalled;
        self.rig.m.kernel.clear(peer.event.id());
        signalled
    }
    /// Another thread of the program, for when one sleeps. Commands come from it until the next change of `rig.thread`.
    fn other_thread(&mut self) -> ObjId {
        let new = NewThread {
            name: "other".into(),
            entry: VAddr(0x10_0000),
            priority: 49,
            arg: 0,
            processor: 0,
            stack_top: VAddr(0),
            owner: self.rig.process,
            ready: true,
        };
        let thread = self.rig.m.kernel.create_thread(&mut self.rig.m.timing, new).unwrap();
        // The kernel keeps it.
        std::mem::replace(&mut self.rig.thread, thread.id())
    }
    fn status(&self, thread: ObjId) -> ThreadStatus {
        self.rig.m.kernel.get::<Thread>(thread).unwrap().status
    }
    fn reply_of(&self, thread: ObjId) -> [u32; 2] {
        self.rig.space().read(self.rig.m.kernel.get::<Thread>(thread).unwrap().command_buffer())
    }
    /// Puts commands behind each other from `index` on.
    fn queue(&self, client: usize, index: u8, commands: &[[u32; 8]]) {
        let at = CommandQueue::at(client);
        for (slot, command) in (usize::from(index)..).zip(commands) {
            self.poke(at + 0x20 + 0x20 * (slot % 15) as u32, *command);
        }
        self.poke(at, [index, commands.len() as u8, 0, 0]);
    }
    fn trigger(&mut self, peer: &Peer) {
        assert_eq!(self.result(peer, &[header(0xC, 0, 0)]), 0);
    }
    /// A static buffer of a command in the memory of the program.
    fn statics(&self, slot: u32, id: u8, words: &[u32]) -> [u32; 2] {
        let at = self.rig.memory().offset(0x100 * slot);
        self.rig.space().write_block(at, bytemuck::cast_slice(words));
        [static_buffer(4 * words.len() as u32, id), at.0]
    }
}

fn info(left: u32, right: u32, stride: u32, format: u32) -> FrameBufferInfo {
    FrameBufferInfo { active: 0, left: VAddr(left), right: VAddr(right), stride, format, shown: 0, unknown: 0 }
}
fn update(index: u8, dirty: u8, info: [FrameBufferInfo; 2]) -> FramebufferUpdate {
    FramebufferUpdate { index, dirty, pad: 0, info, pad2: 0 }
}

#[test]
fn results_are_those_of_the_console() {
    let results = [
        (NO_PERMISSION, 0xD820_2A06),
        (FIRST_INITIALIZATION, 0x2A07),
        (FORCE_MODE_CANCELED, 0x0120_2A08),
        (ALREADY_DONE, 0x2BEB),
        (GPU_RIGHT_BUSY, 0xC840_2BF0),
        (INVALID_BUFFER, 0xE0E0_2BF5),
        (INVALID_PRIORITY, 0xE0E0_2BE8),
        (NOT_SUPPORTED, 0xE0C0_2BF4),
        (REGS_OUT_OF_RANGE, 0xE0E0_2A01),
        (REGS_MISALIGNED, 0xE0E0_2BF2),
        (REGS_INVALID_SIZE, 0xE0E0_2BEC),
    ];
    for (code, raw) in results {
        assert_eq!(code.0, raw, "{code:?}");
    }
}

#[test]
fn each_client_has_a_thread_and_only_the_first_registration_is_special() {
    let mut b = Bench::new();
    b.map();
    // Does not take one.
    let _lcd = b.rig.connect("gsp::Lcd").unwrap();
    let peers = [b.connect(), b.connect(), b.connect(), b.connect()];
    assert!(b.rig.connect("gsp::Gpu").is_err());
    b.poke(0x40, RelayQueue { index: 3, count: 4, error: 1, config: 1, missed: [5, 6], slots: [7; 0x34] });
    assert_eq!(b.register(&peers[1], 0), [0x2A07, 1]);
    let queue = b.relay(1);
    assert_eq!((queue.index, queue.count, queue.error, queue.config, queue.missed), (0, 0, 0, 0, [0; 2]));
    assert_eq!(queue.slots, [7; 0x34]);
    assert_eq!(b.register(&peers[0], 0), [0, 0]);
    assert_eq!(b.register(&peers[1], 0), [0, 1]);
    // The number of who leaves is the next one's.
    let [_, _, third, _] = peers;
    drop(third);
    b.rig.m.collect();
    let next = b.connect();
    assert_eq!(b.register(&next, 0), [0, 2]);
}

#[test]
fn interrupts_of_the_screens_go_to_all_and_others_to_who_draws() {
    let (mut b, first) = Bench::start(TITLE, 0, |_| {});
    let second = b.connect();
    b.register(&second, 0);
    b.raise(GspInterrupt::P3d);
    b.raise(GspInterrupt::Pdc0);
    assert_eq!((b.relay(0).count, b.relay(1).count), (2, 1));
    assert_eq!(b.relay(0).slots[..2], [5, 2]);
    assert_eq!(b.relay(1).slots[0], 2);
    assert!(b.take_signal(&first) && b.take_signal(&second));

    // Who does not want them.
    b.poke(RelayQueue::at(1) + 3, 1u8);
    b.raise(GspInterrupt::Pdc1);
    assert_eq!((b.relay(0).count, b.relay(1).count, b.relay(1).missed), (3, 1, [0; 2]));
    // Nobody draws, or is not registered.
    b.release(&first);
    b.raise(GspInterrupt::P3d);
    assert_eq!(b.relay(0).count, 3);
    assert_eq!(b.result(&first, &[header(0x14, 0, 0)]), 0);
    b.raise(GspInterrupt::Pdc1);
    assert_eq!(b.relay(0).count, 3);
}

#[test]
fn a_full_queue_drops_those_of_the_screens_first() {
    let (mut b, peer) = Bench::start(TITLE, 0, |_| {});
    b.poke(0, [0x30u8, 0x1F]);
    b.raise(GspInterrupt::Pdc0);
    let queue = b.relay(0);
    // It goes round.
    assert_eq!((queue.count, queue.slots[(0x30 + 0x1F) % 0x34]), (0x20, 2));
    b.take_signal(&peer);
    b.raise(GspInterrupt::Pdc0);
    b.raise(GspInterrupt::Pdc1);
    b.raise(GspInterrupt::Pdc1);
    assert_eq!((b.relay(0).count, b.relay(0).missed, b.relay(0).error), (0x20, [1, 2], 0));
    assert!(!b.take_signal(&peer));

    b.poke(1, 0x33u8);
    b.raise(GspInterrupt::Psc1);
    assert_eq!((b.relay(0).count, b.relay(0).error), (0x34, 0));
    assert!(b.take_signal(&peer));
    b.raise(GspInterrupt::Psc1);
    assert_eq!((b.relay(0).count, b.relay(0).error), (0x34, 1));
    assert!(!b.take_signal(&peer));
}

#[test]
fn the_right_goes_round_in_order() {
    let (mut b, first) = Bench::start(TITLE, 0, |_| {});
    let (second, third) = (b.connect(), b.connect());
    assert_eq!(b.acquire(&first, false), ALREADY_DONE.0);
    assert_eq!(b.try_acquire(&second), GPU_RIGHT_BUSY.0);
    assert_eq!(b.result(&second, &[header(5, 8, 0), 0, 0, 0, 0, 0, 0, 0, 0]), NO_PERMISSION.0);

    let command = b.acquire_command(false);
    b.rig.send(&third.session, &command);
    let waits_first = b.other_thread();
    let command = b.acquire_command(false);
    b.rig.send(&second.session, &command);
    let waits_second = b.other_thread();
    assert_eq!([b.status(waits_first), b.status(waits_second)], [ThreadStatus::WaitHle; 2]);

    // Not by who does not have it.
    b.release(&second);
    assert_eq!(b.gsp(|gsp, _| gsp.active_client()), Some(0));
    // A mark from before does not count.
    b.poke(FramebufferUpdate::at(2, 0), [0u8, 1]);
    b.release(&first);
    assert_eq!(b.gsp(|gsp, _| gsp.active_client()), Some(2));
    assert_eq!(b.peek::<[u8; 2]>(FramebufferUpdate::at(2, 0)), [0, 0]);
    assert_eq!((b.reply_of(waits_first), b.status(waits_second)), ([header(0x16, 1, 0), 0], ThreadStatus::WaitHle));
    assert_ne!(b.status(waits_first), ThreadStatus::WaitHle);
    // Who has it leaves.
    drop(third);
    b.rig.m.collect();
    b.rig.m.deliver_wakes();
    assert_eq!(b.gsp(|gsp, _| gsp.active_client()), Some(1));
    assert_eq!(b.reply_of(waits_second), [header(0x16, 1, 0), 0]);
    assert_eq!(b.gpu.seen().applied, [TITLE; 3]);
    assert_eq!(b.gpu.seen().switched, [TITLE; 3]);
}

#[test]
fn force_takes_the_right_once_and_sends_others_away() {
    let (mut b, first) = Bench::start(TITLE, 0, |_| {});
    let (second, third) = (b.connect(), b.connect());
    let command = b.acquire_command(false);
    b.rig.send(&third.session, &command);
    let waits = b.other_thread();
    // Anyone may turn the screens on before that.
    assert_eq!(b.result(&second, &[header(0xB, 1, 0), 0]), 0);
    b.gpu.seen().fills.clear();

    assert_eq!(b.acquire(&second, true), 0);
    assert_eq!(b.gsp(|gsp, _| gsp.active_client()), Some(1));
    // The reset turned them black.
    assert_eq!(b.gpu.seen().fills, [1 << 24]);
    assert_eq!(b.result(&first, &[header(0xB, 1, 0), 0]), NO_PERMISSION.0);
    assert_eq!(b.result(&first, &[header(0xB, 1, 0), 1]), 0);
    assert_eq!(b.result(&second, &[header(0xB, 1, 0), 0]), 0);
    assert_eq!(b.gpu.seen().fills, [1 << 24, 1 << 24, 0]);

    // A second time it waits as well, and gets it before who waits without.
    let command = b.acquire_command(true);
    b.rig.send(&first.session, &command);
    let waits_forced = b.other_thread();
    assert_eq!(b.status(waits_forced), ThreadStatus::WaitHle);
    b.release(&second);
    assert_eq!(b.reply_of(waits), [header(0x16, 1, 0), FORCE_MODE_CANCELED.0]);
    assert_eq!(b.reply_of(waits_forced), [header(0x16, 1, 0), 0]);
    assert_eq!(b.gsp(|gsp, _| (gsp.active_client(), gsp.canceled.len())), (Some(0), 0));
    // The screens stay on this time.
    assert_eq!(b.gpu.seen().fills.len(), 3);
    // Awake again, and it comes before the others.
    b.rig.thread = waits;
    b.release(&first);
    assert_eq!(b.acquire(&second, false), FORCE_MODE_CANCELED.0);
    assert_eq!(b.gsp(|gsp, _| gsp.active_client()), None);
    assert_eq!(b.try_acquire(&second), 0);
}

#[test]
fn a_crash_of_the_shader_cache_is_told_before_it_is_loaded_again() {
    let mut b = Bench::new();
    b.map();
    let peer = b.connect();
    b.gpu.seen().crashed = true;
    let command = b.acquire_command(false);
    b.rig.send(&peer.session, &command);
    assert_eq!(b.rig.m.ext.take::<ShaderCacheCrash>().as_deref(), Some(&ShaderCacheCrash { title_id: TITLE }));
    // It has the right, but goes on only after the load.
    assert_eq!(b.gsp(|gsp, _| gsp.active_client()), Some(0));
    assert!(b.gpu.seen().switched.is_empty());
    let thread = b.rig.thread;
    assert_eq!(b.status(thread), ThreadStatus::WaitHle);
    let reply = b.rig.reply_after(1000);
    assert_eq!(reply[..2], [header(0x16, 1, 0), 0]);
    assert_eq!(b.gpu.seen().switched, [TITLE]);
}

/// A program may leave part of an older reply in the upper bytes.
#[test]
fn force_black_reads_only_the_low_byte() {
    let (mut b, peer) = Bench::start(TITLE, 0, |_| {});
    for (word, fill) in [(1, 1 << 24), (0xC8A0_4500, 0), (0xC8A0_4501, 1 << 24), (0, 0)] {
        assert_eq!(b.result(&peer, &[header(0xB, 1, 0), word]), 0);
        assert_eq!(b.gpu.seen().fills.pop(), Some(fill), "{word:#X}");
    }
}

#[test]
fn a_swap_in_shared_memory_is_shown_at_the_next_vblank() {
    let (mut b, _peer) = Bench::start(TITLE, 0, |_| {});
    let shown = info(0x1F30_0000, 0x1F35_0000, 720, 0x341);
    b.poke(FramebufferUpdate::at(0, 0), update(1, 1, [FrameBufferInfo::default(), shown]));
    // Of a client that does not draw.
    b.poke(FramebufferUpdate::at(1, 1), update(0, 1, [shown; 2]));
    b.raise(GspInterrupt::Pdc1);
    assert!(b.gpu.seen().swaps.is_empty());
    b.raise(GspInterrupt::Pdc0);
    assert_eq!(b.gpu.seen().swaps, [(0, shown)]);
    assert_eq!(b.peek::<[u8; 2]>(FramebufferUpdate::at(0, 0)), [1, 0]);
    // A clean one is left alone.
    b.raise(GspInterrupt::Pdc0);
    assert_eq!(b.gpu.seen().swaps.len(), 1);
    assert_eq!(b.rig.m.perf.game_frames(), 1);
    b.rig.m.ext.insert(HiddenFrames);
    b.poke(FramebufferUpdate::at(0, 0) + 1, 1u8);
    b.raise(GspInterrupt::Pdc0);
    assert_eq!((b.gpu.seen().swaps.len(), b.rig.m.perf.game_frames()), (2, 1));
}

/// The GPU composes the image within `vblank`, before the interrupts of the screens come out of its queue.
#[test]
fn the_image_of_a_vblank_has_what_was_marked_before_it() {
    let (mut b, _peer) = Bench::start(TITLE, 0, |_| {});
    let (top, bottom) = (info(0x1F30_0000, 0, 720, 1), info(0x1F40_0000, 0, 480, 2));
    b.poke(FramebufferUpdate::at(0, 0), update(0, 1, [top; 2]));
    b.poke(FramebufferUpdate::at(0, 1), update(0, 1, [bottom; 2]));
    b.gsp(Gsp::show_framebuffers);
    assert_eq!(b.gpu.seen().swaps, [(0, top), (1, bottom)]);
    // No interrupt yet, and no second swap with it.
    assert_eq!(b.relay(0).count, 0);
    b.raise(GspInterrupt::Pdc0);
    b.raise(GspInterrupt::Pdc1);
    assert_eq!((b.relay(0).count, b.gpu.seen().swaps.len(), b.rig.m.perf.game_frames()), (2, 2, 1));
}

/// The GPU only knows the time of the last command or VBlank then.
#[test]
fn work_that_a_register_starts_takes_its_whole_time() {
    let (mut b, peer) = Bench::start(TITLE, 0, |settings| settings.simulate_3ds_gpu_timings = true);
    let submitted = b.rig.m.timing.global_ticks() - ns_to_cycles(400_000);
    let raised = |id| RaisedInterrupt { id, submitted, delay_ns: 500_000 };
    b.gpu.seen().raised.push(raised(GspInterrupt::P3d));
    b.gpu.seen().raised_by_write.push(raised(GspInterrupt::Psc0));
    let [data, at] = b.statics(0, 0, &[1]);
    b.rig.send(&peer.session, &[header(1, 2, 2), 0x40_001C, 4, data, at]);
    // 100 us are left of what was under way, and 300 us come on top of each.
    b.rig.reply_after(390_000);
    assert_eq!(b.relay(0).count, 0);
    b.rig.reply_after(20_000);
    assert_eq!((b.relay(0).count, b.relay(0).slots[0]), (1, GspInterrupt::P3d as u8));
    b.rig.reply_after(380_000);
    assert_eq!(b.relay(0).count, 1);
    b.rig.reply_after(20_000);
    assert_eq!((b.relay(0).count, b.relay(0).slots[1]), (2, GspInterrupt::Psc0 as u8));
}

#[test]
fn capture_info_takes_the_mark_but_not_the_swap() {
    let (mut b, peer) = Bench::start(TITLE, 0, |_| {});
    let (top, bottom) = (info(0x1F30_0000, 0x1F35_0000, 720, 0x341), info(0x1F40_0000, 0, 480, 2));
    b.poke(FramebufferUpdate::at(0, 0), update(0, 1, [top; 2]));
    b.poke(FramebufferUpdate::at(0, 1), update(0, 1, [bottom; 2]));
    let want = [header(0x18, 9, 0), 0, 0x1F30_0000, 0x1F35_0000, 0x341, 720, 0x1F40_0000, 0, 2, 480];
    assert_eq!(b.rig.call(&peer.session, &[header(0x18, 0, 0)])[..10], want);
    // Also when nobody has the right any more.
    b.release(&peer);
    assert_eq!(b.rig.call(&peer.session, &[header(0x18, 0, 0)])[..10], want);
    b.raise(GspInterrupt::Pdc0);
    b.raise(GspInterrupt::Pdc1);
    b.raise(GspInterrupt::Pdc1);
    assert_eq!(b.gpu.seen().swaps, [(0, top), (1, bottom)]);
}

#[test]
fn commands_are_decoded() {
    let (mut b, peer) = Bench::start(TITLE, 0, |_| {});
    let command = |id: u32| [id, 11, 12, 13, 14, 15, 16, 0x0021_0043];
    b.queue(0, 13, &[1, 2, 3, 4, 5].map(command));
    b.trigger(&peer);
    let want = [
        GxCommand::CommandList { addr: VAddr(11), len: 12, flags: 13, flush: true },
        GxCommand::Fill([
            FillUnit { start: VAddr(11), value: 12, end: VAddr(13), control: 0x43 },
            FillUnit { start: VAddr(14), value: 15, end: VAddr(16), control: 0x21 },
        ]),
        GxCommand::DisplayTransfer { src: VAddr(11), dst: VAddr(12), src_dim: 13, dst_dim: 14, flags: 15 },
        GxCommand::TextureCopy { src: VAddr(11), dst: VAddr(12), len: 13, src_gap: 14, dst_gap: 15, flags: 16 },
        GxCommand::CacheFlush([(VAddr(11), 12), (VAddr(13), 14), (VAddr(15), 16)]),
    ];
    assert_eq!(b.gpu.seen().commands, want);
    // From 13 round to 3.
    assert_eq!(b.peek::<[u8; 4]>(0x800), [3, 0, 0, 0]);
}

#[test]
fn the_queue_keeps_errors_and_stops_when_told() {
    let (mut b, peer) = Bench::start(TITLE, 0, |_| {});
    let nothing = [5, 0, 0, 0, 0, 0, 0, 0];
    b.gpu.seen().results.push_back(INVALID_BUFFER);
    b.queue(0, 0, &[nothing; 2]);
    b.trigger(&peer);
    assert_eq!(b.peek::<[u8; 4]>(0x800), [2, 0, 0x80, 0]);
    assert_eq!(b.peek::<u32>(0x804), INVALID_BUFFER.0);

    // A number that does not exist, and a command that is the last one for now.
    b.queue(0, 2, &[[0x77, 0, 0, 0, 0, 0, 0, 0], [0x1_0005, 0, 0, 0, 0, 0, 0, 0], nothing]);
    b.gpu.seen().commands.clear();
    b.trigger(&peer);
    assert_eq!(b.peek::<[u8; 4]>(0x800), [4, 1, 1, 0]);
    assert_eq!(b.peek::<u32>(0x804), NOT_SUPPORTED.0);
    b.trigger(&peer);
    assert_eq!((b.peek::<[u8; 4]>(0x800), b.gpu.seen().commands.len()), ([4, 1, 1, 0], 1));
    // The program asks for it.
    b.poke(0x800, [4u8, 1, 0, 1]);
    b.trigger(&peer);
    assert_eq!((b.peek::<[u8; 4]>(0x800), b.gpu.seen().commands.len()), ([4, 1, 1, 1], 1));
    b.poke(0x800, [4u8, 1, 0, 0]);
    // Whoever asks, it is the queue of who draws; and nobody's is fine too.
    let other = b.connect();
    b.trigger(&other);
    assert_eq!(b.gpu.seen().commands.len(), 2);
    b.release(&peer);
    b.queue(0, 0, &[nothing]);
    b.trigger(&peer);
    assert_eq!(b.gpu.seen().commands.len(), 2);
}

#[test]
fn a_dma_copies_memory_of_the_program() {
    let (mut b, peer) = Bench::start(TITLE, 0, |_| {});
    let (space, memory) = (b.rig.space(), b.rig.memory());
    let data: Vec<u8> = (0..0x1800u32).map(|i| (i * 7) as u8).collect();
    space.write_block(memory, &data);
    let (src, dst) = (memory.offset(0x10), memory.offset(0x2000));
    b.queue(0, 0, &[[0, src.0, dst.0, 0x1700, 0, 0, 0, 0]]);
    b.trigger(&peer);
    let mut copy = vec![0; 0x1701];
    space.read_block(dst, &mut copy);
    assert_eq!((&copy[..0x1700], copy[0x1700]), (&data[0x10..0x1710], 0));
    assert_eq!(b.gpu.seen().commands, [GxCommand::Dma { src, dst, len: 0x1700 }]);
}

#[test]
fn a_program_that_draws_may_be_held_back() {
    let (mut b, peer) = Bench::start(TITLE, 0, |settings| settings.delay_game_render_thread_us = 500);
    b.queue(0, 0, &[[5, 0, 0, 0, 0, 0, 0, 0]]);
    b.trigger(&peer);
    b.queue(0, 0, &[[1, 0, 0, 0, 0, 0, 0, 0]]);
    let thread = b.rig.thread;
    b.rig.send(&peer.session, &[header(0xC, 0, 0)]);
    b.rig.reply_after(450_000);
    assert_eq!(b.status(thread), ThreadStatus::WaitHle);
    assert_eq!(b.rig.reply_after(100_000)[..2], [header(0xC, 1, 0), 0]);
    assert_ne!(b.status(thread), ThreadStatus::WaitHle);
}

#[test]
fn interrupts_take_the_time_of_the_gpu_if_asked() {
    let submit = |b: &mut Bench, id, delay_ns, gone: i64| {
        let submitted = b.rig.m.timing.global_ticks() - ns_to_cycles(gone);
        b.gpu.seen().raised.push(RaisedInterrupt { id, submitted, delay_ns });
        b.rig.m.pump_ports();
    };
    let (mut b, _peer) = Bench::start(TITLE, 0, |settings| settings.simulate_3ds_gpu_timings = true);
    // 300 us on top, less what has passed.
    submit(&mut b, GspInterrupt::P3d, 500_000, 200_000);
    b.rig.reply_after(590_000);
    assert_eq!(b.relay(0).count, 0);
    b.rig.reply_after(20_000);
    assert_eq!((b.relay(0).count, b.relay(0).slots[0]), (1, 5));
    // More than there is room for come at once.
    (0..513).for_each(|_| submit(&mut b, GspInterrupt::Dma, 0, 0));
    assert_eq!(b.relay(0).count, 2);

    // Off: at once, but for the copies of some titles.
    for (title, delayed) in [(TITLE, false), (SLOW_COPY_TITLE, true)] {
        let (mut b, _peer) = Bench::start(title, 0, |_| {});
        submit(&mut b, GspInterrupt::P3d, 500_000, 0);
        assert_eq!(b.relay(0).count, 1);
        submit(&mut b, GspInterrupt::Ppf, 100_000, 0);
        assert_eq!(b.relay(0).count, if delayed { 1 } else { 2 });
        b.rig.reply_after(1_090_000);
        assert_eq!(b.relay(0).count, if delayed { 1 } else { 2 });
        b.rig.reply_after(20_000);
        assert_eq!(b.relay(0).count, 2);
    }
}

#[test]
fn registers() {
    let (mut b, peer) = Bench::start(TITLE, 0, |_| {});
    let other = b.connect();
    let write = |b: &mut Bench, peer: &Peer, addr: u32, data: &[u32]| {
        let [buffer, at] = b.statics(0, 0, data);
        b.result(peer, &[header(1, 2, 2), addr, 4 * data.len() as u32, buffer, at])
    };
    assert_eq!(write(&mut b, &other, 0x1000, &[1]), NO_PERMISSION.0);
    assert_eq!(write(&mut b, &peer, 0x1002, &[1]), REGS_OUT_OF_RANGE.0);
    assert_eq!(write(&mut b, &peer, 0x42_0000, &[1]), REGS_OUT_OF_RANGE.0);
    assert_eq!(write(&mut b, &peer, 0x1000, &[1; 33]), REGS_INVALID_SIZE.0);
    let [buffer, at] = b.statics(0, 0, &[1, 2]);
    // The size that counts is that of the buffer.
    assert_eq!(b.result(&peer, &[header(1, 2, 2), 0x1000, 8, buffer - (2 << 14), at]), REGS_MISALIGNED.0);
    assert!(b.gpu.seen().writes.is_empty());
    assert_eq!(write(&mut b, &peer, 0x1000, &[0x1111_1111, 0x2222_2222]), 0);
    assert_eq!(b.gpu.seen().writes, [(0x1EB0_1000, 0x1111_1111), (0x1EB0_1004, 0x2222_2222)]);

    // A mask that is too short leaves the rest.
    let ([data, data_at], [mask, mask_at]) = (b.statics(0, 0, &[u32::MAX; 2]), b.statics(1, 1, &[0xFF00]));
    assert_eq!(b.result(&peer, &[header(2, 2, 4), 0x1000, 8, data, data_at, mask, mask_at]), 0);
    b.rig.receive_static(0, 0x100, b.rig.memory().offset(0x800));
    let reply = b.rig.call(&peer.session, &[header(4, 2, 0), 0x1000, 8]);
    assert_eq!(reply[..3], [header(4, 1, 2), 0, static_buffer(8, 0)]);
    assert_eq!(b.rig.space().read::<[u32; 2]>(VAddr(reply[3])), [0x1111_FF11, 0x2222_2222]);
    // Too much is cut.
    assert_eq!(b.rig.call(&peer.session, &[header(4, 2, 0), 0x1000, 0x1002])[2], static_buffer(0x80, 0));
    assert_eq!(b.result(&peer, &[header(4, 2, 0), 0x1000, 6]), REGS_MISALIGNED.0);
    assert_eq!(b.result(&peer, &[header(4, 2, 0), 0x1001, 4]), REGS_OUT_OF_RANGE.0);

    b.gpu.seen().writes.clear();
    let [data, data_at] = b.statics(0, 0, &[7; 20]);
    let [mask, mask_at] = b.statics(1, 1, &[u32::MAX; 20]);
    assert_eq!(b.result(&peer, &[header(2, 2, 4), 0x40_0424, 0x50, data, data_at, mask, mask_at]), 0);
    assert!(b.gpu.seen().writes.is_empty());
    let [data, data_at] = b.statics(0, 0, &[1, 2, 3]);
    assert_eq!(b.result(&peer, &[header(3, 2, 2), 0x1010, 12, data, data_at]), 0);
    assert_eq!(b.gpu.seen().writes, [1, 2, 3].map(|value| (0x1EB0_1010, value)));
}

#[test]
fn small_commands() {
    let (mut b, peer) = Bench::start(TITLE, 0, |_| {});
    for id in [0xA, 0xD, 0xE, 0xF, 0x1D] {
        assert_eq!(b.result(&peer, &[header(id, 0, 0)]), NOT_SUPPORTED.0);
    }
    for id in [6, 7, 0x10] {
        assert_eq!(b.result(&peer, &[header(id, 0, 0)]), 0);
    }
    let priorities =
        [(0xF, 0x20, false), (0x10, 0x11, true), (0x10, 0x10, false), (0x3F, 0x3F, true), (0x40, 0x20, false)];
    for (priority, with_right, good) in priorities {
        let want = if good { 0 } else { INVALID_PRIORITY.0 };
        assert_eq!(b.result(&peer, &[header(0x1E, 2, 0), priority, with_right]), want);
    }
    // Flush, invalidate, store.
    for (start, size, good) in [
        (0x1400_0000, 0x0800_0000, [true; 3]),
        (0x1400_0000, 0x0800_0001, [false; 3]),
        (0x3000_0000, 0x1000, [true; 3]),
        (0x1E80_0000, 0x40_0000, [true; 3]),
        (0x1F00_0000, 0x1000, [false, true, false]),
        (0x1F60_0000, 0x7000_0000, [false, true, false]),
        (0x0800_0000, 0x1000, [false; 3]),
        (0x1400_1000, u32::MAX, [true; 3]),
    ] {
        for (id, good) in [8, 9, 0x1F].into_iter().zip(good) {
            let want = if good { 0 } else { INVALID_BUFFER.0 };
            assert_eq!(b.result(&peer, &[header(id, 2, 2), start, size, 0, 0]), want, "{id}: {start:#X}, {size:#X}");
        }
    }
    // Real hardware takes any screen.
    let shown = info(0x1F30_0000, 0, 720, 1);
    for screen in [0, 1, 2] {
        let mut command = vec![header(5, 8, 0), screen];
        command.extend_from_slice(bytemuck::cast_slice(&[shown]));
        assert_eq!(b.result(&peer, &command), 0);
    }
    assert_eq!(b.gpu.seen().swaps, [(0, shown), (1, shown)]);

    b.gpu.seen().swaps.clear();
    assert_eq!(b.result(&peer, &[header(0x1B, 0, 0)]), 0);
    assert_eq!(b.gpu.seen().fills, [1 << 24]);
    b.raise(GspInterrupt::Pdc0);
    b.raise(GspInterrupt::Pdc1);
    assert_eq!(b.gpu.seen().swaps.len(), 2);
    let other = b.connect();
    assert_eq!(b.result(&other, &[header(0x1B, 0, 0)]), NO_PERMISSION.0);

    assert_eq!(b.result(&peer, &[header(0x1C, 1, 0), 1]), 0);
    let mut led = [0];
    let page = b.rig.m.kernel.memory.shared_page;
    b.rig.m.mem.phys(page.offset(0x84), 1).unwrap().copy_to(0, &mut led);
    assert_eq!(led, [1]);
}

#[test]
fn the_performance_log_counts_while_it_is_on() {
    let (mut b, peer) = Bench::start(TITLE, 0, |_| {});
    b.raise(GspInterrupt::Pdc0);
    assert_eq!(b.result(&peer, &[header(0x11, 1, 0), 1]), 0);
    b.raise(GspInterrupt::Pdc0);
    b.raise(GspInterrupt::Pdc0);
    let submitted = b.rig.m.timing.global_ticks();
    for delay_ns in [1000, 3000] {
        b.gpu.seen().raised.push(RaisedInterrupt { id: GspInterrupt::P3d, submitted, delay_ns });
    }
    b.rig.m.pump_ports();
    let frame = (FRAME_TICKS as f64 / 268_111_856.0 * 1e9) as u32;
    let log = |b: &mut Bench| b.rig.call(&peer.session, &[header(0x12, 0, 0)])[..16].to_vec();
    let want = vec![header(0x12, 15, 0), 0, 0, 0, 0, 0, frame, 2 * frame, 0, 0, 0, 0, 3000, 4000, 0, 0];
    assert_eq!(log(&mut b), want);
    // It stays when it is turned off, and starts again.
    assert_eq!(b.result(&peer, &[header(0x11, 1, 0), 0]), 0);
    b.raise(GspInterrupt::Pdc0);
    assert_eq!(log(&mut b), want);
    b.result(&peer, &[header(0x11, 1, 0), 1]);
    assert_eq!(log(&mut b)[2..], [0; 14]);
}

/// Video memory with other content in each bank.
fn fill_vram(m: &Machine, seed: u32) -> Vec<u8> {
    let data: Vec<u8> = (0..VRAM_SIZE).map(|i| (i.wrapping_mul(0x9E37_79B1 + seed) >> 24) as u8).collect();
    assert!(m.mem.write_phys(PAddr(VRAM_PADDR), &data));
    data
}
fn vram(m: &Machine) -> Vec<u8> {
    let mut data = vec![0; VRAM_SIZE as usize];
    m.mem.phys(PAddr(VRAM_PADDR), VRAM_SIZE).unwrap().copy_to(0, &mut data);
    data
}

#[test]
fn video_memory_is_saved_with_a_picture_of_the_screens_and_comes_back() {
    let (mut b, peer) = Bench::start(TITLE, ALLOW_SAVE_VRAM, |_| {});
    let other = b.connect();
    b.register(&other, 0);
    for id in [0x19, 0x1A] {
        assert_eq!(b.result(&other, &[header(id, 0, 0)]), NO_PERMISSION.0);
    }

    // A picture of 16 bits, wider in memory than the screen, and one that is not there on the right.
    let process = b.rig.process;
    let rw = perm::READ | perm::WRITE;
    let picture = b.rig.m.kernel.linear_allocate(process, VAddr(0), 0x4_0000, rw).unwrap();
    let pixels: Vec<u8> = (0..512u32 * 400).map(|i| ((i * 13) >> 3) as u8).collect();
    b.rig.space().write_block(picture, &pixels);
    let top = info(picture.0, 0, 512, 2);
    // 32 bits are cleared.
    let bottom = info(0x1F10_0000, 0, 960, 0);
    b.poke(FramebufferUpdate::at(0, 0), update(0, 1, [top; 2]));
    b.poke(FramebufferUpdate::at(0, 1), update(0, 1, [bottom; 2]));
    let before = fill_vram(&b.rig.m, 1);

    b.rig.send(&peer.session, &[header(0x19, 0, 0)]);
    let after = vram(&b.rig.m);
    for y in 0..400 {
        let row = SAVED_TOP_LEFT as usize + y * 480;
        assert_eq!(after[row..row + 480], pixels[y * 512..y * 512 + 480], "row {y}");
    }
    assert!(after[SAVED_TOP_RIGHT as usize..][..480 * 400].iter().all(|&byte| byte == 0));
    assert!(after[SAVED_BOTTOM as usize..][..960 * 320].iter().all(|&byte| byte == 0));
    assert_eq!(after[..SAVED_TOP_LEFT as usize], before[..SAVED_TOP_LEFT as usize]);

    // The reply comes with the next VBlank of the bottom screen, which shows the copies.
    let thread = b.rig.thread;
    b.raise(GspInterrupt::Pdc0);
    assert_eq!(b.status(thread), ThreadStatus::WaitHle);
    b.raise(GspInterrupt::Pdc1);
    assert_ne!(b.status(thread), ThreadStatus::WaitHle);
    assert_eq!(b.reply_of(thread), [header(0x19, 1, 0), 0]);
    let (left, right) = (VRAM_VADDR + SAVED_TOP_LEFT, VRAM_VADDR + SAVED_TOP_RIGHT);
    let saved = [(0, info(left, right, 480, 2)), (1, info(VRAM_VADDR + SAVED_BOTTOM, 0, 960, 0))];
    assert_eq!(std::mem::take(&mut b.gpu.seen().swaps), saved);

    // An applet draws. Then the first copy (with the pictures of before) and the second come back.
    let applet = fill_vram(&b.rig.m, 2);
    b.rig.send(&peer.session, &[header(0x1A, 0, 0)]);
    let back = vram(&b.rig.m);
    let size = VramBackup::BANK_SIZE as usize;
    for bank in 0..12 {
        let range = bank * size..(bank + 1) * size;
        let want = if [3, 4, 5, 7, 8, 9, 10, 11].contains(&bank) { &before } else { &applet };
        assert!(back[range.clone()] == want[range], "bank {bank}");
    }
    b.raise(GspInterrupt::Pdc0);
    b.raise(GspInterrupt::Pdc1);
    assert_eq!(b.reply_of(thread), [header(0x1A, 1, 0), 0]);
    assert_eq!(b.gpu.seen().swaps, [(0, top), (1, bottom)]);
    assert!(b.gsp(|gsp, _| gsp.vram_backup.banks.iter().all(Vec::is_empty)));
}

/// 24 bits, a right eye, a picture narrower than the screen, and a format that does not exist.
#[test]
fn pictures_of_other_formats_are_saved() {
    let (mut b, peer) = Bench::start(TITLE, ALLOW_SAVE_VRAM, |_| {});
    let process = b.rig.process;
    let rw = perm::READ | perm::WRITE;
    let picture = b.rig.m.kernel.linear_allocate(process, VAddr(0), 0x10_0000, rw).unwrap();
    let pixels: Vec<u8> = (0..0x10_0000u32).map(|i| ((i * 13) >> 3) as u8).collect();
    b.rig.space().write_block(picture, &pixels);
    let (left, right) = (0, 0x8_0000);
    let top = info(picture.0 + left, picture.0 + right, 700, 1);
    let bottom = info(picture.0, 0, 960, 5);
    b.poke(FramebufferUpdate::at(0, 0), update(0, 1, [top; 2]));
    b.poke(FramebufferUpdate::at(0, 1), update(0, 1, [bottom; 2]));
    let before = fill_vram(&b.rig.m, 1);
    b.rig.send(&peer.session, &[header(0x19, 0, 0)]);
    let after = vram(&b.rig.m);
    for (dst, src) in [(SAVED_TOP_LEFT, left), (SAVED_TOP_RIGHT, right)] {
        for y in 0..400 {
            let (row, from) = (dst as usize + y * 720, src as usize + y * 700);
            assert_eq!(after[row..row + 700], pixels[from..from + 700], "row {y}");
            assert_eq!(after[row + 700..row + 720], before[row + 700..row + 720], "row {y}");
        }
    }
    assert!(after[SAVED_BOTTOM as usize..] == before[SAVED_BOTTOM as usize..]);
    b.raise(GspInterrupt::Pdc1);
    assert_eq!(b.gpu.seen().swaps, [(1, info(VRAM_VADDR + SAVED_BOTTOM, 0, 0, 5))]);
}

#[test]
fn a_frame_that_may_be_thrown_away_leaves_video_memory_to_the_real_one() {
    let (mut b, peer) = Bench::start(TITLE, ALLOW_SAVE_VRAM, |_| {});
    speculation::set_active(true);
    b.rig.send(&peer.session, &[header(0x19, 0, 0)]);
    let aborted = speculation::take_abort();
    speculation::set_active(false);
    assert!(aborted && b.gsp(|gsp, _| gsp.vram_backup.banks.iter().all(Vec::is_empty)));
}

#[test]
fn who_leaves_takes_everything_along() {
    let (mut b, peer) = Bench::start(TITLE, ALLOW_SAVE_VRAM, |_| {});
    let shown = info(0x1F30_0000, 0x1F35_0000, 720, 1);
    b.poke(FramebufferUpdate::at(0, 1), update(1, 1, [shown; 2]));
    b.rig.send(&peer.session, &[header(0x19, 0, 0)]);
    b.raise(GspInterrupt::Pdc1);
    assert_eq!(b.gsp(|gsp, _| gsp.vram_backup.step), 2);
    drop(peer);
    b.rig.m.collect();
    assert_eq!(b.gsp(|gsp, _| (gsp.vram_backup.step, gsp.active_client())), (0, None));
    let left: FramebufferUpdate = b.peek(FramebufferUpdate::at(0, 1));
    assert_eq!((left.index, left.dirty, left.info[0].left, left.info[1].left), (0, 0, VAddr(0), VAddr(0)));
    assert_eq!(left.info[0].right, shown.right);
    b.raise(GspInterrupt::Pdc1);
    assert_eq!(b.relay(0).count, 1);
}

#[test]
fn a_state_has_all_of_it() {
    let (mut b, first) = Bench::start(TITLE, ALLOW_SAVE_VRAM, |settings| settings.simulate_3ds_gpu_timings = true);
    let second = b.connect();
    b.register(&second, 0);
    let before = fill_vram(&b.rig.m, 1);
    b.rig.send(&first.session, &[header(0x19, 0, 0)]);
    b.other_thread();
    let command = b.acquire_command(false);
    b.rig.send(&second.session, &command);
    let waits = b.other_thread();
    b.raise(GspInterrupt::Dma);
    let save = |b: &mut Bench| {
        let mut data = Vec::new();
        let mut w = StateWriter::new(&mut data, StateMode::SaveState);
        b.gsp(|gsp, _| State::save(gsp, &mut w));
        data
    };
    let references = |b: &Bench, data: &[u8]| {
        let kernel = &b.rig.m.kernel;
        let mut objects = Vec::new();
        for (id, _) in kernel.all::<Event>() {
            objects.push(id);
        }
        objects.extend(kernel.all::<cal3ds_kernel::process::SharedMemory>().map(|(id, _)| id));
        let mut table = vec![None; 1 + objects.iter().map(|id| id.index).max().unwrap() as usize];
        for id in objects {
            table[id.index as usize] = kernel.strong(id);
        }
        assert!(!data.is_empty());
        table
    };
    let data = save(&mut b);
    let table = references(&b, &data);

    // Other things happen, and are gone again.
    b.gsp(|gsp, m| {
        gsp.release(m, 0);
        gsp.vram_backup.restore(m, 1);
        gsp.vram_backup.restore(m, 0);
        gsp.pending = PendingInterrupts::default();
        gsp.clients = Default::default();
        gsp.framebuffers[0].stride = 77;
    });
    assert_ne!(save(&mut b), data);
    let load = |b: &mut Bench, data: &[u8]| {
        let mut r = StateReader::new(data, StateMode::SaveState);
        r.set_objects(table.clone());
        b.gsp(|gsp, _| State::load(gsp, &mut r))
    };
    assert_eq!(load(&mut b, &data[..data.len() - 1]), Err(StateError::Truncated));
    assert_eq!(load(&mut b, &data), Ok(()));
    assert_eq!(save(&mut b), data);

    // The GPU hears which title draws, and all goes on.
    b.gpu.seen().applied.clear();
    b.gsp(Module::loaded);
    assert_eq!(b.gpu.seen().applied, [TITLE]);
    assert_eq!(b.relay(0).count, 0);
    b.rig.reply_after(310_000);
    assert_eq!((b.relay(0).count, b.relay(0).slots[0]), (1, 6));
    fill_vram(&b.rig.m, 2);
    b.gsp(|gsp, m| {
        gsp.vram_backup.restore(m, 1);
        gsp.vram_backup.restore(m, 0);
    });
    let bank = 3 * VramBackup::BANK_SIZE as usize..6 * VramBackup::BANK_SIZE as usize;
    assert!(vram(&b.rig.m)[bank.clone()] == before[bank]);
    b.release(&first);
    assert_eq!(b.gsp(|gsp, _| gsp.active_client()), Some(1));
    assert_ne!(b.status(waits), ThreadStatus::WaitHle);
}
