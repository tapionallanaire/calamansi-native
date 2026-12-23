// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-host`: a stand-in for the runner, for hosts that do not run 32-bit code. The test program itself is
//! started as one, and keeps the rules of [`shared`](crate::nce_host::shared) with an interpreter of a few instructions.
//!
//! What it does for a test, besides: with three cores it ends with code 9 at the start, with four it says why.

use crate::nce_host::shared::*;
use memmap2::MmapOptions;
use std::collections::HashMap;
use std::fs::File;
use std::mem::ManuallyDrop;
use std::os::fd::FromRawFd;
use std::ptr::null;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering::{Acquire, Relaxed, SeqCst};

/// This call ends the runner.
pub const SVC_CRASH: u32 = 0xEE;

/// Before `main`, where a test program would run its tests.
#[used]
#[unsafe(link_section = ".init_array")]
static BEFORE_MAIN: extern "C" fn() = {
    extern "C" fn look() {
        // SAFETY: asks about a number. The file, if it is there, stays open as long as the process.
        let shared = unsafe {
            let mut status = std::mem::zeroed::<libc::stat>();
            let found = libc::fstat(FD_CONTROL, &mut status) == 0 && status.st_size as usize == CONTROL_SIZE;
            found.then(|| ManuallyDrop::new(File::from_raw_fd(FD_CONTROL)))
        };
        if let Some(file) = shared {
            run(&file);
        }
    }
    look
};

fn run(control: &File) -> ! {
    // SAFETY: the memory is that large, and never unmapped.
    let control = MmapOptions::new().len(CONTROL_SIZE).map_raw(control).unwrap();
    let ctl: &Control = unsafe { &*ManuallyDrop::new(control).as_ptr().cast() };
    assert_eq!((ctl.magic.load(Relaxed), ctl.version.load(Relaxed)), (MAGIC, VERSION));
    match ctl.num_cores.load(Relaxed) {
        3 => std::process::exit(9),
        4 => {
            b"nce: no".iter().zip(&ctl.message).for_each(|(byte, to)| to.store(*byte, Relaxed));
            ctl.runner_state.store(runner_state::FAILED, SeqCst);
            wake(&ctl.runner_state);
            std::process::exit(1);
        }
        _ => {}
    }
    let backing = ManuallyDrop::new(unsafe { File::from_raw_fd(FD_BACKING) });
    let backing = MmapOptions::new().len(ctl.backing_size.load(Relaxed) as usize).map_raw(&*backing).unwrap();
    // SAFETY: numbers. The signal would end this process; what it says is in `preempt_command` too.
    unsafe {
        libc::signal(libc::SIGUSR2, libc::SIG_IGN);
        ctl.hand.thread_id.store(libc::gettid() as u32, SeqCst);
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
    }
    let frequency: u64;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        std::arch::asm!("mrs {}, cntfrq_el0", out(reg) frequency)
    };
    #[cfg(not(target_arch = "aarch64"))]
    {
        frequency = 1_000_000_000;
    }
    ctl.counter_frequency.store(frequency as u32, Relaxed);
    // 2 GHz.
    ctl.hand.speed_q8.store((2e9 * 256.0 / frequency as f64) as u32, Relaxed);
    ctl.runner_state.store(runner_state::READY, SeqCst);
    wake(&ctl.runner_state);

    let mut runner = Runner {
        ctl,
        backing: backing.as_mut_ptr(),
        pages: HashMap::new(),
        copies: HashMap::new(),
        patches: HashMap::new(),
    };
    loop {
        runner.serve();
        let command = ctl.hand.command.load(Acquire);
        if command != ctl.hand.status.load(Relaxed) {
            runner.execute(command);
            ctl.hand.status.store(command, SeqCst);
        }
        std::thread::yield_now();
    }
}

fn wake(word: &AtomicU32) {
    // SAFETY: the word is there.
    unsafe { libc::syscall(libc::SYS_futex, word.as_ptr(), libc::FUTEX_WAKE, i32::MAX, null::<u8>(), null::<u8>(), 0) };
}

struct Runner {
    ctl: &'static Control,
    backing: *mut u8,
    /// Place in the backing, and whether it is writable.
    pages: HashMap<u32, (u32, bool)>,
    /// Pages it made its own, as the real one does with those it puts a word into: what the emulator writes there is not
    /// seen until it says so.
    copies: HashMap<u32, Vec<u32>>,
    /// The word there, and what stands in its place: nothing for a write of the FPSCR.
    patches: HashMap<u32, (u32, Option<u32>)>,
}

impl Runner {
    /// Changes of the address space.
    fn serve(&mut self) {
        let ctl = self.ctl;
        let request = ctl.ops_request.load(Acquire);
        if request == ctl.ops_done.load(Relaxed) {
            return;
        }
        for op in &ctl.ops[..ctl.ops_count.load(Relaxed) as usize] {
            let (address, length) = (op.address.load(Relaxed), op.length.load(Relaxed));
            let (offset, flags) = (op.backing_offset.load(Relaxed), op.flags.load(Relaxed));
            let pages = address / PAGE..address.saturating_add(length).div_ceil(PAGE);
            match op.kind.load(Relaxed) {
                op::MAP | op::UNMAP | op::INVALIDATE => self.copies.retain(|page, _| !pages.contains(page)),
                op::RESET => self.copies.clear(),
                _ => {}
            }
            match op.kind.load(Relaxed) {
                op::MAP if offset % PAGE != 0 => _ = ctl.ops_failed.fetch_add(1, Relaxed),
                op::MAP => {
                    let places = pages.zip((offset..).step_by(PAGE as usize));
                    self.pages.extend(places.map(|(page, at)| (page, (at, flags & op_flag::WRITABLE != 0))));
                }
                op::UNMAP => pages.for_each(|page| _ = self.pages.remove(&page)),
                op::INVALIDATE => self.patches.retain(|address, _| !pages.contains(&(address / PAGE))),
                op::RESET => self.pages.clear(),
                op::REPLACE => {
                    let is_fpscr = flags & op_flag::FPSCR_WRITE != 0;
                    self.make_own(address / PAGE);
                    self.patches.insert(address, (length, (!is_fpscr).then_some(offset)));
                    if is_fpscr { &ctl.fpscr_sites } else { &ctl.words_replaced }.fetch_add(1, Relaxed);
                }
                kind => panic!("operation {kind}"),
            }
        }
        ctl.ops_done.store(request, SeqCst);
        wake(&ctl.ops_done);
    }

    fn word(&self, address: u32, writes: bool) -> Option<&'static AtomicU32> {
        let (at, writable) = *self.pages.get(&(address / PAGE))?;
        let at = (at + address % PAGE) as usize;
        // SAFETY: in the backing, which stays.
        (writable || !writes).then(|| unsafe { AtomicU32::from_ptr(self.backing.add(at).cast()) })
    }

    fn make_own(&mut self, page: u32) {
        let words = (0..PAGE).step_by(4).map(|at| Some(self.word(page * PAGE + at, false)?.load(Relaxed)));
        if !self.copies.contains_key(&page)
            && let Some(words) = words.collect()
        {
            self.copies.insert(page, words);
        }
    }

    fn execute(&mut self, command: u32) {
        let hand = &self.ctl.hand;
        let core = &self.ctl.cores[hand.core.load(Relaxed) as usize];
        hand.entered_at.store(hand.clock.load(Relaxed), Relaxed);
        let reg = |n: u32| &core.regs[(n & 0xF) as usize];
        let pc = reg(15);
        let (reason, arg, arg2) = loop {
            self.serve();
            if hand.preempt_command.load(Acquire) == command {
                break (stop::PREEMPT, 0, 0);
            }
            let at = pc.load(Relaxed);
            let Some(word) = self.word(at, false) else { break (stop::FAULT, at, 0) };
            let mut word = match self.copies.get(&(at / PAGE)) {
                Some(copy) => copy[(at % PAGE / 4) as usize],
                None => word.load(Relaxed),
            };
            if let Some((_, patch)) = self.patches.get(&at).filter(|(was, _)| *was == word) {
                match patch {
                    Some(like) => word = *like,
                    None if reg(word >> 12).load(Relaxed) & FPSCR_VECTOR_BITS != 0 => {
                        break (stop::VECTOR_MODE, word, 0);
                    }
                    None => {}
                }
            }
            let next = at.wrapping_add(4);
            match word {
                // svc
                _ if word >> 24 == 0xEF => {
                    pc.store(next, Relaxed);
                    self.make_own(at / PAGE);
                    let number = word & 0xFF_FFFF;
                    if number == SVC_CRASH {
                        std::process::exit(7);
                    }
                    // What answers there are, for the test to look at.
                    if number == 0x37
                        && reg(1).load(Relaxed) == 0xFFFF_8000
                        && hand.current_thread_id.load(Relaxed) != 0
                    {
                        reg(0).store(0, Relaxed);
                        reg(1).store(hand.current_thread_id.load(Relaxed), Relaxed);
                        core.answered_cycles.fetch_add(827, Relaxed);
                        continue;
                    }
                    break (stop::SVC, number, 0);
                }
                // b
                _ if word >> 24 == 0xEA => {
                    let offset = ((word << 8) as i32 >> 6) as u32;
                    pc.store(at.wrapping_add(8).wrapping_add(offset), Relaxed);
                    continue;
                }
                // mov rd, #imm8
                _ if word >> 16 == 0xE3A0 && word & 0xF00 == 0 => reg(word >> 12).store(word & 0xFF, Relaxed),
                // add rd, rn, #imm8
                _ if word >> 20 == 0xE28 && word & 0xF00 == 0 => {
                    reg(word >> 12).store(reg(word >> 16).load(Relaxed).wrapping_add(word & 0xFF), Relaxed);
                }
                // ldr rd, [rn] and str rd, [rn]
                _ if word >> 20 & 0xFFE == 0xE58 && word & 0xFFF == 0 => {
                    let (address, load) = (reg(word >> 16).load(Relaxed), word & 1 << 20 != 0);
                    let Some(memory) = self.word(address, !load) else { break (stop::FAULT, address, 0) };
                    if load {
                        reg(word >> 12).store(memory.load(Acquire), Relaxed);
                    } else {
                        self.copies.remove(&(address / PAGE));
                        memory.store(reg(word >> 12).load(Relaxed), Relaxed);
                    }
                }
                // vmsr fpscr, rt: the host leaves out what asks for short vectors
                _ if word & 0xFFFF_0FFF == 0xEEE1_0A10 => {
                    core.fpscr.store(reg(word >> 12).load(Relaxed) & !FPSCR_VECTOR_BITS, Relaxed);
                }
                // The barrier the emulator puts in, counted in a register that no test has another use for.
                0xF57F_F05F => _ = reg(12).fetch_add(1, Relaxed),
                _ => break (stop::UNDEFINED, word, libc::SIGILL as u32),
            }
            pc.store(next, Relaxed);
        };
        hand.stopped_in_stub.store((reason == stop::SVC).into(), Relaxed);
        hand.stop_reason.store(reason, Relaxed);
        hand.stop_arg.store(arg, Relaxed);
        hand.stop_arg2.store(arg2, Relaxed);
        hand.stop_fpscr.store(core.fpscr.load(Relaxed), Relaxed);
    }
}
