// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner.c. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: which system calls the runner's threads may make once programs run.
//!
//! The kernel keeps to it whatever becomes of the runner's memory, and it cannot be taken off again.
//!
//! The emulated program's code is the host's own instructions here, and nothing keeps it out of the
//! runner's: it can jump to them with registers of its choice, write the stubs, and read and write all
//! the runner has. So where a call comes from says little:
//! - one from the emulated address space is turned away to SIGSYS and is the program's supervisor call
//!   (`run::on_signal`);
//! - from anywhere else only what the runner itself calls once it runs programs goes through, by number,
//!   and by its arguments where it could reach further than the runner's own memory, its own threads and
//!   the emulator's memory it was given. None of them opens a file, a socket or another process, so
//!   there is nothing beyond those to get at. Any other call is turned away too, and ends the runner
//!   (`on_signal`): the emulator goes on with its JIT.

use super::nr;
use crate::shared::{FD_BACKING, GUEST_TOP};

/// The kernel's `struct sock_filter`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Insn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

/// The accumulator from the call's data at k
pub const LOAD: u16 = 0x20;
/// Jump if it equals k
pub const JEQ: u16 = 0x15;
/// Jump if it is above k
pub const JGT: u16 = 0x25;
/// The verdict k
pub const RET: u16 = 0x06;

pub const RET_TRAP: u32 = 0x0003_0000;
pub const RET_ALLOW: u32 = 0x7FFF_0000;
pub const AUDIT_ARCH_ARM: u32 = 0x4000_0028;

// What the filter is shown of a call: its number, the kind of program, the address behind its
// instruction, and its arguments (the low words)
const CALL_NUMBER: u32 = 0;
const CALL_ARCH: u32 = 4;
const CALL_ADDRESS: u32 = 8;
const fn call_arg(n: u32) -> u32 {
    16 + 8 * n
}

/// Where a jump goes while the filter is written: the two verdicts at its end. Any other value is how
/// many instructions it skips.
const ALLOW: u8 = 0xFE;
const REFUSE: u8 = 0xFF;

/// Goes through whatever its arguments: the return from a signal's handler, and a call the kernel makes
/// again itself after it stopped the thread in one; the runner's own memory; its own registers and times;
/// and its end.
const ANY: [u32; 11] = [
    nr::RT_SIGRETURN,
    nr::RESTART_SYSCALL,
    nr::MPROTECT,
    nr::MREMAP,
    nr::MUNMAP,
    nr::ARM_CACHEFLUSH,
    nr::ARM_SET_TLS,
    nr::RT_SIGPROCMASK,
    nr::GETPPID,
    nr::GETRUSAGE,
    nr::EXIT_GROUP,
];

pub const LENGTH: usize = 6 + ANY.len() + 3 + 4 + 3 + 3 + 2;

pub fn program(runner_pid: u32) -> [Insn; LENGTH] {
    let mut filter = [Insn { code: 0, jt: 0, jf: 0, k: 0 }; LENGTH];
    let mut n = 0;
    let mut add = |code, jt, jf, k| {
        // (`refuse` and `allow` are the last two)
        let there = |to: u8| match to {
            REFUSE => (LENGTH - 2 - (n + 1)) as u8,
            ALLOW => (LENGTH - 1 - (n + 1)) as u8,
            skip => skip,
        };
        filter[n] = Insn { code, jt: there(jt), jf: there(jf), k };
        n += 1;
    };
    add(LOAD, 0, 0, CALL_ARCH);
    add(JEQ, 0, REFUSE, AUDIT_ARCH_ARM);
    // (the address is behind the instruction: the call at the very end of the emulated address space has
    // GUEST_TOP itself)
    add(LOAD, 0, 0, CALL_ADDRESS);
    add(JGT, 1, 0, GUEST_TOP);
    add(RET, 0, 0, RET_TRAP);
    add(LOAD, 0, 0, CALL_NUMBER);
    for number in ANY {
        add(JEQ, ALLOW, 0, number);
    }
    // A wait for a word or a wake of those who wait (the other operations are not the runner's)
    add(JEQ, 0, 2, nr::FUTEX);
    add(LOAD, 0, 0, call_arg(1));
    add(JGT, REFUSE, ALLOW, nr::FUTEX_WAKE);
    // Memory of no file, or of the emulator's
    add(JEQ, 0, 3, nr::MMAP2);
    add(LOAD, 0, 0, call_arg(4));
    add(JEQ, ALLOW, 0, u32::MAX);
    add(JEQ, ALLOW, REFUSE, FD_BACKING as u32);
    // A signal to one of the runner's own threads
    add(JEQ, 0, 2, nr::TGKILL);
    add(LOAD, 0, 0, call_arg(0));
    add(JEQ, ALLOW, REFUSE, runner_pid);
    // Its last words (`sys::fail`)
    add(JEQ, 0, 2, nr::WRITE);
    add(LOAD, 0, 0, call_arg(0));
    add(JEQ, ALLOW, REFUSE, 2);
    add(RET, 0, 0, RET_TRAP);
    add(RET, 0, 0, RET_ALLOW);
    filter
}
