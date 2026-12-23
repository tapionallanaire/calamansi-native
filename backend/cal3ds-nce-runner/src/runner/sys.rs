// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner.c. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: the kernel and the processor, without a library.

use super::nr;
use crate::shared::{Control, runner_state};
use core::arch::asm;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering::*};

/// # Safety
/// Whatever the call does to memory is the caller's to answer for.
#[inline]
pub unsafe fn call(number: u32, arguments: [u32; 6]) -> u32 {
    let [a, b, c, d, e, f] = arguments;
    let result;
    // (r7 in the operands only compiles in ARM state, where it is no frame pointer: this program is not
    // to be built as Thumb code, see build_runner.py)
    unsafe {
        asm!("svc #0", inlateout("r0") a => result, in("r1") b, in("r2") c, in("r3") d, in("r4") e,
            in("r5") f, in("r7") number, options(nostack));
    }
    result
}

/// A result of [`call`] that is an error, as its number
pub fn error(result: u32) -> Option<u32> {
    (result >= 0xFFFF_F000).then(|| result.wrapping_neg())
}

pub fn exit_group(code: u32) -> ! {
    loop {
        unsafe { call(nr::EXIT_GROUP, [code, 0, 0, 0, 0, 0]) };
    }
}

/// The parent's process id; 1 once the emulator is gone
pub fn getppid() -> u32 {
    unsafe { call(nr::GETPPID, [0; 6]) }
}

pub fn futex_wake(word: &AtomicU32) {
    unsafe { call(nr::FUTEX, [word.as_ptr() as u32, nr::FUTEX_WAKE, 0x7FFF_FFFF, 0, 0, 0]) };
}

/// Sleeps while the word is `expected`, `us` microseconds at the most if given.
pub fn futex_wait(word: &AtomicU32, expected: u32, us: Option<u32>) {
    let time = us.map(|us| [us / 1_000_000, us % 1_000_000 * 1000]);
    let time = time.as_ref().map_or(0, |time| time.as_ptr() as u32);
    unsafe { call(nr::FUTEX, [word.as_ptr() as u32, nr::FUTEX_WAIT, expected, time, 0, 0]) };
}

/// # Safety
/// As for any mapping: with `MAP_FIXED`, nothing of the runner's own may be there. `offset` counts pages.
pub unsafe fn mmap(address: u32, length: u32, protection: u32, flags: u32, fd: u32, offset: u32) -> Result<u32, u32> {
    let result = unsafe { call(nr::MMAP2, [address, length, protection, flags, fd, offset]) };
    error(result).map_or(Ok(result), Err)
}

/// Memory of no file has this for a descriptor
pub const NO_FILE: u32 = u32::MAX;

/// # Safety
/// The range is the program's or the runner's stubs.
pub unsafe fn mprotect(address: u32, length: u32, protection: u32) {
    unsafe { call(nr::MPROTECT, [address, length, protection, 0, 0, 0]) };
}

/// # Safety
/// Nothing uses the range any more.
pub unsafe fn munmap(address: u32, length: u32) {
    unsafe { call(nr::MUNMAP, [address, length, 0, 0, 0, 0]) };
}

/// The instructions from `from` to `to` were written.
pub fn cache_flush(from: u32, to: u32) {
    unsafe { call(nr::ARM_CACHEFLUSH, [from, to, 0, 0, 0, 0]) };
}

/// The thread register a program can only read (nothing of the runner uses it)
pub fn set_tls(value: u32) {
    unsafe { call(nr::ARM_SET_TLS, [value, 0, 0, 0, 0, 0]) };
}

/// The calling thread on the processors of `mask`, unless that is 0
pub fn set_affinity(mask: u32) {
    if mask != 0 {
        let mask = [mask, 0];
        unsafe { call(nr::SCHED_SETAFFINITY, [0, size_of_val(&mask) as u32, mask.as_ptr() as u32, 0, 0, 0]) };
    }
}

/// The other thread register, which the program may write
pub fn set_urw(value: u32) {
    unsafe { asm!("mcr p15, 0, {}, c13, c0, 2", in(reg) value, options(nomem, nostack, preserves_flags)) };
}

pub fn urw() -> u32 {
    let value;
    unsafe { asm!("mrc p15, 0, {}, c13, c0, 2", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// The host's counter of the generic timer, readable from user mode on Android's kernels
pub fn counter() -> u64 {
    let (low, high): (u32, u32);
    unsafe { asm!("mrrc p15, 1, {}, {}, c14", out(reg) low, out(reg) high, options(nostack, preserves_flags)) };
    u64::from(high) << 32 | u64::from(low)
}

pub fn counter_frequency() -> u32 {
    let value;
    unsafe { asm!("mrc p15, 0, {}, c14, c0, 0", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

pub fn relax() {
    unsafe { asm!("yield", options(nostack, preserves_flags)) };
}

/// The word, read so that the processor's exclusive monitor watches its line: a wait for an event after it
/// ends when another processor writes there, or at the latest at the next tick of the kernel's event stream
/// (every 100 us on arm64 kernels).
pub fn load_watched(word: &AtomicU32) -> u32 {
    let value;
    unsafe { asm!("ldrex {}, [{}]", out(reg) value, in(reg) word.as_ptr(), options(nostack, preserves_flags)) };
    value
}

pub fn wait_for_event() {
    unsafe { asm!("wfe", options(nostack, preserves_flags)) };
}

/// Ends what [`load_watched`] began
pub fn clear_watch() {
    unsafe { asm!("clrex", options(nostack, preserves_flags)) };
}

pub fn stack_pointer() -> u32 {
    let value;
    unsafe { asm!("mov {}, sp", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

static CONTROL: AtomicPtr<Control> = AtomicPtr::new(core::ptr::null_mut());

/// # Safety
/// `at` stays mapped, zeroed or written by the emulator, for as long as the runner is there.
pub unsafe fn set_control(at: *mut Control) {
    CONTROL.store(at, Relaxed);
}

/// The memory shared with the emulator (there from the start on, `start::main`)
pub fn control() -> &'static Control {
    unsafe { &*CONTROL.load(Relaxed) }
}

/// A 64-bit word of the memory shared with the emulator, of which one side at a time has it: two plain loads, where one
/// that cannot be torn takes an exclusive pair here.
pub fn long(at: &AtomicU64) -> u64 {
    let [low, high] = halves(at);
    u64::from(high.load(Relaxed)) << 32 | u64::from(low.load(Relaxed))
}

/// The same for a store
pub fn set_long(at: &AtomicU64, value: u64) {
    let [low, high] = halves(at);
    low.store(value as u32, Relaxed);
    high.store((value >> 32) as u32, Relaxed);
}

pub fn halves(at: &AtomicU64) -> &[AtomicU32; 2] {
    unsafe { &*at.as_ptr().cast() }
}

/// Adds to a count that only the calling thread writes.
pub fn count(at: &AtomicU32, more: u32) {
    at.store(at.load(Relaxed).wrapping_add(more), Relaxed);
}

/// Gives up: says why in the control block for the emulator, and on the log channel.
#[cold]
pub fn fail(why: &str, value: u32) -> ! {
    if !CONTROL.load(Relaxed).is_null() {
        let control = control();
        let digit = |i: u32| b"0123456789ABCDEF"[(value >> (28 - 4 * i)) as usize & 15];
        let text = why.bytes().chain(*b" 0x").chain((0..8).map(digit));
        // (the last byte stays 0)
        let (last, room) = control.message.split_last().unwrap();
        for (to, byte) in room.iter().zip(text.chain([0])) {
            to.store(byte, Relaxed);
        }
        last.store(0, Relaxed);
        control.runner_state.store(runner_state::FAILED, SeqCst);
        futex_wake(&control.runner_state);
        // Whoever waits for a run to end sees the runner gone
        futex_wake(&control.hand.status);
    }
    unsafe { call(nr::WRITE, [2, why.as_ptr() as u32, why.len() as u32, 0, 0, 0]) };
    exit_group(1)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    fail("nce: the runner's own mistake at line", info.location().map_or(0, |at| at.line()))
}
