// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner.c. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: numbers of the ARM EABI system calls, and of what is passed to them.
#![allow(dead_code)]

pub const RESTART_SYSCALL: u32 = 0;
pub const WRITE: u32 = 4;
pub const CLOSE: u32 = 6;
pub const GETPID: u32 = 20;
pub const GETPPID: u32 = 64;
pub const GETRUSAGE: u32 = 77;
pub const MUNMAP: u32 = 91;
pub const SETPRIORITY: u32 = 97;
pub const MPROTECT: u32 = 125;
pub const MREMAP: u32 = 163;
pub const PRCTL: u32 = 172;
pub const RT_SIGRETURN: u32 = 173;
pub const RT_SIGACTION: u32 = 174;
pub const RT_SIGPROCMASK: u32 = 175;
pub const SIGALTSTACK: u32 = 186;
pub const MMAP2: u32 = 192;
pub const GETTID: u32 = 224;
pub const FUTEX: u32 = 240;
pub const SCHED_SETAFFINITY: u32 = 241;
pub const EXIT_GROUP: u32 = 248;
pub const TGKILL: u32 = 268;
pub const ARM_CACHEFLUSH: u32 = 0x0F_0002;
pub const ARM_SET_TLS: u32 = 0x0F_0005;

pub const PROT_NONE: u32 = 0;
pub const PROT_READ: u32 = 1;
pub const PROT_WRITE: u32 = 2;
pub const PROT_EXEC: u32 = 4;
pub const MAP_SHARED: u32 = 0x01;
pub const MAP_PRIVATE: u32 = 0x02;
pub const MAP_FIXED: u32 = 0x10;
pub const MAP_ANONYMOUS: u32 = 0x20;
pub const MAP_NORESERVE: u32 = 0x4000;
pub const MAP_FIXED_NOREPLACE: u32 = 0x10_0000;
pub const MREMAP_MAYMOVE: u32 = 1;
pub const MREMAP_FIXED: u32 = 2;

pub const FUTEX_WAIT: u32 = 0;
pub const FUTEX_WAKE: u32 = 1;
pub const RUSAGE_THREAD: u32 = 1;
pub const PRIO_PROCESS: u32 = 0;

pub const CLONE_VM: u32 = 0x0000_0100;
pub const CLONE_FS: u32 = 0x0000_0200;
pub const CLONE_FILES: u32 = 0x0000_0400;
pub const CLONE_SIGHAND: u32 = 0x0000_0800;
pub const CLONE_THREAD: u32 = 0x0001_0000;
pub const CLONE_SYSVSEM: u32 = 0x0004_0000;

pub const SIGILL: u32 = 4;
pub const SIGTRAP: u32 = 5;
pub const SIGBUS: u32 = 7;
pub const SIGFPE: u32 = 8;
pub const SIGKILL: u32 = 9;
pub const SIGUSR1: u32 = 10;
pub const SIGSEGV: u32 = 11;
pub const SIGUSR2: u32 = 12;
pub const SIGSYS: u32 = 31;

pub const SA_SIGINFO: u32 = 0x0000_0004;
pub const SA_RESTORER: u32 = 0x0400_0000;
pub const SA_ONSTACK: u32 = 0x0800_0000;
pub const SIG_SETMASK: u32 = 2;

pub const PR_SET_PDEATHSIG: u32 = 1;
pub const PR_SET_NAME: u32 = 15;
pub const PR_SET_SECCOMP: u32 = 22;
pub const PR_SET_NO_NEW_PRIVS: u32 = 38;
pub const SECCOMP_MODE_FILTER: u32 = 2;
