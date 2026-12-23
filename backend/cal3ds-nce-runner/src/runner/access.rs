// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner.c. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: loads and stores the runner makes for the program, beside what the renderer keeps
//! (`shared::Watch`).
//!
//! A load or store that faulted on a page the renderer keeps comes through a stub from then on, like a supervisor
//! call (the same stub, with the site's slot in place of a call's number). `nce_svc_entry` asks `run::svc_fast` as
//! it does for a call the runner may answer; for an access that works out where it goes from the program's registers
//! and looks at the page. Plain memory by now: made as it is. Shown readable only (a store), or not shown at all:
//! the emulator's table says whether the cells it touches are anybody's business, and if not it is made through the
//! second view of the backing. Anything else is handed over as the fault it would have been. A site that nearly
//! always finds plain memory gets its instruction back.

use super::asm::{FAST_SAVE, nce_try_copy, nce_vfp_read, nce_vfp_write};
use super::insn::{Form, MOST_WORDS, Registers, access_where, load_finish};
use super::sites::{ACCESS_SITE, SITES, drop_access_site, give_back};
use super::space::{BACKING_PAGE, MAPPED, PRIVATE, WRITABLE, page};
use super::watch::{EDGE_WORDS, is_kept};
use super::{nr, sys};
use crate::shared::*;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering::*};

/// Where the second, writable view of the backing is
const ALIAS_BASE: u32 = 0x4000_0000;
const ALIAS_END: u32 = 0x7000_0000;

/// The emulator's table of the cells it wants to be handed (null without one, and then there is no second view of the
/// backing either) and its table of the cells that are its business only in part (null without it)
static GUARD: AtomicPtr<AtomicU32> = AtomicPtr::new(core::ptr::null_mut());
static EDGES: AtomicPtr<AtomicU32> = AtomicPtr::new(core::ptr::null_mut());
/// Where the access that was last looked at goes, for the hand-over
pub static LAST_ADDRESS: AtomicU32 = AtomicU32::new(0);
/// Loads made beside what the renderer keeps: one in 256 goes to the emulator all the same, as its own rule has it
/// (that is how a page whose surface has been written back is found out)
static FREE_LOADS: AtomicU32 = AtomicU32::new(0);

/// Whether there is anything to look accesses up in
pub fn is_on() -> bool {
    !GUARD.load(Relaxed).is_null()
}

/// Maps the emulator's tables and the second view of the backing, where the emulator has them.
pub fn set_up() {
    let control = sys::control();
    let guard_offset = control.watch.guard_offset.load(Relaxed);
    let guard_pages = control.watch.guard_pages.load(Relaxed);
    let edge_offset = control.watch.edge_offset.load(Relaxed);
    let backing_size = control.backing_size.load(Relaxed);
    if guard_offset == 0 || guard_pages == 0 || backing_size == 0 || backing_size > ALIAS_END - ALIAS_BASE {
        return;
    }
    let table = |offset: u32, bytes: u32| unsafe {
        sys::mmap(0, bytes, nr::PROT_READ, nr::MAP_SHARED, FD_BACKING as u32, offset / PAGE)
    };
    let guard = table(guard_offset, guard_pages * 16);
    let view = unsafe {
        let shown = nr::MAP_SHARED | nr::MAP_FIXED_NOREPLACE;
        sys::mmap(ALIAS_BASE, backing_size, nr::PROT_READ | nr::PROT_WRITE, shown, FD_BACKING as u32, 0)
    };
    match (guard, view) {
        (Ok(guard), Ok(ALIAS_BASE)) => {
            if edge_offset != 0
                && let Ok(edges) = table(edge_offset, (EDGE_SLOTS * EDGE_WORDS * 4) as u32)
            {
                EDGES.store(edges as *mut AtomicU32, Relaxed);
            }
            GUARD.store(guard as *mut AtomicU32, Relaxed);
        }
        (_, Ok(elsewhere)) => unsafe { sys::munmap(elsewhere, backing_size) },
        _ => {}
    }
}

/// The table of `words` words at `at`, unless that is null
fn table(at: &AtomicPtr<AtomicU32>, words: usize) -> Option<&'static [AtomicU32]> {
    let at = at.load(Relaxed);
    // (mapped by `set_up` with this length, and never taken away)
    (!at.is_null()).then(|| unsafe { core::slice::from_raw_parts(at, words) })
}

/// The program's registers at a stub's call: r0 where the stub put it, r4-r11 where `nce_svc_entry` put them, the
/// rest in `FAST_SAVE`
struct Frame<'a> {
    r0: &'a AtomicU32,
    middle: &'a [AtomicU32; 8],
    pc: u32,
}

impl Frame<'_> {
    fn place(&self, n: u32) -> Option<&AtomicU32> {
        Some(match n {
            0 => self.r0,
            1..=3 => &FAST_SAVE[n as usize - 1],
            4..=11 => &self.middle[n as usize - 4],
            12 => &FAST_SAVE[3],
            14 => &FAST_SAVE[4],
            _ => return None,
        })
    }
}

impl Registers for Frame<'_> {
    fn get(&self, n: u32) -> u32 {
        match self.place(n) {
            Some(place) => place.load(Relaxed),
            // (the stub keeps a word on the program's stack)
            None if n == 13 => self.r0.as_ptr() as u32 + 4,
            None => self.pc + 8,
        }
    }

    fn set(&self, n: u32, value: u32) {
        if let Some(place) = self.place(n) {
            place.store(value, Relaxed);
        }
    }

    fn vfp(&self) -> [u32; 64] {
        let mut registers = [0; 64];
        unsafe { nce_vfp_read(&mut registers) };
        registers
    }

    fn set_vfp(&self, registers: &[u32; 64]) {
        unsafe { nce_vfp_write(registers) };
    }
}

/// Makes the access of the site `number` names, if it is the runner's to make. Returns whether it did; if not (always
/// where the emulator asked for the run to end), `run::svc_from_stub` hands it over.
pub fn make(number: u32, r0: &AtomicU32, middle: &[AtomicU32; 8], run_is_ending: bool) -> bool {
    LAST_ADDRESS.store(0, Relaxed);
    let Some(slot) = SITES.get((number & !ACCESS_SITE) as usize).filter(|_| !run_is_ending) else {
        return false;
    };
    let watch = &sys::control().watch;
    let insn = slot.orig.load(Relaxed);
    let load = slot.form.load(Relaxed) == Form::Load as u32;
    let frame = Frame { r0, middle, pc: slot.site.load(Relaxed) };
    let mut data = [0; MOST_WORDS];
    let access = access_where(insn, &frame, &mut data);
    let (address, bytes) = (access.address, access.bytes);
    LAST_ADDRESS.store(address, Relaxed);
    // Within one page of the emulated address space, or it is the emulator's
    if bytes == 0 || !(GUEST_BOTTOM..GUEST_TOP - bytes).contains(&address) {
        return false;
    }
    let (number, first) = (address / PAGE, address % PAGE);
    let last = first + bytes - 1;
    if last >= PAGE {
        return false;
    }
    let mut info = page(number).load(Relaxed);
    if !load && info & PRIVATE != 0 {
        // Into code the runner made its own copy of: the page goes back to the emulator's first
        give_back(number);
        info = page(number).load(Relaxed);
    }
    let plain = info & MAPPED != 0 && (load || info & WRITABLE != 0);
    let at = if plain {
        sys::count(&slot.plain, 1);
        address
    } else {
        // Shown readable only (a store), or not shown at all: by the emulator's table
        sys::count(&slot.other, 1);
        let backing_page = if info & MAPPED != 0 { Some(info & BACKING_PAGE) } else { watch.backing_page_at(number) };
        let Some(backing_page) = backing_page else {
            return false;
        };
        let Some(cell_page) = watch.cell_page_of(backing_page) else {
            return false;
        };
        let Some(guard) = table(&GUARD, watch.guard_pages.load(Relaxed) as usize * 4) else {
            return false;
        };
        if is_kept(guard, table(&EDGES, EDGE_SLOTS * EDGE_WORDS), cell_page, first, last, load) {
            return false;
        }
        if load {
            sys::count(&FREE_LOADS, 1);
            if FREE_LOADS.load(Relaxed) & 255 == 0 {
                return false;
            }
        }
        ALIAS_BASE + backing_page * PAGE + first
    };
    // (whatever becomes of the program's page meanwhile, the copy says so)
    let moved = data.as_mut_ptr();
    let made = unsafe {
        if load { nce_try_copy(moved, at as *const u32, bytes) } else { nce_try_copy(at as *mut u32, moved, bytes) }
    };
    if made == 0 {
        return false;
    }
    if load {
        load_finish(insn, &frame, &data);
    }
    let made = match (plain, load) {
        (true, _) => &watch.plain,
        (false, true) => &watch.loads_beside,
        (false, false) => &watch.stores_beside,
    };
    sys::count(made, 1);
    if let Some((register, value)) = access.write_back {
        frame.set(register, value);
    }
    if slot.plain.load(Relaxed) >= 4096 {
        if slot.other.load(Relaxed).wrapping_mul(64) < slot.plain.load(Relaxed) {
            drop_access_site(slot);
        }
        slot.plain.store(0, Relaxed);
        slot.other.store(0, Relaxed);
    }
    true
}
