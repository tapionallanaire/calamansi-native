// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner.c. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: the emulated address space: which pages show what, and the emulator's changes to them.

use super::{nr, sites, sys};
use crate::shared::*;
use core::sync::atomic::{AtomicU32, Ordering::*};

/// Each page of the emulated address space as the emulator mapped it here: whether it is, from which page of
/// the backing, writable or not, and whether the runner made it a copy of its own (to replace words in, see
/// `sites`). An access's stub reads these bits too (`sites::access_prefix`).
pub const MAPPED: u32 = 0x8000_0000;
pub const WRITABLE: u32 = 0x4000_0000;
pub const PRIVATE: u32 = 0x2000_0000;
pub const BACKING_PAGE: u32 = 0x000F_FFFF;

/// An entry for every page of the 32-bit address space, though only the emulated one's are ever set: an
/// access's stub looks its page up by whatever address the program has.
pub static PAGES: [AtomicU32; 0x10_0000] = [const { AtomicU32::new(0) }; 0x10_0000];

/// The page at a page number
pub fn page(number: u32) -> &'static AtomicU32 {
    &PAGES[number as usize & (PAGES.len() - 1)]
}

fn is_mapped(number: u32) -> bool {
    page(number).load(Relaxed) & MAPPED != 0
}

fn mark(address: u32, length: u32, entry: impl Fn(u32) -> u32) {
    let first = address / PAGE;
    for (i, number) in (first..(address + length) / PAGE).enumerate() {
        page(number).store(entry(i as u32), Relaxed);
    }
}

/// Held while the address space changes: by the main thread for the emulator's changes, by the programs' thread
/// while it replaces words of the program's code.
pub struct MapLock(());

static LOCKED: AtomicU32 = AtomicU32::new(0);

impl MapLock {
    pub fn take() -> Self {
        while LOCKED.swap(1, Acquire) != 0 {
            sys::relax();
        }
        Self(())
    }
}

impl Drop for MapLock {
    fn drop(&mut self) {
        LOCKED.store(0, Release);
    }
}

/// The protection of a page that shows the backing
fn protection(writable: bool) -> u32 {
    nr::PROT_READ | nr::PROT_EXEC | if writable { nr::PROT_WRITE } else { 0 }
}

const NOTHING_THERE: u32 = nr::MAP_PRIVATE | nr::MAP_ANONYMOUS | nr::MAP_FIXED | nr::MAP_NORESERVE;

/// Shows the backing's pages again at a page the runner made its own, as the emulator mapped it: what was
/// replaced there is gone, its calls are caught by the filter again.
pub fn unprivatize(_lock: &MapLock, number: u32) {
    let info = page(number).load(Relaxed);
    if info & PRIVATE == 0 {
        return;
    }
    let shown = nr::MAP_SHARED | nr::MAP_FIXED;
    let protection = protection(info & WRITABLE != 0);
    // (an entry with that bit is of the emulated address space)
    let _ = unsafe { sys::mmap(number * PAGE, PAGE, protection, shown, FD_BACKING as u32, info & BACKING_PAGE) };
    page(number).store(info & !PRIVATE, Relaxed);
}

/// Page by page, and only where something is mapped
fn flush_mapped(address: u32, length: u32) {
    let limit = address.wrapping_add(length);
    let end = limit.wrapping_add(PAGE - 1) / PAGE;
    let mut first = address / PAGE;
    while first < end {
        if !is_mapped(first) {
            first += 1;
            continue;
        }
        let behind = (first..end).find(|&n| !is_mapped(n)).unwrap_or(end);
        sys::cache_flush((first * PAGE).max(address), (behind * PAGE).min(limit));
        first = behind;
    }
}

/// Carries out one change of the emulator's. Returns whether it could be.
pub fn apply(lock: &MapLock, op: &Op) -> bool {
    let address = op.address.load(Relaxed);
    let length = op.length.load(Relaxed);
    let backing_offset = op.backing_offset.load(Relaxed);
    let flags = op.flags.load(Relaxed);
    let inside = (GUEST_BOTTOM..GUEST_TOP).contains(&address);
    match op.kind.load(Relaxed) {
        op::MAP => {
            if !inside || length > GUEST_TOP - address {
                return true;
            }
            let writable = flags & op_flag::WRITABLE != 0;
            let shown = nr::MAP_SHARED | nr::MAP_FIXED;
            let made = unsafe {
                sys::mmap(address, length, protection(writable), shown, FD_BACKING as u32, backing_offset / PAGE)
            };
            if made != Ok(address) {
                return false;
            }
            let bits = MAPPED | if writable { WRITABLE } else { 0 };
            mark(address, length, |i| bits | ((backing_offset / PAGE + i) & BACKING_PAGE));
            true
        }
        op::UNMAP => {
            if !inside {
                return true;
            }
            let length = length.min(GUEST_TOP - address);
            let _ = unsafe { sys::mmap(address, length, nr::PROT_NONE, NOTHING_THERE, sys::NO_FILE, 0) };
            mark(address, length, |_| 0);
            true
        }
        op::INVALIDATE => {
            // The emulator changed code (a module loaded, a cheat): pages the runner made its own go back to the
            // backing, which has the change
            let end = address.wrapping_add(length).min(GUEST_TOP);
            for number in address / PAGE..end.div_ceil(PAGE) {
                unprivatize(lock, number);
            }
            flush_mapped(address, length);
            true
        }
        op::RESET => {
            let _ = unsafe {
                sys::mmap(GUEST_BOTTOM, GUEST_TOP - GUEST_BOTTOM, nr::PROT_NONE, NOTHING_THERE, sys::NO_FILE, 0)
            };
            mark(0, GUEST_TOP, |_| 0);
            // (What is known of replaced words stays: each is only put back where the word it replaced still is,
            // and a supervisor call keeps its stub)
            true
        }
        op::REPLACE => {
            // The emulator found an instruction this host only runs by way of its kernel, and what does the same
            // here (in `length` the word that is there, in `backing_offset` the one to run in its place)
            if flags & op_flag::FPSCR_WRITE != 0 {
                // (a write of the floating-point status register: what stands in its place is chosen here)
                sites::patch_fpscr_write(lock, address, length);
            } else if sites::replace_word(lock, address, length, backing_offset, 0) {
                sys::count(&sys::control().words_replaced, 1);
            }
            true
        }
        op::QUIT => {
            sys::control().runner_state.store(runner_state::FAILED, SeqCst);
            sys::exit_group(0)
        }
        _ => false,
    }
}
