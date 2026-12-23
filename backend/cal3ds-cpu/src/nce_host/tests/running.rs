// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-host`: the host side with a process on the other side.

use super::fake_runner::SVC_CRASH;
use super::*;
use crate::nce_host::host::{Answers, Host, Options, Stop};
use crate::nce_host::report::Counts;
use crate::nce_host::shared::stop;
use crate::nce_host::{KernelFacts, NceCore, NceSession, Rates, prepare_answers, ticks_of};
use cal3ds_mem::PageMark;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SPIN: u32 = 0xEAFF_FFFE; // b .
const SECOND: u64 = 1_000_000_000;

fn myself() -> PathBuf {
    std::env::current_exe().unwrap()
}
const fn svc(number: u32) -> u32 {
    0xEF00_0000 | number
}
const fn mov(rd: u32, value: u32) -> u32 {
    0xE3A0_0000 | rd << 12 | value
}
const fn ldr(rd: u32, rn: u32) -> u32 {
    0xE590_0000 | rn << 16 | rd << 12
}
const fn str(rd: u32, rn: u32) -> u32 {
    0xE580_0000 | rn << 16 | rd << 12
}

fn start(memory: &GuestMemory, num_cores: u32) -> Result<Host, String> {
    start_runner(myself(), memory, num_cores)
}
fn start_runner(runner: PathBuf, memory: &GuestMemory, num_cores: u32) -> Result<Host, String> {
    let (backing_fd, backing_size) = memory.backing_descriptor().unwrap();
    Host::start(&Options {
        runner,
        backing_fd,
        backing_size,
        num_cores,
        cpu_mask: 0,
        spin: Duration::from_micros(50),
        watch_us: 10,
        rest_rounds: 20_000,
        thread_nice: 0,
        guard: memory.write_guard(),
    })
}
/// A host with a page of code at [`CODE`], and the memory it is in.
fn with_code(code: &[u32]) -> (Arc<GuestMemory>, Host) {
    let memory = GuestMemory::with_descriptor(true).unwrap();
    assert!(memory.write_phys(PAddr(FCRAM_PADDR), bytemuck::cast_slice(code)));
    let host = start(&memory, 2).unwrap();
    host.map(CODE, 0, PAGE_SIZE, false);
    assert!(host.flush());
    (memory, host)
}
fn run(host: &Host, core: usize, budget_ns: u64) -> Stop {
    host.run(core, budget_ns, &Answers::default()).expect("the runner is there")
}

#[test]
fn a_runner_starts_and_answers() {
    let (_memory, host) = with_code(&[mov(0, 5), svc(0x32), mov(2, 7), svc(0x24), SPIN]);
    host.core(1).regs[15].store(CODE, Relaxed);
    let stop = run(&host, 1, SECOND);
    assert_eq!((stop.reason, stop.arg, stop.via_stub), (stop::SVC, 0x32, true));
    assert_eq!(host.core(1).regs[0].load(Relaxed), 5);
    assert_eq!(host.core(1).regs[15].load(Relaxed), CODE + 8);
    let stop = run(&host, 1, SECOND);
    assert_eq!((stop.reason, stop.arg), (stop::SVC, 0x24));
    assert!(stop.guest_counts <= stop.elapsed_counts);
    // The end of a slice.
    let began = Instant::now();
    let stop = run(&host, 1, 3_000_000);
    assert_eq!(stop.reason, stop::PREEMPT);
    assert!(stop.elapsed_counts > 0 && began.elapsed() > Duration::from_micros(300), "{:?}", began.elapsed());
    // Nothing there.
    host.core(1).regs[15].store(CODE + PAGE_SIZE, Relaxed);
    let stop = run(&host, 1, SECOND);
    assert_eq!((stop.reason, stop.arg), (stop::FAULT, CODE + PAGE_SIZE));
    assert!(host.alive() && !host.is_running(1));
    assert!((1.0..3.0).contains(&host.runner_speed().unwrap()));
    // Naps are for longer waits, and taken back.
    let nap = || (host.control().nap_seq.load(Relaxed), host.control().nap_us.load(Relaxed));
    host.nap(Duration::from_micros(1199));
    assert_eq!(nap(), (0, 0));
    host.nap(Duration::from_micros(5000));
    assert_eq!(nap(), (1, 4600));
    run(&host, 1, SECOND);
    assert_eq!(nap(), (1, 0));
}

#[test]
fn many_runs_and_the_clock() {
    let (_memory, host) = with_code(&[svc(1), 0xEAFF_FFFD]);
    host.core(0).regs[15].store(CODE, Relaxed);
    let mut clock = host.control().hand.clock.load(Relaxed);
    for _ in 0..3000 {
        let stop = run(&host, 0, SECOND);
        assert_eq!((stop.reason, stop.arg), (stop::SVC, 1));
        let now = host.control().hand.clock.load(Relaxed);
        assert!(now >= clock + stop.elapsed_counts, "it never goes back");
        clock = now;
    }
    assert!((0.2..=200.0).contains(&host.ns_per_count()));
}

#[test]
fn starts_that_fail() {
    let memory = GuestMemory::with_descriptor(true).unwrap();
    assert_eq!(start(&memory, 3).err().unwrap(), "the runner did not get ready (it ended with 9)");
    assert_eq!(start(&memory, 4).err().unwrap(), "the runner did not get ready: nce: no");
    memory.close_backing_descriptor();
    assert!(NceSession::start(&memory, &myself(), 2).is_none());
}

#[test]
fn a_runner_that_goes_away() {
    let (_memory, host) = with_code(&[svc(SVC_CRASH)]);
    host.core(0).regs[15].store(CODE, Relaxed);
    // On a busy host a slice may be over before the program gets to the call.
    while let Some(stop) = host.run(0, 1_000_000, &Answers::default()) {
        assert_eq!(stop.reason, stop::PREEMPT);
    }
    assert!(host.is_dead() && !host.alive() && !host.flush());
    assert_eq!(host.run(0, 1_000_000, &Answers::default()), None);

    let (_memory, host) = with_code(&[SPIN]);
    host.end_runner_for_test();
    host.map(CODE, 0, PAGE_SIZE, true);
    assert!(!host.flush());
    assert!(host.is_dead());
}

#[test]
fn changes_of_the_address_space() {
    let (memory, host) = with_code(&[SPIN, svc(9)]);
    let at = |offset: u32| PAddr(FCRAM_PADDR + offset);
    host.core(0).regs[15].store(CODE, Relaxed);
    // Another thread changes the program's page while it runs. It has to be in place when the call returns.
    memory.write_phys(at(0x3000), bytemuck::cast_slice(&[svc(8)]));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !host.is_running(0) {
                std::thread::yield_now();
            }
            std::thread::sleep(Duration::from_millis(5));
            host.map(CODE, 0x3000, PAGE_SIZE, false);
        });
        let stop = run(&host, 0, 20 * SECOND);
        assert_eq!((stop.reason, stop.arg), (stop::SVC, 8));
    });
    // More than one hand-over holds, in order: the last one counts.
    host.reset();
    for n in 0..2500 {
        host.map(DATA, 0x2000 + n % 2 * 0x1000, PAGE_SIZE, true);
    }
    host.map(CODE, 0, PAGE_SIZE, false);
    assert!(host.flush());
    let usage = host.usage();
    assert_eq!((usage.maps, usage.unmaps, usage.pages), (2503, 0, 2503));
    assert!((4..=5).contains(&usage.flushes), "{}", usage.flushes);
    // One that is refused.
    host.map(DATA, 1, PAGE_SIZE, true);
    assert!(!host.flush() && host.failed_changes() == 1);
    assert!(host.flush() && !host.is_dead());
    // The same change of the code from each core is one.
    let before = host.usage().flushes;
    (0..5000).for_each(|_| host.invalidate(CODE, 4));
    assert_eq!(host.usage().flushes, before);
    assert!(host.flush());
    // `preempt` ends a run from another thread.
    host.core(0).regs[15].store(CODE, Relaxed);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !host.is_running(0) {
                std::thread::yield_now();
            }
            std::thread::sleep(Duration::from_millis(5));
            host.preempt(1);
            host.preempt(0);
        });
        assert_eq!(run(&host, 0, 20 * SECOND).reason, stop::PREEMPT);
    });
}

#[test]
fn what_the_runner_may_answer() {
    let (_memory, host) = with_code(&[svc(0x37), svc(0x28)]);
    assert_eq!(prepare_answers(None, &host, 1.0, 9), Answers::default());
    let facts = KernelFacts { ticks: 1 << 40, clock_scale: 1.0 / 3.0, thread_id: 12, handle_epoch: Some(77) };
    assert!(!prepare_answers(Some(facts), &host, 1.5, 9).thread_handles_usable);

    // Handles of one owner: eight at the most, the oldest goes first.
    let handles =
        || host.control().thread_handles.each_ref().map(|entry| entry.each_ref().map(|word| word.load(Relaxed)));
    (1..=9).for_each(|n| host.note_thread_handle(77, n, 100 + n));
    host.note_thread_handle(77, 3, 200);
    host.note_thread_handle(77, 0, 5);
    assert_eq!(handles(), [[9, 109], [2, 102], [3, 200], [4, 104], [5, 105], [6, 106], [7, 107], [8, 108]]);
    let answers = prepare_answers(Some(facts), &host, 1.5, 9);
    let expected = Answers {
        current_thread_id: 12,
        thread_handles_usable: true,
        tick_base: 1 << 40,
        ticks_per_count: 0.5,
        ticks_per_cycle: 1.0 / 3.0,
        stop_overhead_counts: 9,
    };
    assert_eq!(answers, expected);
    host.core(0).regs[15].store(CODE, Relaxed);
    host.core(0).regs[1].store(0xFFFF_8000, Relaxed);
    let stop = host.run(0, SECOND, &answers).unwrap();
    assert_eq!((stop.reason, stop.arg, stop.answered_cycles), (stop::SVC, 0x28, 827));
    assert_eq!(host.core(0).regs[1].load(Relaxed), 12);
    let hand = &host.control().hand;
    assert_eq!(hand.tick_base.load(Relaxed), 1 << 40);
    assert_eq!(hand.ticks_per_count_q16.load(Relaxed), 0x8000);
    assert_eq!(hand.ticks_per_cycle_q16.load(Relaxed), 0x5555);
    host.note_thread_handle(78, 0, 0);
    assert_eq!(handles(), [[0; 2]; 8]);
    assert!(host.has_thread_handles_of(78));
}

#[test]
fn time_for_the_program() {
    let stop = Stop { guest_counts: 1000, via_stub: true, ..Stop::default() };
    // 2.5 ns a round, half a tick a nanosecond: 150 ns are the stop's.
    assert_eq!(ticks_of(&stop, 2.5, 1.25), (940.0 * 1.25) as u64 + 1);
    assert_eq!(ticks_of(&Stop { via_stub: false, ..stop }, 2.5, 1.25), (600.0 * 1.25) as u64 + 1);
    assert_eq!(ticks_of(&Stop { guest_counts: 10, ..stop }, 2.5, 1.25), 1);
    let rates = Rates::read();
    assert!((rates.ticks_per_ns(Some(1.0)) - 0.54).abs() < 1e-9);
    assert_eq!(rates.ticks_per_ns(None), rates.ticks_per_ns(Some(2.0)));
}

/// What the core that takes over was asked for.
#[derive(Default)]
struct Log(Mutex<Vec<&'static str>>);
struct Logged(RefInterpreter, Arc<Log>);

impl CpuCore for Logged {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        self.1.0.lock().unwrap().push("run");
        self.0.run(state, cx)
    }
    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        self.1.0.lock().unwrap().push("step");
        self.0.step(state, cx)
    }
    fn invalidate_code(&mut self, addr: VAddr, len: u32) {
        self.0.invalidate_code(addr, len);
    }
    fn clear_code(&mut self) {
        self.0.clear_code();
    }
}

struct Rig {
    memory: Arc<GuestMemory>,
    space: AddressSpace,
    session: Arc<NceSession>,
    core: NceCore,
    monitor: ExclusiveMonitor,
    log: Arc<Log>,
    state: CpuState,
    env: Env,
}

impl Rig {
    fn new(code: &[u32]) -> Self {
        Self::with_runner(&myself(), code)
    }
    fn with_runner(runner: &std::path::Path, code: &[u32]) -> Self {
        let memory = GuestMemory::with_descriptor(true).unwrap();
        let session = NceSession::start(&memory, runner, 2).unwrap();
        memory.close_backing_descriptor();
        let space = space(&memory, code, 4);
        let log = Arc::<Log>::default();
        let mut core = NceCore::with_session(session.clone(), Box::new(Logged(RefInterpreter::new(), log.clone())));
        core.switch_process(1, &space);
        core.code_loaded(&space, VAddr(CODE), PAGE_SIZE, true, true);
        core.code_loaded(&space, VAddr(CODE + PAGE_SIZE), PAGE_SIZE, true, false);
        let mut state = CpuState::default();
        state.ctx.cpsr = 0x10;
        state.ctx.r[15] = CODE;
        let env = Env { left: 1 << 40, ..Env::default() };
        Self { memory, space, session, core, monitor: ExclusiveMonitor::new(2), log, state, env }
    }
    fn run(&mut self) -> Halt {
        let mut cx = RunContext { core: 0, space: &self.space, monitor: &self.monitor, env: &mut self.env };
        self.core.run(&mut self.state, &mut cx)
    }
    fn log(&self) -> Vec<&'static str> {
        std::mem::take(&mut self.log.0.lock().unwrap())
    }
}

#[test]
fn a_core_calls_the_kernel() {
    let mut rig = Rig::new(&[mov(1, 3), svc(0x10), str(1, 2), svc(0x11), mov(4, 1), svc(0x12)]);
    rig.env.stop_at = Some(0x11);
    rig.state.ctx.r[2] = DATA + 8;
    rig.state.ctx.fpr = std::array::from_fn(|n| n as u32 * 3);
    (rig.state.tls, rig.state.uprw) = (0x1FF8_2000, 7);
    let before = rig.state;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!(rig.env.calls, [0x10, 0x11]);
    assert_eq!(rig.space.read::<u32>(VAddr(DATA + 8)), 0x13);
    assert_eq!(rig.state.ctx.r[1], 0x24);
    assert_eq!(rig.state.ctx.r[15], CODE + 16);
    assert_eq!((rig.state.ctx.fpr, rig.state.tls, rig.state.uprw), (before.ctx.fpr, 0x1FF8_2000, 7));
    // Each call costs its way in and out, and each run at least a tick.
    assert!(rig.env.used >= 2 * 651);
    assert!(rig.log().is_empty() && rig.core.is_native());

    // The slice ends inside of a loop that never stops.
    rig.space.write(VAddr(CODE), SPIN);
    rig.core.invalidate_code(VAddr(CODE), 4);
    rig.state.ctx.r[15] = CODE;
    (rig.env.used, rig.env.left) = (0, 100_000);
    assert_eq!(rig.run(), Halt::SliceEnd);
    assert_eq!(rig.state.ctx.r[15], CODE);
    assert!(rig.env.used >= 100_000);
    assert_eq!(rig.run(), Halt::SliceEnd);
}

#[test]
fn memory_that_the_renderer_keeps() {
    let code = [ldr(0, 2), str(0, 3), svc(1)];
    let mut rig = Rig::new(&code);
    rig.env.stop_at = Some(1);
    // The first page of the data is not shown at all, the second is readable only.
    let page = |n: u32| PAddr(FCRAM_PADDR + n * PAGE_SIZE);
    rig.space.write(VAddr(DATA + 4), 0xABCDu32);
    rig.memory.mark(page(0), PAGE_SIZE, PageMark::Cached, true);
    rig.memory.mark(page(1), PAGE_SIZE, PageMark::Watched, true);
    (rig.state.ctx.r[2], rig.state.ctx.r[3]) = (DATA + 4, DATA + PAGE_SIZE + 4);
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!(rig.space.read::<u32>(VAddr(DATA + PAGE_SIZE + 4)), 0xABCD);
    assert!(rig.log().is_empty(), "the emulator made both");
    let faults = |rig: &Rig| {
        let lines = rig.core.counts.lines(0, rig.session.host(), &rig.space, 1.0);
        lines[1].split(" faults/s").next().unwrap().rsplit(' ').next().unwrap().to_string()
    };
    assert_eq!(faults(&rig), "2");

    // The runner's address space follows the marks: now it makes them itself.
    rig.memory.mark(page(0), PAGE_SIZE, PageMark::Cached, false);
    rig.memory.mark(page(1), PAGE_SIZE, PageMark::Watched, false);
    rig.state.ctx.r[15] = CODE;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!(faults(&rig), "2");
}

#[test]
fn what_the_jit_has_to_run() {
    // mul r5, r4, r4 is not known to the runner here.
    const MUL: u32 = 0xE005_0494;
    let mut rig = Rig::new(&[mov(4, 9), MUL, mov(6, 1), MUL, mov(6, 2), svc(1)]);
    rig.env.stop_at = Some(1);
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!((rig.state.ctx.r[5], rig.state.ctx.r[6]), (81, 2));
    assert_eq!(rig.log(), ["step", "run"], "one alone, then for a while");

    // For a while means no longer than so many ticks.
    rig.space.write_block(VAddr(CODE), bytemuck::cast_slice(&[MUL, MUL, SPIN]));
    rig.core.invalidate_code(VAddr(CODE), PAGE_SIZE);
    (rig.state.ctx.r[15], rig.env.used) = (CODE, 0);
    assert_eq!(rig.run(), Halt::SliceEnd);
    assert!((20_000..30_000).contains(&rig.env.used), "{}", rig.env.used);

    // One that no processor runs: udf.
    rig.space.write(VAddr(CODE), 0xE7F0_00F0u32);
    rig.core.invalidate_code(VAddr(CODE), 4);
    rig.state.ctx.r[15] = CODE;
    assert_eq!(rig.run(), Halt::Fault { pc: VAddr(CODE) });

    let lines = rig.core.counts.lines(0, rig.session.host(), &rig.space, 1.0);
    assert!(lines.iter().any(|line| line.contains("undefined/s (last E7F000F0)")), "{lines:#?}");
}

#[test]
fn short_vectors_are_the_jits() {
    const VMSR: u32 = 0xEEE1_1A10; // vmsr fpscr, r1
    let mut rig = Rig::new(&[VMSR, svc(1), VMSR, svc(2), 0xEE07_0FBA, svc(3), svc(4)]);
    // Looks like a barrier, in memory for constants.
    rig.space.write(VAddr(CODE + PAGE_SIZE), 0xEE07_0FBAu32);
    rig.env.stop_at = Some(2);
    // `svc` adds its number to r1.
    rig.state.ctx.r[1] = 0x0300_0000;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert!(rig.log().is_empty());
    assert_eq!(rig.state.ctx.fpscr, 0x0300_0001);
    let host = rig.session.host();
    assert_eq!((host.fpscr_writes_caught(), host.words_replaced()), (2, 1));

    // With a length the write and all behind it are the JIT's, up to the end of the slice.
    rig.state.ctx.r[1] = 0x0033_0000;
    rig.state.ctx.r[15] = CODE + 8;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!(rig.log(), ["run"]);
    assert_eq!(rig.state.ctx.fpscr, 0x0033_0000);
    // And so is the next slice, as long as the mode is on.
    rig.env.stop_at = Some(3);
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!(rig.log(), ["run"]);
    // Then the barrier runs as its like, which counts in r12.
    (rig.state.ctx.fpscr, rig.state.ctx.r[12]) = (0, 0);
    rig.state.ctx.r[15] = CODE + 16;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert!(rig.log().is_empty());
    assert_eq!(rig.state.ctx.r[12], 1);

    // Nothing is looked through twice, until the code changes.
    let host = rig.session.host();
    assert_eq!(host.words_replaced(), 1);
    rig.core.invalidate_code(VAddr(CODE + 16), 4);
    rig.state.ctx.r[15] = CODE + 16;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!((rig.state.ctx.r[12], rig.session.host().words_replaced()), (2, 2));
    rig.core.clear_code();
    rig.state.ctx.r[15] = CODE + 16;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!(rig.session.host().words_replaced(), 3);
    // Code runs in the second area: now it is looked through.
    rig.space.write(VAddr(CODE + PAGE_SIZE + 4), svc(3));
    rig.state.ctx.r[15] = CODE + PAGE_SIZE;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!((rig.state.ctx.r[12], rig.session.host().words_replaced()), (4, 4));
}

/// Not only those of the area that runs next.
#[test]
fn all_code_may_have_changed() {
    let mut rig = Rig::new(&[0xEA00_03FE]); // b CODE + PAGE_SIZE
    rig.env.stop_at = Some(1);
    let other = VAddr(CODE + PAGE_SIZE);
    for (value, everything) in [(1, true), (2, false), (3, true)] {
        rig.space.write_block(other, bytemuck::cast_slice(&[mov(4, value), svc(1)]));
        if everything {
            rig.core.invalidate_code(VAddr(0), u32::MAX);
        } else {
            rig.core.clear_code();
        }
        // The backend announces all areas anew then.
        rig.core.switch_process(1, &rig.space);
        rig.core.code_loaded(&rig.space, VAddr(CODE), PAGE_SIZE, true, true);
        rig.core.code_loaded(&rig.space, other, PAGE_SIZE, true, true);
        rig.state.ctx.r[15] = CODE;
        assert_eq!(rig.run(), Halt::Reschedule);
        assert_eq!(rig.state.ctx.r[4], value);
    }
}

#[test]
fn processes_take_turns() {
    let mut rig = Rig::new(&[svc(1)]);
    rig.env.stop_at = Some(1);
    assert_eq!(rig.run(), Halt::Reschedule);
    // Another one with other code at the same address.
    let table = PageTable::new();
    rig.memory.register_table(&table);
    let other = rig.memory.space(&table);
    other.map(VAddr(CODE), PAGE_SIZE, PAddr(FCRAM_PADDR + 0x20_0000));
    other.write_block(VAddr(CODE), bytemuck::cast_slice(&[mov(7, 77), svc(1)]));
    let first = std::mem::replace(&mut rig.space, other.clone());
    rig.core.switch_process(2, &other);
    rig.state.ctx.r[15] = CODE;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!(rig.state.ctx.r[7], 77);
    // The first is no longer followed, and shown anew when it is back.
    let maps = rig.session.host().usage().maps;
    first.map(VAddr(CODE), PAGE_SIZE, PAddr(FCRAM_PADDR + 0x20_0000));
    assert_eq!(rig.session.host().usage().maps, maps);
    first.write_block(VAddr(CODE), bytemuck::cast_slice(&[mov(7, 78), svc(1)]));
    rig.space = first;
    rig.state.ctx.r[15] = CODE;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!(rig.state.ctx.r[7], 78);
    assert!(rig.log().is_empty());
}

#[test]
fn the_jit_takes_over() {
    // A debugger has it for as long as it is there.
    let mut rig = Rig::new(&[mov(4, 1), svc(1), mov(4, 2), svc(SVC_CRASH), mov(4, 3), svc(1)]);
    rig.env.stop_at = Some(1);
    rig.env.debugging = true;
    assert_eq!(rig.run(), Halt::Reschedule);
    assert!(!rig.core.is_native());
    assert_eq!(rig.log(), ["run"]);
    rig.env.debugging = false;
    // The runner ends in the next run: the JIT goes on from where that began. It is missed once the slice is over.
    (rig.env.used, rig.env.left) = (0, 50_000_000);
    assert_eq!(rig.run(), Halt::Reschedule);
    assert_eq!(rig.log(), ["run"]);
    assert_eq!(rig.env.calls, [1, SVC_CRASH, 1]);
    assert_eq!(rig.state.ctx.r[4], 3);
    assert!(!rig.core.is_native());
    // Another core of the session finds out.
    let mut other =
        NceCore::with_session(rig.session.clone(), Box::new(Logged(RefInterpreter::new(), rig.log.clone())));
    assert!(!other.is_native());
    rig.state.ctx.r[15] = CODE;
    let mut cx = RunContext { core: 1, space: &rig.space, monitor: &rig.monitor, env: &mut rig.env };
    assert_eq!(other.run(&mut rig.state, &mut cx), Halt::Reschedule);
    assert_eq!(rig.log(), ["run"]);
}

#[test]
fn a_report() {
    let mut rig = Rig::new(&[svc(1)]);
    rig.env.stop_at = Some(1);
    rig.run();
    let mut counts = Counts::starting_at(rig.session.host());
    counts.report(0, rig.session.host(), &rig.space);
    let lines = rig.core.counts.lines(0, rig.session.host(), &rig.space, 2.0);
    assert_eq!(lines.len(), 4, "{lines:#?}");
    assert!(lines[1].contains("0 runs/s") || lines[1].contains("1 runs/s"));
}

/// The real runner, or the C++ one: its path is in `CAL3DS_NCE_RUNNER`. Needs a processor that runs 32-bit code. Calls
/// come last, since only a kernel with seccomp hands them over (user-mode QEMU has none). The emulator must not be
/// process 1, so in Docker: `--init`.
#[test]
#[ignore = "needs a runner"]
fn a_real_runner() {
    let runner = PathBuf::from(std::env::var_os("CAL3DS_NCE_RUNNER").expect("CAL3DS_NCE_RUNNER"));
    const UDF: u32 = 0xE7F0_00F0;
    let code = [
        mov(0, 5),
        0xE080_0000, // add r0, r0, r0
        0xEE00_0A10, // vmov s0, r0
        0xEEB8_1AC0, // vcvt.f32.s32 s2, s0
        0xEE07_0FBA, // a barrier, for its like
        str(0, 2),   // a page that is there
        ldr(4, 3),   // one that the renderer keeps
        str(4, 3),
        UDF,
    ];
    // Says why not.
    start_runner(runner.clone(), &GuestMemory::with_descriptor(true).unwrap(), 2).map(drop).unwrap();
    let mut rig = Rig::with_runner(&runner, &code);
    eprintln!("ready at {:?} GHz", rig.session.host().runner_speed());
    rig.space.write(VAddr(DATA + 0x1010), 0x1234_5678u32);
    rig.memory.mark(PAddr(FCRAM_PADDR + PAGE_SIZE), PAGE_SIZE, PageMark::Cached, true);
    (rig.state.ctx.r[2], rig.state.ctx.r[3]) = (DATA + 4, DATA + 0x1010);
    rig.state.ctx.fpr[8] = 77;
    rig.state.tls = 0x1FF8_2000;
    assert_eq!(rig.run(), Halt::Fault { pc: VAddr(CODE + 32) });
    assert_eq!((rig.state.ctx.r[0], rig.state.ctx.r[4]), (10, 0x1234_5678));
    assert_eq!((rig.state.ctx.fpr[2], rig.state.ctx.fpr[8]), (10f32.to_bits(), 77));
    assert_eq!(rig.space.read::<u32>(VAddr(DATA + 4)), 10);
    assert_eq!(rig.log(), ["step"], "the JIT ran the udf only");
    assert_eq!(rig.session.host().words_replaced(), 1);
    eprintln!("faults, replaced words and undefined instructions");

    // r0 counts in a loop until the slice ends.
    rig.space.write_block(VAddr(CODE), bytemuck::cast_slice(&[0xE280_0001u32, 0xEAFF_FFFD]));
    rig.core.invalidate_code(VAddr(CODE), 8);
    rig.state.ctx.r[15] = CODE;
    for _ in 0..20 {
        let before = rig.state.ctx.r[0];
        (rig.env.used, rig.env.left) = (0, 2_000_000);
        assert_eq!(rig.run(), Halt::SliceEnd);
        assert!(rig.state.ctx.r[0] > before && rig.env.used >= 2_000_000);
    }
    eprintln!("slices");
    if std::env::var_os("CAL3DS_NCE_NO_CALLS").is_some() {
        return;
    }
    rig.space.write_block(VAddr(CODE), bytemuck::cast_slice(&[svc(0x10), 0xEAFF_FFFD]));
    rig.core.invalidate_code(VAddr(CODE), 8);
    // The stubs of calls use the stack.
    rig.state.ctx.r[13] = DATA + 0x800;
    (rig.state.ctx.r[15], rig.env.used, rig.env.left) = (CODE, 0, 100_000_000);
    assert_eq!(rig.run(), Halt::SliceEnd);
    assert!(rig.env.calls.len() > 100 && rig.env.calls.iter().all(|number| *number == 0x10));
    assert_eq!(rig.log(), [""; 0]);
}
