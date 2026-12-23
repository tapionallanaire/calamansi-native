// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/test/nce_selftest.cpp. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: the checks (`nce_selftest.cpp`, and more of the runner's own).

use super::host::{Answers, Host, Shared, Stop};
use super::insn::{Form, Registers, access_form, access_where};
use super::shared::*;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU32, Ordering::*};
use std::time::{Duration, Instant};

const SIZE: usize = 1 << 20;
/// The test's backing stands for main memory in its first 64 pages; the table of stores to hand over is at its
/// middle, and the table of the cells that are the emulator's only in part behind it.
const FCRAM_PAGES: u32 = 64;
const GUARD: u32 = 0x80000;
const EDGES: u32 = 0x90000;

/// Where the code page and the data page show
const CODE: u32 = 0x0010_0000;
const DATA: u32 = 0x0020_0000;
/// The stack pointer of every run, unless a test has another
const STACK: u32 = DATA + 0x800;
const FAR: u32 = 0x0300_0000;
const N: u32 = 1 << 31;
const Z: u32 = 1 << 30;
const C: u32 = 1 << 29;
const V: u32 = 1 << 28;

/// The registers of a core before a run, as the runner's own reading of an instruction wants them
struct Before([u32; 16]);

impl Registers for Before {
    fn get(&self, n: u32) -> u32 {
        self.0[n as usize]
    }
    fn set(&self, _: u32, _: u32) {}
    fn vfp(&self) -> [u32; 64] {
        [0; 64]
    }
    fn set_vfp(&self, _: &[u32; 64]) {}
}

struct Test {
    host: Host,
    mem: Shared,
    failures: u32,
}

fn write_code(mem: &Shared) {
    mem.put(
        0x000,
        &[
            0xE3A0_002A, // mov r0, #42
            0xEE1D_5F70, // mrc p15, 0, r5, c13, c0, 3
            0xEF00_0032, // svc 0x32
            0xE280_0001, // add r0, r0, #1
            0xE3A0_1602, // mov r1, #0x00200000
            0xE581_0000, // str r0, [r1]
            0xE281_3A01, // add r3, r1, #0x1000
            0xE593_2000, // ldr r2, [r3]          (nothing there: a fault)
            0xEF00_0033, // svc 0x33
            0xE284_4001, // add r4, r4, #1
            0xEAFF_FFFD, // b .-4
        ],
    );
    mem.put(0x100, &[0xEF00_0001, 0xEAFF_FFFD]); // svc 1; b .-4
    mem.put(0x200, &[0xEE31_0B02, 0xEF00_0002]); // vadd.f64 d0, d1, d2; svc 2
    mem.write(0x300, [0x2007u16, 0xDF09, 0xE7FE]); // movs r0, #7; svc 9; b .
    mem.put(0x400, &[0xEF00_0010, 0xE285_5001, 0xEAFF_FFFC]); // svc 0x10; add r5, r5, #1; b .-8
    mem.put(0x500, &[0xEF00_0037, 0xEF00_0011, 0xEAFF_FFFC]); // svc 0x37 (GetThreadId); svc 0x11; b .-8
    mem.put(
        0x600,
        &[
            0xEF00_0037, // svc 0x37
            0xE3A0_1902, // mov r1, #0x8000
            0xE381_14FF, // orr r1, r1, #0xFF000000
            0xE381_18FF, // orr r1, r1, #0x00FF0000   (r1 = 0xFFFF8000, the calling thread)
            0xEAFF_FFFA, // b .-16
        ],
    );
    mem.put(0x700, &[0xEE07_0FBA, 0xE286_6001, 0xEAFF_FFFC]); // mcr p15, 0, r0, c7, c10, 5; add r6, r6, #1; b .-8
    mem.put(
        0x800,
        &[
            0xE581_0000, // str r0, [r1]
            0xE280_0001, // add r0, r0, #1
            0xE5A1_0004, // str r0, [r1, #4]!
            0xE4C1_0001, // strb r0, [r1], #1
            0xEF00_0013, // svc 0x13
            0xEAFF_FFF9, // b .-20
        ],
    );
    mem.put(
        0x900,
        &[
            0xE591_0000, // ldr r0, [r1]
            0xE5D1_2001, // ldrb r2, [r1, #1]
            0xE581_0008, // str r0, [r1, #8]
            0xEF00_0014, // svc 0x14
            0xEAFF_FFFA, // b .-16
        ],
    );
    mem.put(
        0xA00,
        &[
            0xE350_0001, // cmp r0, #1
            0x8120_0A76, // bkpthi #0xA6
            0xE285_5001, // add r5, r5, #1
            0xEF00_0015, // svc 0x15
            0xEAFF_FFFA, // b .-16
        ],
    );
    mem.put(
        0xB00,
        &[
            0xE350_0005, // cmp r0, #5
            0xEEE1_2A10, // vmsr fpscr, r2
            0xEEF1_3A10, // vmrs r3, fpscr
            0x0285_5001, // addeq r5, r5, #1
            0xEF00_0016, // svc 0x16
        ],
    );
    mem.put(0xB40, &[0xEEE1_0A10, 0xEEF1_3A10, 0xEF00_0017]); // vmsr fpscr, r0; vmrs r3, fpscr; svc 0x17
    mem.put(0xB80, &[0xE350_0001, 0x1EE1_2A10, 0xEEF1_3A10, 0xEF00_0018]); // cmp r0, #1; vmsrne; vmrs; svc 0x18
    mem.put(0xC00, &[0xE3A0_7014, 0xE12F_FF14]); // mov r7, #20 (the host's getpid); bx r4
    mem.put(0xC40, &[0xEF00_0028, 0xEF00_0019]); // svc 0x28 (GetSystemTick); svc 0x19
    mem.put(0xC80, &[0xE891_000C, 0xE257_7001, 0x1AFF_FFFC, 0xEF00_001A]); // ldm r1, {r2, r3}; subs r7, #1; bne; svc
    mem.put(0xCC0, &[0xE581_0000, 0xEF00_001C]); // str r0, [r1]; svc 0x1C
}

/// The first system call in the runner's own code, where it is when it runs, as its file says
fn runners_call(path: &str) -> Option<u32> {
    let bytes = std::fs::read(path).ok()?;
    let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let headers = word(28)? as usize;
    (0..word(44)? as usize & 0xFFFF).find_map(|i| {
        let at = headers + 32 * i;
        let (kind, offset, address, size, flags) =
            (word(at)?, word(at + 4)?, word(at + 8)?, word(at + 16)?, word(at + 24)?);
        let runs = kind == 1 && flags & 1 != 0;
        (0..size).step_by(4).find(|o| runs && word((offset + o) as usize) == Some(0xEF00_0000)).map(|o| address + o)
    })
}

fn set(core: &Core, registers: &[(usize, u32)]) {
    for &(n, value) in registers {
        core.regs[n].store(value, Relaxed);
    }
}

fn regs(core: &Core) -> [u32; 16] {
    std::array::from_fn(|n| core.regs[n].load(Relaxed))
}

fn set_double(core: &Core, n: usize, value: f64) {
    core.vfp[n].store(value.to_bits(), Relaxed);
}

fn double(core: &Core, n: usize) -> f64 {
    f64::from_bits(core.vfp[n].load(Relaxed))
}

/// All registers of `core` for a run from `pc`, r0 to r12 marked with `mark`
fn begin(core: &Core, pc: u32, mark: u32, flags: u32) {
    for n in 0..13 {
        core.regs[n].store(mark + n as u32, Relaxed);
    }
    set(core, &[(13, STACK), (14, 0x0BAD_F00D), (15, pc)]);
    core.cpsr.store(flags | 0x10, Relaxed);
}

/// Whether all of them are as [`begin`] left them, but for r0 to r12 of `but`, and the program counter
fn kept(core: &Core, mark: u32, flags: u32, but: &[usize]) -> bool {
    let r = regs(core);
    (0..13).filter(|n| !but.contains(n)).all(|n| r[n] == mark + n as u32)
        && r[13] == STACK
        && r[14] == 0x0BAD_F00D
        && core.cpsr.load(Relaxed) & 0xF000_0020 == flags
}

fn same<const M: usize>(counts: [&AtomicU32; M]) -> [u32; M] {
    counts.map(|count| count.load(Relaxed))
}

impl Test {
    fn check(&mut self, ok: bool, what: &str) {
        println!("  {} {what}", if ok { "ok  " } else { "FAIL" });
        self.failures += u32::from(!ok);
    }

    fn core(&self, index: usize) -> &Core {
        self.host.core(index)
    }

    /// Runs the first core until it stops by itself
    fn go(&mut self) -> Stop {
        self.go_with(0, Answers::default())
    }

    fn go_with(&mut self, core: usize, answers: Answers) -> Stop {
        self.host.run(core, 20, answers)
    }

    /// Runs, and says whether that ended in the call `number`
    fn calls(&mut self, number: u32) -> bool {
        let s = self.go();
        s.reason == stop::SVC && s.arg == number
    }

    /// (loads and stores that come through stubs; made in the runner: to plain memory, stores beside, loads beside;
    /// handed over)
    fn counts(&self) -> [u32; 5] {
        let w = &self.host.control().watch;
        same([&w.sites, &w.plain, &w.stores_beside, &w.loads_beside, &w.handed])
    }

    /// The word for the page `page` of the backing in the emulator's table
    fn guard(&self, page: u32, loads: bool, cells: u64) {
        self.mem.write(GUARD + 16 * page + if loads { 8 } else { 0 }, cells);
    }

    fn first_steps(&mut self) {
        println!("ARM code:");
        begin(self.core(0), CODE, 0, 0);
        self.core(0).tpidr_uro.store(0x1FF8_2000, Relaxed);
        let ok = self.calls(0x32);
        self.check(ok, "svc 0x32");
        let r = regs(self.core(0));
        self.check(r[0] == 42 && r[15] == CODE + 12, "r0 and pc after it");
        self.check(r[5] == 0x1FF8_2000, "thread register read by the program");

        set(self.core(0), &[(0, 100)]);
        let s = self.go();
        let faulted = s.reason == stop::FAULT && s.arg == DATA + 0x1000;
        self.check(faulted && regs(self.core(0))[15] == CODE + 0x1C, "fault at the load, not run");
        self.check(self.mem.read::<u32>(0x1000) == 101, "the store before it reached the shared memory");
        set(self.core(0), &[(2, 0x77), (15, CODE + 0x20)]);
        let ok = self.calls(0x33) && regs(self.core(0))[2] == 0x77;
        self.check(ok, "svc 0x33");

        set(self.core(0), &[(4, 0)]);
        let s = self.host.run(0, 2, Answers::default());
        let turns = regs(self.core(0))[4];
        println!("  {turns} rounds of two instructions in {:?}", s.took);
        self.check(s.reason == stop::PREEMPT && turns > 0, "slice ended by the emulator");

        println!("floating point:");
        set_double(self.core(0), 1, 1.25);
        set_double(self.core(0), 2, 2.5);
        set(self.core(0), &[(15, CODE + 0x200)]);
        let ok = self.calls(2) && double(self.core(0), 0) == 3.75;
        self.check(ok, "vadd.f64 d0 = 3.75");

        println!("Thumb:");
        begin(self.core(0), CODE + 0x300, 0, 0x20);
        let ok = self.calls(9);
        let r = regs(self.core(0));
        let thumb = self.core(0).cpsr.load(Relaxed) & 0x20 != 0;
        self.check(ok && r[0] == 7 && r[15] == CODE + 0x304 && thumb, "svc 9 in Thumb");

        println!("second core:");
        begin(self.core(1), CODE + 0x100, 0, 0);
        let s = self.go_with(1, Answers::default());
        self.check(s.reason == stop::SVC && s.arg == 1, "svc 1 on core 1");
    }

    fn calls_through_stubs(&mut self) {
        println!("supervisor calls through a stub:");
        begin(self.core(0), CODE + 0x400, 0x1000, Z | C);
        set_double(self.core(0), 3, -7.5);
        set_double(self.core(0), 31, 8.25);
        self.core(0).tpidr_urw.store(0x1234_5678, Relaxed);
        let before = self.core(0).stub_calls.load(Relaxed);
        let mut ok = true;
        for round in 0..6 {
            ok &= self.calls(0x10) && kept(self.core(0), 0x1000, Z | C, &[5]);
            let r = regs(self.core(0));
            ok &= r[5] == 0x1005 + round && r[15] == CODE + 0x404;
            ok &= double(self.core(0), 3) == -7.5 && double(self.core(0), 31) == 8.25;
            ok &= self.core(0).tpidr_urw.load(Relaxed) == 0x1234_5678;
        }
        self.check(ok, "registers, flags and floating point kept across six calls");
        let core = self.core(0);
        let through = core.stub_calls.load(Relaxed) - before;
        let ok = core.sites_patched.load(Relaxed) > 0 && through >= 5;
        self.check(ok, "the calls after the first came through the stub");
        self.check(self.mem.read::<u32>(0x400) == 0xEF00_0010, "the emulator's memory still has the program's word");
        const ROUNDS: u32 = 5000;
        let start = Instant::now();
        let all = (0..ROUNDS).all(|_| self.calls(0x10));
        println!("  {:?} a call", start.elapsed() / ROUNDS);
        self.check(all, "all were supervisor calls");

        println!("two cores taking turns through stubs:");
        begin(self.core(0), CODE + 0x400, 0xA000, 0);
        begin(self.core(1), CODE + 0x400, 0xB000, V);
        let mut ok = true;
        for _ in 0..8 {
            ok &= self.go_with(0, Answers::default()).via_stub & self.go_with(1, Answers::default()).via_stub;
            ok &= kept(self.core(0), 0xA000, 0, &[5]) && kept(self.core(1), 0xB000, V, &[5]);
        }
        let ok = ok && regs(self.core(0))[5] == 0xA00C && regs(self.core(1))[5] == 0xB00C;
        self.check(ok, "each core's registers stayed its own");

        println!("a core stopped by a signal and one stopped in a stub, taking turns:");
        begin(self.core(1), CODE + 0x400, 0xD000, C);
        self.core(1).tpidr_uro.store(0x1FF8_3000, Relaxed);
        let mut ok = true;
        for _ in 0..8 {
            begin(self.core(0), CODE + 0x300, 0xC000, 0x20); // (a call in Thumb code is never replaced)
            let (a, b) = (self.go_with(0, Answers::default()), self.go_with(1, Answers::default()));
            ok &= a.reason == stop::SVC && a.arg == 9 && !a.via_stub && b.arg == 0x10 && b.via_stub;
            ok &= regs(self.core(0))[0] == 7 && kept(self.core(0), 0xC000, 0x20, &[0]);
            ok &= kept(self.core(1), 0xD000, C, &[5]);
        }
        self.check(ok, "each core's registers stayed its own");
        begin(self.core(0), CODE, 0, 0);
        let ok = self.calls(0x32) && regs(self.core(0))[5] == 0x1FF8_2000;
        self.check(ok, "the thread register is the running core's");
        begin(self.core(0), CODE + 0x400, 0x1000, 0);
        set(self.core(0), &[(13, 0x0050_0000)]);
        let s = self.go();
        let ok = s.reason == stop::FAULT && s.arg == 0x004F_FFFC && regs(self.core(0))[15] == CODE + 0x400;
        self.check(ok && regs(self.core(0))[13] == 0x0050_0000, "without a stack, the call itself is what faults");
    }

    fn answers(&mut self) {
        println!("the id of a thread by its handle, answered in the runner:");
        const HANDLE: u32 = 0x0001_8123;
        let ask = |t: &mut Self, handle: u32, answers: Answers| {
            begin(t.core(0), CODE + 0x500, 0xE000, N | V);
            set(t.core(0), &[(1, handle)]);
            let s = t.go_with(0, answers);
            if s.reason == stop::SVC { s.arg } else { 0 }
        };
        let mut answers = Answers { current_thread_id: 5, ..Answers::default() };
        // (twice: the second call comes through its stub)
        let ok = ask(self, HANDLE, answers) == 0x37 && ask(self, HANDLE, answers) == 0x37;
        self.check(ok, "not known: a stop");
        let known = &self.host.control().thread_handles[3];
        known[0].store(HANDLE, Relaxed);
        known[1].store(77, Relaxed);
        answers.handles_usable = true;
        ask(self, HANDLE, answers);
        set_double(self.core(0), 5, 6.25);
        set_double(self.core(0), 20, 6.25);
        let cycles = self.core(0).answered_cycles.load(Relaxed);
        let ok = ask(self, HANDLE, answers) == 0x11;
        let r = regs(self.core(0));
        let cycles = self.core(0).answered_cycles.load(Relaxed) - cycles;
        let ok = ok && r[0] == 0 && r[1] == 77 && r[15] == CODE + 0x508 && cycles == 827;
        self.check(ok, "known: answered, the next call is the stop");
        let ok = kept(self.core(0), 0xE000, N | V, &[0, 1]);
        let ok = ok && double(self.core(0), 5) == 6.25 && double(self.core(0), 20) == 6.25;
        self.check(ok, "registers, flags, d5 and d20 kept across the answered call");
        let ok = ask(self, 0xFFFF_8000, answers) == 0x11 && regs(self.core(0))[1] == 5;
        self.check(ok, "the current thread's");
        answers.handles_usable = false;
        let ok = ask(self, HANDLE, answers) == 0x37;
        self.check(ok, "another owner's handles: a stop again");

        println!("the tick count:");
        let answers = Answers { tick_base: 0x1_FFFF_F000, ticks_per_cycle_q16: 0x20000, ..Answers::default() };
        begin(self.core(0), CODE + 0xC40, 0, 0);
        let s = self.go_with(0, answers);
        self.check(s.arg == 0x28, "not answered without the ticks of a round");
        let answers = Answers { ticks_per_count_q16: 1, ..answers };
        for _ in 0..2 {
            begin(self.core(0), CODE + 0xC40, 0, 0);
            let s = self.go_with(0, answers);
            let r = regs(self.core(0));
            let ticks = u64::from(r[1]) << 32 | u64::from(r[0]);
            // (490 cycles of the call, two ticks each, and one tick for 65536 rounds of the clock)
            let ok = s.arg == 0x19 && (0x1_FFFF_F000 + 980..0x1_FFFF_F000 + 1080).contains(&ticks);
            self.check(ok, "answered from the base, the cycles and the clock");
        }

        println!("a loop of nothing but answered calls, ended by the emulator:");
        let answers = Answers { current_thread_id: 5, ..Answers::default() };
        let (mut ended, mut late, mut longest) = (true, 0, Duration::ZERO);
        let before = self.core(0).answered_calls.load(Relaxed);
        for _ in 0..100 {
            begin(self.core(0), CODE + 0x600, 0, 0);
            set(self.core(0), &[(1, 0xFFFF_8000)]);
            let s = self.host.run(0, 1, answers);
            ended &= s.reason == stop::PREEMPT || (s.reason == stop::SVC && s.arg == 0x37);
            longest = longest.max(s.took);
            late += u32::from(s.took > Duration::from_millis(4) * self.host.patience);
        }
        let answered = self.core(0).answered_calls.load(Relaxed).wrapping_sub(before);
        println!("  100 runs, the longest {longest:?}, {answered} calls answered");
        // (a run now and then is held back by the system, which is not the hand-over's doing)
        self.check(ended && late <= 1 && answered > 100, "every run ended near its time");
    }

    fn replaced_words(&mut self) {
        println!("a memory barrier written the ARMv6 way, and replaced by the ARMv7 one:");
        const BARRIER: u32 = 0xEE07_0FBA;
        for replaced in [false, true] {
            if replaced {
                let ok = self.host.change(&[[op::REPLACE, CODE + 0x700, BARRIER, 0xF57F_F05F, 0]]);
                self.check(ok, "replacement taken");
            }
            begin(self.core(0), CODE + 0x700, 0, 0);
            let s = self.host.run(0, 2, Answers::default());
            let turns = regs(self.core(0))[6];
            println!("  {turns} barriers in {:?}", s.took);
            self.check(s.reason == stop::PREEMPT && turns > 6, "the loop ran and was ended");
        }
        self.check(self.host.control().words_replaced.load(Relaxed) == 1, "one word replaced");
        self.check(self.mem.read::<u32>(0x700) == BARRIER, "the emulator's memory still has the program's word");
        self.host.change(&[[op::REPLACE, CODE + 0x704, BARRIER, 0xF57F_F05F, 0]]);
        self.check(self.host.control().words_replaced.load(Relaxed) == 1, "not where another word is");

        println!("a page with replaced words, shown again and written to:");
        // (the code page once more, writable, where the program can write to it)
        const COPY: u32 = 0x0011_0000;
        let ok = self.host.map(COPY, 0, 0x1000, true);
        begin(self.core(0), COPY + 0x400, 0x1000, 0);
        let ok = ok && self.calls(0x10) && self.calls(0x10);
        self.check(ok, "calls from it");
        // The program stores into the page that is the runner's copy by now
        set(self.core(0), &[(0, 0xEF00_0044), (1, COPY + 0x400), (15, COPY + 0xCC0)]);
        let ok = self.calls(0x1C) && self.mem.read::<u32>(0x400) == 0xEF00_0044;
        self.check(ok, "a store of the program's reaches the emulator's memory");
        set(self.core(0), &[(15, COPY + 0x400)]);
        let ok = self.calls(0x44) && self.calls(0x44) && regs(self.core(0))[15] == COPY + 0x404;
        self.check(ok, "and the new call is the one that runs, through a stub too");
        // The emulator changes code itself
        self.mem.write(0x400, 0xEF00_0010u32);
        let ok = self.host.change(&[[op::INVALIDATE, COPY, 0x1000, 0, 0]]);
        set(self.core(0), &[(15, COPY + 0x400)]);
        let ok = ok && self.calls(0x10) && self.calls(0x10);
        self.check(ok, "what the emulator changed is what runs");
        self.host.unmap(COPY, 0x1000);
    }

    /// Runs, making each access that faults as the emulator would (`make` gets the place in the code page). Returns
    /// how many did.
    fn emulated_accesses(&mut self, make: impl Fn(&Core, &Shared, u32)) -> u32 {
        for faults in 0..6 {
            if self.go().reason != stop::FAULT {
                return faults;
            }
            let core = self.core(0);
            let pc = core.regs[15].load(Relaxed);
            make(core, &self.mem, pc & 0xFFF);
            core.regs[15].store(pc + 4, Relaxed);
        }
        6
    }

    fn watched_stores(&mut self) {
        println!("stores into a page shown readable only:");
        const PAGE: u32 = 0x0030_0000;
        let ok = self.host.map(PAGE, 0x4000, 0x1000, false);
        self.check(ok, "page mapped readable only");
        let start = |t: &Self, address: u32, value: u32| {
            begin(t.core(0), CODE + 0x800, 0x5000, N);
            set(t.core(0), &[(0, value), (1, address)]);
        };
        let same = |t: &Self| kept(t.core(0), 0x5000, N, &[0, 1]);
        start(self, PAGE + 0x10, 0x1122_3344);
        let faults = self.emulated_accesses(|core, mem, at| {
            let [r0, mut r1, ..] = regs(core);
            r1 += if at == 0x808 { 4 } else { 0 };
            let to = 0x4000 + (r1 & 0xFFF);
            if at == 0x80C {
                mem.write(to, r0 as u8)
            } else {
                mem.write(to, r0)
            };
            set(core, &[(1, r1 + u32::from(at == 0x80C))]);
        });
        self.check(faults == 3, "three faults, then the call");
        let ok = self.mem.read::<u32>(0x4010) == 0x1122_3344 && regs(self.core(0))[1] == PAGE + 0x15;
        self.check(ok, "the test's own stores");
        let before = self.counts();
        self.check(before[0] == 3, "the three stores come through stubs from now on");

        start(self, PAGE + 0x20, 0xA0B0_C0D0);
        let ok = self.calls(0x13);
        let r = regs(self.core(0));
        let words = [self.mem.read::<u32>(0x4020), self.mem.read(0x4024)];
        let ok = ok && words == [0xA0B0_C0D0, 0xA0B0_C0D1] && r[1] == PAGE + 0x25 && r[0] == 0xA0B0_C0D1;
        self.check(ok, "stores made in the runner, the address written back");
        self.check(same(self), "the other registers and the flags kept");
        let now = self.counts();
        self.check(now[2] - before[2] == 3 && now[4] == 0, "counted as made beside what is kept");

        self.guard(4, false, 1); // the page's first 64 bytes
        start(self, PAGE + 0x20, 0x0102_0304);
        let s = self.go();
        let r = regs(self.core(0));
        let handed = s.reason == stop::FAULT && s.arg == PAGE + 0x20 && s.via_stub && r[15] == CODE + 0x800;
        let ok = handed && self.mem.read::<u32>(0x4020) == 0xA0B0_C0D0 && r[0] == 0x0102_0304;
        self.check(ok, "a store into a kept cell is handed over, not made");
        let ok = same(self) && self.counts()[4] == 1;
        self.check(ok, "registers as they were, counted");
        start(self, PAGE + 0x40, 0x0A0B_0C0D);
        let ok = self.calls(0x13) && self.mem.read::<u32>(0x4040) == 0x0A0B_0C0D;
        self.check(ok, "the next cell is free");
        self.guard(4, false, 0);

        let before = self.counts();
        start(self, DATA + 0x100, 0x5566_7788);
        let ok = self.calls(0x13) && same(self);
        let words = [self.mem.read::<u32>(0x1100), self.mem.read(0x1104)];
        self.check(ok && words == [0x5566_7788, 0x5566_7789], "and into plain memory");
        self.check(self.counts() == before, "by the instructions themselves, without the helper");
        self.host.unmap(PAGE, 0x1000);
    }

    fn accesses_not_shown(&mut self) {
        println!("loads and stores on a page that is not shown at all:");
        // Main memory shows at 0x00400000 as far as the runner is told, and nothing is mapped there: the page at
        // 0x00404000 is the backing's page 4, whose cells the table has
        const PAGE: u32 = 0x0040_4000;
        let start = |t: &Self, address: u32| {
            begin(t.core(0), CODE + 0x900, 0x6000, Z);
            set(t.core(0), &[(1, address)]);
        };
        self.mem.write(0x4110, 0xCAFE_1234u32);
        start(self, PAGE + 0x110);
        let faults = self.emulated_accesses(|core, mem, at| {
            let [r0, r1, ..] = regs(core);
            let from = 0x4000 + (r1 & 0xFFF);
            match at {
                0x900 => set(core, &[(0, mem.read(from))]),
                0x904 => set(core, &[(2, mem.read::<u8>(from + 1).into())]),
                _ => mem.write(from + 8, r0),
            }
        });
        self.check(faults == 3 && regs(self.core(0))[0] == 0xCAFE_1234, "three faults, then the call");

        let before = self.counts();
        self.mem.write(0x4120, 0x8899_AABBu32);
        start(self, PAGE + 0x120);
        let ok = self.calls(0x14);
        let r = regs(self.core(0));
        let ok = ok && r[0] == 0x8899_AABB && r[2] == 0xAA && self.mem.read::<u32>(0x4128) == r[0];
        self.check(ok, "a word and a byte loaded and a word stored by the runner");
        self.check(kept(self.core(0), 0x6000, Z, &[0, 1, 2]), "the other registers and the flags kept");
        let now = self.counts();
        let ok = now[3] - before[3] == 2 && now[2] - before[2] == 1;
        self.check(ok, "counted as two loads and a store beside what is kept");

        self.guard(4, true, 1 << 4); // bytes 0x100 to 0x13F of the page
        let handed = |t: &mut Self, address: u32, pc: u32| {
            let s = t.go();
            s.reason == stop::FAULT && s.arg == address && s.via_stub && regs(t.core(0))[15] == pc
        };
        start(self, PAGE + 0x120);
        let ok = handed(self, PAGE + 0x120, CODE + 0x900) && regs(self.core(0))[0] == 0x6000;
        self.check(ok, "a load from a kept cell is handed over, not made");

        // The same cell kept only in part, its last 16 bytes, for loads and for stores
        let cell = 4 * 64 + 4;
        let edge = EDGES + 40 * edge_hash(cell) as u32;
        self.mem.write(edge + 24, [0xFFFFu64 << 48; 2]);
        self.mem.write(edge, u64::from(cell) + 1);
        self.guard(4, false, 1 << 4);
        self.mem.write(0x4120, 0x0D0C_0B0Au32);
        start(self, PAGE + 0x120);
        let ok = self.calls(0x14);
        let r = regs(self.core(0));
        let ok = ok && r[0] == 0x0D0C_0B0A && r[2] == 0x0B && self.mem.read::<u32>(0x4128) == r[0];
        self.check(ok, "beside the bytes kept of a cell: made by the runner");
        // (eight bytes on, the store of the third instruction goes into them)
        start(self, PAGE + 0x128);
        let ok = handed(self, PAGE + 0x130, CODE + 0x908);
        self.check(ok, "a store into the bytes kept of it is handed over");
        self.mem.write(edge, 0u64);
        start(self, PAGE + 0x120);
        let ok = handed(self, PAGE + 0x120, CODE + 0x900);
        self.check(ok, "without a slot the whole cell is kept");
        self.mem.write(edge + 24, [0u64; 2]);
        self.guard(4, false, 0);
        self.guard(4, true, 0);

        let mut handed = 0;
        for _ in 0..256 {
            start(self, PAGE + 0x120);
            handed += u32::from(self.go().reason == stop::FAULT);
        }
        self.check(handed == 2, "one load in 256 goes to the emulator all the same");
    }

    /// Every kind of access the runner makes, against the processor's own way of making it on plain memory
    fn every_access(&mut self) {
        println!("random loads and stores, made by the runner and by the processor:");
        // The same bytes at the backing's pages 5 and 6: one shown as it is, one not
        const PLAIN: u32 = 0x0028_0000;
        const HIDDEN: u32 = 0x0040_6000;
        const CODE_AT: u32 = 0xE00;
        self.host.map(PLAIN, 0x5000, 0x1000, true);
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 16) as u32
        };
        let (mut tried, mut wrong, mut by_runner) = ([0u32; 8], 0, 0);
        while tried.iter().sum::<u32>() < 400 {
            let kind = [0, 2, 3, 4, 6][random() as usize % 5];
            let mut insn = 0xE000_0000 | (kind << 25) | (random() & 0x01FF_FFFF);
            match kind {
                0 => insn |= 0x90,
                3 => insn &= !0x10,
                // (few registers, of the coprocessor's two names)
                6 => insn = (insn & !0xF80) | 0xA00,
                _ => {}
            }
            let Some(form) = access_form(insn) else {
                continue;
            };
            let two = kind == 0 && insn & (1 << 20) == 0 && (insn >> 5) & 3 != 1;
            if two && insn & (1 << 22) != 0 {
                insn &= !3;
            }
            let exact = matches!(kind, 4 | 6) || two;
            let base = (insn >> 16) & 15;
            let by_register = kind == 3 || (kind == 0 && insn & (1 << 22) == 0);
            let index = insn & 15;
            if base == 13 || (by_register && (index == 13 || index == base)) {
                continue; // (the stack is elsewhere, and a register of both has no small value)
            }
            // Whether the base is among what is moved: its value says which page it was
            let rt = (insn >> 12) & 15;
            let moves_base = match kind {
                4 => (insn >> base) & 1 != 0,
                6 => false,
                _ => rt == base || (two && rt + 1 == base),
            };
            if moves_base && form == Form::Store {
                continue;
            }
            // Offsets of up to a page, so the base is somewhere in the middle; of a word where the processor wants it
            let at = 0x400 + (random() & 0x7FF) & if exact { !3 } else { !0 };
            let offset = random() & 0x3F & if exact { !3 } else { !0 };
            let mut before = Before([0; 16]);
            if by_register {
                before.0[index as usize] = offset;
            }
            before.0[base as usize] = PLAIN + at;
            let access = access_where(insn, &before, &mut [0; 32]);
            if access.address < PLAIN || access.address + access.bytes > PLAIN + 0x1000 {
                continue; // (shifted far away)
            }
            // What one instruction leaves behind, by the page it goes to
            let mut results = Vec::new();
            for page in [PLAIN, HIDDEN] {
                let backing = if page == PLAIN { 0x5000 } else { 0x6000 };
                for word in 0..1024u32 {
                    self.mem.write(backing + 4 * word, word.wrapping_mul(0x9E37_79B1) ^ 0x80C0_4020);
                }
                self.mem.put(CODE_AT, &[insn, 0xEF00_001B]);
                self.host.change(&[[op::INVALIDATE, CODE, 0x1000, 0, 0]]);
                let set_up = |core: &Core| {
                    begin(core, CODE + CODE_AT, 0x0102_0300, C);
                    if by_register {
                        core.regs[index as usize].store(offset, Relaxed);
                    }
                    core.regs[base as usize].store(page + at, Relaxed);
                    for (n, word) in core.vfp.iter().enumerate() {
                        word.store(0x7000_0000_8000_0000 + n as u64 * 0x1_0000_0001, Relaxed);
                    }
                };
                set_up(self.core(0));
                let mut s = self.go();
                if page == HIDDEN && s.reason == stop::FAULT && !s.via_stub {
                    // (patched now: once more from the start)
                    let before = self.counts();
                    set_up(self.core(0));
                    s = self.go();
                    if s.reason == stop::FAULT && s.via_stub {
                        s = self.go(); // (the one load in 256)
                    }
                    let now = self.counts();
                    by_runner += (now[2] - before[2]) + (now[3] - before[3]);
                }
                let mut r = regs(self.core(0));
                if !moves_base {
                    r[base as usize] = r[base as usize].wrapping_sub(page);
                }
                let vfp: [u64; 32] = std::array::from_fn(|n| self.core(0).vfp[n].load(Relaxed));
                let memory: Vec<u32> = (0..1024).map(|n| self.mem.read(backing + 4 * n)).collect();
                let flags = self.core(0).cpsr.load(Relaxed);
                results.push(((s.reason, s.arg), r, vfp, memory, flags));
            }
            tried[kind as usize] += 1;
            if results[0] != results[1] {
                wrong += 1;
                let (a, b) = (&results[0], &results[1]);
                println!("  {insn:08X} ({form:?}): {:X?} {:X?} against {:X?} {:X?}", a.0, a.1, b.0, b.1);
            }
        }
        println!("  tried by kind {tried:?}, made by the runner {by_runner}");
        self.check(wrong == 0, "both ways leave the same registers and memory");
        self.check(by_runner >= 390, "and the runner made the ones on the page not shown");
        self.host.unmap(PLAIN, 0x1000);
    }

    fn site_given_back(&mut self) {
        println!("an access that nearly always finds plain memory:");
        // (several registers at once: nothing in front of the stub looks at the page)
        let dropped = |t: &Self| t.host.control().watch.sites_dropped.load(Relaxed);
        let start = |t: &Self, address: u32, times: u32| {
            begin(t.core(0), CODE + 0xC80, 0, 0);
            set(t.core(0), &[(1, address), (7, times)]);
        };
        start(self, 0x0040_4100, 1);
        let s = self.go();
        let faulted = s.reason == stop::FAULT && !s.via_stub;
        let (before, plain) = (dropped(self), self.counts()[1]);
        start(self, DATA + 0x100, 5000);
        let ok = faulted && self.calls(0x1A);
        self.check(ok && self.counts()[1] - plain == 4096, "made in the runner 4096 times");
        self.check(dropped(self) == before + 1, "then the processor has its instruction back");
        let sites = self.counts()[0];
        for _ in 0..64 {
            start(self, 0x0040_4100, 1);
            self.go();
        }
        let ok = self.counts()[0] == sites;
        start(self, 0x0040_4100, 1);
        self.go();
        self.check(ok && self.counts()[0] == sites + 1, "and a stub again after 64 more faults");
    }

    /// Faults of the runner's own instructions, which are the program's
    fn faults_in_stubs(&mut self) {
        println!("accesses through a stub that fault after all:");
        // Mapped, as far as the runner knows, but behind the end of the backing
        const NOWHERE: u32 = 0x0050_0000;
        self.host.map(NOWHERE, 2 * SIZE as u32, 0x1000, true);
        let faults = |t: &mut Self, at: u32, address: u32, stack: u32, to: u32| {
            begin(t.core(0), CODE + at, 0x7000, C | V);
            set(t.core(0), &[(1, address), (13, stack)]);
            let s = t.go();
            let r = regs(t.core(0));
            let whole = (2..13).all(|n| r[n] == 0x7000 + n as u32) && r[0] == 0x7000 && r[1] == address;
            let flags = t.core(0).cpsr.load(Relaxed) & 0xF000_0000 == C | V;
            let there = s.reason == stop::FAULT && s.arg == to && r[15] == CODE + at && r[13] == stack;
            (whole && flags && there, s.via_stub)
        };
        let ok = faults(self, 0xC80, NOWHERE + 0x10, STACK, NOWHERE + 0x10) == (true, true);
        self.check(ok, "made by the runner: handed over");
        let ok = faults(self, 0x900, NOWHERE + 0x10, STACK, NOWHERE + 0x10) == (true, false);
        self.check(ok, "the instruction in front of the stub: at its own place");
        let ok = faults(self, 0x900, DATA, 0x0060_0000, 0x005F_FFFC) == (true, false);
        self.check(ok, "no stack for the stub's first word");
        let ok = faults(self, 0x900, DATA, DATA + 4, DATA - 4) == (true, false);
        self.check(ok, "nor for its second");
        self.host.unmap(NOWHERE, 0x1000);
    }

    fn conditional_breakpoint(&mut self) {
        println!("a breakpoint with a condition:");
        let start = |t: &Self, r0: u32| {
            begin(t.core(0), CODE + 0xA00, 0, 0);
            set(t.core(0), &[(0, r0), (5, 0)]);
        };
        for round in 0..3 {
            start(self, 1);
            let ok = self.calls(0x15) && regs(self.core(0))[5] == 1;
            self.check(
                ok,
                if round == 0 { "left out where the condition does not hold" } else { "and again, without a trap" },
            );
        }
        start(self, 5);
        let s = self.go();
        let r = regs(self.core(0));
        let ok = s.reason == stop::UNDEFINED && s.arg == 0x8120_0A76 && r[15] == CODE + 0xA04 && r[5] == 0;
        self.check(ok, "taken where it holds, at its own address");
    }

    fn fpscr_writes(&mut self) {
        println!("writes of the floating-point status register, with and without short vectors:");
        let ignored = self.host.control().features.load(Relaxed) & feature::FPSCR_LEN_IGNORED != 0;
        println!("  the host {} the short-vector fields", if ignored { "leaves out" } else { "keeps" });
        // The code page also where no branch reaches the stubs from
        self.host.map(FAR, 0, 0x1000, false);
        let named = |page: u32| {
            [(0xB04, 0xEEE1_2A10), (0xB40, 0xEEE1_0A10), (0xB84, 0x1EE1_2A10)]
                .map(|(at, word)| [op::REPLACE, page + at, word, 0, op_flag::FPSCR_WRITE])
        };
        let ok = self.host.change(&named(CODE)) && self.host.change(&named(FAR));
        let sites = self.host.control().fpscr_sites.load(Relaxed);
        self.check(ok && sites == 6, "each write that is named has something in its place");
        for page in [CODE, FAR] {
            println!("  {}", if page == CODE { "through stubs:" } else { "through a trap:" });
            let start = |t: &Self, at: u32, r0: u32, r2: u32| {
                begin(t.core(0), page + at, 0, 0);
                t.core(0).fpscr.store(0, Relaxed);
                set(t.core(0), &[(0, r0), (2, r2), (3, u32::MAX), (5, 0)]);
            };
            for _ in 0..2 {
                start(self, 0xB00, 5, 0x0300_0000);
                let ok = self.calls(0x16);
                self.check(ok, "the write is made, the program goes on");
                let r = regs(self.core(0));
                self.check(r[3] & 0x0337_0000 == 0x0300_0000, "the register holds what was written");
                self.check(r[0] == 5 && r[2] == 0x0300_0000 && r[5] == 1, "r0, the value and the flags are kept");
            }
            let stopped = |t: &mut Self, word: u32, at: u32| {
                let s = t.go();
                let there = regs(t.core(0))[15] == page + at;
                s.reason == stop::VECTOR_MODE && s.arg == word && there && s.fpscr & 0x0337_0000 == 0
            };
            start(self, 0xB00, 5, 0x0303_0000);
            let ok = stopped(self, 0xEEE1_2A10, 0xB04);
            self.check(ok, "a write that asks for short vectors stops the program in front of it");
            let r = regs(self.core(0));
            let equal = self.core(0).cpsr.load(Relaxed) & Z != 0;
            self.check(r[0] == 5 && r[2] == 0x0303_0000 && r[5] == 0 && equal, "registers and flags as they were");
            start(self, 0xB40, 0x0100_0000, 0);
            let ok = self.calls(0x17);
            let r = regs(self.core(0));
            let ok = ok && r[0] == 0x0100_0000 && r[3] & 0x0337_0000 == 0x0100_0000;
            self.check(ok, "the value in r0: written and kept");
            start(self, 0xB40, 0x0001_0000, 0);
            let ok = stopped(self, 0xEEE1_0A10, 0xB40) && regs(self.core(0))[0] == 0x0001_0000;
            self.check(ok, "the value in r0 with short vectors: stopped, r0 as it was");
            start(self, 0xB80, 1, 0x0003_0000);
            let ok = self.calls(0x18) && regs(self.core(0))[3] & 0x0337_0000 == 0;
            self.check(ok, "a write whose condition does not hold is none");
            start(self, 0xB80, 2, 0x0003_0000);
            let ok = stopped(self, 0x1EE1_2A10, 0xB84);
            self.check(ok, "and where it holds it stops as the others");
        }
        self.check(self.mem.read::<u32>(0xB04) == 0xEEE1_2A10, "the emulator's memory still has the program's word");
        self.core(0).fpscr.store(0, Relaxed);
    }

    fn waiting(&mut self) {
        println!("a run after the runner slept:");
        begin(self.core(0), CODE + 0x400, 0, 0);
        let asleep = |t: &Self| t.host.control().hand.runner_waiting.load(SeqCst) != 0;
        self.host.control().rest_rounds.store(1000, Relaxed);
        self.calls(0x10);
        let until = Instant::now() + Duration::from_secs(5);
        while !asleep(self) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        let ok = asleep(self) && self.calls(0x10);
        self.check(ok, "it sleeps once its rest is over, and wakes for the next");
        self.host.control().rest_rounds.store(u32::MAX, Relaxed);
        self.calls(0x10);
        let rests = self.host.control().hand.rests_done.load(Relaxed);
        std::thread::sleep(Duration::from_millis(10));
        self.calls(0x10);
        // (counted when the next run comes; the kernel's events are 100 us apart)
        let rests = self.host.control().hand.rests_done.load(Relaxed).wrapping_sub(rests);
        println!("  at rest it waited for an event {rests} times in 10 ms");
        if self.host.patience == 1 {
            // (QEMU's processors go on at once)
            self.check((1..2000).contains(&rests), "its rest waits");
        }
        self.host.control().nap_us.store(50_000, Relaxed);
        self.host.control().nap_seq.fetch_add(1, SeqCst);
        std::thread::sleep(Duration::from_millis(20));
        let ok = asleep(self) && self.calls(0x10);
        self.check(ok, "and while the emulator says it waits itself, a command ends that too");
        self.host.control().rest_rounds.store(200, Relaxed);
    }

    /// The stubs of calls grow up and those of status register writes down, in the same room.
    fn no_room_for_stubs(&mut self) {
        println!("more calls and status register writes than there is room for stubs:");
        const WRITES: u32 = 12_000;
        const CALLS: u32 = 2_300;
        const AT: u32 = 0x40000;
        const PAGE: u32 = 0x0080_0000;
        const CALLS_AT: u32 = 0x10000;
        for n in 0..WRITES {
            self.mem.write(AT + 4 * n, 0xEEE1_2A10u32); // vmsr fpscr, r2
        }
        self.mem.put(AT + 4 * WRITES, &[0xEEF1_3A10, 0xEF00_001D]); // vmrs r3, fpscr; svc 0x1D
        for n in 0..CALLS {
            self.mem.write(AT + CALLS_AT + 4 * n, 0xEF00_1000 | n);
        }
        let mut ok = self.host.map(PAGE, AT, 0x20000, false);
        let named: Vec<_> =
            (0..WRITES).map(|n| [op::REPLACE, PAGE + 4 * n, 0xEEE1_2A10, 0, op_flag::FPSCR_WRITE]).collect();
        for ops in named.chunks(MAX_OPS) {
            ok &= self.host.change(ops);
        }
        self.check(ok, "the writes are named to the runner");
        for round in ["by their signals", "through stubs as far as there are any"] {
            begin(self.core(0), PAGE + CALLS_AT, 0x1000, Z);
            let (mut ok, mut through) = (true, 0);
            for n in 0..CALLS {
                let s = self.go();
                ok &= s.reason == stop::SVC && s.arg == 0x1000 | n && kept(self.core(0), 0x1000, Z, &[]);
                through += u32::from(s.via_stub);
            }
            println!("  {through} of {CALLS} calls came through a stub");
            self.check(ok, round);
        }
        begin(self.core(0), PAGE, 0x1000, Z);
        set(self.core(0), &[(2, 0x0300_0000)]);
        let ok = self.calls(0x1D) && kept(self.core(0), 0x1000, Z, &[2, 3]);
        let ok = ok && regs(self.core(0))[3] & 0x0337_0000 == 0x0300_0000;
        self.check(ok, "every write still goes through its own");
        self.core(0).fpscr.store(0, Relaxed);
        self.host.unmap(PAGE, 0x20000);
    }

    fn ends(&mut self, path: &str) {
        println!("unmap and run into it, and nothing at all:");
        self.host.unmap(DATA, 0x1000);
        begin(self.core(0), CODE + 0x10, 0, 0);
        let s = self.go();
        self.check(s.reason == stop::FAULT && s.arg == DATA, "store into the unmapped page");
        self.host.change(&[[op::RESET, 0, 0, 0, 0]]);
        begin(self.core(0), CODE, 0, 0);
        let s = self.go();
        self.check(s.reason == stop::FAULT && s.arg == CODE, "no code after a reset");
        self.host.map(CODE, 0, 0x1000, false);
        let ok = self.calls(0x32);
        self.check(ok, "and there again once it is mapped");
        let made = self.host.change(&[[99, 0, 0, 0, 0]]);
        self.check(!made, "a change that is none is counted as failed");

        println!("a host call from the runner's own code (last: it ends the runner):");
        // The program runs as the host's own instructions, so it can jump into the runner's code with registers of
        // its choice, and that code has the instruction for a call to the host's kernel. Made from there, only the
        // runner's own calls go through: any other ends the runner, and nothing was called.
        let call = runners_call(path);
        self.check(call.is_some(), "the runner's code has the instruction");
        begin(self.core(0), CODE + 0xC00, 0, 0);
        set(self.core(0), &[(4, call.unwrap_or(0))]);
        let s = self.go();
        self.check(s.dead, "the runner ends at a call that is not its own");
        println!("  its last words: {}", self.host.message());
        self.check(self.host.message().contains("does not make, 0x00000014"), "and says which call it was");
    }
}

fn settings(control: &Control) {
    control.backing_size.store(SIZE as u32, Relaxed);
    control.watch_us.store(20, Relaxed);
    control.rest_rounds.store(200, Relaxed);
    let watch = &control.watch;
    watch.guard_offset.store(GUARD, Relaxed);
    watch.guard_pages.store(FCRAM_PAGES, Relaxed);
    watch.edge_offset.store(EDGES, Relaxed);
    watch.fcram_pages.store(FCRAM_PAGES, Relaxed);
    watch.new_linear_address.store(0x0040_0000, Relaxed);
    watch.new_linear_pages.store(FCRAM_PAGES, Relaxed);
}

pub fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    let Some(path) = arguments.next() else {
        println!("nce_selftest RUNNER [PATIENCE]");
        return ExitCode::from(2);
    };
    let patience = arguments.next().and_then(|n| n.parse().ok()).unwrap_or(1);
    let mem = Shared::new(SIZE);
    write_code(&mem);
    let start = Instant::now();
    let host = match Host::start(&path, &mem, settings) {
        Ok(host) => host,
        Err(error) => {
            println!("start: {error}");
            return ExitCode::FAILURE;
        }
    };
    println!("runner ready in {:?}, features {:X}", start.elapsed(), host.control().features.load(Relaxed));
    let mut t = Test { host, mem, failures: 0 };
    t.host.patience = patience;
    let ok = t.host.map(CODE, 0, 0x1000, false) && t.host.map(DATA, 0x1000, 0x1000, true);
    t.check(ok, "maps");
    t.first_steps();
    t.calls_through_stubs();
    t.answers();
    t.replaced_words();
    t.watched_stores();
    t.accesses_not_shown();
    t.site_given_back();
    t.faults_in_stubs();
    t.every_access();
    t.conditional_breakpoint();
    t.fpscr_writes();
    t.waiting();
    t.no_room_for_stubs();
    t.ends(&path);

    println!("other ends of a runner:");
    let error = Host::start(&path, &t.mem, |control| control.version.store(1, Relaxed)).err();
    t.check(error.is_some_and(|e| e.contains("speaks another version 0x00000001")), "another version is refused");
    let mut host = Host::start(&path, &t.mem, settings).unwrap();
    host.patience = patience;
    host.change(&[[op::QUIT, 0, 0, 0, 0]]);
    t.check(host.end().code() == Some(0), "it ends when it is told to");
    let mut host = Host::start(&path, &t.mem, settings).unwrap();
    host.patience = patience;
    host.kill();
    t.check(host.run(0, 5, Answers::default()).dead, "a run of a runner that died is noticed");

    println!("{} ({} failed)", if t.failures == 0 { "ALL OK" } else { "FAILED" }, t.failures);
    ExitCode::from(u8::from(t.failures != 0))
}
