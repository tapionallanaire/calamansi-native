// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-runner`: the parts that need no ARM processor. What the runner does as a whole is tested by
//! `src/bin/nce_selftest`, which also has the processor make every access that `insn` works out.

use super::insn::*;
use super::watch::{EDGE_WORDS, is_kept};
use super::{filter, nr};
use crate::shared::*;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

struct File {
    r: [Cell<u32>; 16],
    vfp: RefCell<[u32; 64]>,
}

impl File {
    fn new() -> Self {
        Self {
            r: std::array::from_fn(|n| Cell::new(0x1000 * n as u32)),
            vfp: RefCell::new(std::array::from_fn(|n| 0xF000 + n as u32)),
        }
    }
}

impl Registers for File {
    fn get(&self, n: u32) -> u32 {
        self.r[n as usize].get()
    }
    fn set(&self, n: u32, value: u32) {
        self.r[n as usize].set(value);
    }
    fn vfp(&self) -> [u32; 64] {
        *self.vfp.borrow()
    }
    fn set_vfp(&self, registers: &[u32; 64]) {
        *self.vfp.borrow_mut() = *registers;
    }
}

/// The form, address, size, write-back and first words stored of an instruction, rN being N * 0x1000
fn looked_at(insn: u32) -> (Form, u32, u32, Option<(u32, u32)>, [u32; 3]) {
    let mut data = [0; MOST_WORDS];
    let form = access_form(insn).unwrap_or_else(|| panic!("{insn:08X} is not taken"));
    let access = access_where(insn, &File::new(), &mut data);
    (form, access.address, access.bytes, access.write_back, [data[0], data[1], data[2]])
}

#[test]
fn accesses_go_where_the_manual_says() {
    use Form::{Load, Store};
    // str r2, [r1, #-4]!; ldrb r2, [r1], #255; str r2, [r1, r3, lsr #4]; ldr r2, [r1, -r3, ror #12]
    assert_eq!(looked_at(0xE521_2004), (Store, 0xFFC, 4, Some((1, 0xFFC)), [0x2000, 0, 0]));
    assert_eq!(looked_at(0xE4D1_20FF), (Load, 0x1000, 1, Some((1, 0x10FF)), [0; 3]));
    assert_eq!(looked_at(0xE781_2223), (Store, 0x1300, 4, None, [0x2000, 0, 0]));
    assert_eq!(looked_at(0xE711_2663), (Load, 0x1000 - 3, 4, None, [0; 3]));
    // strh r2, [r1, #0x12]; ldrsb r2, [r1, -r3]!; strd r2, [r1], #8; ldrd r2, [r1, #8]
    assert_eq!(looked_at(0xE1C1_21B2), (Store, 0x1012, 2, None, [0x2000, 0, 0]));
    assert_eq!(looked_at(0xE131_20D3), (Load, 0xFFFF_E000, 1, Some((1, 0xFFFF_E000)), [0; 3]));
    assert_eq!(looked_at(0xE0C1_20F8), (Store, 0x1000, 8, Some((1, 0x1008)), [0x2000, 0x3000, 0]));
    assert_eq!(looked_at(0xE1C1_20D8).1, 0x1008);
    // stmia r1!, {r2, r4, lr}; stmdb r1!, {...}; stmib r1, {...}; ldmda r1, {...}
    let three = [0x2000, 0x4000, 0xE000];
    assert_eq!(looked_at(0xE8A1_4014), (Store, 0x1000, 12, Some((1, 0x100C)), three));
    assert_eq!(looked_at(0xE921_4014), (Store, 0xFF4, 12, Some((1, 0xFF4)), three));
    assert_eq!(looked_at(0xE981_4014), (Store, 0x1004, 12, None, three));
    assert_eq!(looked_at(0xE811_4014), (Load, 0xFF8, 12, None, [0; 3]));
    // vstr d17, [r1, #-8]; vstr s3, [r1, #4]; vstmia r1!, {d1, d2}; vldmdb r1!, {s1-s3}
    assert_eq!(looked_at(0xED41_1B02), (Store, 0xFF8, 8, None, [0xF022, 0xF023, 0]));
    assert_eq!(looked_at(0xEDC1_1A01), (Store, 0x1004, 4, None, [0xF003, 0, 0]));
    assert_eq!(looked_at(0xECA1_1B04), (Store, 0x1000, 16, Some((1, 0x1010)), [0xF002, 0xF003, 0xF004]));
    assert_eq!(looked_at(0xED71_0A03), (Load, 0xFF4, 12, Some((1, 0xFF4)), [0; 3]));
}

#[test]
fn accesses_the_runner_leaves_alone() {
    for (insn, what) in [
        (0x0581_2000, "streq r2, [r1]"),
        (0xF5D1_F000, "pld [r1]"),
        (0xE59F_2000, "ldr r2, [pc]"),
        (0xE591_F000, "ldr pc, [r1]"),
        (0xE591_D000, "ldr sp, [r1]"),
        (0xE52D_0004, "push {r0}"),
        (0xE5B1_1004, "ldr r1, [r1, #4]!"),
        (0xE4A1_2004, "strt r2, [r1], #4"),
        (0xE791_2063, "ldr r2, [r1, r3, rrx]"),
        (0xE791_201F, "a media instruction"),
        (0xE011_0392, "muls r1, r2, r3"),
        (0xE181_2F93, "strex r2, r3, [r1]"),
        (0xE1C1_30F8, "strd of an odd register"),
        (0xE1E1_00D8, "ldrd r0, [r1, #8]!"),
        (0xE891_8004, "ldm r1, {r2, pc}"),
        (0xE8D1_0004, "ldm r1, {r2}^"),
        (0xE8B1_0002, "ldm r1!, {r1}"),
        (0xE8BD_0004, "pop {r2}"),
        (0xE891_2000, "ldm r1, {sp}"),
        (0xEC51_0B10, "vmov r0, r1, d0"),
        (0xECB1_0B22, "vldmia r1!, {d0-d16}"),
        (0xECB1_0B03, "fldmiax r1!, {d0}"),
        (0xEC21_0A01, "vstmda"),
        (0xEE31_0B02, "vadd.f64 d0, d1, d2"),
        (0xEAFF_FFFE, "b ."),
    ] {
        assert_eq!(access_form(insn), None, "{what}");
    }
}

#[test]
fn what_was_loaded_goes_into_the_registers() {
    let mut data = [0; MOST_WORDS];
    data[..3].copy_from_slice(&[0x8765_C3A9, 0x1111_1111, 0x2222_2222]);
    let loaded = |insn: u32, n: usize| {
        let file = File::new();
        load_finish(insn, &file, &data);
        file.r[n].get()
    };
    assert_eq!(loaded(0xE591_2000, 2), 0x8765_C3A9); // ldr
    assert_eq!(loaded(0xE5D1_2000, 2), 0xA9); // ldrb
    assert_eq!(loaded(0xE1D1_20B0, 2), 0xC3A9); // ldrh
    assert_eq!(loaded(0xE1D1_20D0, 2), 0xFFFF_FFA9); // ldrsb
    assert_eq!(loaded(0xE1D1_20F0, 2), 0xFFFF_C3A9); // ldrsh
    assert_eq!(loaded(0xE1C1_20D0, 3), 0x1111_1111); // ldrd
    assert_eq!(loaded(0xE891_4014, 14), 0x2222_2222); // ldm r1, {r2, r4, lr}
    let file = File::new();
    load_finish(0xECF1_0A03, &file, &data); // vldmia r1!, {s1-s3}
    assert_eq!(file.vfp()[..5], [0xF000, 0x8765_C3A9, 0x1111_1111, 0x2222_2222, 0xF004]);
}

/// Runs the two instructions of [`address_code`] (`mov`, `add` and `sub` of ARM) and returns r0.
fn run(code: [u32; 2], file: &File) -> u32 {
    for insn in code {
        let operand = if insn & (1 << 25) != 0 {
            (insn & 0xFF).rotate_right(((insn >> 8) & 15) * 2)
        } else {
            let (value, amount) = (file.get(insn & 15), (insn >> 7) & 31);
            match (insn >> 5) & 3 {
                0 => value << amount,
                1 => value.checked_shr(if amount == 0 { 32 } else { amount }).unwrap_or(0),
                2 => ((value as i32) >> if amount == 0 { 31 } else { amount }) as u32,
                _ => value.rotate_right(amount),
            }
        };
        let first = file.get((insn >> 16) & 15);
        assert_eq!((insn >> 28, (insn >> 12) & 15, (insn >> 20) & 1), (0xE, 0, 0), "to r0, and no flags");
        file.set(
            0,
            match (insn >> 21) & 15 {
                2 => first.wrapping_sub(operand),
                4 => first.wrapping_add(operand),
                13 => operand,
                other => panic!("{insn:08X}: operation {other}"),
            },
        );
    }
    file.get(0)
}

#[test]
fn the_code_for_an_address_agrees_with_the_address() {
    let mut seed = 0x1234_5678u32;
    let mut checked = [0; 8];
    for _ in 0..400_000 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let insn = seed & 0x0FFF_FFFF | 0xE000_0000;
        let Some(code) = access_form(insn).and_then(|_| address_code(insn)) else {
            continue;
        };
        let file = File::new();
        let mut data = [0; MOST_WORDS];
        let address = access_where(insn, &file, &mut data).address;
        assert_eq!(run(code, &file), address, "{insn:08X}");
        checked[(insn as usize >> 25) & 7] += 1;
    }
    assert!([0, 2, 3, 6].iter().all(|&kind| checked[kind] > 100), "{checked:?}");
}

#[test]
fn branches() {
    assert_eq!(branch(ALWAYS, 0x0010_0000, 0x0010_0008), 0xEA00_0000);
    assert_eq!(branch(ALWAYS, 0x0010_0000, 0x0010_0000), 0xEAFF_FFFE);
    assert_eq!(branch(0x8120_0A76, 0x0010_0000, 0x0001_0000), 0x8AFC_3FFE);
    assert!(in_reach(0x0200_0000, 0x0000_0008) && !in_reach(0x0200_0000, 0x0000_0004));
    assert!(in_reach(0x0010_0000, 0x0210_0004) && !in_reach(0x0010_0000, 0x0210_0008));
}

#[test]
fn conditions() {
    let (n, z, c, v) = (1 << 31, 1 << 30, 1 << 29, 1 << 28);
    // For each condition, flags with which it holds and with which it does not
    for (condition, yes, no) in [
        (0, z, 0),
        (1, 0, z),
        (2, c, 0),
        (3, 0, c),
        (4, n, 0),
        (5, 0, n),
        (6, v, 0),
        (7, 0, v),
        (8, c, c | z),
        (9, c | z, c),
        (10, n | v, n),
        (11, v, n | v),
        (12, 0, z),
        (13, z, 0),
    ] {
        assert!(condition_holds(condition, yes) && !condition_holds(condition, no), "{condition}");
    }
    assert!(condition_holds(14, 0) && condition_holds(14, u32::MAX));
}

#[test]
fn names_of_instructions() {
    assert!(is_fpscr_write(0xEEE1_2A10) && is_fpscr_write(0x1EE1_2A10));
    assert!(!is_fpscr_write(0xFEE1_2A10) && !is_fpscr_write(0xEEF1_2A10));
    assert!(is_breakpoint(0xE120_0070) && is_breakpoint(0x8120_0A76) && !is_breakpoint(0xE12F_FF14));
}

/// What the kernel would say: the filter run on a call
fn verdict(filter: &[filter::Insn], number: u32, arch: u32, address: u32, arguments: [u32; 6]) -> u32 {
    let (mut at, mut value) = (0, 0);
    loop {
        let insn = filter[at];
        at += 1;
        let jump = |taken: bool| usize::from(if taken { insn.jt } else { insn.jf });
        match insn.code {
            filter::LOAD => {
                value = match insn.k {
                    0 => number,
                    4 => arch,
                    8 => address,
                    k => arguments[(k as usize - 16) / 8],
                }
            }
            filter::JEQ => at += jump(value == insn.k),
            filter::JGT => at += jump(value > insn.k),
            filter::RET => return insn.k,
            code => panic!("instruction {code:X}"),
        }
    }
}

#[test]
fn only_the_runners_own_calls_go_through() {
    const PID: u32 = 4711;
    const RUNNER: u32 = 0x7000_5000;
    let filter = filter::program(PID);
    let goes = |number: u32, address: u32, arguments: [u32; 6]| match verdict(
        &filter,
        number,
        filter::AUDIT_ARCH_ARM,
        address,
        arguments,
    ) {
        filter::RET_ALLOW => true,
        filter::RET_TRAP => false,
        other => panic!("verdict {other:X}"),
    };
    // From the emulated address space nothing does, up to the call at its very end
    for address in [GUEST_BOTTOM, 0x1234_5678, GUEST_TOP] {
        assert!(!goes(nr::EXIT_GROUP, address, [0; 6]));
    }
    assert!(goes(nr::EXIT_GROUP, GUEST_TOP + 4, [0; 6]));
    // Nor from another kind of program
    assert_eq!(verdict(&filter, nr::EXIT_GROUP, 0xC000_00B7, RUNNER, [0; 6]), filter::RET_TRAP);
    let whatever = [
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
    let by_argument = [nr::FUTEX, nr::MMAP2, nr::TGKILL, nr::WRITE];
    for number in (0..500).chain(0x0F_0000..0x0F_0010) {
        if !by_argument.contains(&number) {
            assert_eq!(goes(number, RUNNER, [9; 6]), whatever.contains(&number), "call {number}");
        }
    }
    let with = |n: usize, value: u32| {
        let mut arguments = [77; 6];
        arguments[n] = value;
        arguments
    };
    assert!(goes(nr::FUTEX, RUNNER, with(1, 0)) && goes(nr::FUTEX, RUNNER, with(1, 1)));
    assert!(!goes(nr::FUTEX, RUNNER, with(1, 2)));
    assert!(goes(nr::MMAP2, RUNNER, with(4, u32::MAX)) && goes(nr::MMAP2, RUNNER, with(4, FD_BACKING as u32)));
    assert!(!goes(nr::MMAP2, RUNNER, with(4, FD_CONTROL as u32)));
    assert!(goes(nr::TGKILL, RUNNER, with(0, PID)) && !goes(nr::TGKILL, RUNNER, with(0, PID + 1)));
    assert!(goes(nr::WRITE, RUNNER, with(0, 2)) && !goes(nr::WRITE, RUNNER, with(0, FD_BACKING as u32)));
}

fn words(count: usize) -> Vec<AtomicU32> {
    (0..count).map(|_| AtomicU32::new(0)).collect()
}

fn store_long(words: &[AtomicU32], at: usize, value: u64) {
    words[at].store(value as u32, Relaxed);
    words[at + 1].store((value >> 32) as u32, Relaxed);
}

#[test]
fn what_the_renderer_keeps() {
    let guard = words(4 * 8);
    let edges = words(EDGE_SLOTS * EDGE_WORDS);
    // Page 3: the cells 1 and 63 for stores, the cell 40 for loads
    store_long(&guard, 12, 1 << 1 | 1 << 63);
    store_long(&guard, 14, 1 << 40);
    let kept = |first, last, load| is_kept(&guard, None, 3, first, last, load);
    assert!(!kept(0, 63, false) && kept(64, 64, false) && kept(127, 130, false) && !kept(128, 4031, false));
    assert!(kept(0, 4095, false) && kept(4095, 4095, false) && !kept(4095, 4095, true));
    assert!(kept(40 * 64 - 1, 40 * 64, true) && !kept(40 * 64, 40 * 64, false));
    assert!(!is_kept(&guard, None, 2, 0, 4095, false));

    // The first half of the cell 1 is kept from stores, by a slot that is not the first in its place
    let with = |first, last, load| is_kept(&guard, Some(&edges), 3, first, last, load);
    let cell = 3 * 64 + 1;
    let place = |n: usize| EDGE_WORDS * ((edge_hash(cell) + n) % EDGE_SLOTS);
    assert!(with(100, 103, false), "no slot: all of it is kept");
    store_long(&edges, place(0), 9999);
    store_long(&edges, place(1), 8888);
    store_long(&edges, place(2), u64::from(cell) + 1);
    store_long(&edges, place(2) + 6, 0xFFFF_FFFF);
    assert!(with(64, 67, false) && with(95, 95, false) && with(92, 99, false) && !with(96, 127, false));
    assert!(!with(96, 131, false), "into the next cell, which is free");
    assert!(with(60, 64, false) && !with(60, 63, false));
    // A free place ends the search
    store_long(&edges, place(1), 0);
    assert!(with(96, 127, false));
    // For loads the fifth word counts, not the fourth
    let cell = 3 * 64 + 40;
    let at = EDGE_WORDS * edge_hash(cell);
    store_long(&edges, at, u64::from(cell) + 1);
    store_long(&edges, at + 6, u64::MAX);
    store_long(&edges, at + 8, 1 << 63);
    assert!(!with(40 * 64, 40 * 64 + 62, true) && with(40 * 64 + 63, 40 * 64 + 63, true));
}

#[test]
fn where_the_backing_shows() {
    // (every word of it may be zero)
    let watch: Watch = unsafe { std::mem::zeroed() };
    for (at, value) in [
        (&watch.fcram_page, 0x100),
        (&watch.fcram_pages, 0x40),
        (&watch.vram_page, 0x800),
        (&watch.vram_pages, 0x10),
        (&watch.guard_pages, 0x4F),
        (&watch.linear_address, 0x1400_0000),
        (&watch.linear_pages, 0x20),
        (&watch.new_linear_address, 0x3000_0000),
        (&watch.new_linear_pages, 0x40),
        (&watch.vram_address, 0x1F00_0000),
    ] {
        at.store(value, Relaxed);
    }
    assert_eq!(watch.backing_page_at(0x14000), Some(0x100));
    assert_eq!(watch.backing_page_at(0x1401F), Some(0x11F));
    assert_eq!(watch.backing_page_at(0x14020), None);
    assert_eq!(watch.backing_page_at(0x3003F), Some(0x13F));
    assert_eq!(watch.backing_page_at(0x1F00F), Some(0x80F));
    assert_eq!(watch.backing_page_at(0x13FFF), None);
    assert_eq!(watch.cell_page_of(0x13F), Some(0x3F));
    assert_eq!(watch.cell_page_of(0x140), None);
    assert_eq!(watch.cell_page_of(0x800), Some(0x40));
    assert_eq!(watch.cell_page_of(0x80F), None, "the table ends before it");
}
