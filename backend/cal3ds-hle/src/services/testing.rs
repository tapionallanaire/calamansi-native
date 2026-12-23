// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-framework`: a machine for the tests of services, with one program that sends commands.

use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, StereoFrame};
use cal3ds_api::gpu::*;
use cal3ds_api::host::{Display, Host, HostEvent, InputState, NativeWindow};
use cal3ds_api::regions::{HEAP_VADDR, PAGE_SIZE};
use cal3ds_api::{CpuState, KRef, KResult, ObjId, PAddr, Settings, State, StateError, StateReader, StateWriter, VAddr};
use cal3ds_common::files::UserDirs;
use cal3ds_kernel::Kernel;
use cal3ds_kernel::errors::NOT_FOUND;
use cal3ds_kernel::ipc::{COMMAND_WORDS, STATIC_BUFFERS_OFFSET, static_buffer};
use cal3ds_kernel::machine::{Machine, MachineParts};
use cal3ds_kernel::objects::{LimitCategory, Thread};
use cal3ds_kernel::perf::PerfStats;
use cal3ds_kernel::process::{CodeSet, MemoryMode, Process, Segment, VmaState, perm};
use cal3ds_kernel::timing::{MAX_SLICE, Timing, ns_to_cycles};
use cal3ds_mem::{AddressSpace, GuestMemory};
use std::path::PathBuf;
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
    fn set_recording(&mut self, _: Option<cal3ds_api::dsp::Record>) {}
    fn apply_settings(&mut self, _: &Settings) {}
}
#[rustfmt::skip]
impl Host for Nothing {
    fn input(&self) -> InputState { InputState::default() }
    fn event(&self, _: HostEvent) {}
}

pub(crate) struct Rig {
    pub m: Machine,
    pub process: ObjId,
    pub thread: ObjId,
    cpu: CpuState,
}

impl Rig {
    /// The program runs and has four pages of memory at [`Rig::memory`].
    pub fn new() -> Self {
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
            dirs: UserDirs::new(PathBuf::new()),
        };
        let mut m = Machine::new(parts, Timing::new(2, 100, 0), PerfStats::new(0, Arc::default()));
        m.register_kernel_events();

        let entry = VAddr(0x10_0000);
        let segment = Segment { offset: 0, addr: entry, size: 0x1000 };
        let segments = [segment, Segment::default(), Segment::default()];
        let code = CodeSet { name: "game".into(), segments, entry, memory: vec![0; 0x1000], ..CodeSet::default() };
        let process = m.kernel.create_process(&m.timing, code).id();
        let limit = m.kernel.limit(LimitCategory::Application).and_then(|limit| m.kernel.strong(limit));
        m.kernel.get_mut::<Process>(process).unwrap().resource_limit = limit;
        let thread = m.run_process(process, 48, 0x1000).unwrap().id();
        let rw = perm::READ | perm::WRITE;
        m.kernel.heap_allocate(process, Self::MEMORY, 4 * PAGE_SIZE, rw, VmaState::Private, false).unwrap();
        Self { m, process, thread, cpu: CpuState::default() }
    }
    const MEMORY: VAddr = VAddr(HEAP_VADDR);
    pub fn memory(&self) -> VAddr {
        Self::MEMORY
    }
    pub fn space(&self) -> AddressSpace {
        self.m.kernel.get::<Process>(self.process).unwrap().vm.space.clone()
    }
    /// A session to a service, or else to a named port.
    pub fn connect(&mut self, name: &str) -> KResult<KRef> {
        let names = &self.m.kernel.services;
        let port = names.services.get(name).or_else(|| names.named_ports.get(name)).ok_or(NOT_FOUND)?.id();
        self.m.connect(port)
    }
    pub fn give(&mut self, object: &KRef) -> u32 {
        self.m.kernel.open_handle(self.process, object.clone()).unwrap()
    }
    fn buffer(&self) -> VAddr {
        self.m.kernel.get::<Thread>(self.thread).unwrap().command_buffer()
    }
    /// Where the program wants the static buffer `id` of a reply.
    pub fn receive_static(&self, id: u8, size: u32, address: VAddr) {
        let entry = self.buffer().offset(STATIC_BUFFERS_OFFSET + 8 * u32::from(id));
        self.space().write(entry, [static_buffer(size, id), address.0]);
    }
    /// Sends a command. The reply is there at once unless the command sleeps.
    pub fn send(&mut self, session: &KRef, command: &[u32]) {
        self.m.kernel.reschedule(&mut self.m.timing, 0, &mut self.cpu);
        assert_eq!(self.m.kernel.thread_on(0), Some(self.thread), "the program sleeps");
        self.space().write_block(self.buffer(), bytemuck::cast_slice(command));
        self.m.send_sync_request(session.id(), self.thread).unwrap();
        self.m.deliver_wakes();
    }
    /// The command buffer after `ns` have passed and what is due has been done.
    pub fn reply_after(&mut self, ns: i64) -> [u32; COMMAND_WORDS] {
        self.m.kernel.reschedule(&mut self.m.timing, 0, &mut self.cpu);
        let end = self.m.timing.ticks_of(0) + ns_to_cycles(ns);
        while self.m.timing.ticks_of(0) < end {
            let left = end - self.m.timing.ticks_of(0);
            self.m.timing.begin_slice(0, MAX_SLICE.min(left));
            self.m.timing.add_instructions(self.m.timing.downcount() as u64);
            self.m.run_events(0);
            self.m.deliver_wakes();
        }
        self.space().read(self.buffer())
    }
    /// Sends a command that does not sleep and returns the reply.
    pub fn call(&mut self, session: &KRef, command: &[u32]) -> [u32; COMMAND_WORDS] {
        self.send(session, command);
        self.reply_after(40_000)
    }
}
