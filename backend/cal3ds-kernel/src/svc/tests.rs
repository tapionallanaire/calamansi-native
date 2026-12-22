// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls as programs make them: arguments in registers, structures in memory.

use super::wait_trace::*;
use super::*;
use crate::errors::*;
use crate::framework::{Module, Port, Target};
use crate::ipc::{Request, ServerSession};
use crate::machine::{DynModule, MachineParts, ShutdownRequest};
use crate::objects::{CURRENT_PROCESS, CURRENT_THREAD, LimitCategory, Mutex, Thread, ThreadStatus, WakeReason};
use crate::perf::PerfStats;
use crate::process::{CodeSet, MemoryMode, Segment, SharedMemory, VmaState, perm};
use crate::timing::{MAX_SLICE, Timing, ns_to_cycles};
use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, StereoFrame};
use cal3ds_api::gpu::*;
use cal3ds_api::host::{Display, Host, HostEvent, InputState, NativeWindow};
use cal3ds_api::regions::*;
use cal3ds_api::{PAddr, Settings, State, StateError, StateReader, StateWriter, VAddr};
use cal3ds_mem::GuestMemory;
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
impl Module for Nothing {
    const NAME: &'static str = "test";
    const PORTS: &'static [Port<Self>] = &[];
    fn create(_: &mut Machine) -> Self {
        Self
    }
}
/// Answers every request with the number of its command.
struct Service;
#[rustfmt::skip]
impl DynModule for Service {
    fn request(&mut self, _: &mut Machine, request: &mut Request) {
        let id = u32::from(request.command_id());
        request.reply(ResultCode::SUCCESS, 2, 0).raw(id);
    }
    fn connected(&mut self, _: &mut Machine, _: Target, _: ObjId) {}
    fn closed(&mut self, m: &mut Machine, _: Target, _: ObjId) { m.ext.insert(Closed); }
    fn woken(&mut self, _: &mut Machine, _: &mut Request, _: crate::Wake, _: WakeReason) {}
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
    fn loaded(&mut self, _: &mut Machine) {}
    fn run_ahead(&self) -> crate::RunAheadPolicy {
        crate::RunAheadPolicy { always_active: false, keeps_host_state: false }
    }
}
struct Closed;

const TEXT: u32 = PROCESS_IMAGE_VADDR;
const HEAP: u32 = HEAP_VADDR;
const RW: u32 = perm::READ | perm::WRITE;
const NO_INDEX: u32 = u32::MAX;
/// What a register has that a call should not touch.
const UNTOUCHED: u32 = 0xCAFE_0000;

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
            dirs: cal3ds_common::files::UserDirs::new(PathBuf::new()),
        };
        let mut m = Machine::new(parts, Timing::new(2, 100, 0), PerfStats::new(0, Arc::default()));
        m.register_kernel_events();
        Self { m, cpu: CpuState::default() }
    }
    /// With a program whose thread runs.
    fn running() -> (Self, ObjId, ObjId) {
        let mut rig = Self::new();
        let (process, thread) = rig.program(48);
        rig.switch_to(thread);
        // The time only runs after events had their turn.
        rig.m.run_events(0);
        rig.m.timing.begin_slice(0, MAX_SLICE);
        (rig, process, thread)
    }
    /// A running program with four pages of heap, and its thread. A smaller `priority` goes first.
    fn program(&mut self, priority: i32) -> (ObjId, ObjId) {
        let segment = |addr, offset| Segment { offset, addr: VAddr(addr), size: PAGE_SIZE };
        let code = CodeSet {
            name: format!("program {priority}"),
            program_id: 0x0004_0000_0012_3400,
            segments: [segment(TEXT, 0), segment(TEXT + 0x1000, 0x1000), segment(TEXT + 0x2000, 0x2000)],
            entry: VAddr(TEXT),
            memory: vec![0; 0x3000],
        };
        let m = &mut self.m;
        let process = m.kernel.create_process(&m.timing, code).id();
        let limit = m.kernel.limit(LimitCategory::Application).and_then(|limit| m.kernel.strong(limit));
        m.kernel.get_mut::<Process>(process).unwrap().resource_limit = limit;
        let thread = m.run_process(process, priority, 0x1000).unwrap().id();
        m.kernel.heap_allocate(process, VAddr(HEAP), 4 * PAGE_SIZE, RW, VmaState::Private, false).unwrap();
        (process, thread)
    }
    fn switch(&mut self) -> Option<ObjId> {
        self.m.kernel.reschedule(&mut self.m.timing, 0, &mut self.cpu);
        self.m.kernel.reschedule = false;
        self.m.kernel.code_changes.clear();
        self.m.kernel.thread_on(0)
    }
    fn switch_to(&mut self, thread: ObjId) {
        assert_eq!(self.switch(), Some(thread));
    }
    /// The call for the thread that runs, with the arguments from r0 on. Other registers have [`UNTOUCHED`].
    fn call(&mut self, number: u32, args: &[u32]) -> SvcExit {
        for (i, register) in self.cpu.ctx.r[..8].iter_mut().enumerate() {
            *register = args.get(i).copied().unwrap_or(UNTOUCHED + i as u32);
        }
        self.m.svc(0, &mut self.cpu, number)
    }
    fn svc(&mut self, number: u32, args: &[u32]) -> ResultCode {
        self.call(number, args);
        ResultCode(self.cpu.ctx.r[0])
    }
    fn ok(&mut self, number: u32, args: &[u32]) -> u32 {
        assert_eq!(self.svc(number, args), ResultCode::SUCCESS, "{}", name(number));
        self.cpu.ctx.r[1]
    }
    #[track_caller]
    fn fails(&mut self, number: u32, args: &[u32], code: ResultCode) {
        assert_eq!(self.svc(number, args), code, "{} {args:X?}", name(number));
    }
    fn r<const N: usize>(&self) -> [u32; N] {
        std::array::from_fn(|i| self.cpu.ctx.r[i])
    }
    fn long(&self) -> i64 {
        i64::from(self.cpu.ctx.r[2]) << 32 | i64::from(self.cpu.ctx.r[1])
    }
    fn space(&self) -> AddressSpace {
        self.space_of(self.m.kernel.current_process().unwrap())
    }
    fn space_of(&self, process: ObjId) -> AddressSpace {
        self.process(process).vm.space.clone()
    }
    fn process(&self, process: ObjId) -> &Process {
        self.m.kernel.get(process).unwrap()
    }
    fn thread(&self, thread: ObjId) -> &Thread {
        self.m.kernel.get(thread).unwrap()
    }
    fn write(&self, address: u32, words: &[u32]) {
        self.space().write_block(VAddr(address), bytemuck::cast_slice(words));
    }
    fn read<const N: usize>(&self, address: u32) -> [u32; N] {
        std::array::from_fn(|i| self.space().read(VAddr(address + 4 * i as u32)))
    }
    fn query(&mut self, address: u32) -> [u32; 4] {
        self.ok(0x02, &[0, 0, address]);
        let [_, base, size, permissions, state, flags] = self.r();
        assert_eq!(flags, 0);
        [base, size, permissions, state]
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
    fn reserved(&self, what: LimitType) -> i32 {
        let limit = self.m.kernel.limit(LimitCategory::Application).unwrap();
        self.m.kernel.get::<ResourceLimit>(limit).unwrap().current[what as usize]
    }
}
use crate::objects::ResourceLimit;

/// All names, cycles and gaps of the C++, by a sum that a script made of its source.
#[test]
fn table_is_that_of_the_cpp() {
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    for (number, row) in TABLE.iter().enumerate() {
        let line = format!("{number:02X}:{}:{}:{};", row.name, row.cycles, u8::from(row.run.is_some()));
        for byte in line.bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
        }
    }
    assert_eq!(hash, 0x953E_3EF8_B8F6_98DD);
    assert_eq!([name(0x32), name(0xB3), name(180)], ["SendSyncRequest", "ControlProcess", "Unknown"]);
}

#[test]
fn time_and_numbers_without_a_call() {
    let (mut rig, ..) = Rig::running();
    let before = rig.m.timing.ticks_of(0);
    // Neither these nor a trace point's without one take time or touch registers.
    for number in [0x00, 0x04, 0xB4, 0xFE, 0x12_3456] {
        assert_eq!(rig.call(number, &[]), SvcExit::Continue);
        assert_eq!(rig.r::<8>(), std::array::from_fn(|i| UNTOUCHED + i as u32));
    }
    assert_eq!(rig.m.timing.ticks_of(0), before);

    assert_eq!(rig.call(0x28, &[]), SvcExit::Continue);
    let ticks = rig.m.timing.ticks_of(0);
    assert!(ticks > before);
    assert_eq!(rig.r(), [ticks as u32, (ticks >> 32) as u32, UNTOUCHED + 2]);
}

mod memory_calls {
    use super::*;

    const FREE: u32 = 1;
    const COMMIT: u32 = 3;
    const MAP: u32 = 4;
    const UNMAP: u32 = 5;
    const PROTECT: u32 = 6;
    const LINEAR: u32 = 0x1_0000;

    #[test]
    fn control_memory() {
        let (mut rig, process, _) = Rig::running();
        let end = HEAP + 4 * PAGE_SIZE;
        let used = rig.process(process).memory_used;
        assert_eq!(rig.query(HEAP), [HEAP, 0x4000, RW, VmaState::Private as u32]);
        // The region bits do not matter.
        assert_eq!(rig.call(0x01, &[COMMIT | 0x100, end, 0, 0x2000, RW]), SvcExit::Stop);
        assert_eq!(rig.r(), [0, end, 0]);
        assert_eq!(rig.process(process).memory_used, used + 0x2000);
        assert_eq!(rig.query(end), [HEAP, 0x6000, RW, VmaState::Private as u32]);

        assert_eq!(rig.ok(0x01, &[PROTECT, end, 0, 0x1000, perm::READ]), end);
        assert_eq!(rig.query(end + 0x123), [end, 0x1000, perm::READ, VmaState::Private as u32]);
        assert_eq!(rig.ok(0x01, &[PROTECT, end, 0, 0x1000, RW]), end);
        assert_eq!(rig.ok(0x01, &[FREE, end, 0, 0x2000, 0]), end);
        assert_eq!(rig.process(process).memory_used, used);
        assert_eq!(rig.query(end)[3], VmaState::Free as u32);

        // An alias shows the same memory.
        rig.write(HEAP, &[0x1234_5678]);
        let alias = TEXT + 0x10_0000;
        rig.ok(0x01, &[MAP, alias, HEAP, 0x1000, RW]);
        assert_eq!(rig.read(alias), [0x1234_5678]);
        rig.ok(0x01, &[UNMAP, alias, HEAP, 0x1000, RW]);
        assert_eq!(rig.query(alias)[3], VmaState::Free as u32);

        // Linear memory is where the kernel wants it, with an address that says where it is.
        let linear = rig.ok(0x01, &[COMMIT | LINEAR, 0, 0, 0x1000, RW]);
        let area = rig.process(process).linear_area();
        assert!(rig.m.kernel.linear_heap(process).contains(&linear));
        rig.call(0x90, &[linear + 0x10]);
        assert_eq!(rig.r(), [linear + 0x10 - area + FCRAM_PADDR]);
        assert_eq!(rig.ok(0x01, &[FREE, linear, 0, 0x1000, 0]), linear);
        rig.call(0x90, &[linear]);
        assert_eq!(rig.r(), [0]);
    }

    #[test]
    fn control_memory_refuses() {
        let (mut rig, ..) = Rig::running();
        for (args, code) in [
            ([COMMIT, HEAP + 1, 0, 0x1000, RW], MISALIGNED_ADDRESS),
            ([COMMIT, HEAP, 0x800, 0x1000, RW], MISALIGNED_ADDRESS),
            ([COMMIT, HEAP, 0, 0x1001, RW], MISALIGNED_SIZE),
            ([COMMIT, HEAP, 0, 0x1000, perm::ALL], INVALID_COMBINATION),
            ([COMMIT, HEAP, 0, 0x1000, perm::DONT_CARE], INVALID_COMBINATION),
            ([FREE, TEXT, 0, 0x1000, 0], INVALID_ADDRESS),
            ([2, HEAP, 0, 0x1000, RW], INVALID_COMBINATION),
        ] {
            rig.fails(0x01, &args, code);
            assert_eq!(rig.cpu.ctx.r[1], args[1]);
        }
        rig.fails(0x02, &[0, 0, u32::MAX], INVALID_ADDRESS);
        rig.fails(0x7D, &[0, 0, 0x77, HEAP], INVALID_HANDLE);
        rig.ok(0x7D, &[0, 0, CURRENT_PROCESS, HEAP]);
        assert_eq!(rig.r::<5>(), [0, HEAP, 0x4000, RW, VmaState::Private as u32]);
    }

    #[test]
    fn memory_blocks() {
        let (mut rig, process, _) = Rig::running();
        let map = SHARED_MEMORY_VADDR;
        let block = rig.ok(0x1E, &[RW, 0, 0x1000, RW]);
        assert_eq!(rig.reserved(LimitType::SharedMemory), 1);
        assert_eq!(rig.call(0x1F, &[block, map, RW, perm::DONT_CARE]), SvcExit::Stop);
        assert_eq!(rig.r(), [0]);
        rig.write(map, &[7]);
        assert_eq!(rig.read(map), [7]);
        assert_eq!(rig.query(map)[1..], [0x1000, RW, VmaState::Shared as u32]);
        for permissions in [0, 8, 0x2000_0000] {
            rig.fails(0x1F, &[block, map, permissions, 0], INVALID_COMBINATION);
        }
        rig.fails(0x1F, &[0x55, map, RW, 0], INVALID_HANDLE);
        rig.ok(0x20, &[block, map]);
        assert_eq!(rig.query(map)[3], VmaState::Free as u32);

        // Of memory that the program has already: it is the one that owns it.
        let own = rig.ok(0x1E, &[perm::READ, HEAP, 0x1000, RW]);
        let object = rig.process(process).handles.get(own).unwrap().id();
        let object = rig.m.kernel.get::<SharedMemory>(object).unwrap();
        assert_eq!((object.permissions, object.other_permissions), (RW, perm::READ));

        for (args, code) in [
            ([RW, 0, 0x1001, RW], MISALIGNED_SIZE),
            ([RW, 0, 0x1000, perm::EXECUTE], INVALID_COMBINATION),
            ([4, 0, 0x1000, RW], INVALID_COMBINATION),
            ([RW, TEXT - 0x1000, 0x1000, RW], INVALID_ADDRESS),
            ([RW, SHARED_MEMORY_VADDR_END - 0x1000, 0x2000, RW], INVALID_ADDRESS),
            ([RW, HEAP, 0xFFFF_F000, RW], INVALID_ADDRESS),
        ] {
            rig.fails(0x1E, &args, code);
        }
        assert_eq!(rig.reserved(LimitType::SharedMemory), 2);
        // The last reference gives its place back.
        rig.ok(0x23, &[block]);
        assert_eq!(rig.reserved(LimitType::SharedMemory), 1);
    }

    #[test]
    fn caches() {
        let (mut rig, ..) = Rig::running();
        for number in 0x52..=0x54 {
            assert_eq!(rig.call(number, &[CURRENT_PROCESS, HEAP, 0x20]), SvcExit::Continue);
            assert_eq!(rig.r(), [0]);
            rig.fails(number, &[0x99, HEAP, 0x20], INVALID_HANDLE);
        }
        assert_eq!(rig.call(0x93, &[TEXT, 0x20]), SvcExit::Stop);
        assert_eq!(std::mem::take(&mut rig.m.kernel.code_changes), [(VAddr(TEXT), 0x20)]);
        assert_eq!(rig.call(0x94, &[]), SvcExit::Stop);
        assert_eq!(rig.m.kernel.code_changes, [(VAddr(0), u32::MAX)]);
    }

    #[test]
    fn memory_of_another_process() {
        let (mut rig, _, _) = Rig::running();
        let (other, _) = rig.program(50);
        let object = rig.m.kernel.strong(other).unwrap();
        let this = rig.m.kernel.current_process().unwrap();
        let other_handle = rig.m.kernel.open_handle(this, object).unwrap();
        rig.space_of(other).write(VAddr(HEAP + 0x1004), 0xABCD_u32);

        const TARGET: u32 = 0x0500_0000;
        const VERSION_2: u32 = 0xFFFF_FFF2;
        // The size becomes whole pages.
        rig.ok(0xA0, &[CURRENT_PROCESS, TARGET, other_handle, HEAP + 0x1000, 0x801, UNTOUCHED, UNTOUCHED]);
        assert_eq!(rig.read(TARGET + 4), [0xABCD]);
        assert_eq!(rig.query(TARGET), [TARGET, 0x1000, perm::ALL, VmaState::Shared as u32]);
        let args = [CURRENT_PROCESS, TARGET, other_handle, HEAP, 0x1000];
        rig.fails(0xA0, &args, INVALID_ADDRESS_STATE);
        rig.ok(0xA1, &[CURRENT_PROCESS, TARGET, 0x801]);
        rig.fails(0xA1, &[CURRENT_PROCESS, TARGET, 0x1000], INVALID_ADDRESS);
        assert_eq!(rig.query(TARGET)[3], VmaState::Free as u32);

        rig.ok(0xA0, &[VERSION_2, TARGET, other_handle, HEAP, 0x1000, 1, CURRENT_PROCESS]);
        assert_eq!(rig.query(TARGET)[3], VmaState::Private as u32);
        for (address, size) in [(HEAP + 0x3000, 0x1001), (HEAP + 0x4000, 0x1000), (HEAP, u32::MAX)] {
            rig.fails(0xA0, &[CURRENT_PROCESS, 0x0600_0000, other_handle, address, size], INVALID_ADDRESS);
        }
    }

    #[test]
    fn control_process() {
        let (mut rig, process, thread) = Rig::running();
        let second = rig.ok(0x08, &[50, TEXT, 0, HEAP + 0x1000, 0]);
        let second = rig.process(process).handles.get(second).unwrap().id();
        let is_paused = |rig: &Rig, thread| rig.thread(thread).unscheduled != 0;

        rig.ok(0xB3, &[CURRENT_PROCESS, 1, 0, 0]);
        assert_eq!(rig.query(TEXT)[2], perm::ALL);
        assert_eq!(rig.query(HEAP)[2], perm::ALL);

        rig.fails(0xB3, &[CURRENT_PROCESS, 2, HEAP, 0], NOT_FOUND);
        rig.m.ext.insert(MemoryChangedHandle(|_| Ok(0x1234)));
        rig.ok(0xB3, &[CURRENT_PROCESS, 2, HEAP, 0]);
        assert_eq!(rig.read(HEAP), [0x1234]);

        // Not the one with the number in its storage.
        let tls = rig.thread(second).tls;
        rig.space().write(tls, 0x77_u32);
        rig.ok(0xB3, &[CURRENT_PROCESS, 6, 1, 0x77]);
        assert!(!is_paused(&rig, second));
        assert_eq!(rig.call(0xB3, &[CURRENT_PROCESS, 6, 1, 0x78]), SvcExit::Stop);
        assert!(is_paused(&rig, second) && !is_paused(&rig, thread));
        rig.ok(0xB3, &[CURRENT_PROCESS, 6, 0, 0x78]);
        assert!(!is_paused(&rig, second));

        rig.ok(0xB3, &[CURRENT_PROCESS, 7, 1, 0]);
        assert!(rig.process(process).no_thread_restrictions);
        rig.ok(0xB3, &[CURRENT_PROCESS, 7, 2, 0]);
        assert!(!rig.process(process).no_thread_restrictions);
        for operation in [0, 3, 4, 5, 8] {
            rig.fails(0xB3, &[CURRENT_PROCESS, operation, 0, 0], NOT_IMPLEMENTED);
        }
    }
}

mod waiting {
    use super::*;

    const HANDLES: u32 = HEAP;
    const FOREVER: [u32; 2] = [u32::MAX; 2];

    #[test]
    fn one_object() {
        let (mut rig, _, thread) = Rig::running();
        let event = rig.ok(0x17, &[0, 0]);
        // Without time it only asks.
        rig.fails(0x24, &[event, 0, 0, 0], TIMEOUT);
        assert_eq!(rig.thread(thread).status, ThreadStatus::Running);
        rig.ok(0x18, &[event]);
        assert_eq!(rig.call(0x24, &[event, 0, 0, 0]), SvcExit::Continue);
        assert_eq!(rig.r(), [0]);
        // It took the signal. Now the time runs out.
        assert_eq!(rig.call(0x24, &[event, 0, 1_000_000, 0]), SvcExit::Stop);
        assert_eq!(rig.thread(thread).status, ThreadStatus::WaitAny);
        assert_eq!(rig.switch(), None);
        rig.pass(1_100_000);
        rig.switch_to(thread);
        assert_eq!(ResultCode(rig.cpu.ctx.r[0]), TIMEOUT);

        // The upper half of the time counts: this is more than 4 s.
        rig.call(0x24, &[event, 0, 0, 1]);
        rig.switch();
        rig.pass(20_000_000);
        assert_eq!(rig.switch(), None);
        let id = rig.thread(thread).wait_objects[0].id();
        rig.m.signal(id);
        rig.switch_to(thread);
        assert_eq!(rig.r(), [0]);

        rig.fails(0x24, &[0x4242, 0, 0, 0], INVALID_HANDLE);
        rig.fails(0x24, &[CURRENT_PROCESS + 7, 0, 0, 0], INVALID_HANDLE);
        // Sticky stays, until it is cleared.
        let sticky = rig.ok(0x17, &[0, 1]);
        rig.ok(0x18, &[sticky]);
        rig.ok(0x24, &[sticky, 0, 0, 0]);
        rig.ok(0x24, &[sticky, 0, 0, 0]);
        rig.ok(0x19, &[sticky]);
        rig.fails(0x24, &[sticky, 0, 0, 0], TIMEOUT);
    }

    #[test]
    fn several_objects() {
        let (mut rig, process, thread) = Rig::running();
        let events = [(); 3].map(|()| rig.ok(0x17, &[0, 0]));
        let ids = events.map(|event| rig.process(process).handles.get(event).unwrap().id());
        rig.write(HANDLES, &events);
        let any = |ns: [u32; 2]| [ns[0], HANDLES, 3, 0, ns[1]];
        let all = |ns: [u32; 2]| [ns[0], HANDLES, 3, 1, ns[1]];

        rig.fails(0x25, &any([0; 2]), TIMEOUT);
        assert_eq!(rig.cpu.ctx.r[1], HANDLES);
        rig.ok(0x18, &[events[2]]);
        assert_eq!(rig.ok(0x25, &any([0; 2])), 2);

        rig.call(0x25, &any(FOREVER));
        assert_eq!(rig.r::<2>(), [TIMEOUT.0, NO_INDEX]);
        rig.switch();
        rig.m.signal(ids[1]);
        rig.switch_to(thread);
        assert_eq!(rig.r::<2>(), [0, 1]);

        // All: only once the last is there, and then none keeps its signal.
        rig.ok(0x18, &[events[0]]);
        rig.ok(0x18, &[events[1]]);
        rig.fails(0x25, &all([0; 2]), TIMEOUT);
        rig.call(0x25, &all(FOREVER));
        assert_eq!(rig.thread(thread).status, ThreadStatus::WaitAll);
        assert_eq!(rig.switch(), None);
        rig.m.signal(ids[2]);
        rig.switch_to(thread);
        assert_eq!(rig.r::<2>(), [0, NO_INDEX]);
        rig.fails(0x25, &any([0; 2]), TIMEOUT);
        for event in events {
            rig.ok(0x18, &[event]);
        }
        assert_eq!(rig.ok(0x25, &all([0; 2])), HANDLES);
        rig.fails(0x25, &any([0; 2]), TIMEOUT);

        // Time out of a wait that sleeps leaves no index.
        rig.call(0x25, &any([1_000_000, 0]));
        rig.switch();
        rig.pass(1_100_000);
        rig.switch_to(thread);
        assert_eq!(rig.r::<2>(), [TIMEOUT.0, NO_INDEX]);

        rig.fails(0x25, &[0, 0, 1, 0, 0], INVALID_POINTER);
        rig.fails(0x25, &[0, HANDLES, u32::MAX, 0, 0], OUT_OF_RANGE);
        rig.write(HANDLES + 4, &[0x9999]);
        rig.fails(0x25, &any([0; 2]), INVALID_HANDLE);
        // Of all of nothing each is ready.
        rig.ok(0x25, &[0, HANDLES, 0, 1, 0]);
    }

    #[test]
    fn objects_and_their_limits() {
        let (mut rig, process, thread) = Rig::running();
        rig.cpu.ctx.r[14] = 0x12_3456;
        let kinds = [
            (0x13, LimitType::Mutex, "mutex-00123456"),
            (0x15, LimitType::Semaphore, "semaphore-00123456"),
            (0x17, LimitType::Event, "event-00123456"),
            (0x1A, LimitType::Timer, "timer-00123456"),
            (0x21, LimitType::AddressArbiter, ""),
        ];
        for (number, what, name) in kinds {
            let before = rig.reserved(what);
            // A mutex that is locked would belong to the thread, too.
            let handle = rig.ok(number, &[0, u32::from(what != LimitType::Mutex), 2]);
            assert_eq!(rig.reserved(what), before + 1);
            let id = rig.process(process).handles.get(handle).unwrap().id();
            assert!(describe(&rig.m.kernel, id).contains(name));
            rig.ok(0x23, &[handle]);
            assert_eq!(rig.reserved(what), before, "{what:?}");
        }

        let mutex = rig.ok(0x13, &[0, 1]);
        let id = rig.process(process).handles.get(mutex).unwrap().id();
        assert_eq!(rig.m.kernel.get::<Mutex>(id).unwrap().holder, Some(thread));
        rig.ok(0x14, &[mutex]);
        assert!(rig.svc(0x14, &[mutex]).is_error());

        let semaphore = rig.ok(0x15, &[0, 1, 3]);
        assert_eq!(rig.ok(0x16, &[0, semaphore, 2]), 1);
        rig.fails(0x16, &[0, semaphore, 1], OUT_OF_RANGE_KERNEL);
        assert!(rig.svc(0x15, &[0, 4, 3]).is_error());
        assert_eq!(rig.reserved(LimitType::Semaphore), 1);
        rig.fails(0x18, &[semaphore], INVALID_HANDLE);

        let copy = rig.ok(0x27, &[0, semaphore]);
        rig.ok(0x23, &[semaphore]);
        rig.fails(0x23, &[semaphore], INVALID_HANDLE);
        assert_eq!(rig.ok(0x16, &[0, copy, 0]), 3);
        let this = rig.ok(0x27, &[0, CURRENT_THREAD]);
        assert_eq!(rig.process(process).handles.get(this).unwrap().id(), thread);
    }

    #[test]
    fn timers() {
        let (mut rig, _, thread) = Rig::running();
        let timer = rig.ok(0x1A, &[0, 0]);
        rig.fails(0x1B, &[timer, 0, 0, 0x8000_0000, 0], OUT_OF_RANGE_KERNEL);
        rig.fails(0x1B, &[timer, 0, 0, 0, 0x8000_0000], OUT_OF_RANGE_KERNEL);
        // After 1 ms, then every 3 ms.
        rig.ok(0x1B, &[timer, 3_000_000, 1_000_000, 0, 0]);
        for ms in [1, 3, 3] {
            let before = rig.m.timing.ticks_of(0);
            rig.call(0x24, &[timer, 0, u32::MAX, u32::MAX]);
            while rig.switch().is_none() {
                rig.pass(50_000);
            }
            assert_eq!(rig.r(), [0]);
            let took = rig.m.timing.ticks_of(0) - before;
            assert!((took - ns_to_cycles(ms * 1_000_000)).abs() < ns_to_cycles(200_000), "{ms}: {took}");
        }
        rig.ok(0x1C, &[timer]);
        rig.call(0x24, &[timer, 0, 10_000_000, 0]);
        rig.switch();
        rig.pass(10_100_000);
        rig.switch_to(thread);
        assert_eq!(rig.r(), [TIMEOUT.0]);
        rig.ok(0x1B, &[timer, 0, 0, 0, 0]);
        rig.ok(0x1D, &[timer]);
        rig.fails(0x24, &[timer, 0, 0, 0], TIMEOUT);
    }

    #[test]
    fn arbiters() {
        let (mut rig, process, thread) = Rig::running();
        let arbiter = rig.ok(0x21, &[]);
        rig.write(HEAP, &[5]);
        // Waits only for a smaller value than that of the argument.
        assert_eq!(rig.call(0x22, &[arbiter, HEAP, 1, 5, 0, 0]), SvcExit::Stop);
        assert_eq!((rig.r(), rig.thread(thread).status), ([0], ThreadStatus::Running));
        rig.m.kernel.reschedule = false;
        // With a time limit, in r4 and r5.
        rig.call(0x22, &[arbiter, HEAP, 3, 6, 2_000_000, 0]);
        assert_eq!(rig.thread(thread).status, ThreadStatus::WaitArbiter);
        rig.switch();
        rig.pass(1_000_000);
        assert_eq!(rig.switch(), None);
        rig.pass(1_100_000);
        rig.switch_to(thread);
        assert_eq!(rig.r(), [TIMEOUT.0]);

        let waiter = rig.ok(0x08, &[26, TEXT, 0, HEAP + 0x1000, 0]);
        let waiter = rig.process(process).handles.get(waiter).unwrap().id();
        rig.write(HEAP, &[5]);
        rig.switch_to(waiter);
        rig.call(0x22, &[arbiter, HEAP, 1, 6, 0, 0]);
        rig.switch_to(thread);
        rig.ok(0x22, &[arbiter, HEAP, 0, u32::MAX, 0, 0]);
        rig.switch_to(waiter);
        assert_eq!(rig.r(), [0]);
        rig.fails(0x22, &[arbiter, HEAP, 9, 0, 0, 0], INVALID_ENUM_VALUE_FND);
    }
}

mod thread_calls {
    use super::*;

    #[test]
    fn create_and_end() {
        let (mut rig, process, thread) = Rig::running();
        let before = rig.reserved(LimitType::Thread);
        let handle = rig.ok(0x08, &[30, TEXT + 0x100, 0x1234, HEAP + 0x1000, u32::MAX - 1]);
        assert!(rig.m.kernel.reschedule);
        let new = rig.process(process).handles.get(handle).unwrap().id();
        assert_eq!(rig.reserved(LimitType::Thread), before + 1);
        assert_eq!(rig.thread(new).name, format!("program 48-{:08X}", TEXT + 0x100));
        let id = rig.thread(new).id;
        assert_eq!(rig.ok(0x37, &[0, handle]), id);
        assert_eq!(rig.ok(0x0B, &[0, handle]), 30);
        assert_eq!(rig.ok(0x36, &[0, handle]), rig.process(process).id);
        rig.ok(0x2C, &[0, handle, 0x1_0000]);
        assert_eq!(rig.long(), i64::from(rig.thread(new).tls.0));
        rig.fails(0x2C, &[0, handle, 1], INVALID_ENUM_VALUE);
        let other = rig.ok(0x34, &[0, CURRENT_PROCESS, id]);
        assert_eq!(rig.process(process).handles.get(other).unwrap().id(), new);
        rig.fails(0x34, &[0, CURRENT_PROCESS, 0x999], ResultCode(0xD900_1819));
        rig.fails(0x34, &[0, 0, id], ResultCode(0xD900_1819));

        rig.switch_to(new);
        assert_eq!((rig.cpu.ctx.r[0], rig.cpu.ctx.r[13], rig.cpu.ctx.r[15]), (0x1234, HEAP + 0x1000, TEXT + 0x100));
        assert_eq!(rig.call(0x09, &[]), SvcExit::Stop);
        rig.switch_to(thread);
        assert_eq!(rig.reserved(LimitType::Thread), before);
        // Who waits for it finds it dead.
        rig.ok(0x24, &[handle, 0, 0, 0]);
    }

    #[test]
    fn refusals() {
        let (mut rig, process, _) = Rig::running();
        let create = |priority, core| [priority, TEXT, 0, HEAP + 0x1000, core];
        rig.fails(0x08, &create(64, 0), OUT_OF_RANGE);
        // An application's best is 0x18.
        rig.fails(0x08, &create(0x17, 0), NOT_AUTHORIZED);
        for core in [4, u32::MAX - 2] {
            rig.fails(0x08, &create(0x18, core), OUT_OF_RANGE);
        }
        rig.ok(0x08, &create(0x18, 0));
        rig.fails(0x0C, &[CURRENT_THREAD, 64], OUT_OF_RANGE);
        rig.fails(0x0C, &[CURRENT_THREAD, 0x17], NOT_AUTHORIZED);
        rig.fails(0x0C, &[0x777, 0x17], INVALID_HANDLE);
        rig.ok(0x0C, &[CURRENT_THREAD, 0x20]);
        assert_eq!(rig.ok(0x0B, &[0, CURRENT_THREAD]), 0x20);
        rig.m.kernel.get_mut::<Process>(process).unwrap().no_thread_restrictions = true;
        rig.ok(0x08, &create(5, 0));
        rig.fails(0x0C, &[CURRENT_THREAD, 0x17], NOT_AUTHORIZED);
    }

    #[test]
    fn sleep() {
        let (mut rig, process, thread) = Rig::running();
        // Nobody to give way to.
        assert_eq!(rig.call(0x0A, &[0, 0]), SvcExit::Continue);
        assert_eq!(rig.thread(thread).status, ThreadStatus::Running);
        let other = rig.ok(0x08, &[48, TEXT, 0, HEAP + 0x1000, 0]);
        let other = rig.process(process).handles.get(other).unwrap().id();
        assert_eq!(rig.call(0x0A, &[0, 0]), SvcExit::Stop);
        rig.switch_to(other);
        rig.call(0x0A, &[2_000_000, 0]);
        // Its registers are its own: this call has no result.
        assert_eq!(rig.r(), [2_000_000, 0]);
        rig.pass(100_000);
        rig.switch_to(thread);
        rig.call(0x0A, &[5_000_000, 0]);
        rig.switch();
        rig.pass(2_000_000);
        rig.switch_to(other);
    }

    #[test]
    fn processes() {
        let (mut rig, process, _) = Rig::running();
        let (other, _) = rig.program(50);
        let ids = [process, other].map(|process| rig.process(process).id);
        assert_eq!(rig.ok(0x65, &[0, HEAP, 8]), 2);
        assert_eq!(rig.read(HEAP), ids);
        assert_eq!(rig.ok(0x65, &[0, HEAP, 1]), 1);
        assert_eq!(rig.ok(0x65, &[0, HEAP, u32::MAX]), 0);
        rig.fails(0x65, &[0, 0, 8], INVALID_POINTER);

        rig.fails(0x33, &[0, 0x999], ResultCode(0xD900_1818));
        let handle = rig.ok(0x33, &[0, ids[1]]);
        assert_eq!(rig.ok(0x35, &[0, handle]), ids[1]);
        rig.ok(0x76, &[handle]);
        assert_eq!(rig.process(other).status, ProcessStatus::Exited);
        assert_eq!(rig.call(0x03, &[]), SvcExit::Stop);
        assert_eq!(rig.switch(), None);
        assert!(rig.m.kernel.get::<Process>(process).is_none_or(|p| p.status == ProcessStatus::Exited));
    }

    #[test]
    fn resource_limits() {
        let (mut rig, ..) = Rig::running();
        let limit = rig.ok(0x38, &[0, CURRENT_PROCESS]);
        let (names, values) = (HEAP, HEAP + 0x100);
        rig.write(names, &[0, 2, 1]);
        rig.ok(0x39, &[values, limit, names, 2]);
        assert_eq!(rig.read(values), [0x18, 0, 0x20, 0]);
        rig.ok(0x3A, &[values, limit, names, 2]);
        assert_eq!(rig.read(values), [rig.reserved(LimitType::Priority) as u32, 0, 1, 0]);

        // The memory of the application, and what the configuration page says about it.
        rig.write(values, &[0x10, 0, 0x21, 0, 0x600_0000, 0x500_0000]);
        rig.ok(0x79, &[limit, names, values, 3]);
        rig.ok(0x39, &[values, limit, names, 3]);
        assert_eq!(rig.read(values), [0x10, 0, 0x21, 0, 0x600_0000, 0]);
        assert_eq!(rig.space().read::<u32>(VAddr(CONFIG_MEMORY_VADDR + 0x40)), 0x500_0000);
        rig.write(values, &[0, 0x8000_0000]);
        rig.fails(0x79, &[limit, names, values, 1], OUT_OF_RANGE_KERNEL);
        rig.write(names, &[10]);
        rig.fails(0x39, &[values, limit, names, 1], INVALID_ENUM_VALUE);
        rig.fails(0x79, &[limit, names, values, 1], INVALID_ENUM_VALUE);
        rig.fails(0x39, &[values, CURRENT_PROCESS, names, 1], INVALID_HANDLE);
    }

    #[test]
    fn system_state() {
        let (mut rig, ..) = Rig::running();
        let speed = |rig: &mut Rig| {
            rig.ok(0x2A, &[0, 0x2_0000, 2]);
            rig.long()
        };
        assert_eq!(speed(&mut rig), 100);
        rig.ok(0x7C, &[0x2_0000, 250, 0]);
        assert_eq!((rig.m.frame_limit_override, speed(&mut rig)), (Some(250.0), 250));
        rig.ok(0x7C, &[0x2_0000, 0xFFFF, 0]);
        assert_eq!(rig.m.frame_limit_override, None);
        rig.ok(0x7C, &[3, 0, 0]);
        assert!(rig.m.ext.get::<ShutdownRequest>().is_none());
        assert_eq!(rig.call(0x7C, &[7, 0, 0]), SvcExit::Stop);
        assert!(rig.m.ext.get::<ShutdownRequest>().is_some());
    }

    #[test]
    fn for_debuggers() {
        #[derive(Default)]
        struct Heard(Vec<String>);
        let (mut rig, ..) = Rig::running();
        rig.m.ext.insert(Heard::default());
        rig.m.hooks.guest_error.push(|m, _, text| m.ext.get_mut::<Heard>().unwrap().0.push(text.into()));
        rig.m.hooks.debug_io = Some(|m, at| m.ext.get_mut::<Heard>().unwrap().0.push(format!("{:X}", at.0)));
        rig.call(0x3D, &[HEAP + 4, 0]);
        rig.call(0x3D, &[0, 0]);
        rig.call(0x3D, &[HEAP, 0xFFFF_FFFF]);
        rig.call(0x3D, &[HEAP, 0x7FFF_FFFF]);
        assert_eq!(rig.r(), [HEAP, 0x7FFF_FFFF]);
        assert_eq!(rig.call(0x3C, &[0x101]), SvcExit::Stop);
        let heard = &rig.m.ext.get::<Heard>().unwrap().0;
        assert_eq!(*heard, [format!("{:X}", HEAP + 4), "Emulated program broke execution! Reason: ASSERT".into()]);
    }
}

#[test]
fn information() {
    let (mut rig, process, _) = Rig::running();
    let info = |rig: &mut Rig, number, handle, what| {
        rig.ok(number, &[0, handle, what]);
        rig.long()
    };
    let (memory_used, area) = (rig.process(process).memory_used, rig.process(process).linear_area());
    for (what, value) in [
        (0, i64::from(memory_used)),
        (2, i64::from(memory_used)),
        (3, 0),
        (20, i64::from(FCRAM_PADDR - area)),
        (0x1_0000, i64::from_le_bytes(*b"program ")),
        (0x1_0001, 0x0004_0000_0012_3400),
        (0x1_0003, 0x1000),
        (0x1_0007, i64::from(TEXT + 0x2000)),
    ] {
        assert_eq!(info(&mut rig, 0x2B, CURRENT_PROCESS, what), value, "{what:#X}");
    }
    // Newer programs have their linear heap above main memory, and the difference stays one of 32 bits.
    assert_eq!(info(&mut rig, 0x2B, CURRENT_PROCESS, 20), 0x0C00_0000);
    rig.m.kernel.get_mut::<Process>(process).unwrap().kernel_version = 0x22C;
    assert_eq!(info(&mut rig, 0x2B, CURRENT_PROCESS, 20), 0xF000_0000);
    rig.fails(0x2B, &[0, CURRENT_PROCESS, 21], NOT_IMPLEMENTED);
    for what in [9, 19, 0x1_0008] {
        rig.fails(0x2B, &[0, CURRENT_PROCESS, what], INVALID_ENUM_VALUE);
    }

    let event = rig.ok(0x17, &[0, 0]);
    assert_eq!(info(&mut rig, 0x29, event, 1), 1);
    let copy = rig.ok(0x27, &[0, event]);
    assert_eq!(info(&mut rig, 0x29, copy, 1), 2);
    assert_eq!(info(&mut rig, 0x29, event, 0), 0);
    assert_eq!(info(&mut rig, 0x29, event, 0x3_2107), 0);
    assert_eq!(info(&mut rig, 0x29, CURRENT_PROCESS, 0), rig.process(process).creation_ticks);
    rig.fails(0x29, &[0, event, 3], INVALID_ENUM_VALUE);

    // By type and parameter.
    let used = rig.m.kernel.memory.regions.each_ref().map(|region| i64::from(region.used));
    assert_eq!(info(&mut rig, 0x2A, 0, 0), used.iter().sum());
    assert_eq!([1, 2, 3].map(|region| info(&mut rig, 0x2A, 0, region)), used);
    assert_eq!(info(&mut rig, 0x2A, 0, 4), 0);
    assert_eq!(info(&mut rig, 0x2A, 26, 0), 5);
    assert_eq!(info(&mut rig, 0x2A, 0x1_0000, 0x80), i64::from(rig.m.kernel.memory.regions[0].size));
    assert_eq!(info(&mut rig, 0x2A, 0x2_0000, 0), 2);
    assert!(info(&mut rig, 0x2A, 0x2_0000, 1) >= 0);
    let name = info(&mut rig, 0x2A, 0x2_0000, 10).to_le_bytes();
    let expected = cal3ds_common::settings::build::NAME.as_bytes();
    assert_eq!(name[..expected.len().min(7)], expected[..expected.len().min(7)]);
    assert_eq!(name[7], 0);
    rig.fails(0x2A, &[0, 0x1_0001, 0], INVALID_ENUM_VALUE);
    assert_eq!(rig.long(), 0);
}

mod messages {
    use super::*;

    fn command(rig: &Rig, thread: ObjId) -> VAddr {
        rig.thread(thread).command_buffer()
    }

    #[test]
    fn to_a_service() {
        let (mut rig, _, thread) = Rig::running();
        let module = rig.m.add_module::<Nothing>(Box::new(Service));
        let (_, client) = rig.m.kernel.create_port(3, "srv:", Some(Target { module, port: 0, object: 0 }));
        rig.m.kernel.services.named_ports.insert("srv:".into(), client);
        for (name, code) in [
            (&b"srv:\0"[..], ResultCode::SUCCESS),
            (b"none\0", NOT_FOUND),
            (b"elevenchars\0", NOT_FOUND),
            (b"twelve chars\0", PORT_NAME_TOO_LONG),
        ] {
            rig.space().write_block(VAddr(HEAP), name);
            assert_eq!(rig.svc(0x2D, &[0, HEAP]), code);
        }
        rig.fails(0x2D, &[0, 0], NOT_FOUND);
        rig.space().write_block(VAddr(HEAP), b"srv:\0");
        let session = rig.ok(0x2D, &[0, HEAP]);

        rig.space().write(command(&rig, thread), 0x0042_0000_u32);
        assert_eq!(rig.call(0x32, &[session]), SvcExit::Stop);
        assert_eq!(rig.r(), [0]);
        for _ in 0..100 {
            if rig.switch().is_some() {
                break;
            }
            rig.pass(100_000);
        }
        assert_eq!(rig.read(command(&rig, thread).0), [0x0042_0080, 0, 0x42]);
        rig.fails(0x32, &[CURRENT_THREAD], INVALID_HANDLE);
        // The module hears at once that the last handle is gone.
        assert!(rig.m.ext.get::<Closed>().is_none());
        rig.ok(0x23, &[session]);
        assert!(rig.m.ext.get::<Closed>().is_some());
    }

    /// A client and a server, as threads of one process, over a port.
    #[test]
    fn between_threads() {
        let (mut rig, process, client) = Rig::running();
        let id_of = |rig: &Rig, handle| rig.process(process).handles.get(handle).unwrap().id();
        rig.ok(0x47, &[0, 0, 0, 1]);
        let [_, server_port, client_port] = rig.r();
        rig.fails(0x47, &[0, 0, HEAP, 1], NOT_IMPLEMENTED);
        rig.fails(0x4A, &[0, server_port], NO_PENDING_SESSIONS);
        rig.fails(0x48, &[0, server_port], INVALID_HANDLE);
        let session = rig.ok(0x48, &[0, client_port]);
        rig.fails(0x48, &[0, client_port], MAX_CONNECTIONS_REACHED);
        let server_session = rig.ok(0x4A, &[0, server_port]);

        let server = rig.ok(0x08, &[26, TEXT, 0, HEAP + 0x1000, 0]);
        let server = id_of(&rig, server);
        rig.switch_to(server);
        let handles = HEAP + 0x2000;
        rig.write(handles, &[server_port, server_session]);
        let receive = |reply| [UNTOUCHED, handles, 2, reply];
        rig.call(0x4F, &receive(0));
        assert_eq!(rig.r::<2>(), [0, NO_INDEX]);
        assert_eq!(rig.thread(server).status, ThreadStatus::WaitAny);

        // The client asks, and the server that waits has it.
        rig.switch_to(client);
        let (to_client, to_server) = (command(&rig, client), command(&rig, server));
        rig.write(to_client.0, &[0x0007_0040, 0x1111]);
        rig.call(0x32, &[session]);
        assert_eq!(rig.thread(client).status, ThreadStatus::WaitIpc);
        rig.switch_to(server);
        assert_eq!(rig.r::<2>(), [0, 1]);
        assert_eq!(rig.read(to_server.0), [0x0007_0040, 0x1111]);

        // It replies, and nothing else is there yet.
        rig.write(to_server.0, &[0x0007_0080, 0, 0x2222]);
        rig.call(0x4F, &receive(server_session));
        assert_eq!(rig.r::<2>(), [0, NO_INDEX]);
        rig.switch_to(client);
        assert_eq!(rig.r(), [0]);
        assert_eq!(rig.read(to_client.0), [0x0007_0080, 0, 0x2222]);

        // The next request wakes it again.
        rig.write(to_client.0, &[0x0008_0000]);
        rig.call(0x32, &[session]);
        rig.switch_to(server);
        assert_eq!(rig.read(to_server.0), [0x0008_0000]);
        // A reply without handles returns at once.
        rig.write(to_server.0, &[0x0008_0040, 0]);
        assert_eq!(rig.ok(0x4F, &[0, handles, 0, server_session]), 0);
        rig.fails(0x4F, &[0, handles, 0, server_session], SESSION_CLOSED);
        assert_eq!(rig.cpu.ctx.r[1], NO_INDEX);
        // 0xFFFF says that there is no reply.
        rig.write(to_server.0, &[0xFFFF_0000]);
        rig.fails(0x4F, &[0, handles, 0, server_session], ResultCode(0xE7E3_FFFF));
        assert_eq!(rig.cpu.ctx.r[1], 0);
        rig.fails(0x4F, &[0, 0, 1, 0], INVALID_POINTER);
        rig.fails(0x4F, &[0, handles, u32::MAX, 0], OUT_OF_RANGE);

        // A request that came while the server did something else is received without a wait.
        rig.call(0x0A, &[1_000_000, 0]);
        rig.switch_to(client);
        rig.write(to_client.0, &[0x0009_0000]);
        rig.call(0x32, &[session]);
        rig.switch();
        rig.pass(1_100_000);
        rig.switch_to(server);
        assert_eq!(rig.ok(0x4F, &receive(0)), 1);
        assert_eq!(rig.read(to_server.0), [0x0009_0000]);
        assert_eq!(rig.m.kernel.get::<ServerSession>(id_of(&rig, server_session)).unwrap().handling, Some(client));

        // The other end is gone: that is what it receives, and what a reply says.
        rig.ok(0x23, &[session]);
        rig.fails(0x4F, &receive(server_session), SESSION_CLOSED);
        assert_eq!(rig.cpu.ctx.r[1], NO_INDEX);
        rig.fails(0x4F, &receive(0), SESSION_CLOSED);
        assert_eq!(rig.cpu.ctx.r[1], 1);
    }

    #[test]
    fn sessions_without_a_port() {
        let (mut rig, process, _) = Rig::running();
        rig.ok(0x49, &[]);
        let [_, server, client] = rig.r();
        let kind = |handle| describe(&rig.m.kernel, rig.process(process).handles.get(handle).unwrap().id());
        assert!(kind(server).starts_with("ServerSession:"));
        assert!(!kind(client).starts_with("ServerSession:"));
    }
}

mod tracing {
    use super::*;

    /// A folder that goes with the test.
    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("cal3ds-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.join(name)).unwrap()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn waits() {
        let folder = Folder::new("wait-trace");
        let (mut rig, _, thread) = Rig::running();
        // A caller: bl before the address. The next word is no address after a call.
        rig.write(TEXT + 0x10, &[0xEB00_0000, 0xE1A0_0000]);
        rig.cpu.ctx.r[13] = HEAP + 0x100;
        rig.cpu.ctx.r[14] = 0xAA;
        rig.cpu.ctx.r[15] = TEXT + 0x40;
        rig.write(HEAP + 0x100, &[TEXT + 0x14, 5, TEXT + 0x18, TEXT + 0x21]);

        let event = rig.ok(0x17, &[0, 0]);
        assert!(!is_active(&rig.m));
        start(&mut rig.m, 2, &folder.0);
        assert!(is_active(&rig.m) && !points_armed(&rig.m));
        rig.ok(0x18, &[event]);
        note_vblank(&mut rig.m);
        rig.ok(0x24, &[event, 0, 0, 0]);
        rig.write(HEAP, &[event]);
        rig.fails(0x25, &[0, HEAP, 1, 0, 0], TIMEOUT);
        rig.call(0x0A, &[0, 0]);
        note_vblank(&mut rig.m);
        assert!(!is_active(&rig.m));
        rig.ok(0x18, &[event]);

        let text = folder.read("wait-trace.txt");
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 5, "{text}");
        assert!(lines[0].starts_with("# title 0004000000123400, text 00100000+1000; columns: VBlank, ms into it,"));
        let id = rig.thread(thread).id;
        for (line, start, middle) in [
            (lines[1], "v0 0.0", " SIG event-000000aa@"),
            (lines[2], "v1 0.0", " W1 Event:event-000000aa@"),
            (lines[3], "v1 0.0", " WN Event:event-000000aa@"),
            (lines[4], "v1 0.", " SLEEP t=0 pc="),
        ] {
            assert!(line.starts_with(start) && line.contains(middle), "{line}");
            assert!(line.contains(&format!(" th{id} pr48 ")), "{line}");
            let end = " pc=00100040 lr=000000AA sp=08000100 st= 00100014 00100021 r=";
            assert!(line.contains(end), "{line}");
        }
        assert!(lines[2].contains(" t=0 ready pc="));
        assert!(lines[3].contains(" all=false t=0 pc="));
        assert!(
            lines[1]
                .ends_with(&format!("r={event:08X},CAFE0001,CAFE0002,CAFE0003,CAFE0004,CAFE0005,CAFE0006,CAFE0007"))
        );
        let code = std::fs::read(folder.0.join("code-0004000000123400-text-00100000.bin")).unwrap();
        assert_eq!((code.len(), &code[0x10..0x14]), (0x1000, &0xEB00_0000_u32.to_le_bytes()[..]));
        assert!(folder.0.join("code-0004000000123400-data-00102000.bin").exists());
    }

    #[test]
    fn points() {
        let folder = Folder::new("trace-points");
        let (mut rig, ..) = Rig::running();
        let base = HEAP + 0x200;
        rig.write(base, &[0x1122_3344, 0x8899_AABB]);
        /// Address and instruction, then registers before and after.
        type Case = (u32, &'static [(usize, u32)], &'static [(usize, u32)]);
        const BASE: u32 = HEAP + 0x200;
        let cases: [Case; 10] = [
            (0xE320_F000, &[], &[]),
            // ldr r2, [r1, #4]; ldrb r2, [r1, #3]; ldr r2, [r1, #-4]
            (0xE591_2004, &[(1, BASE)], &[(2, 0x8899_AABB)]),
            (0xE5D1_2003, &[(1, BASE)], &[(2, 0x11)]),
            (0xE511_2004, &[(1, BASE + 4)], &[(2, 0x1122_3344)]),
            // ldr r3, [pc, #-0x20]: the pc is 8 ahead
            (0xE51F_3020, &[], &[(3, 0x5555)]),
            // mov r4, #0xFF000000; mov r4, #3; mov r5, r6; mov r5, pc
            (0xE3A0_44FF, &[], &[(4, 0xFF00_0000)]),
            (0xE3A0_4003, &[], &[(4, 3)]),
            (0xE1A0_5006, &[(6, 9)], &[(5, 9)]),
            (0xE1A0_500F, &[], &[(5, TEXT + 0x100 + 4 * 8 + 8)]),
            // push {r0, r4, lr}
            (0xE92D_4011, &[(0, 1), (4, 2), (13, HEAP + 0x40), (14, 3)], &[(13, HEAP + 0x34)]),
        ];
        // For the fifth: 0x100 + 4 * 4 + 8 - 0x20
        rig.write(TEXT + 0xF8, &[0x5555]);
        let code: Vec<u32> = cases.iter().map(|case| case.0).collect();
        rig.write(TEXT + 0x100, &code);
        let mut addresses: Vec<_> = (0..10).map(|i| VAddr(TEXT + 0x100 + 4 * i)).collect();
        // Not aligned, nothing there, and not an instruction for it.
        addresses.extend([VAddr(TEXT + 2), VAddr(0), VAddr(TEXT)]);
        arm_points(&mut rig.m, &addresses, true, &folder.0);
        assert!(points_armed(&rig.m) && is_active(&rig.m));
        assert_eq!(rig.read(TEXT + 0x100), [0xEF00_00FE; 10]);
        assert_eq!(rig.read(TEXT), [0]);
        assert_eq!(rig.m.kernel.code_changes.len(), 10);
        rig.m.kernel.code_changes.clear();

        let ticks = rig.m.timing.ticks_of(0);
        for (i, (_, before, after)) in cases.iter().enumerate() {
            for &(register, value) in *before {
                rig.cpu.ctx.r[register] = value;
            }
            // Some processors have moved the pc on, some not.
            rig.cpu.ctx.r[15] = TEXT + 0x100 + 4 * i as u32 + if i % 2 == 0 { 4 } else { 0 };
            // A neighbour is a point as well, so the first that is found has to be the right one.
            if i % 2 != 0 {
                rig.cpu.ctx.r[15] += 4;
            }
            let mut expected = rig.cpu.ctx.r;
            for &(register, value) in *after {
                expected[register] = value;
            }
            assert_eq!(rig.m.svc(0, &mut rig.cpu, 0xFE), SvcExit::Continue);
            assert_eq!(rig.cpu.ctx.r, expected, "{i}");
        }
        assert_eq!(rig.read(HEAP + 0x34), [1, 2, 3]);
        assert_eq!(rig.m.timing.ticks_of(0), ticks);

        note_vblank(&mut rig.m);
        rig.call(0x0A, &[0, 0]);
        note_point(&mut rig.m, "FILE", "read 5");
        disarm_points(&mut rig.m);
        assert!(!points_armed(&rig.m));
        assert_eq!(rig.read::<10>(TEXT + 0x100)[..], code);
        assert_eq!(rig.m.kernel.code_changes.len(), 10);
        // Without the point it is a number that does not exist.
        let before = rig.cpu.ctx.r;
        rig.m.svc(0, &mut rig.cpu, 0xFE);
        assert_eq!(rig.cpu.ctx.r, before);

        let text = folder.read("trace-points.txt");
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 13, "{text}");
        assert!(lines[0].starts_with("# 12 lines, 0 older ones dropped; columns: VBlank, ms into it, T = ms"));
        assert!(lines[1].starts_with("v0 0.000 T") && lines[1].contains(" TP 00100100 pc=00100104 "), "{}", lines[1]);
        assert!(lines[11].starts_with("v1 ") && lines[11].contains(" SLEEP t=0 "));
        assert!(lines[12].contains(" th0 pr0 FILE read 5 pc=0 lr=0 sp=0 st= r=0"));
    }

    /// Stores, and an interpreter whose pc is still at the call.
    #[test]
    fn stores() {
        let folder = Folder::new("trace-stores");
        let (mut rig, ..) = Rig::running();
        // str r2, [r1, #4]; strb r2, [r1]
        for (word, stored) in [(0xE581_2004_u32, [0, 0xAABB_CCDD]), (0xE5C1_2000, [0xDD, 0])] {
            rig.write(HEAP, &[0, 0]);
            rig.write(TEXT, &[word]);
            arm_points(&mut rig.m, &[VAddr(TEXT)], false, &folder.0);
            assert!(points_armed(&rig.m) && !is_active(&rig.m));
            rig.cpu.ctx.r[1] = HEAP;
            rig.cpu.ctx.r[2] = 0xAABB_CCDD;
            rig.cpu.ctx.r[15] = TEXT;
            rig.m.svc(0, &mut rig.cpu, 0xFE);
            assert_eq!(rig.read(HEAP), stored);
        }
        // These run as they are: other conditions, write-back, flags, jumps and a push of the stack pointer.
        for word in [0x0591_2004, 0xE5B1_2004, 0xE591_F004, 0xE3B0_4003, 0xE1A0_F00E, 0xE92D_2010, 0xE1A0_5106_u32] {
            rig.write(TEXT + 4, &[word]);
            arm_points(&mut rig.m, &[VAddr(TEXT + 4)], false, &folder.0);
            assert!(!points_armed(&rig.m), "{word:08X}");
        }
    }
}
