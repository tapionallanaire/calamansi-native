// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner.c. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: words the runner replaces in its own copy of the program's code, and the stubs the
//! replacements branch to.
//!
//! **Supervisor calls without a signal.** An ARM `svc` the filter caught once becomes a branch to a stub of its
//! own below the emulated address space. The page it is on becomes the runner's own copy first (the emulator,
//! its JIT and save states keep seeing the code as it is). The stub saves r0 below the stack pointer and the
//! registers a function may change in `asm::FAST_SAVE`, and jumps to `asm::nce_svc_entry` with the address of
//! its return and the call's number. That first asks `run::svc_fast`, on the thread's own stack, whether the
//! runner answers the call itself; if not, it stores the registers into the core's block and calls
//! `run::svc_from_stub`, which hands the stop over as a signal's handler would.
//!
//! **Accesses** come through the same stub, with something in front of it: see [`access_prefix`].
//!
//! The handler of signals knows where in a stub an instruction is by its offset: see [`fault_in_stub`].

use super::asm::{FAST_SAVE, nce_svc_entry};
use super::insn::{self, ALWAYS, Form, branch, in_reach};
use super::space::{MAPPED, MapLock, PAGES, PRIVATE, WRITABLE, page, unprivatize};
use super::{access, nr, sys};
use crate::shared::*;
use core::sync::atomic::{AtomicU32, Ordering::*};

/// The instructions the runner replaces in its own copy of the program's code, by where they are (open
/// addressing).
pub struct Site {
    pub site: AtomicU32,
    /// The word that was there: a replacement is only made where it still is (the program or the emulator may
    /// have put other code there since).
    pub orig: AtomicU32,
    /// The word put in its place.
    pub word: AtomicU32,
    /// The stub the word branches to, 0 for none (kept when the page is copied again).
    pub stub: AtomicU32,
    /// For an access that comes through a stub: how often it found plain memory and how often anything else
    /// since that was last weighed, and how many faults more it takes before a site that was given back is
    /// patched again.
    pub plain: AtomicU32,
    pub other: AtomicU32,
    pub cooldown: AtomicU32,
    /// What `access_form` says of the instruction, kept from when the site was patched
    pub form: AtomicU32,
}

pub const SITE_SLOTS: usize = 16384;

pub static SITES: [Site; SITE_SLOTS] = [const {
    const ZERO: AtomicU32 = AtomicU32::new(0);
    Site { site: ZERO, orig: ZERO, word: ZERO, stub: ZERO, plain: ZERO, other: ZERO, cooldown: ZERO, form: ZERO }
}; SITE_SLOTS];

/// The number and the slot of `site`, or a free one for it; `None` if all are taken
fn slot_for(site: u32) -> Option<(usize, &'static Site)> {
    let start = (site >> 2).wrapping_mul(2_654_435_761) as usize % SITE_SLOTS;
    (0..SITE_SLOTS).map(|n| (start + n) % SITE_SLOTS).map(|i| (i, &SITES[i])).find(|(_, slot)| {
        let there = slot.site.load(Relaxed);
        there == site || there == 0
    })
}

/// The slot of `site` if something is known of it
pub fn known(site: u32) -> Option<&'static Site> {
    slot_for(site).map(|(_, slot)| slot).filter(|slot| slot.site.load(Relaxed) == site)
}

/// Whether the runner's stubs have their memory (`start::main`)
pub static STUBS_USABLE: AtomicU32 = AtomicU32::new(0);
static NEXT_STUB: AtomicU32 = AtomicU32::new(STUB_BASE);
/// Stubs that stand for an instruction with a breakpoint grow down from the end of the stubs' room.
static NEXT_TRAP: AtomicU32 = AtomicU32::new(STUB_END);

/// The stub proper is 44 bytes; an access's has 104 more behind it ([`access_prefix`]).
const STUB_SIZE: u32 = 148;
/// Where in a stub the address the call returns to is
const STUB_RETURN: u32 = 28;
const PREFIX_AT: u32 = 44;
const PREFIX_INSN: u32 = 80;

fn is_site(site: u32) -> bool {
    (GUEST_BOTTOM..GUEST_TOP).contains(&site) && site & 3 == 0
}

fn read_code(address: u32) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

/// # Safety
/// `address` is in the stubs' room or on a page of the runner's own copies that is writable now.
unsafe fn write_code(address: u32, word: u32) {
    unsafe { (address as *mut u32).write_volatile(word) };
}

/// # Safety
/// The stubs' room from `address` on is the caller's.
unsafe fn write_stub(address: u32, words: &[u32]) {
    for (at, &word) in (address..).step_by(4).zip(words) {
        unsafe { write_code(at, word) };
    }
    sys::cache_flush(address, address + 4 * words.len() as u32);
}

/// Writes a word into a page that is the runner's own copy, and read-only.
fn write_private(_lock: &MapLock, site: u32, word: u32) {
    let start = site & !(PAGE - 1);
    let readable = nr::PROT_READ | nr::PROT_EXEC;
    unsafe {
        sys::mprotect(start, PAGE, readable | nr::PROT_WRITE);
        write_code(site, word);
        sys::mprotect(start, PAGE, readable);
    }
    sys::cache_flush(site, site + 4);
}

/// Makes a mapped page the runner's own copy, executable, with every word known to be replaced on it replaced.
/// The copy is made beside and moved into place at one go: the program may be running on the page (the emulator
/// sends replacements at any time).
fn privatize(_lock: &MapLock, number: u32) -> bool {
    let info = page(number).load(Relaxed);
    if info & PRIVATE != 0 {
        return true;
    }
    let base = number * PAGE;
    let anonymous = nr::MAP_PRIVATE | nr::MAP_ANONYMOUS;
    let Ok(made) = (unsafe { sys::mmap(0, PAGE, nr::PROT_READ | nr::PROT_WRITE, anonymous, sys::NO_FILE, 0) }) else {
        return false;
    };
    // The page is mapped (readable at the least), and nobody else has the copy
    let copy = unsafe {
        core::ptr::copy_nonoverlapping(base as *const u32, made as *mut u32, PAGE as usize / 4);
        core::slice::from_raw_parts_mut(made as *mut u32, PAGE as usize / 4)
    };
    for slot in &SITES {
        let site = slot.site.load(Relaxed);
        if site != 0 && site / PAGE == number {
            let word = &mut copy[(site % PAGE) as usize / 4];
            if *word == slot.orig.load(Relaxed) {
                *word = slot.word.load(Relaxed);
            }
        }
    }
    unsafe {
        sys::mprotect(made, PAGE, nr::PROT_READ | nr::PROT_EXEC);
        let how = nr::MREMAP_MAYMOVE | nr::MREMAP_FIXED;
        if sys::call(nr::MREMAP, [made, PAGE, PAGE, how, base, 0]) != base {
            sys::munmap(made, PAGE);
            return false;
        }
    }
    sys::cache_flush(base, base + PAGE);
    page(number).store(info | PRIVATE, Relaxed);
    true
}

/// The word `orig` at `site` is `word` from now on in the runner's copy of the page (`stub`: what the replacement
/// branches to, 0 for none). The page becomes the runner's own copy, read-only (the emulator maps all of the
/// emulated memory writable, code too); should the program write there after all, the page goes back to the
/// emulator's (`run::on_signal`). Returns whether the word is in place.
pub fn replace_word(lock: &MapLock, site: u32, orig: u32, word: u32, stub: u32) -> bool {
    if !is_site(site) {
        return false;
    }
    let Some((_, slot)) = slot_for(site) else {
        return false;
    };
    slot.site.store(site, Relaxed);
    slot.orig.store(orig, Relaxed);
    slot.word.store(word, Relaxed);
    slot.stub.store(stub, Relaxed);
    let number = site / PAGE;
    let info = page(number).load(Relaxed);
    if info & MAPPED == 0 {
        // (in place once the page is mapped and something on it is replaced)
        return false;
    }
    if info & PRIVATE == 0 {
        // (replaces every known word of the page, this one with them)
        return privatize(lock, number) && read_code(site) == word;
    }
    let now = read_code(site);
    if now == word {
        return true;
    }
    if now != orig {
        return false;
    }
    write_private(lock, site, word);
    true
}

/// The stub of the site in `slot` with `number` as the word `nce_svc_entry` is handed (a call's number, or an
/// access's slot): the one it has, or a new one where there is one to spare within a branch's reach.
fn stub_for(_lock: &MapLock, slot: &Site, site: u32, number: u32) -> Option<u32> {
    let next = NEXT_STUB.load(Relaxed);
    let stub = slot.stub.load(Relaxed);
    if slot.site.load(Relaxed) == site && stub != 0 && stub < next {
        // (what is there may be another instruction now, of another program)
        unsafe { write_code(stub + 32, number) };
        return Some(stub);
    }
    // (The C++ looks at the end of the room only, and in a full one writes over the stubs that grow down from there.)
    if next + STUB_SIZE > NEXT_TRAP.load(Relaxed) || !in_reach(site, next) {
        return None;
    }
    NEXT_STUB.store(next + STUB_SIZE, Relaxed);
    let words = [
        0xE52D_0004, // push {r0}
        0xE59F_000C, // ldr r0, [pc, #12]   (r0 = FAST_SAVE)
        0xE880_500E, // stmia r0, {r1, r2, r3, r12, lr}
        0xE28F_1008, // add r1, pc, #8      (r1 = stub + 28)
        0xE51F_F004, // ldr pc, [pc, #-4]   (pc = the next word)
        nce_svc_entry as *const () as u32,
        FAST_SAVE.as_ptr() as u32,
        site + 4, // (STUB_RETURN) where it goes on
        number,
        // The tail, for what was done here: r0 from where the stub put it, and back
        0xE49D_0004, // pop {r0}
        0xE51F_F014, // ldr pc, [pc, #-20]  (pc = the word at stub + 28)
    ];
    unsafe { write_stub(next, &words) };
    Some(next)
}

/// The ARM supervisor call `insn` at `site`, just caught by the filter, is to come through a stub from now on,
/// where it can: within a branch's reach of the stubs, and a stub to spare.
pub fn patch_call(core: &Core, site: u32, insn: u32) {
    if STUBS_USABLE.load(Relaxed) == 0 || insn >> 28 != 0xE || !(GUEST_BOTTOM..GUEST_TOP).contains(&site) {
        return;
    }
    let lock = MapLock::take();
    if page(site / PAGE).load(Relaxed) & MAPPED == 0 {
        return;
    }
    let Some((_, slot)) = slot_for(site) else {
        return;
    };
    if let Some(stub) = stub_for(&lock, slot, site, insn & 0x00FF_FFFF)
        && replace_word(&lock, site, insn, branch(ALWAYS, site, stub), stub)
    {
        sys::count(&core.sites_patched, 1);
    }
}

/// The number of an access's stub is this with the number of the site's slot.
pub const ACCESS_SITE: u32 = 0x8000_0000;

/// The site's instruction goes back to where it was: it nearly always finds plain memory, where the processor does
/// it in a cycle and this takes forty times as long. Not patched again before it has faulted a number of times
/// more.
pub fn drop_access_site(slot: &Site) {
    let lock = MapLock::take();
    let site = slot.site.load(Relaxed);
    let copied = MAPPED | PRIVATE;
    if page(site / PAGE).load(Relaxed) & copied == copied && read_code(site) == slot.word.load(Relaxed) {
        write_private(&lock, site, slot.orig.load(Relaxed));
    }
    // (nothing is replaced there until it is patched again)
    slot.word.store(slot.orig.load(Relaxed), Relaxed);
    slot.cooldown.store(64, Relaxed);
    sys::count(&sys::control().watch.sites_dropped, 1);
}

/// In front of an access's stub (behind the stub proper, which stays as a call's): the access looks at its page
/// itself. The page's entry in `space::PAGES` says whether it is mapped, writable and the runner's own copy; a
/// load of a mapped page and a store into a mapped, writable one that is not a copy are run as the instruction has
/// them, right there, and go back. Anything else goes on into the stub proper, with the stack as that expects it.
/// No flag is touched. Returns where the program is to branch to: the prefix, or the stub proper where there is
/// no prefix for the instruction (`address_code`).
fn access_prefix(_lock: &MapLock, stub: u32, site: u32, insn: u32, form: Form) -> u32 {
    let Some([address0, address1]) = insn::address_code(insn) else {
        return stub;
    };
    let at = stub + PREFIX_AT;
    let (fast, slow) = (at + 72, at + 96);
    let to = |offset: u32, target: u32| branch(ALWAYS, at + offset, target);
    let mut words = [0; 26];
    words[..10].copy_from_slice(&[
        0xE52D_0004, // str r0, [sp, #-4]!
        0xE52D_1004, // str r1, [sp, #-4]!
        address0,
        address1,
        0xE59F_1044, // ldr r1, [pc, #68]       (r1 = PAGES)
        0xE1A0_0620, // mov r0, r0, lsr #12
        0xE791_0100, // ldr r0, [r1, r0, lsl #2]
        0xE1A0_0EA0, // mov r0, r0, lsr #29     (mapped 4, writable 2, a copy 1)
        0xE08F_F100, // add pc, pc, r0, lsl #2  (to at + 40 + 4 * r0)
        to(36, slow),
    ]);
    for i in 0..8 {
        let runs = if form == Form::Load { i & 4 != 0 } else { i == 6 };
        words[10 + i as usize] = to(40 + 4 * i, if runs { fast } else { slow });
    }
    words[18..].copy_from_slice(&[
        0xE49D_1004, // ldr r1, [sp], #4
        0xE49D_0004, // ldr r0, [sp], #4
        insn,        // (PREFIX_INSN)
        0xE51F_F004, // ldr pc, [pc, #-4]
        site + 4,
        PAGES.as_ptr() as u32,
        0xE49D_1004, // ldr r1, [sp], #4       (r0 stays where the stub wants it)
        to(100, stub + 4),
    ]);
    unsafe { write_stub(at, &words) };
    at
}

/// The load or store at `site` just faulted at `address`. Where the runner could have made it (`access`: an access
/// `access_form` takes, a store into a page shown readable only or any access to a page that is not shown where main
/// or video memory would), it comes through a stub from now on.
pub fn patch_access(site: u32, address: u32) {
    let on = STUBS_USABLE.load(Relaxed) != 0 && access::is_on();
    if !on || !is_site(site) || !(GUEST_BOTTOM..GUEST_TOP).contains(&address) {
        return;
    }
    // (held from here on: the emulator may take the page away at any time)
    let lock = MapLock::take();
    if page(site / PAGE).load(Relaxed) & MAPPED == 0 {
        // A jump to where nothing is: there is no instruction to read. (The C++ reads it all the same, which ends
        // its runner.)
        return;
    }
    let insn = read_code(site);
    let Some(form) = insn::access_form(insn) else {
        return;
    };
    let watch = &sys::control().watch;
    let target = page(address / PAGE).load(Relaxed);
    let may_be_kept = if target & PRIVATE != 0 {
        false
    } else if target & MAPPED != 0 {
        form == Form::Store && target & WRITABLE == 0
    } else {
        watch.backing_page_at(address / PAGE).is_some()
    };
    if !may_be_kept {
        return;
    }
    let Some((number, slot)) = slot_for(site) else {
        return;
    };
    let cooldown = slot.cooldown.load(Relaxed);
    if slot.site.load(Relaxed) == site && cooldown != 0 {
        slot.cooldown.store(cooldown - 1, Relaxed);
        return;
    }
    let Some(stub) = stub_for(&lock, slot, site, ACCESS_SITE | number as u32) else {
        return;
    };
    let entry = access_prefix(&lock, stub, site, insn, form);
    if replace_word(&lock, site, insn, branch(ALWAYS, site, entry), stub) {
        slot.plain.store(0, Relaxed);
        slot.other.store(0, Relaxed);
        slot.form.store(form as u32, Relaxed);
        sys::count(&watch.sites, 1);
    }
}

/// A fault at `pc` in a stub where nothing of the call or access has happened yet: the program's own fault, at the
/// instruction the stub stands for. Returns where that is and what the stack pointer is short of the program's.
///
/// - The stub's first instruction saves r0 below the program's stack pointer, which may not be one.
/// - The same for the two words an access's stub saves first, of which the first may be in place.
/// - The instruction itself, run in front of the stub ([`access_prefix`]): its page was plain when the stub looked
///   and is no more, or it reaches into the next one.
pub fn fault_in_stub(pc: u32) -> Option<(u32, u32)> {
    if !(STUB_BASE..NEXT_STUB.load(Relaxed)).contains(&pc) {
        return None;
    }
    let offset = (pc - STUB_BASE) % STUB_SIZE;
    const SECOND_SAVE: u32 = PREFIX_AT + 4;
    const INSN: u32 = PREFIX_AT + PREFIX_INSN;
    let short = match offset {
        0 | PREFIX_AT | INSN => 0,
        SECOND_SAVE => 4,
        _ => return None,
    };
    Some((read_code(pc - offset + STUB_RETURN) - 4, short))
}

/// The breakpoint at `pc` where it is a trap stub's: the address of the instruction it stands for.
pub fn trap_site(pc: u32) -> Option<u32> {
    (NEXT_TRAP.load(Relaxed)..STUB_END).contains(&pc).then(|| read_code(pc + 4))
}

/// Room for a trap stub of `size` bytes that a branch at `site` reaches
fn new_trap(_lock: &MapLock, site: u32, size: u32) -> Option<u32> {
    let stub = NEXT_TRAP.load(Relaxed) - size;
    if STUBS_USABLE.load(Relaxed) == 0 || stub < NEXT_STUB.load(Relaxed) || !in_reach(site, stub) {
        return None;
    }
    NEXT_TRAP.store(stub, Relaxed);
    Some(stub)
}

/// The trap stub that `site` has, where it stands for an instruction `is_same` agrees to
fn known_trap(site: u32, is_same: impl Fn(u32) -> bool) -> Option<u32> {
    let slot = known(site)?;
    let stub = slot.stub.load(Relaxed);
    (stub >= NEXT_TRAP.load(Relaxed) && is_same(slot.orig.load(Relaxed))).then_some(stub)
}

/// **A breakpoint with a condition.** The console's processor leaves a breakpoint instruction with a condition out
/// where the condition does not hold; a processor of the host's kind takes it whatever the flags say. One game has
/// such a thing where it checks a bound, thousands of times a second with the condition never holding (Luigi's
/// Mansion: Dark Moon, `bkpthi`), and each was a trap, a stop and an instruction run by the JIT. The instruction
/// becomes a branch with the same condition to a breakpoint of its own below the emulated address space: nothing
/// where the condition does not hold, and the trap it was where it does.
pub fn patch_conditional_trap(site: u32, insn: u32) {
    if STUBS_USABLE.load(Relaxed) == 0 || !is_site(site) {
        return;
    }
    let lock = MapLock::take();
    if slot_for(site).is_none() || page(site / PAGE).load(Relaxed) & MAPPED == 0 {
        return;
    }
    // (one for a write of the status register is up there too)
    let stub = known_trap(site, insn::is_breakpoint).or_else(|| {
        let stub = new_trap(&lock, site, 8)?;
        unsafe { write_stub(stub, &[0xE120_0070, site]) }; // bkpt
        Some(stub)
    });
    if let Some(stub) = stub {
        replace_word(&lock, site, insn, branch(insn, site, stub), stub);
    }
}

/// The undefined instruction that stands for a write of the status register where no stub is within reach (udf
/// #0xFA10; none of those the kernel keeps for itself)
pub const FPSCR_WRITE_TRAP: u32 = 0xE7FF_A1F0;

/// The write of the status register `insn` at `site` goes through a stub from now on, or traps.
///
/// **Short vectors.** The console's floating-point unit (VFPv2) runs an instruction on up to four registers in a row
/// where the LEN field of its status and control register says so, STRIDE registers apart. A program switches that on
/// with a write of the register, does its sums and switches it off again. The host has no such thing: it keeps both
/// fields at zero whatever is written to them, without a word, and runs every instruction on one register. The
/// emulator hands a program in that mode to its JIT, which has short vectors, but it went by the fields as the host
/// had them: always zero. The mode was never seen, and what the program worked out with it was wrong (Asphalt 3D:
/// numbers that are none in the matrices it draws with, and a black top screen).
///
/// So the write itself is caught. The emulator names every `vmsr fpscr, Rt` in the program's code, and the word
/// becomes a branch, with the instruction's condition, to a stub of its own up with the trap stubs: where the value
/// asks for no short vectors the stub makes the write and goes on behind the instruction, some ten instructions in
/// all; where it does, the stub ends in a breakpoint that stands for the instruction, and the program stops in front
/// of it (`stop::VECTOR_MODE`) for the JIT to run it and what follows. Code a branch does not reach from (a module
/// loaded high up) gets an undefined instruction instead, and the handler does the same from the signal.
pub fn patch_fpscr_write(lock: &MapLock, site: u32, insn: u32) {
    let rt = (insn >> 12) & 0xF;
    if !insn::is_fpscr_write(insn) || rt == 13 || rt == 15 || !is_site(site) || slot_for(site).is_none() {
        return;
    }
    let stub = known_trap(site, |orig| orig == insn).or_else(|| {
        // r0 is kept in the stub's own word meanwhile (one thread runs the programs, and a signal that finds it in a
        // stub leaves it there), and nothing here changes the flags
        let words = [
            0xE58F_000C,              // str r0, [pc, #12]      (stub + 20)
            0xE200_0837 | (rt << 16), // and r0, Rt, #0x00370000
            0xE16F_0F10,              // clz r0, r0             (32 if none)
            0xE1A0_02A0,              // lsr r0, r0, #5         (1 if none)
            0xE08F_F100,              // add pc, pc, r0, lsl #2
            0,                        // (r0)
            0xEA00_0003,              // b stub + 44            (short vectors)
            0xE51F_0010,              // ldr r0, [pc, #-16]     (none)
            0xEEE1_0A10 | (rt << 12), // vmsr fpscr, Rt
            0xE51F_F004,              // ldr pc, [pc, #-4]
            site + 4,
            0xE51F_0020, // ldr r0, [pc, #-32]
            0xE120_0070, // bkpt (`trap_site`: the instruction's)
            site,
        ];
        let stub = new_trap(lock, site, 4 * words.len() as u32)?;
        unsafe { write_stub(stub, &words) };
        Some(stub)
    });
    let word = stub.map_or(FPSCR_WRITE_TRAP, |stub| branch(insn, site, stub));
    if replace_word(lock, site, insn, word, stub.unwrap_or(0)) {
        sys::count(&sys::control().fpscr_sites, 1);
    }
}

/// A store goes into a page that may be the runner's copy: the page is the emulator's again.
pub fn give_back(number: u32) {
    unprivatize(&MapLock::take(), number);
}
