// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner_asm.S. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: the runner's entry, its return from signal handlers, the start of its thread, and what
//! has to be exact about registers (`runner_asm.S`).
//!
//! All of it is ARM code. Floating-point registers are used here only, where the program's are saved or
//! meant: the compiler is told not to use them, and the copies it may call for are the ones below.

use super::{run, start};
use crate::shared::Core;
use core::arch::global_asm;
use core::sync::atomic::AtomicU32;

unsafe extern "C" {
    pub fn nce_restorer();
    /// A thread that calls `run::thread_start` with the word at the top of its stack.
    pub fn nce_clone(flags: u32, stack: *mut u32) -> i32;
    pub fn nce_svc_entry();
    /// The 32 double registers as they are
    pub fn nce_vfp_read(out: *mut [u32; 64]);
    /// The 32 double registers from there
    pub fn nce_vfp_write(from: *const [u32; 64]);
    pub fn nce_fpscr_read() -> u32;
    pub fn nce_fpscr_write(value: u32);
    /// Copies, a word at a time while there is one (a word the program stores is stored as one), and
    /// returns 1. A fault between the start and [`nce_try_copy_end`] (the page was taken away meanwhile)
    /// ends it with 0: the handler of the fault puts the program counter at the latter.
    pub fn nce_try_copy(to: *mut u32, from: *const u32, bytes: u32) -> u32;
    pub fn nce_try_copy_end();
}

global_asm!(
    ".syntax unified",
    ".arm",
    ".text",
    ".global _start",
    ".type _start, %function",
    "_start:",
    // The kernel's stack, aligned to eight
    "bic sp, sp, #7",
    "bl {main}",
    "b .",
    ".global nce_restorer",
    ".type nce_restorer, %function",
    "nce_restorer:",
    "mov r7, #173", // rt_sigreturn
    "svc #0",
    ".global nce_clone",
    ".type nce_clone, %function",
    "nce_clone:",
    "push {{r4, r7}}",
    "mov r2, #0",
    "mov r3, #0",
    "mov r4, #0",
    "mov r7, #120", // clone
    "svc #0",
    "cmp r0, #0",
    "beq 1f",
    "pop {{r4, r7}}",
    "bx lr",
    "1:",
    "ldr r0, [sp]",
    "bl {thread_start}",
    "b .",
    main = sym start::main,
    thread_start = sym run::thread_start,
);

// A call through a stub (`sites`). The stub has put the program's r0 below its stack pointer and its r1, r2,
// r3, r12 and lr into FAST_SAVE, whose address is in r0; r1 holds the address of the stub's two words,
// where the call returns to and its number, and behind them the stub's tail, which returns into the program.
// Every other register is the program's.
//
// First, on the thread's own stack and with nothing more saved than the flags, what the runner does itself
// (`run::svc_fast`, which uses no floating-point register): if it did, the answer is in the slot of r0 and in
// FAST_SAVE, and the stub's tail goes back.
//
// Otherwise the registers go into the running core's block, the call is handed over (`run::svc_from_stub`), and
// what that returns is loaded: the floating-point registers and status, the thread register, the flags, and
// last r0-r12 and pc (Thumb by its lowest bit) from RESUME, sp and lr before them.
global_asm!(
    ".syntax unified",
    ".arm",
    ".fpu neon",
    ".text",
    // The program's registers in `Core`
    ".equ NCE_CPSR, 64",
    ".equ NCE_FPSCR, 68",
    ".equ NCE_TPIDR_URW, 76",
    ".equ NCE_VFP, 80",
    // FAST_SAVE: r1, r2, r3, r12, lr, then
    ".equ SAVE_LR, 16",
    ".equ SAVE_FLAGS, 20",
    ".equ SAVE_SP, 24",
    ".equ SAVE_WORDS, 28",
    ".global nce_svc_entry",
    ".type nce_svc_entry, %function",
    "nce_svc_entry:",
    "mrs r2, APSR",
    "str r2, [r0, #SAVE_FLAGS]",
    "str sp, [r0, #SAVE_SP]",
    "str r1, [r0, #SAVE_WORDS]",
    "ldr r3, ={stub_stack}",
    "mov r12, sp",
    "ldr sp, [r3]",
    // (r4-r11 where the runner can read and change them: a store it makes for the program may take its
    // address and its value from them, and write the address back)
    "push {{r4-r11}}",
    "ldr r0, [r1, #4]",
    "mov r1, r12",
    "mov r2, sp",
    "bl {svc_fast}",
    "pop {{r4-r11}}",
    "ldr r3, ={fast_save}",
    "cmp r0, #0",
    "beq 1f",
    // Done: everything as it was, and to the stub's tail (two words behind its words)
    "ldr r2, [r3, #SAVE_FLAGS]",
    "msr APSR_nzcvqg, r2",
    "ldr sp, [r3, #SAVE_SP]",
    "ldr r0, [r3, #SAVE_WORDS]",
    "add r0, r0, #8",
    "ldr lr, [r3, #SAVE_LR]",
    "str r0, [r3, #SAVE_LR]",
    "ldmia r3, {{r1, r2, r3, r12, pc}}",
    "1:",
    "ldr r1, ={stub_core}",
    "ldr r1, [r1]",
    "add r2, r1, #16",
    "stmia r2, {{r4-r11}}",
    "ldmia r3, {{r4-r8}}", // the program's r1, r2, r3, r12, lr
    "ldr r2, [r3, #SAVE_SP]",
    "ldr r0, [r2]",
    "add r2, r2, #4",
    "str r0, [r1]",
    "str r4, [r1, #4]",
    "str r5, [r1, #8]",
    "str r6, [r1, #12]",
    "str r7, [r1, #48]",
    "str r2, [r1, #52]",
    "str r8, [r1, #56]",
    "ldr r0, [r3, #SAVE_WORDS]",
    "ldr r2, [r0]",
    "str r2, [r1, #60]",
    "ldr r4, [r0, #4]",
    "ldr r2, [r3, #SAVE_FLAGS]",
    "str r2, [r1, #NCE_CPSR]",
    "vmrs r2, fpscr",
    "str r2, [r1, #NCE_FPSCR]",
    "mrc p15, 0, r2, c13, c0, 2",
    "str r2, [r1, #NCE_TPIDR_URW]",
    "add r2, r1, #NCE_VFP",
    "vstmia r2!, {{d0-d15}}",
    "vstmia r2, {{d16-d31}}",
    "mov r0, r4",
    "bl {svc_from_stub}",
    "add r2, r0, #NCE_VFP",
    "vldmia r2!, {{d0-d15}}",
    "vldmia r2, {{d16-d31}}",
    "ldr r2, [r0, #NCE_FPSCR]",
    "vmsr fpscr, r2",
    "ldr r2, [r0, #NCE_TPIDR_URW]",
    "mcr p15, 0, r2, c13, c0, 2",
    "ldr r2, [r0, #NCE_CPSR]",
    "msr APSR_nzcvqg, r2",
    "clrex",
    "ldr r0, ={resume}",
    "ldr sp, [r0, #60]",
    "ldr lr, [r0, #56]",
    "ldm r0, {{r0-r12, pc}}",
    ".ltorg",
    ".global nce_vfp_read",
    ".type nce_vfp_read, %function",
    "nce_vfp_read:",
    "vstmia r0!, {{d0-d15}}",
    "vstmia r0, {{d16-d31}}",
    "bx lr",
    ".global nce_vfp_write",
    ".type nce_vfp_write, %function",
    "nce_vfp_write:",
    "vldmia r0!, {{d0-d15}}",
    "vldmia r0, {{d16-d31}}",
    "bx lr",
    ".global nce_fpscr_read",
    ".type nce_fpscr_read, %function",
    "nce_fpscr_read:",
    "vmrs r0, fpscr",
    "bx lr",
    ".global nce_fpscr_write",
    ".type nce_fpscr_write, %function",
    "nce_fpscr_write:",
    "vmsr fpscr, r0",
    "bx lr",
    ".global nce_try_copy",
    ".global nce_try_copy_end",
    ".type nce_try_copy, %function",
    ".type nce_try_copy_end, %function",
    "nce_try_copy:",
    "1:",
    "cmp r2, #4",
    "blo 2f",
    "ldr r3, [r1], #4",
    "str r3, [r0], #4",
    "sub r2, r2, #4",
    "b 1b",
    "2:",
    "cmp r2, #2",
    "blo 3f",
    "ldrh r3, [r1], #2",
    "strh r3, [r0], #2",
    "sub r2, r2, #2",
    "3:",
    "cmp r2, #0",
    "beq 4f",
    "ldrb r3, [r1]",
    "strb r3, [r0]",
    "4:",
    "mov r0, #1",
    "bx lr",
    "nce_try_copy_end:",
    "mov r0, #0",
    "bx lr",
    svc_fast = sym run::svc_fast,
    svc_from_stub = sym run::svc_from_stub,
    stub_stack = sym STUB_STACK,
    stub_core = sym STUB_CORE,
    fast_save = sym FAST_SAVE,
    resume = sym RESUME,
);

// The compiler may call these for copies and clears of structures (its own `__aeabi_` ones come here too). In
// assembly so that they are not compiled into calls of themselves, and touch no floating-point register.
global_asm!(
    ".syntax unified",
    ".arm",
    ".text",
    ".global memcpy",
    ".type memcpy, %function",
    "memcpy:",
    "mov r12, r0",
    "orr r3, r0, r1",
    "tst r3, #3",
    "bne 2f",
    "1:",
    "subs r2, r2, #4",
    "ldrhs r3, [r1], #4",
    "strhs r3, [r12], #4",
    "bhs 1b",
    "add r2, r2, #4",
    "2:",
    "subs r2, r2, #1",
    "ldrbhs r3, [r1], #1",
    "strbhs r3, [r12], #1",
    "bhs 2b",
    "bx lr",
    ".global memmove",
    ".type memmove, %function",
    "memmove:",
    "cmp r0, r1",
    "bls memcpy",
    "1:",
    "subs r2, r2, #1",
    "ldrbhs r3, [r1, r2]",
    "strbhs r3, [r0, r2]",
    "bhs 1b",
    "bx lr",
    ".global memset",
    ".type memset, %function",
    "memset:",
    "mov r12, r0",
    "tst r0, #3",
    "bne 2f",
    "and r1, r1, #0xFF",
    "orr r1, r1, r1, lsl #8",
    "orr r1, r1, r1, lsl #16",
    "1:",
    "subs r2, r2, #4",
    "strhs r1, [r12], #4",
    "bhs 1b",
    "add r2, r2, #4",
    "2:",
    "subs r2, r2, #1",
    "strbhs r1, [r12], #1",
    "bhs 2b",
    "bx lr",
    ".global memcmp",
    ".global bcmp",
    ".type memcmp, %function",
    ".type bcmp, %function",
    "memcmp:",
    "bcmp:",
    "mov r12, r0",
    "mov r0, #0",
    "1:",
    "subs r2, r2, #1",
    "bxlo lr",
    "ldrb r0, [r12], #1",
    "ldrb r3, [r1], #1",
    "subs r0, r0, r3",
    "beq 1b",
    "bx lr",
    // What the tables for unwinding of the compiled `core` and `compiler_builtins` ask for; nothing unwinds here
    ".global __aeabi_unwind_cpp_pr0",
    ".global __aeabi_unwind_cpp_pr1",
    ".global rust_eh_personality",
    "__aeabi_unwind_cpp_pr0:",
    "__aeabi_unwind_cpp_pr1:",
    "rust_eh_personality:",
    "bx lr",
);

const ZERO: AtomicU32 = AtomicU32::new(0);

// Only one core runs at a time, so where the running one is can be global.
/// The core whose program runs now, and its thread's own stack
pub static STUB_CORE: core::sync::atomic::AtomicPtr<Core> = core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());
pub static STUB_STACK: AtomicU32 = ZERO;
/// What nce_svc_entry loads to go on: r0-r12, pc (Thumb in its lowest bit), lr, sp
pub static RESUME: [AtomicU32; 16] = [ZERO; 16];
/// What a stub and nce_svc_entry keep of the program while the runner looks at a call: r1, r2, r3, r12, lr
/// (the stub), the flags, the stack pointer less the word r0 is in, the stub's words
pub static FAST_SAVE: [AtomicU32; 8] = [ZERO; 8];
