// SPDX-License-Identifier: GPL-3.0-or-later
//! The cases of `src/tests/core/hle/kernel/hle_ipc.cpp`, and whole requests between two processes.

use super::*;
use crate::errors::*;
use crate::framework::{Module, Port};
use crate::kernel::KObject;
use crate::machine::{DynModule, MachineParts};
use crate::objects::{CURRENT_PROCESS, CURRENT_THREAD, Event, LimitCategory, WakeReason};
use crate::perf::{FrameLimiter, PerfStats};
use crate::process::{CodeSet, MemoryMode, RegionId, Segment, VmaState};
use crate::timing::{MAX_SLICE, Timing, ns_to_cycles};
use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, StereoFrame};
use cal3ds_api::gpu::*;
use cal3ds_api::host::{Display, Host, HostEvent, InputState, NativeWindow};
use cal3ds_api::regions::{HEAP_VADDR, IPC_MAPPING_VADDR, PAGE_SIZE};
use cal3ds_api::{CpuState, Settings, State, StateMode};
use cal3ds_common::speculation;
use std::sync::mpsc::channel;

/// GPU, DSP and frontend that do nothing.
struct Nothing;
#[rustfmt::skip]
impl RasterizerHooks for Nothing {
    fn flush(&self, _: PAddr, _: u32) {}
    fn invalidate(&self, _: PAddr, _: u32) {}
    fn flush_and_invalidate(&self, _: PAddr, _: u32) {}
    fn has_pending(&self) -> bool { false }
    fn wait_idle(&self, _: GpuWait) {}
    fn note_access(&self, _: GpuWait) {}
    fn note_game_access(&self, _: PAddr, _: u32, _: bool) {}
    fn read_reg(&self, _: VAddr) -> u32 { 0 }
    fn write_reg(&self, _: VAddr, _: u32) {}
}
#[rustfmt::skip]
impl GpuPort for Nothing {
    fn submit(&self, _: i64, _: &GxCommand) -> KResult { Ok(()) }
    fn set_buffer_swap(&self, _: u32, _: &FramebufferInfo) {}
    fn set_color_fill(&self, _: u32) {}
    fn vblank(&self, _: i64) {}
    fn end_frame(&self) {}
    fn completes_early(&self) -> bool { false }
    fn take_interrupts(&self, _: &mut Vec<RaisedInterrupt>) {}
    fn switch_disk_resources(&self, _: u64) {}
    fn disk_resources_load_crashed(&self) -> bool { false }
    fn apply_settings(&self, _: &Arc<Settings>, _: u64) {}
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
#[rustfmt::skip]
impl State for Nothing {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
}
#[rustfmt::skip]
impl DspPort for Nothing {
    fn load_component(&mut self, _: &[u8]) {}
    fn unload_component(&mut self) {}
    fn recv_ready(&self, _: u32) -> bool { false }
    fn recv(&mut self, _: u32) -> u16 { 0 }
    fn set_semaphore(&mut self, _: u16) {}
    fn pipe_read(&mut self, _: DspPipe, _: usize) -> Vec<u8> { Vec::new() }
    fn pipe_readable(&self, _: DspPipe) -> usize { 0 }
    fn pipe_write(&mut self, _: DspPipe, _: &[u8]) {}
    fn tick(&mut self, _: f64) -> i64 { 0 }
    fn take_events(&mut self, _: &mut Vec<DspEvent>) {}
    fn output_csnd_frame(&mut self, _: &StereoFrame) {}
    fn set_run_ahead(&mut self, _: bool, _: u32) {}
    fn allow_mix_ahead(&mut self, _: bool) {}
    fn set_recording(&mut self, _: Option<cal3ds_api::dsp::Record>) {}
    fn apply_settings(&mut self, _: &Settings) {}
}
#[rustfmt::skip]
impl Host for Nothing {
    fn input(&self) -> InputState { InputState::default() }
    fn event(&self, _: HostEvent) {}
}
impl Module for Nothing {
    const NAME: &'static str = "test";
    const PORTS: &'static [Port<Self>] = &[];
    fn create(_: &mut Machine) -> Self {
        Self
    }
}

type Handler = Box<dyn FnMut(&mut Machine, &mut Request) + Send>;
/// Stands for a module without the framework, which is a later unit.
struct Service {
    run: Handler,
}
/// `Wake::tag` with which `woken` ends the process that sent the request.
const EXITS: u16 = 99;
/// Calls that a module got besides requests.
#[derive(Default)]
struct Seen(Vec<String>);
fn note(m: &mut Machine, line: String) {
    m.ext.get_mut::<Seen>().unwrap().0.push(line);
}
impl DynModule for Service {
    fn request(&mut self, m: &mut Machine, request: &mut Request) {
        (self.run)(m, request);
    }
    fn connected(&mut self, m: &mut Machine, target: Target, session: ObjId) {
        note(m, format!("connected {} {}", target.object, session.index));
    }
    fn closed(&mut self, m: &mut Machine, target: Target, session: ObjId) {
        note(m, format!("closed {} {}", target.object, session.index));
    }
    fn woken(&mut self, m: &mut Machine, request: &mut Request, wake: Wake, why: WakeReason) {
        note(m, format!("woken {} {:?} {why:?}", wake.tag, wake.data));
        if wake.tag != 0 {
            request.reply(ResultCode(u32::from(wake.tag)), 1, 0);
        }
        if wake.tag == EXITS {
            m.exit_process(request.process);
        }
    }
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
    }
    fn loaded(&mut self, _: &mut Machine) {}
    fn run_ahead(&self) -> crate::RunAheadPolicy {
        crate::RunAheadPolicy { always_active: false, keeps_host_state: false }
    }
}

const HEAP: VAddr = VAddr(HEAP_VADDR);
const RW: u32 = perm::READ | perm::WRITE;

struct Rig {
    m: Machine,
    cpu: CpuState,
}
impl Rig {
    fn new() -> Self {
        let mem = GuestMemory::new(false).unwrap();
        let mut kernel = Kernel::new(mem.clone(), 2);
        kernel.init_memory(MemoryMode::Prod, Some(1000));
        kernel.init_resource_limits();
        let parts = MachineParts {
            kernel,
            mem,
            gpu: Arc::new(Nothing),
            dsp: Box::new(Nothing),
            host: Arc::new(Nothing),
            settings: Arc::default(),
            pacing: Arc::default(),
            dirs: cal3ds_common::files::UserDirs::new(std::path::PathBuf::new()),
        };
        let mut m = Machine::new(parts, Timing::new(2, 100, 0), PerfStats::new(0, Arc::default()));
        m.register_kernel_events();
        m.ext.insert(Seen::default());
        Self { m, cpu: CpuState::default() }
    }
    /// A running program with four pages of heap, and its thread. A smaller `priority` goes first.
    fn program(&mut self, priority: i32) -> (ObjId, ObjId) {
        let segment = Segment { offset: 0, addr: VAddr(0x10_0000), size: 0x1000 };
        let code = CodeSet {
            name: format!("program {priority}"),
            segments: [segment, Segment::default(), Segment::default()],
            entry: VAddr(0x10_0000),
            memory: vec![0; 0x1000],
            ..CodeSet::default()
        };
        let m = &mut self.m;
        let process = m.kernel.create_process(&m.timing, code).id();
        let limit = m.kernel.limit(LimitCategory::Application).and_then(|limit| m.kernel.strong(limit));
        m.kernel.get_mut::<Process>(process).unwrap().resource_limit = limit;
        let thread = m.run_process(process, priority, 0x1000).unwrap().id();
        m.kernel.heap_allocate(process, HEAP, 4 * PAGE_SIZE, RW, VmaState::Private, false).unwrap();
        (process, thread)
    }
    fn service(&mut self, run: impl FnMut(&mut Machine, &mut Request) + Send + 'static) -> Target {
        let module = self.m.add_module::<Nothing>(Box::new(Service { run: Box::new(run) }));
        Target { module, port: 0, object: 5 }
    }
    fn space(&self, process: ObjId) -> AddressSpace {
        self.m.kernel.get::<Process>(process).unwrap().vm.space.clone()
    }
    fn send(&self, thread: ObjId, words: &[u32]) {
        let end = self.m.kernel.end_of(thread).unwrap();
        end.space.write_block(end.buffer, bytemuck::cast_slice(words));
    }
    fn command(&self, thread: ObjId) -> Words {
        let end = self.m.kernel.end_of(thread).unwrap();
        end.space.read(end.buffer)
    }
    fn set_static(&self, thread: ObjId, id: u32, size: u32, address: VAddr) {
        let end = self.m.kernel.end_of(thread).unwrap();
        end.space.write(end.buffer.offset(STATIC_BUFFERS_OFFSET + 8 * id), [static_buffer(size, id as u8), address.0]);
    }
    fn event(&mut self) -> KRef {
        self.m.kernel.create_event(Reset::OneShot, "")
    }
    fn give(&mut self, process: ObjId, object: &KRef) -> u32 {
        self.m.kernel.open_handle(process, object.clone()).unwrap()
    }
    fn held(&self, process: ObjId, handle: u32) -> Option<KRef> {
        self.m.kernel.get::<Process>(process).unwrap().handles.get(handle).cloned()
    }
    fn status(&self, thread: ObjId) -> ThreadStatus {
        self.m.kernel.get::<Thread>(thread).unwrap().status
    }
    fn switch(&mut self) -> Option<ObjId> {
        self.m.kernel.reschedule(&mut self.m.timing, 0, &mut self.cpu);
        self.m.kernel.thread_on(0)
    }
    /// What the run loop does while no thread runs.
    fn pass(&mut self, ns: i64) {
        let end = self.m.timing.ticks_of(0) + ns_to_cycles(ns);
        while self.m.timing.ticks_of(0) < end {
            let left = end - self.m.timing.ticks_of(0);
            self.m.timing.begin_slice(0, MAX_SLICE.min(left));
            self.m.timing.add_instructions(self.m.timing.downcount() as u64);
            self.m.run_events(0);
            self.m.deliver_wakes();
        }
    }
    /// For work on other threads: until `thread` can go on.
    fn pass_until_ready(&mut self, thread: ObjId) {
        for _ in 0..5000 {
            self.pass(100_000);
            if self.status(thread) == ThreadStatus::Ready {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("the thread does not wake");
    }
    fn parse(&mut self, thread: ObjId, words: &[u32]) -> KResult<Request> {
        self.send(thread, words);
        Request::from_guest(&mut self.m, ObjId::default(), thread, Target::default())
    }
    fn seen(&mut self) -> Vec<String> {
        std::mem::take(&mut self.m.ext.get_mut::<Seen>().unwrap().0)
    }
    fn base_used(&mut self) -> u32 {
        self.m.kernel.region_mut(RegionId::Base).used
    }
}

#[test]
fn the_end_of_a_frame_waits_and_then_reads_the_input() {
    let mut rig = Rig::new();
    let mut limiter = FrameLimiter::new(rig.m.pacing.clone());
    // By then the limiter has told what the frame took.
    rig.m.hooks.frame_begin = Some(|m| {
        let emulated = m.pacing.emulated_us.load(std::sync::atomic::Ordering::Relaxed);
        note(m, format!("input after {} ms", (emulated + 500) / 1000));
    });
    for frame in 1..=2 {
        rig.pass(16_000_000);
        rig.m.end_frame(&mut limiter);
        let now = rig.m.timing.global_time_us();
        assert_eq!(rig.m.perf.last_presented_us(), Some(now));
        assert!((now - 16_000 * frame).abs() < 100, "{now}");
    }
    assert_eq!(rig.seen(), ["input after 16 ms"; 2]);
}

/// `HLERequestContext::PopulateFromIncomingCommandBuffer`
mod incoming {
    use super::*;

    fn rig() -> (Rig, ObjId, ObjId) {
        let mut rig = Rig::new();
        let (process, thread) = rig.program(48);
        (rig, process, thread)
    }

    #[test]
    fn empty_and_regular() {
        let (mut rig, _, thread) = rig();
        let request = rig.parse(thread, &[header(0x1234, 0, 0)]).unwrap();
        assert_eq!((request.words()[0], request.command_id()), (0x1234_0000, 0x1234));
        let request = rig.parse(thread, &[header(0, 3, 0), 0x1234_5678, 0x2112_2112, 0xAABB_CCDD]).unwrap();
        assert_eq!(request.words()[1..4], [0x1234_5678, 0x2112_2112, 0xAABB_CCDD]);
    }

    #[test]
    fn handles() {
        let (mut rig, process, thread) = rig();
        let [a, b, c] = [rig.event(), rig.event(), rig.event()];
        let handle = rig.give(process, &a);
        let mut request = rig.parse(thread, &[header(0, 0, 2), copy_handles(1), handle]).unwrap();
        assert_eq!(request.args().object(), Ok(Some(a.clone())));
        assert_eq!(rig.held(process, handle), Some(a.clone()));
        let mut request = rig.parse(thread, &[header(0, 0, 2), move_handles(1), handle]).unwrap();
        assert_eq!(request.args().object(), Ok(Some(a.clone())));
        assert_eq!(rig.held(process, handle), None);

        let [x, y, z] = [&a, &b, &c].map(|object| rig.give(process, object));
        let mut request = rig.parse(thread, &[header(0, 0, 5), move_handles(2), x, y, move_handles(1), z]).unwrap();
        let mut args = request.args();
        assert_eq!(args.objects(2), Ok(vec![Some(a.clone()), Some(b)]));
        assert_eq!(args.object(), Ok(Some(c)));
        // Only a descriptor of one handle closes it.
        assert_eq!([x, y, z].map(|handle| rig.held(process, handle).is_some()), [true, true, false]);

        // Null, and one that does not exist.
        for handle in [0, 0x1234] {
            let mut request = rig.parse(thread, &[header(0, 0, 2), move_handles(1), handle]).unwrap();
            assert_eq!(request.args().object(), Ok(None));
        }
        rig.switch();
        let command = [header(0, 0, 3), copy_handles(2), CURRENT_THREAD, CURRENT_PROCESS];
        let mut request = rig.parse(thread, &command).unwrap();
        let objects = request.args().objects(2).unwrap();
        assert_eq!(objects.iter().map(|o| o.as_ref().unwrap().id()).collect::<Vec<_>>(), [thread, process]);
    }

    #[test]
    fn mixed() {
        let (mut rig, process, thread) = rig();
        let (statics, mapped) = (HEAP, HEAP.offset(2 * PAGE_SIZE));
        rig.space(process).write_block(statics, &[0xCE; PAGE_SIZE as usize]);
        rig.space(process).write_block(mapped, &[0xDF; PAGE_SIZE as usize]);
        let object = rig.event();
        let handle = rig.give(process, &object);
        let command = [
            header(0, 2, 8),
            0x1234_5678,
            0xABCD_EF00,
            move_handles(1),
            handle,
            CALLING_PID,
            0x9898_9898,
            static_buffer(PAGE_SIZE, 3),
            statics.0,
            mapped_buffer(PAGE_SIZE, 1),
            mapped.0,
        ];
        let mut request = rig.parse(thread, &command).unwrap();
        let mut args = request.args();
        assert_eq!(args.raw::<u64>(), Ok(0xABCD_EF00_1234_5678));
        assert_eq!(args.object(), Ok(Some(object)));
        assert_eq!(args.pid(), Ok(rig.m.kernel.get::<Process>(process).unwrap().id));
        assert_eq!(args.static_buffer().unwrap(), [0xCE; PAGE_SIZE as usize]);
        let buffer = args.mapped().unwrap();
        assert_eq!(buffer.read_all().unwrap(), [0xDF; PAGE_SIZE as usize]);
        assert_eq!((buffer.address(), buffer.len()), (mapped, PAGE_SIZE));
        // Its limits.
        let mut two = [0; 2];
        assert_eq!(buffer.read(PAGE_SIZE - 2, &mut two), Ok(()));
        assert_eq!(buffer.read(PAGE_SIZE - 1, &mut two), Err(INVALID_BUFFER_DESCRIPTOR));
        assert_eq!(buffer.read(u32::MAX, &mut two), Err(INVALID_BUFFER_DESCRIPTOR));
        assert_eq!(buffer.write(0, &two), Err(INVALID_BUFFER_DESCRIPTOR));
    }

    #[test]
    fn arguments_of_the_wrong_kind() {
        let (mut rig, _, thread) = rig();
        let command = [header(0, 0, 4), CALLING_PID, 0, static_buffer(0, 0), 0];
        let mut request = rig.parse(thread, &command).unwrap();
        assert_eq!(request.args().object(), Err(INVALID_BUFFER_DESCRIPTOR));
        assert_eq!(request.args().static_buffer(), Err(INVALID_BUFFER_DESCRIPTOR));
        assert!(request.args().mapped().is_err());
        let mut args = request.args();
        args.skip(2);
        assert_eq!(args.pid(), Err(INVALID_BUFFER_DESCRIPTOR));
        args.skip(COMMAND_WORDS);
        assert_eq!(args.raw::<u8>(), Err(INVALID_BUFFER_DESCRIPTOR));
        let mut args = request.args();
        args.skip(COMMAND_WORDS - 2);
        assert_eq!(args.raw::<u64>(), Err(INVALID_BUFFER_DESCRIPTOR));
        let mut request = rig.parse(thread, &[header(0, 0, 3), copy_handles(2), 0, 0]).unwrap();
        assert_eq!(request.args().object(), Err(INVALID_BUFFER_DESCRIPTOR));
    }

    #[test]
    fn commands_that_do_not_fit() {
        let (mut rig, _, thread) = rig();
        for command in
            [[header(0, 63, 1), 0, 0], [header(0, 0, 63), copy_handles(63), 0], [header(0, 0, 2), copy_handles(2), 0]]
        {
            assert_eq!(rig.parse(thread, &command).err(), Some(COMMAND_TOO_LARGE));
        }
        assert_eq!(COMMAND_TOO_LARGE, ResultCode(0xC8A0_1836));
    }
}

/// `HLERequestContext::WriteToOutgoingCommandBuffer`
#[test]
fn outgoing() {
    let mut rig = Rig::new();
    let (process, thread) = rig.program(48);
    let mut request = rig.parse(thread, &[header(0x1234, 0, 0)]).unwrap();
    request.write_back(&mut rig.m).unwrap();
    assert_eq!(rig.command(thread)[0], 0x1234_0000);

    request.reply(ResultCode(7), 6, 0).raw(0x1122_3344_5566_7788u64).raw(0xABu8).flag(true).raw([1u8, 2, 3]);
    request.write_back(&mut rig.m).unwrap();
    assert_eq!(rig.command(thread)[..7], [0x1234_0180, 7, 0x5566_7788, 0x1122_3344, 0xAB, 1, 0x03_0201]);

    let [a, b, c] = [rig.event(), rig.event(), rig.event()];
    let mut reply = request.reply(ResultCode::SUCCESS, 1, 8);
    reply.move_object(a.clone()).copy_object(&b).copy_objects(&[Some(c.clone()), None, Some(a.clone())]);
    reply.move_objects(vec![]);
    drop(reply);
    request.write_back(&mut rig.m).unwrap();
    let out = rig.command(thread);
    assert_eq!([out[2], out[4], out[6]], [0x10, 0, 2 << 26]);
    let held = [3, 5, 7, 8, 9].map(|at| rig.held(process, out[at]));
    assert_eq!(held, [Some(a.clone()), Some(b), Some(c), None, Some(a)]);
    assert_eq!(out[8], 0);

    // The static buffer goes where the thread wants it.
    let data = vec![0xAB; PAGE_SIZE as usize];
    rig.set_static(thread, 2, PAGE_SIZE, HEAP);
    request.reply(ResultCode::SUCCESS, 1, 2).static_buffer(2, data.clone());
    request.write_back(&mut rig.m).unwrap();
    assert_eq!(rig.command(thread)[2..4], [static_buffer(PAGE_SIZE, 2), HEAP.0]);
    assert_eq!(rig.space(process).read::<[u8; 0x1000]>(HEAP)[..], data);
    rig.set_static(thread, 2, PAGE_SIZE - 1, HEAP);
    assert_eq!(request.write_back(&mut rig.m), Err(INVALID_BUFFER_DESCRIPTOR));

    // A mapped buffer gets its address back.
    let target = HEAP.offset(0x1234);
    let mut request = rig.parse(thread, &[header(9, 0, 2), mapped_buffer(0x100, 2), target.0]).unwrap();
    let buffer = request.args().mapped().unwrap();
    buffer.write(0x10, &[0x5A; 0xF0]).unwrap();
    assert_eq!(buffer.read(0, &mut [0]), Err(INVALID_BUFFER_DESCRIPTOR));
    request.reply(ResultCode::SUCCESS, 1, 2).mapped(&buffer);
    request.write_back(&mut rig.m).unwrap();
    assert_eq!(rig.command(thread)[..4], [header(9, 1, 2), 0, mapped_buffer(0x100, 2), target.0]);
    assert_eq!(rig.space(process).read::<[u8; 4]>(target.offset(0xE)), [0, 0, 0x5A, 0x5A]);
}

#[test]
#[should_panic(expected = "does not match its header")]
#[cfg(debug_assertions)]
fn a_reply_has_to_match_its_header() {
    let mut rig = Rig::new();
    let (_, thread) = rig.program(48);
    rig.parse(thread, &[0]).unwrap().reply(ResultCode::SUCCESS, 2, 0);
}

#[test]
fn descriptors() {
    // Known ones of libctru and of the console's modules.
    assert_eq!(header(0x0005, 4, 0), 0x0005_0100);
    assert_eq!(header(0x0802, 1, 2), 0x0802_0042);
    assert_eq!([static_buffer(0x20, 0), static_buffer(1, 15)], [0x8_0002, 0x7C02]);
    assert_eq!([mapped_buffer(0x100, 1), mapped_buffer(0x100, 2)], [0x100A, 0x100C]);
    assert_eq!(pxi_buffer(0x10, 3, true), 0x1036);
    use Descriptor::*;
    let cases = [
        (0x0800_0010, Handles { count: 3, moved: true }),
        (0x0000_0000, Handles { count: 1, moved: false }),
        (0x0000_0020, CallingPid),
        (0x0000_0030, Other),
        // Rights in the bits of the other kinds.
        (0x0000_100E, Mapped { size: 0x100, permissions: 3 }),
        (0x0000_1036, Other),
        (0x0000_1004, Other),
        (0x0008_0402, Static { id: 1, size: 0x20 }),
    ];
    for (raw, expected) in cases {
        assert_eq!(Descriptor::of(raw), expected, "{raw:#X}");
    }
}

/// The word of a PXI buffer is passed on, and what follows is found.
#[test]
fn unsupported_descriptors_keep_their_word() {
    let mut rig = Rig::new();
    let (process, thread) = rig.program(48);
    let request = rig.parse(thread, &[header(1, 0, 4), pxi_buffer(4, 0, true), 0x1FF8_0000, CALLING_PID, 0]).unwrap();
    let id = rig.m.kernel.get::<Process>(process).unwrap().id;
    assert_eq!(request.words()[1..5], [0x406, 0x1FF8_0000, CALLING_PID, id]);
}

#[test]
fn ports_and_sessions() {
    let mut rig = Rig::new();
    let target = rig.service(|_, _| {});
    let (server_port, client_port) = rig.m.kernel.create_port(2, "srv:", Some(target));
    speculation::set_active(true);
    let first = rig.m.connect(client_port.id()).unwrap();
    assert!(speculation::take_abort());
    let second = rig.m.connect(client_port.id()).unwrap();
    assert!(!speculation::take_abort());
    speculation::set_active(false);
    assert_eq!(rig.m.connect(client_port.id()), Err(MAX_CONNECTIONS_REACHED));
    let k = &rig.m.kernel;
    let client = k.get::<ClientSession>(first.id()).unwrap();
    assert_eq!((client.name.as_str(), &client.port), ("srv:_Server_Client", &Some(client_port.clone())));
    let servers = [&first, &second].map(|c| k.get::<ClientSession>(c.id()).unwrap().server.unwrap());
    assert_eq!(k.get::<ServerSession>(servers[0]).unwrap().client, Some(first.id()));
    assert!(k.get::<ServerPort>(server_port.id()).unwrap().pending.is_empty());
    assert_eq!(rig.seen(), servers.map(|server| format!("connected 5 {}", server.index)));
    rig.m.collect();
    assert!(rig.seen().is_empty());
    drop(first);
    rig.m.collect();
    assert_eq!(rig.seen(), [format!("closed 5 {}", servers[0].index)]);
    let third = rig.m.connect(client_port.id()).unwrap();
    assert_eq!(rig.m.connect(client_port.id()), Err(MAX_CONNECTIONS_REACHED));

    // A file has no port.
    let file = rig.m.connect_hle(Target { object: 9, ..target });
    assert_eq!(rig.m.kernel.get::<ClientSession>(file.id()).unwrap().port, None);
    drop((second, third, file));
    rig.m.collect();
    assert_eq!(rig.m.kernel.get::<ClientPort>(client_port.id()).unwrap().active_sessions, 0);
    assert_eq!(rig.seen().iter().filter(|line| line.starts_with("closed")).count(), 3);
}

#[test]
fn a_program_accepts_the_last_session_first() {
    let mut rig = Rig::new();
    let (server_port, client_port) = rig.m.kernel.create_port(3, "test", None);
    assert_eq!(rig.m.kernel.accept(server_port.id()), Err(NO_PENDING_SESSIONS));
    let clients = [0; 2].map(|_| rig.m.connect(client_port.id()).unwrap());
    for client in clients.iter().rev() {
        let session = rig.m.kernel.accept(server_port.id()).unwrap();
        assert_eq!(rig.m.kernel.get::<ServerSession>(session.id()).unwrap().client, Some(client.id()));
    }
    assert_eq!(rig.m.kernel.accept(server_port.id()), Err(NO_PENDING_SESSIONS));
}

#[test]
fn a_request_to_a_module_takes_39_us() {
    let mut rig = Rig::new();
    let (_, thread) = rig.program(48);
    let target = rig.service(|_, r| {
        let value: u32 = r.args().raw().unwrap();
        r.reply(ResultCode::SUCCESS, 2, 0).raw(value + 1);
    });
    let client = rig.m.connect_hle(target);
    assert_eq!(rig.switch(), Some(thread));
    rig.send(thread, &[header(3, 1, 0), 41]);
    assert_eq!(rig.m.send_sync_request(client.id(), thread), Ok(()));
    assert_eq!(rig.command(thread)[..3], [header(3, 2, 0), 0, 42]);
    assert_eq!(rig.status(thread), ThreadStatus::WaitIpc);
    assert_eq!(rig.switch(), None);
    rig.pass(38_900);
    assert_eq!(rig.status(thread), ThreadStatus::WaitIpc);
    rig.pass(200);
    assert_eq!(rig.switch(), Some(thread));

    // Without its server.
    let server = rig.m.kernel.get_mut::<ClientSession>(client.id()).unwrap().server.take();
    assert_eq!(rig.m.send_sync_request(client.id(), thread), Err(SESSION_CLOSED));
    rig.m.kernel.get_mut::<ClientSession>(client.id()).unwrap().server = server;
    // Not a command at all: the thread goes on with the error.
    rig.send(thread, &[header(3, 63, 63)]);
    assert_eq!(rig.m.send_sync_request(client.id(), thread), Err(COMMAND_TOO_LARGE));
    assert_eq!(rig.status(thread), ThreadStatus::Running);
}

/// Sends commands with one word to a module that gets `run` and lets the thread run up to where it sleeps.
fn asleep_in(run: impl FnMut(&mut Machine, &mut Request) + Send + 'static) -> (Rig, ObjId, KRef) {
    let mut rig = Rig::new();
    let (_, thread) = rig.program(48);
    let target = rig.service(run);
    let client = rig.m.connect_hle(target);
    rig.switch();
    rig.seen();
    rig.send(thread, &[header(3, 1, 2), 41, mapped_buffer(0x40, 3), HEAP.0]);
    rig.m.send_sync_request(client.id(), thread).unwrap();
    (rig, thread, client)
}

#[test]
fn sleep_until_an_event_or_a_timeout() {
    let (send, events) = channel();
    let run = move |m: &mut Machine, r: &mut Request| {
        let event = r.sleep(m, "test", Some(Duration::from_micros(500)), Wake { tag: 77, data: vec![1, 2] });
        send.send(event).unwrap();
    };
    let (mut rig, thread, client) = asleep_in(run);
    let event = events.recv().unwrap();
    assert_eq!(rig.m.kernel.get::<Event>(event.id()).unwrap().name, "HLE Pause Event: test");
    assert_eq!((rig.switch(), rig.status(thread)), (None, ThreadStatus::WaitHle));
    assert_eq!(rig.command(thread)[0], header(3, 1, 2));
    rig.m.signal(event.id());
    assert_eq!(rig.status(thread), ThreadStatus::Ready);
    rig.m.deliver_wakes();
    assert_eq!(rig.seen(), ["woken 77 [1, 2] Signal"]);
    assert_eq!(rig.command(thread)[..2], [header(3, 1, 0), 77]);
    assert_eq!(rig.switch(), Some(thread));

    rig.m.send_sync_request(client.id(), thread).unwrap();
    rig.switch();
    rig.pass(499_000);
    assert!(rig.seen().is_empty());
    rig.pass(2_000);
    assert_eq!(rig.seen(), ["woken 77 [1, 2] Timeout"]);
}

/// Its thread-local storage may belong to another process by then.
#[test]
fn nothing_is_written_to_a_process_that_ended_when_it_woke() {
    let (mut rig, thread, _client) = asleep_in(|m, r| {
        r.sleep(m, "test", Some(Duration::from_micros(300)), Wake { tag: EXITS, data: vec![] });
    });
    rig.switch();
    rig.pass(301_000);
    assert_eq!(rig.seen(), ["woken 99 [] Timeout"]);
    assert_eq!(rig.status(thread), ThreadStatus::Dead);
    assert_eq!(rig.command(thread)[0], header(3, 1, 2));
}

/// `fs` does this for the time that a file takes. 0 is no timeout.
#[test]
fn a_reply_that_is_only_late() {
    let (mut rig, thread, _) = asleep_in(|m, r| {
        r.reply(ResultCode(5), 1, 0);
        r.sleep(m, "test", Some(Duration::from_micros(300)), Wake::default());
    });
    assert_eq!(rig.command(thread)[0], header(3, 1, 2));
    rig.pass(301_000);
    assert_eq!(rig.command(thread)[..2], [header(3, 1, 0), 5]);
    assert_eq!(rig.status(thread), ThreadStatus::Ready);

    let (mut rig, thread, _) = asleep_in(|m, r| {
        r.sleep(m, "test", Some(Duration::ZERO), Wake::default());
    });
    rig.pass(50_000_000);
    assert_eq!(rig.status(thread), ThreadStatus::WaitHle);
}

#[test]
fn a_sleeping_request_in_a_state() {
    let object = std::sync::Arc::new(parking_lot::Mutex::new(None));
    let to_send = object.clone();
    let (mut rig, thread, _client) = asleep_in(move |m, r| {
        let buffer = r.args().0.mapped[0].clone();
        let event = r.sleep(m, "test", Some(Duration::from_micros(300)), Wake { tag: 0, data: vec![9] });
        r.reply(ResultCode(5), 1, 6).copy_object(&event).static_buffer(1, vec![1, 2, 3]).mapped(&buffer);
        *to_send.lock() = Some(event);
    });
    rig.set_static(thread, 1, 0x10, HEAP.offset(0x100));
    let process = rig.m.kernel.get::<Thread>(thread).unwrap().owner;
    rig.switch();
    let event = object.lock().take().unwrap();
    let mut out = Vec::new();
    let mut w = StateWriter::new(&mut out, StateMode::SaveState);
    rig.m.kernel.save(&mut w);
    rig.m.timing.save(&mut w);

    // It ends once, and after the load again.
    for again in [true, false] {
        rig.pass(301_000);
        assert_eq!(rig.seen(), ["woken 0 [9] Timeout"]);
        let reply = rig.command(thread);
        assert_eq!(reply[1], 5);
        assert_eq!(rig.held(process, reply[3]), Some(event.clone()));
        assert_eq!(reply[4..8], [static_buffer(3, 1), HEAP.0 + 0x100, mapped_buffer(0x40, 3), HEAP.0]);
        if again {
            let mut r = StateReader::new(&out, StateMode::SaveState);
            rig.m.kernel.load(&mut r).unwrap();
            rig.m.timing.load(&mut r).unwrap();
            rig.m.kernel.after_load(&mut rig.m.timing);
            assert_eq!(rig.status(thread), ThreadStatus::WaitHle);
        }
    }
}

mod asynchronous {
    use super::*;
    use std::thread::current;

    fn work(lane: Lane, inline: bool, delay_us: u64) -> impl FnMut(&mut Machine, &mut Request) + Send {
        move |m, r| {
            let here = current().id();
            let work = move |buffers: &[MappedBuffer]| {
                let written = buffers[0].write(0, &[0x77; 4]).is_ok();
                ((written, current().id() == here), Duration::from_micros(delay_us))
            };
            r.run_async(m, lane, inline, work, move |_, r, (written, same)| {
                assert_eq!(current().id(), here);
                let buffer = r.args().0.mapped[0].clone();
                r.reply(ResultCode::SUCCESS, 3, 2).flag(written).flag(same).mapped(&buffer);
                Ok(())
            });
        }
    }

    #[test]
    fn work_on_another_thread() {
        for lane in [Lane::Files, Lane::Other, Lane::Net] {
            let (mut rig, thread, _) = asleep_in(work(lane, false, 0));
            assert_eq!((rig.status(thread), rig.m.kernel.async_pending), (ThreadStatus::WaitHle, 1));
            rig.switch();
            rig.pass_until_ready(thread);
            assert_eq!(rig.m.kernel.async_pending, 0);
            // A thread of `Net` may outlive its process, so it cannot write.
            let writes = lane != Lane::Net;
            assert_eq!(rig.command(thread)[1..4], [0, u32::from(writes), 0]);
            let process = rig.m.kernel.get::<Thread>(thread).unwrap().owner;
            assert_eq!(rig.space(process).read::<u32>(HEAP), if writes { 0x7777_7777 } else { 0 });
        }
    }

    #[test]
    fn inline_work() {
        let (rig, thread, _) = asleep_in(work(Lane::Files, true, 0));
        assert_eq!((rig.status(thread), rig.m.kernel.async_pending), (ThreadStatus::WaitIpc, 0));
        assert_eq!(rig.command(thread)[1..4], [0, 1, 1]);

        let (mut rig, thread, _) = asleep_in(work(Lane::Files, true, 200));
        assert_eq!((rig.status(thread), rig.m.kernel.async_pending), (ThreadStatus::WaitHle, 1));
        rig.switch();
        rig.pass(199_000);
        assert_eq!(rig.command(thread)[0], header(3, 1, 2));
        rig.pass(2_000);
        assert_eq!((rig.status(thread), rig.m.kernel.async_pending), (ThreadStatus::Ready, 0));
        assert_eq!(rig.command(thread)[1..4], [0, 1, 1]);
    }

    #[test]
    fn deterministic_operations_are_inline() {
        let mut rig = Rig::new();
        let (_, thread) = rig.program(48);
        rig.m.settings = Arc::new(Settings { deterministic_async_operations: true, ..Settings::default() });
        let target = rig.service(work(Lane::Other, false, 0));
        let client = rig.m.connect_hle(target);
        rig.switch();
        rig.send(thread, &[header(3, 0, 2), mapped_buffer(0x40, 3), HEAP.0]);
        rig.m.send_sync_request(client.id(), thread).unwrap();
        assert_eq!(rig.command(thread)[1..4], [0, 1, 1]);
    }

    /// The state gets the reply, and the thread still wakes at its time.
    #[test]
    fn finished_before_a_state() {
        let (mut rig, thread, _client) = asleep_in(work(Lane::Files, false, 1000));
        rig.switch();
        rig.m.finish_async();
        assert_eq!((rig.status(thread), rig.m.kernel.async_pending), (ThreadStatus::WaitHle, 0));
        let mut out = Vec::new();
        let mut w = StateWriter::new(&mut out, StateMode::RunAhead);
        rig.m.kernel.save(&mut w);
        rig.m.timing.save(&mut w);
        let mut r = StateReader::new(&out, StateMode::RunAhead);
        rig.m.kernel.load(&mut r).unwrap();
        rig.m.timing.load(&mut r).unwrap();
        rig.m.kernel.after_load(&mut rig.m.timing);
        rig.pass(990_000);
        assert_eq!(rig.command(thread)[0], header(3, 1, 2));
        rig.pass_until_ready(thread);
        assert_eq!(rig.command(thread)[1..6], [0, 1, 0, mapped_buffer(0x40, 3), HEAP.0]);
    }

    #[test]
    fn an_error_or_a_panic_becomes_the_reply() {
        for panics in [false, true] {
            let (mut rig, thread, _) = asleep_in(move |m, r| {
                let work = move |_: &[MappedBuffer]| {
                    assert!(!panics, "a test of panics");
                    ((), Duration::ZERO)
                };
                r.run_async(m, Lane::Files, false, work, |_, _, ()| Err(NOT_FOUND));
            });
            rig.switch();
            rig.pass_until_ready(thread);
            let expected = if panics { ResultCode::UNKNOWN } else { NOT_FOUND };
            assert_eq!(rig.command(thread)[..2], [header(3, 1, 0), expected.0]);
        }
    }

    /// Its memory has a new owner after that.
    #[test]
    fn a_process_does_not_end_before_its_work() {
        let (go, wait) = channel::<()>();
        let mut wait = Some(wait);
        let (send, done) = channel();
        let (mut rig, thread, _) = asleep_in(move |m, r| {
            let (wait, send) = (wait.take().unwrap(), send.clone());
            let work = move |_: &[MappedBuffer]| {
                wait.recv().unwrap();
                std::thread::sleep(Duration::from_millis(20));
                send.send(()).unwrap();
                ((), Duration::ZERO)
            };
            r.run_async(m, Lane::Files, false, work, |_, _, ()| panic!("nobody waits for this"));
        });
        let process = rig.m.kernel.get::<Thread>(thread).unwrap().owner;
        go.send(()).unwrap();
        rig.m.exit_process(process);
        assert_eq!(done.try_recv(), Ok(()));
        rig.pass(1_000_000);
        assert_eq!(rig.m.kernel.async_pending, 0);
    }

    /// One that waits for a peer that never comes must not hold up the end of the game, or another request.
    #[test]
    fn network_work_is_left_behind() {
        let (go, wait) = channel::<()>();
        let mut wait = Some(wait);
        let (mut rig, thread, _) = asleep_in(move |m, r| {
            let wait = wait.take().unwrap();
            r.run_async(m, Lane::Net, false, move |_| (wait.recv().is_ok(), Duration::ZERO), |_, _, _| Ok(()));
        });
        let process = rig.m.kernel.get::<Thread>(thread).unwrap().owner;
        rig.m.exit_process(process);
        go.send(()).unwrap();
        rig.pass(1_000_000);
        assert_eq!(rig.m.kernel.async_pending, 0);
    }
}

/// A client and a server that waits in `svcReplyAndReceive`, on one core.
struct Pair {
    rig: Rig,
    client: (ObjId, ObjId),
    server: (ObjId, ObjId),
    session: KRef,
    /// Client side.
    sender: KRef,
}
impl Pair {
    fn new() -> Self {
        let mut rig = Rig::new();
        let (client, server) = (rig.program(48), rig.program(40));
        let (server_port, client_port) = rig.m.kernel.create_port(1, "test", None);
        let sender = rig.m.connect(client_port.id()).unwrap();
        let session = rig.m.kernel.accept(server_port.id()).unwrap();
        let mut pair = Self { rig, client, server, session, sender };
        assert_eq!(pair.rig.switch(), Some(server.1));
        pair.receive();
        pair
    }
    fn receive(&mut self) {
        let (m, thread) = (&mut self.rig.m, self.server.1);
        let (status, action) = (ThreadStatus::WaitAny, WakeAction::ReplyAndReceive);
        m.kernel.wait_on(&mut m.timing, thread, vec![self.session.clone()], status, action, -1);
        assert_eq!(self.rig.switch(), Some(self.client.1));
    }
    /// Returns what the server gets.
    fn request(&mut self, words: &[u32]) -> Words {
        self.rig.send(self.client.1, words);
        assert_eq!(self.rig.m.send_sync_request(self.sender.id(), self.client.1), Ok(()));
        assert_eq!(self.rig.status(self.client.1), ThreadStatus::WaitIpc);
        self.rig.m.deliver_wakes();
        assert_eq!(self.rig.switch(), Some(self.server.1));
        assert_eq!(self.rig.cpu.ctx.r[..2], [0, 0]);
        self.rig.command(self.server.1)
    }
    /// Returns what the client gets.
    fn reply(&mut self, words: &[u32]) -> Words {
        self.rig.send(self.server.1, words);
        let session = self.session.id();
        assert_eq!(self.rig.m.translate_command_buffer(self.server.1, self.client.1, session, true), Ok(()));
        self.rig.command(self.client.1)
    }
    fn areas(&self) -> Vec<(u32, u32, VmaState)> {
        let process = self.rig.m.kernel.get::<Process>(self.server.0).unwrap();
        let areas = process.vm.areas().filter(|area| area.backing.is_some());
        let here = areas.filter(|area| (IPC_MAPPING_VADDR..HEAP_VADDR).contains(&area.base.0));
        here.map(|area| (area.base.0 - IPC_MAPPING_VADDR, area.size, area.state)).collect()
    }
}

#[test]
fn a_request_between_two_processes() {
    let mut pair = Pair::new();
    let (client, server) = (pair.client, pair.server);
    let [a, b] = [pair.rig.event(), pair.rig.event()];
    let handles = [&a, &b].map(|object| pair.rig.give(client.0, object));
    pair.rig.space(client.0).write_block(HEAP, b"static");
    pair.rig.set_static(server.1, 1, 0x20, HEAP.offset(0x800));
    let got = pair.request(&[
        header(7, 2, 13),
        11,
        22,
        move_handles(1),
        handles[0],
        copy_handles(4),
        handles[1],
        0x1234,
        CURRENT_THREAD,
        CURRENT_PROCESS,
        CALLING_PID,
        0,
        static_buffer(6, 1),
        HEAP.0,
        mapped_buffer(0, 3),
        0x5555_5555,
    ]);
    assert_eq!(got[..3], [header(7, 2, 13), 11, 22]);
    let held = [4, 6, 7, 8, 9].map(|at| pair.rig.held(server.0, got[at]).map(|object| object.id()));
    assert_eq!(held, [Some(a.id()), Some(b.id()), None, Some(client.1), Some(client.0)]);
    assert_eq!(got[7], 0);
    assert_eq!(handles.map(|handle| pair.rig.held(client.0, handle).is_some()), [false, true]);
    assert_eq!(got[11], pair.rig.m.kernel.get::<Process>(client.0).unwrap().id);
    assert_eq!(got[12..16], [static_buffer(6, 1), HEAP.0 + 0x800, mapped_buffer(0, 3), 0]);
    assert_eq!(pair.rig.space(server.0).read::<[u8; 8]>(HEAP.offset(0x800)), *b"static\0\0");
    assert_eq!(pair.areas(), []);

    let session = pair.rig.m.kernel.get::<ServerSession>(pair.session.id()).unwrap();
    assert_eq!((session.handling, session.pending.len()), (Some(client.1), 0));
    let got = pair.reply(&[header(7, 1, 2), 0, move_handles(1), got[4]]);
    assert_eq!(pair.rig.held(client.0, got[3]), Some(a));
}

#[test]
fn mapped_buffers_between_two_processes() {
    let mut pair = Pair::new();
    let (client, server) = (pair.rig.space(pair.client.0), pair.rig.space(pair.server.0));
    let used = pair.rig.base_used();
    let holding = |pair: &Pair| pair.rig.m.kernel.get::<Process>(pair.server.0).unwrap().holding_tls.clone();
    let held = holding(&pair);
    // Twice, so that the second finds the memory and the place of the first.
    for round in 0..2 {
        client.write_block(HEAP, &[0x11; 4 * PAGE_SIZE as usize]);
        let (read, write) = (HEAP.offset(0xFF0), HEAP.offset(0x2000));
        let got = pair.request(&[header(7, 0, 4), mapped_buffer(0x20, 1), read.0, mapped_buffer(0x1000, 3), write.0]);
        // Two pages for one that crosses a border. Guards of neighbours are one area.
        use VmaState::{Reserved, Shared};
        let base = IPC_MAPPING_VADDR;
        assert_eq!([got[2], got[4]], [base + 0x1FF0, base + 0x5000]);
        let guards_apart = [(0, 0x1000, Reserved), (0x1000, 0x2000, Shared), (0x3000, 0x1000, Reserved)];
        let areas = pair.areas();
        assert_eq!(areas[..2], guards_apart[..2]);
        assert_eq!(areas.last(), Some(&(0x6000, 0x1000, Reserved)));
        assert_eq!(pair.rig.base_used(), used + 0x7000);
        // Only the buffer, not what is around it in the client.
        let around: [u8; 0x22] = server.read(VAddr(got[2] - 1));
        assert_eq!((around[0], &around[1..0x21], around[0x21]), (0, &[0x11; 0x20][..], 0), "round {round}");
        // Only what the server may write goes back.
        server.write_block(VAddr(got[2]), &[0x22; 0x20]);
        server.write_block(VAddr(got[4]), &[0x33; 0x1000]);
        assert_eq!(client.read::<u8>(write), 0x11);
        let got = pair.reply(&[header(7, 1, 4), 0, mapped_buffer(0x20, 1), got[2], mapped_buffer(0x1000, 3), got[4]]);
        assert_eq!(got[3], base + 0x1FF0);
        assert_eq!(client.read::<[u8; 0x20]>(read), [0x11; 0x20]);
        assert_eq!(client.read::<[u8; 0x1001]>(write.offset(0))[..], [&[0x33; 0x1000][..], &[0x11]].concat());
        assert_eq!((pair.areas(), pair.rig.base_used()), (vec![], used));
        assert_eq!(holding(&pair), held);

        let (m, thread) = (&mut pair.rig.m, pair.client.1);
        m.kernel.get_mut::<ServerSession>(pair.session.id()).unwrap().handling = None;
        m.kernel.resume_thread(&mut m.timing, thread, WakeReason::Signal);
        pair.receive();
    }

    // One that the server did not get.
    let got = pair.request(&[header(7, 0, 2), mapped_buffer(0x20, 3), HEAP.0]);
    let session = pair.session.id();
    for (descriptor, address) in
        [(mapped_buffer(0x20, 1), got[2]), (mapped_buffer(0x21, 3), got[2]), (mapped_buffer(0x20, 3), got[2] + 1)]
    {
        pair.rig.send(pair.server.1, &[header(7, 0, 2), descriptor, address]);
        let result = pair.rig.m.translate_command_buffer(pair.server.1, pair.client.1, session, true);
        assert_eq!(result, Err(INVALID_BUFFER_DESCRIPTOR));
    }
    // It never replies: the memory goes with it.
    assert_eq!(pair.rig.base_used(), used + 0x3000);
    pair.rig.m.exit_process(pair.server.0);
    pair.rig.m.exit_process(pair.client.0);
    assert_eq!(pair.rig.base_used(), 0);
}

#[test]
fn the_last_request_goes_first_and_a_closed_client_wakes_the_server() {
    let mut rig = Rig::new();
    let (process, first) = rig.program(48);
    let (_, second) = rig.program(48);
    let (server, client) = rig.m.kernel.create_session("test", None, None);
    for thread in [first, second] {
        assert_eq!(rig.switch(), Some(thread));
        rig.send(thread, &[0]);
        rig.m.send_sync_request(client.id(), thread).unwrap();
    }
    let session = rig.m.kernel.get::<ServerSession>(server.id()).unwrap();
    assert_eq!(session.pending, [first, second]);
    rig.m.kernel.acquire(server.id(), first);
    let session = rig.m.kernel.get::<ServerSession>(server.id()).unwrap();
    assert_eq!((session.handling, &session.pending[..]), (Some(second), &[first][..]));
    assert!(matches!(rig.m.kernel.object(process), Some(KObject::Process(_))));

    let mut pair = Pair::new();
    let sender = std::mem::replace(&mut pair.sender, pair.session.clone());
    drop(sender);
    pair.rig.m.collect();
    pair.rig.m.deliver_wakes();
    assert_eq!(pair.rig.switch(), Some(pair.server.1));
    assert_eq!(pair.rig.cpu.ctx.r[0], SESSION_CLOSED.0);
}

#[test]
fn the_call_log() {
    let mut pair = Pair::new();
    pair.rig.m.kernel.ipc.recording = true;
    let process = pair.rig.m.kernel.get::<Process>(pair.client.0).unwrap().id;
    let got = pair.request(&[header(7, 0, 2), CALLING_PID, 0]);
    let record = pair.rig.m.kernel.ipc.records[0].clone();
    assert_eq!((record.id, record.status, record.hle, record.process), (1, RecordStatus::Handling, false, process));
    assert_eq!((record.process_name.as_str(), record.service.as_str()), ("program 48", "test_Client"));
    assert_eq!(
        (&record.request[..], &record.translated_request[..]),
        (&[header(7, 0, 2), CALLING_PID, 0][..], &got[..3])
    );
    assert!(record.server.is_some());
    pair.reply(&[header(7, 1, 0), 3]);
    let record = &pair.rig.m.kernel.ipc.records[0];
    assert_eq!((record.status, &record.translated_reply[..]), (RecordStatus::Handled, &[header(7, 1, 0), 3][..]));

    let mut rig = Rig::new();
    let (_, thread) = rig.program(48);
    let target = rig.service(|m, r| {
        r.note_command(m, "GetNothing", r.command_id() != 4);
        r.reply_ok();
    });
    let client = rig.m.connect_hle(target);
    // Off, then on.
    for (id, expected) in [(3, None), (3, Some(RecordStatus::Handled)), (4, Some(RecordStatus::HleUnimplemented))] {
        rig.switch();
        rig.send(thread, &[header(id, 0, 0)]);
        rig.m.kernel.ipc.recording = expected.is_some();
        rig.m.send_sync_request(client.id(), thread).unwrap();
        let record = rig.m.kernel.ipc.records.last();
        assert_eq!(record.map(|record| record.status), expected);
        assert!(record.is_none_or(|r| r.hle && r.function == "GetNothing" && r.server.is_none()));
        rig.switch();
        rig.pass(40_000);
    }
}
