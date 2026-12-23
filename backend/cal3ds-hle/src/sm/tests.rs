// SPDX-License-Identifier: GPL-3.0-or-later
//! `srv:` from the command buffer of a guest thread and back. The C++ has no tests for it.

use super::*;
use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, Record, StereoFrame};
use cal3ds_api::gpu::*;
use cal3ds_api::host::{Display, Host, HostEvent, InputState, NativeWindow};
use cal3ds_api::{CpuState, ObjId, PAddr, Settings, StateMode, VAddr};
use cal3ds_kernel::errors::INVALID_BUFFER_DESCRIPTOR;
use cal3ds_kernel::ipc::{
    CALLING_PID, ClientPort, ClientSession, ServerPort, ServerSession, copy_handles, header, move_handles,
};
use cal3ds_kernel::kernel::Kernel;
use cal3ds_kernel::machine::MachineParts;
use cal3ds_kernel::objects::{Event, Semaphore, Thread, ThreadStatus};
use cal3ds_kernel::perf::PerfStats;
use cal3ds_kernel::process::{CodeSet, MemoryMode, Process, Segment};
use cal3ds_kernel::{Target, Timing};
use cal3ds_mem::GuestMemory;
use std::sync::Arc;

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
    fn set_recording(&mut self, _: Option<Record>) {}
    fn apply_settings(&mut self, _: &Settings) {}
}
#[rustfmt::skip]
impl Host for Nothing {
    fn input(&self) -> InputState { InputState::default() }
    fn event(&self, _: HostEvent) {}
}

type Words = [u32; 64];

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
        Self { m, cpu: CpuState::default() }
    }
    /// The only thread of a new process.
    fn program(&mut self) -> ObjId {
        let m = &mut self.m;
        let segment = Segment { offset: 0, addr: VAddr(0x10_0000), size: 0x1000 };
        let code = CodeSet {
            segments: [segment, Segment::default(), Segment::default()],
            entry: VAddr(0x10_0000),
            memory: vec![0; 0x1000],
            ..CodeSet::default()
        };
        let process = m.kernel.create_process(&m.timing, code).id();
        m.run_process(process, 48, 0x1000).unwrap().id()
    }
    fn thread(&self, id: ObjId) -> &Thread {
        self.m.kernel.get(id).unwrap()
    }
    fn process(&self, thread: ObjId) -> &Process {
        self.m.kernel.get(self.thread(thread).owner).unwrap()
    }
    fn send(&mut self, thread: ObjId, words: &[u32]) {
        // The one that sent before waits now. Another may be ready too.
        self.m.kernel.set_priority(thread, 40);
        self.m.kernel.reschedule(&mut self.m.timing, 0, &mut self.cpu);
        assert_eq!(self.m.kernel.thread_on(0), Some(thread));
        self.m.kernel.set_priority(thread, 48);
        let buffer = self.thread(thread).command_buffer();
        self.process(thread).vm.space.write_block(buffer, bytemuck::cast_slice(words));
    }
    fn answer(&self, thread: ObjId) -> Words {
        self.process(thread).vm.space.read(self.thread(thread).command_buffer())
    }
    /// The object of the handle in word 3 of the reply.
    fn object(&self, thread: ObjId) -> KRef {
        self.process(thread).handles.get(self.answer(thread)[3]).unwrap().clone()
    }

    /// A command to `sm`, which the framework is not needed for. The answer, or `None` if the thread sleeps.
    fn call(&mut self, sm: &mut Sm, thread: ObjId, words: &[u32]) -> Option<Words> {
        self.send(thread, words);
        let mut r = Request::from_guest(&mut self.m, ObjId::default(), thread, Target::default()).unwrap();
        let run = SRV.iter().find(|command| command.id == r.command_id()).unwrap().run.unwrap();
        if let Err(code) = run(sm, &mut self.m, &mut r) {
            r.reply(code, 1, 0);
        }
        if r.is_pending() {
            self.m.kernel.get_mut::<Thread>(thread).unwrap().request = Some(Box::new(r));
            return None;
        }
        r.write_back(&mut self.m).unwrap();
        Some(self.answer(thread))
    }
    /// Goes on with the threads that woke. They all waited for `name`.
    fn deliver(&mut self, sm: &mut Sm, name: &[u8]) -> Vec<ObjId> {
        let mut woken = Vec::new();
        while let Some((id, why)) = self.m.kernel.wakes.pop_front() {
            let mut r = self.m.kernel.get_mut::<Thread>(id).unwrap().request.take().unwrap();
            if let Err(code) = sm.woken(&mut self.m, &mut r, Wake { tag: 0, data: name.to_vec() }, why) {
                r.reply(code, 1, 0);
            }
            r.write_back(&mut self.m).unwrap();
            woken.push(id);
        }
        woken
    }
}

fn named(id: u16, normal: u32, name: &[u8], rest: &[u32]) -> Vec<u32> {
    let mut bytes = [0u8; 8];
    bytes[..name.len()].copy_from_slice(name);
    let mut words = vec![header(id, normal, 0)];
    words.extend_from_slice(&bytemuck::cast::<_, [u32; 2]>(bytes));
    words.extend_from_slice(rest);
    words
}
fn get(name: &[u8], flags: u32) -> Vec<u32> {
    named(5, 4, name, &[name.len() as u32, flags])
}
fn register(name: &[u8], max_sessions: u32) -> Vec<u32> {
    named(3, 4, name, &[name.len() as u32, max_sessions])
}
/// Header and result of a reply that has nothing else.
fn plain(words: Option<Words>) -> [u32; 2] {
    let words = words.unwrap();
    [words[0], words[1]]
}
/// Puts a service into the registry as the framework does for a module.
fn add(rig: &mut Rig, name: &str, max_sessions: u32) -> KRef {
    let (_, client) = rig.m.kernel.create_port(max_sessions, name, None);
    rig.m.kernel.services.services.insert(name.into(), client.clone());
    client
}

#[test]
fn results_have_the_codes_of_the_console() {
    let codes = [SERVICE_NOT_REGISTERED, INVALID_NAME_SIZE, NAME_CONTAINS_NUL, ALREADY_REGISTERED];
    assert_eq!(codes.map(|code| code.0), [0xD040_6401, 0xD900_6405, 0xD900_6407, 0xD900_1BFC]);
    let checks: [(&[u8], KResult); 6] = [
        (b"", Err(INVALID_NAME_SIZE)),
        (b"a", Ok(())),
        (b"gsp::Gpu", Ok(())),
        (b"gsp::Gpus", Err(INVALID_NAME_SIZE)),
        (b"fs:\0", Err(NAME_CONTAINS_NUL)),
        // The length comes first.
        (b"\0\0\0\0\0\0\0\0\0", Err(INVALID_NAME_SIZE)),
    ];
    for (name, result) in checks {
        assert_eq!(check_name(name), result, "{name:?}");
    }
}

#[test]
fn clients_and_notifications() {
    let (mut rig, mut sm) = (Rig::new(), Sm::default());
    let thread = rig.program();
    let reply = rig.call(&mut sm, thread, &[header(1, 0, 2), CALLING_PID, 0]);
    assert_eq!(plain(reply), [0x0001_0040, 0]);
    let reply = rig.call(&mut sm, thread, &[header(1, 0, 2), copy_handles(1), 0]);
    assert_eq!(plain(reply), [0x0001_0040, INVALID_BUFFER_DESCRIPTOR.0]);

    let reply = rig.call(&mut sm, thread, &[header(2, 0, 0)]).unwrap();
    assert_eq!(reply[..3], [0x0002_0042, 0, copy_handles(1)]);
    let object = rig.object(thread);
    let semaphore = rig.m.kernel.get::<Semaphore>(object.id()).unwrap();
    assert_eq!((semaphore.available, semaphore.max), (0, 16));
    assert_eq!(sm.notifications, Some(object));

    for id in [9, 10] {
        let reply = rig.call(&mut sm, thread, &[header(id, 1, 0), 0x100]);
        assert_eq!(plain(reply), [header(id, 1, 0), 0]);
    }
    let reply = rig.call(&mut sm, thread, &[header(11, 0, 0), 5, 5]).unwrap();
    assert_eq!(reply[..3], [0x000B_0080, 0, 0]);
}

#[test]
fn only_one_notification_turns_the_console_off() {
    let (mut rig, mut sm) = (Rig::new(), Sm::default());
    let thread = rig.program();
    for (notification, turns_off) in [(0x100, false), (0x203, true)] {
        let reply = rig.call(&mut sm, thread, &[header(12, 2, 0), notification, 0]);
        assert_eq!(plain(reply), [0x000C_0040, 0]);
        assert_eq!(rig.m.ext.get::<ShutdownRequest>().is_some(), turns_off);
    }
}

#[test]
fn a_service_that_is_there_gives_a_session() {
    let (mut rig, mut sm) = (Rig::new(), Sm::default());
    let thread = rig.program();
    // Served by a module, so that nobody has to accept the session.
    let (_, port) = rig.m.kernel.create_port(1, "fs:USER", Some(Target::default()));
    rig.m.kernel.services.services.insert("fs:USER".into(), port.clone());
    // What comes after the name is not looked at.
    let mut command = get(b"fs:USER", 0);
    command[2] |= 0xAB00_0000;
    let reply = rig.call(&mut sm, thread, &command).unwrap();
    assert_eq!(reply[..3], [0x0005_0042, 0, move_handles(1)]);
    let session = rig.object(thread).id();
    let session = rig.m.kernel.get::<ClientSession>(session).unwrap();
    assert_eq!(session.port, Some(port));

    // Full, whether the caller would wait or not.
    for flags in [0, 1] {
        assert_eq!(plain(rig.call(&mut sm, thread, &get(b"fs:USER", flags))), [0x0005_0040, 0xD040_1834]);
    }
    // One is free again.
    let handle = reply[3];
    let process = rig.thread(thread).owner;
    rig.m.kernel.close_handle(process, handle).unwrap();
    rig.m.collect();
    assert_eq!(plain(rig.call(&mut sm, thread, &get(b"fs:USER", 0))), [0x0005_0042, 0]);
}

#[test]
fn names_that_are_refused() {
    let (mut rig, mut sm) = (Rig::new(), Sm::default());
    let thread = rig.program();
    add(&mut rig, "fs:USER", 1);
    let mut refused = |command: &[u32], code: ResultCode| {
        let id = command[0] >> 16;
        assert_eq!(plain(rig.call(&mut sm, thread, command)), [id << 16 | 0x40, code.0], "{command:X?}");
    };
    refused(&get(b"cfg:u", 1), SERVICE_NOT_REGISTERED);
    // Not waited for either.
    refused(&get(b"", 0), INVALID_NAME_SIZE);
    refused(&named(5, 4, b"cfg:u", &[6, 0]), NAME_CONTAINS_NUL);
    refused(&named(5, 4, b"gsp::Gpu", &[9, 0]), INVALID_NAME_SIZE);
    refused(&named(5, 4, b"gsp::Gpu", &[u32::MAX, 0]), INVALID_NAME_SIZE);
    refused(&register(b"", 1), INVALID_NAME_SIZE);
    refused(&named(3, 4, b"cfg:u", &[8, 1]), NAME_CONTAINS_NUL);
    refused(&register(b"fs:USER", 1), ALREADY_REGISTERED);
    refused(&named(14, 3, b"gsp::Gpu", &[9]), INVALID_NAME_SIZE);
    assert!(sm.waiting.is_empty());
    let services = &rig.m.kernel.services.services;
    assert_eq!(services.keys().collect::<Vec<_>>(), ["fs:USER"]);
    // Bytes that are not text stay apart.
    assert_ne!(text(b"\xFF"), text(b"\xFE"));
}

#[test]
fn it_says_which_services_there_are() {
    let (mut rig, mut sm) = (Rig::new(), Sm::default());
    let thread = rig.program();
    add(&mut rig, "gsp::Gpu", 1);
    for (name, there) in [(&b"gsp::Gpu"[..], 1), (b"gsp::Lcd", 0)] {
        let reply = rig.call(&mut sm, thread, &named(14, 3, name, &[8])).unwrap();
        assert_eq!(reply[..3], [0x000E_0080, 0, there]);
    }
}

/// Two threads that wait for one service and one that waits for another, also over a state.
#[test]
fn threads_wait_until_a_service_is_registered() {
    let (mut rig, mut sm) = (Rig::new(), Sm::default());
    let waiting = [rig.program(), rig.program()];
    let other = rig.program();
    for thread in waiting {
        assert!(rig.call(&mut sm, thread, &get(b"ldr:ro", 0)).is_none());
    }
    assert!(rig.call(&mut sm, other, &get(b"ldr:r", 0)).is_none());

    let mut data = Vec::new();
    let mut w = StateWriter::new(&mut data, StateMode::RunAhead);
    rig.m.kernel.save(&mut w);
    State::save(&sm, &mut w);
    let mut r = StateReader::new(&data, StateMode::RunAhead);
    rig.m.kernel.load(&mut r).unwrap();
    let mut sm = Sm::default();
    State::load(&mut sm, &mut r).unwrap();
    assert_eq!((sm.waiting.len(), r.remaining()), (3, 0));

    sm.wake(&mut rig.m, "ldr:");
    assert!(rig.m.kernel.wakes.is_empty());
    // Only the registry, since `Machine::register_service` is the framework's.
    let client = add(&mut rig, "ldr:ro", 2);
    sm.wake(&mut rig.m, "ldr:ro");
    assert_eq!(rig.deliver(&mut sm, b"ldr:ro"), waiting);
    for thread in waiting {
        assert_eq!(rig.thread(thread).status, ThreadStatus::Ready);
        assert_eq!(rig.answer(thread)[..3], [0x0005_0042, 0, move_handles(1)]);
    }
    let sessions = waiting.map(|thread| rig.object(thread).id());
    assert_ne!(sessions[0], sessions[1]);
    assert_eq!(rig.thread(other).status, ThreadStatus::WaitHle);
    assert_eq!(sm.waiting.len(), 1);
    assert!(rig.m.kernel.get::<Event>(sm.waiting[0].1.id()).is_some());
    let server = rig.m.kernel.get::<ClientPort>(client.id()).unwrap().server;
    assert_eq!(rig.m.kernel.get::<ServerPort>(server).unwrap().pending.len(), 2);
}

#[test]
fn a_thread_that_waited_hears_that_no_session_is_left() {
    let (mut rig, mut sm) = (Rig::new(), Sm::default());
    let threads = [rig.program(), rig.program()];
    for thread in threads {
        assert!(rig.call(&mut sm, thread, &get(b"ldr:ro", 0)).is_none());
    }
    add(&mut rig, "ldr:ro", 1);
    sm.wake(&mut rig.m, "ldr:ro");
    assert_eq!(rig.deliver(&mut sm, b"ldr:ro"), threads);
    assert_eq!(threads.map(|thread| rig.answer(thread)[1]), [0, MAX_CONNECTIONS_REACHED.0]);
}

#[test]
fn a_damaged_state_is_refused() {
    let mut data = Vec::new();
    let mut w = StateWriter::new(&mut data, StateMode::SaveState);
    w.section(SECTION, VERSION, |w| {
        w.object(None);
        w.pod(&1u32);
        w.text("fs:USER");
        w.object(None);
    });
    let mut sm = Sm::default();
    assert!(State::load(&mut sm, &mut StateReader::new(&data, StateMode::SaveState)).is_err());
    data[4] += 1;
    let error = State::load(&mut sm, &mut StateReader::new(&data, StateMode::SaveState));
    assert_eq!(error, Err(StateError::Version { found: 2, want: 1 }));
}

/// Through the framework, with modules in the machine.
mod installed {
    use super::*;
    use cal3ds_kernel::framework::install;

    /// Stands for `hid`: a device that runs, and a state that says whether it should.
    #[derive(Default)]
    struct Device {
        wanted: bool,
        runs: bool,
        loads: u32,
        event: Option<KRef>,
        sessions: Vec<ObjId>,
    }
    #[rustfmt::skip]
    impl State for Device {
        fn save(&self, w: &mut StateWriter<'_>) { w.flag(self.wanted); }
        fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> { self.wanted = r.flag()?; Ok(()) }
    }
    impl Module for Device {
        const NAME: &'static str = "device";
        const PORTS: &'static [Port<Self>] = &[
            Port { name: "dev:a", kind: PortKind::Service, max_sessions: 1, commands: &[] },
            Port { name: "dev:b", kind: PortKind::Service, max_sessions: 1, commands: &[] },
        ];
        const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: true };
        fn create(_: &mut Machine) -> Self {
            Self::default()
        }
        fn connected(&mut self, _: &mut Machine, _: Target, session: ObjId) {
            self.sessions.push(session);
        }
        fn closed(&mut self, _: &mut Machine, _: Target, session: ObjId) {
            self.sessions.retain(|known| *known != session);
        }
        fn loaded(&mut self, _: &mut Machine) {
            self.runs = self.wanted;
            self.loads += 1;
        }
    }
    fn device<R>(rig: &mut Rig, f: impl FnOnce(&mut Device) -> R) -> R {
        rig.m.with::<Device, _>(|device, _| f(device)).unwrap()
    }

    #[test]
    fn a_program_becomes_a_service_for_another() {
        let mut rig = Rig::new();
        install::<Sm>(&mut rig.m);
        let srv = rig.m.kernel.services.named_ports["srv:"].id();
        let [client, server, late] = [(); 3].map(|()| rig.program());
        let [to_client, to_server, to_late] = [(); 3].map(|()| rig.m.connect(srv).unwrap());
        let call = |rig: &mut Rig, session: &KRef, thread, words: &[u32]| {
            rig.send(thread, words);
            rig.m.send_sync_request(session.id(), thread).unwrap();
            rig.m.deliver_wakes();
        };
        call(&mut rig, &to_client, client, &get(b"my:srv", 0));
        assert_eq!(rig.answer(client)[..5], get(b"my:srv", 0));
        call(&mut rig, &to_server, server, &register(b"my:srv", 1));
        assert_eq!(rig.answer(server)[..3], [0x0003_0042, 0, move_handles(1)]);
        assert_eq!(rig.answer(client)[..3], [0x0005_0042, 0, move_handles(1)]);
        let port = rig.object(server).id();
        let session = rig.m.kernel.accept(port).unwrap();
        let session = rig.m.kernel.get::<ServerSession>(session.id()).unwrap();
        assert_eq!(session.client, Some(rig.object(client).id()));

        // One that is registered in another way wakes who waits too.
        call(&mut rig, &to_late, late, &get(b"dev:a", 0));
        assert_eq!(rig.thread(late).status, ThreadStatus::WaitHle);
        install::<Device>(&mut rig.m);
        rig.m.deliver_wakes();
        assert_eq!(rig.answer(late)[..2], [0x0005_0042, 0]);
    }

    #[test]
    fn a_rollback_fits_each_device_once_to_the_loaded_state() {
        let mut rig = Rig::new();
        install::<Sm>(&mut rig.m);
        let id = install::<Device>(&mut rig.m);
        let port = rig.m.kernel.services.services["dev:b"].id();
        let _session = rig.m.connect(port).unwrap();
        let mut transfer = HostStateTransfer::new();
        // The device is started between two checkpoints.
        let mut states = [Vec::new(), Vec::new()];
        for (slot, state) in states.iter_mut().enumerate() {
            device(&mut rig, |device| (device.wanted, device.runs) = (slot == 1, slot == 1));
            assert_eq!(transfer.checkpoint(&rig.m, slot), [rig.m.module_id::<Sm>().unwrap(), id]);
            device(&mut rig, |device| State::save(device, &mut StateWriter::new(state, StateMode::RunAhead)));
        }
        let mut roll_back = |rig: &mut Rig, slot: usize, fails: bool| {
            transfer.before_restore(&rig.m, slot);
            device(rig, |device| State::load(device, &mut StateReader::new(&states[slot % 4], StateMode::RunAhead)))
                .unwrap();
            if fails {
                transfer.drop_restore();
            }
            transfer.after_restore(&mut rig.m);
            device(rig, |device| (device.runs, device.loads))
        };
        assert_eq!(roll_back(&mut rig, 1, false), (true, 1));
        assert_eq!(roll_back(&mut rig, 4, false), (false, 2));
        assert_eq!(roll_back(&mut rig, 5, false), (true, 3));
        assert_eq!(roll_back(&mut rig, 0, true), (true, 3));
    }

    /// The replay gets a session of the same number. A module that still had the old one would mistake it for that.
    #[test]
    fn a_first_session_that_is_taken_back_is_closed() {
        let mut rig = Rig::new();
        install::<Sm>(&mut rig.m);
        install::<Device>(&mut rig.m);
        let mut transfer = HostStateTransfer::new();
        transfer.checkpoint(&rig.m, 0);
        let mut state = Vec::new();
        rig.m.kernel.save(&mut StateWriter::new(&mut state, StateMode::RunAhead));
        let session = rig.m.connect(rig.m.kernel.services.services["dev:a"].id()).unwrap();
        assert_eq!(device(&mut rig, |device| device.sessions.len()), 1);

        transfer.before_restore(&rig.m, 0);
        rig.m.kernel.load(&mut StateReader::new(&state, StateMode::RunAhead)).unwrap();
        transfer.after_restore(&mut rig.m);
        assert_eq!(device(&mut rig, |device| (device.sessions.len(), device.loads)), (0, 0));
        drop(session);
    }

    /// Its event has to outlive the rollback, and what the replay made has to go.
    #[test]
    fn a_module_that_nobody_uses_is_left_out_of_a_checkpoint() {
        let mut rig = Rig::new();
        install::<Sm>(&mut rig.m);
        let id = install::<Device>(&mut rig.m);
        let event = rig.m.kernel.create_event(cal3ds_kernel::Reset::Sticky, "of the device");
        let kept = event.id();
        device(&mut rig, |device| device.event = Some(event));
        let mut transfer = HostStateTransfer::new();
        assert_eq!(transfer.checkpoint(&rig.m, 0), [rig.m.module_id::<Sm>().unwrap()]);

        let mut state = Vec::new();
        rig.m.kernel.save(&mut StateWriter::new(&mut state, StateMode::RunAhead));
        let made_by_replay = rig.m.kernel.create_event(cal3ds_kernel::Reset::Sticky, "of the replay").id();
        rig.m.signal(kept);
        transfer.before_restore(&rig.m, 0);
        rig.m.kernel.load(&mut StateReader::new(&state, StateMode::RunAhead)).unwrap();
        transfer.after_restore(&mut rig.m);
        rig.m.collect();
        assert!(!rig.m.kernel.get::<Event>(kept).unwrap().signalled);
        assert!(rig.m.kernel.object(made_by_replay).is_none());
        assert_eq!(device(&mut rig, |device| device.loads), 0);
        // Once the module lets go of it, it is gone as ever.
        device(&mut rig, |device| device.event = None);
        rig.m.collect();
        assert!(rig.m.kernel.object(kept).is_none());

        let session = rig.m.connect(rig.m.kernel.services.services["dev:a"].id()).unwrap();
        assert!(transfer.checkpoint(&rig.m, 1).contains(&id));
        drop(session);
        rig.m.collect();
        assert!(!transfer.checkpoint(&rig.m, 1).contains(&id));
    }

    /// Those whose devices the C++ carries over (`NeedsRunAheadHostTransfer`); `ns:s` has its own from `apt`.
    #[test]
    fn modules_that_keep_host_state() {
        macro_rules! names {
            ($($module:ty),*) => { [$((<$module>::NAME, <$module>::RUN_AHEAD.keeps_host_state)),*] };
        }
        use crate::{am, apt, cam, cfg, fs, hid, ir, mic};
        let modules = names![am::Am, apt::Apt, cam::Cam, cfg::Cfg, fs::Fs, hid::Hid, ir::Ir, mic::Mic];
        assert_eq!(modules.iter().filter(|(_, keeps)| *keeps).count(), 8, "{modules:?}");
    }
}
