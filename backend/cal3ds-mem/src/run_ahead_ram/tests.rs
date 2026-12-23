// SPDX-License-Identifier: GPL-3.0-or-later
// Ported in part from azahar-rf src/tests/core/run_ahead_policy.cpp. Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `core-root-run-ahead`: tests of the undo log.

use super::*;
use crate::PageMark;
use cal3ds_api::VAddr;
use cal3ds_api::regions::*;
use cal3ds_common::logging::checked::{Role, set_role};

/// Memory of a test's own.
struct Memory {
    bytes: Vec<u8>,
    delta: RamDelta,
}
impl Memory {
    /// Of `value`, with this many pages of main memory and of the DSP's.
    fn new(value: u8, pages: u32, dsp_pages: u32, limit: u32, max_hot: usize) -> Self {
        let mut bytes = vec![value; (pages + dsp_pages) as usize * PAGE];
        let base = bytes.as_mut_ptr();
        let region = |first: u32, pages, addr, always_hot: bool| Region {
            base: base.wrapping_add(first as usize * PAGE),
            addr: PAddr(addr),
            first,
            pages,
            for_gpu: !always_hot,
            always_hot,
        };
        let mut regions = vec![region(0, pages, FCRAM_PADDR, false)];
        if dsp_pages != 0 {
            regions.push(region(pages, dsp_pages, DSP_RAM_PADDR, true));
        }
        Self { bytes, delta: RamDelta::over(regions, limit, max_hot) }
    }
    fn get(&self, page: usize) -> u8 {
        // SAFETY: inside. By pointer, since the log writes by pointer too.
        unsafe { self.bytes.as_ptr().add(page * PAGE).read_volatile() }
    }
    fn poke(&mut self, page: usize, value: u8) {
        // SAFETY: as above.
        unsafe { self.bytes.as_mut_ptr().add(page * PAGE).write_volatile(value) }
    }
    fn write(&mut self, page: usize, value: u8) {
        self.delta.log.before_write(page_addr(page), 4);
        self.poke(page, value);
    }
}
fn page_addr(page: usize) -> PAddr {
    PAddr(FCRAM_PADDR + (page * PAGE) as u32)
}

#[test]
fn commits_restores_and_learns_what_to_copy_ahead() {
    let mut m = Memory::new(0x11, 16, 2, 8, 4);
    assert!(m.delta.begin());
    // Both pages of the DSP.
    assert_eq!(m.delta.dirty_pages(), 2);
    m.write(3, 0xAA);
    m.poke(16, 0xBB);
    // Once in a slot.
    m.write(3, 0xCC);
    assert_eq!(m.delta.dirty_pages(), 3);
    assert_eq!(m.delta.restore(false), [page_addr(3)]);
    assert_eq!((m.get(3), m.get(16)), (0x11, 0x11));
    assert_eq!(m.delta.hot_pages(), 0);

    for value in [0x55, 0x56] {
        m.delta.begin();
        m.write(3, value);
        m.delta.commit();
        assert_eq!(m.get(3), value);
    }
    assert_eq!(m.delta.hot_pages(), 1);
    // Copied ahead, so that nobody has to announce it.
    m.delta.begin();
    m.poke(3, 0x99);
    m.delta.restore(true);
    assert_eq!(m.get(3), 0x56);

    // Too much for one frame, and all of it can be taken back all the same.
    m.delta.begin();
    for page in 0..12 {
        m.write(page, 0x77);
    }
    assert!(m.delta.overflowed());
    m.delta.seal();
    assert!(m.delta.overflowed());
    assert_eq!(m.delta.restore(false).len(), 12);
    assert!((0..16).all(|page| m.get(page) == if page == 3 { 0x56 } else { 0x11 }));
    assert!(!m.delta.overflowed());
}

#[test]
fn two_slots_slide_and_go_back_together() {
    let mut m = Memory::new(0x10, 16, 0, 8, 4);
    m.delta.begin();
    m.write(2, 0x20);
    m.delta.seal();
    assert_eq!(m.delta.filled_slots(), 1);
    m.delta.begin();
    m.write(2, 0x30);
    m.write(5, 0x51);
    assert_eq!(m.delta.filled_slots(), 2);
    m.delta.commit();
    assert_eq!(m.delta.filled_slots(), 1);
    m.delta.begin();
    m.write(2, 0x10);
    m.write(7, 0x71);
    assert_eq!(m.delta.filled_slots(), 2);
    assert!(!m.delta.begin(), "there are two");

    // To the start of the second frame: pages in order and each once.
    assert_eq!(m.delta.restore(false), [2, 5, 7].map(page_addr));
    assert_eq!(m.delta.filled_slots(), 0);
    assert_eq!([2, 5, 7].map(|page| m.get(page)), [0x20, 0x10, 0x10]);
}

#[test]
fn a_page_that_rests_is_not_copied_ahead_for_ever() {
    let mut m = Memory::new(0, 16, 0, 8, 4);
    m.delta.begin();
    m.write(1, 1);
    m.write(2, 1);
    m.delta.commit();
    for frame in 0..HOT_CHECK_INTERVAL * (HOT_IDLE_CHECKS as u32 + 2) {
        assert!(m.delta.begin());
        m.poke(1, frame as u8);
        m.delta.commit();
    }
    assert_eq!(m.delta.hot, [1]);
    // And it is kept again when it is written.
    m.delta.begin();
    m.write(2, 9);
    assert_eq!(m.delta.restore(false), [page_addr(2)]);
    assert_eq!(m.get(2), 1);
}

#[test]
fn ranges_reach_their_pages_only() {
    let log = Memory::new(0, 16, 2, 8, 4).delta.log.clone();
    let pages = |addr: u32, len| log.pages_at(PAddr(addr), len).collect::<Vec<_>>();
    assert_eq!(pages(FCRAM_PADDR + 0xFFF, 1), [0]);
    assert_eq!(pages(FCRAM_PADDR + 0xFFF, 2), [0, 1]);
    assert_eq!(pages(FCRAM_PADDR - 4, 5), [0]);
    assert_eq!(pages(FCRAM_PADDR + 15 * PAGE_SIZE, u32::MAX - FCRAM_PADDR), [15]);
    assert_eq!(pages(DSP_RAM_PADDR + PAGE_SIZE, 4), [17]);
    assert!(pages(FCRAM_PADDR + 16 * PAGE_SIZE, 64).is_empty() && pages(0, 64).is_empty());
}

/// Small deterministic generator (xorshift64*).
struct Random(u64);
impl Random {
    fn below(&mut self, end: u32) -> u32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32 % end
    }
}

struct Console {
    memory: Arc<GuestMemory>,
    table: Arc<PageTable>,
    space: AddressSpace,
    delta: RamDelta,
}
/// Pages of main memory that the tests write.
const USED: u32 = 48;
/// The first pages again, twice.
const ALIASES: [u32; 2] = [PROCESS_IMAGE_VADDR, NEW_LINEAR_HEAP_VADDR];

fn console() -> Console {
    set_role(Role::Emulation);
    let memory = GuestMemory::new(false).unwrap();
    let table = PageTable::new();
    memory.register_table(&table);
    let space = memory.space(&table);
    space.map(VAddr(LINEAR_HEAP_VADDR), USED * PAGE_SIZE, PAddr(FCRAM_PADDR));
    for (at, pages) in ALIASES.into_iter().zip([16, 4]) {
        space.map(VAddr(at), pages * PAGE_SIZE, PAddr(FCRAM_PADDR));
    }
    let mut delta = RamDelta::new(memory.clone());
    memory.set_write_log(Some(delta.write_log()));
    delta.set_space(&table, &space);
    Console { memory, table, space, delta }
}
impl Console {
    fn content(&self) -> Vec<u8> {
        let mut bytes = vec![0; (USED * PAGE_SIZE) as usize];
        self.memory.phys(PAddr(FCRAM_PADDR), USED * PAGE_SIZE).unwrap().copy_to(0, &mut bytes);
        let mut dsp = vec![0; PAGE];
        self.memory.phys(PAddr(DSP_RAM_PADDR), PAGE_SIZE).unwrap().copy_to(0, &mut dsp);
        bytes.extend(dsp);
        bytes
    }
    /// As translated code does, by the host's view. `false` if there is none.
    fn store(&self, at: VAddr, value: u32) -> bool {
        let view = self.delta.log.view.load(Relaxed);
        if view.is_null() {
            return false;
        }
        // SAFETY: mapped; if it is shut the handler of faults opens it.
        unsafe { view.add(at.0 as usize).cast::<u32>().write_volatile(value) };
        true
    }
}

/// Against copies of everything: writes of each kind, slots, commits and replays in any order.
#[test]
fn agrees_with_whole_copies() {
    let mut c = console();
    let has_view = !c.delta.log.view.load(Relaxed).is_null();
    assert_eq!(has_view, cfg!(any(target_os = "linux", target_os = "android")));
    let mut random = Random(0xD1CE);
    // What memory was at the start of each slot.
    let mut copies: Vec<Vec<u8>> = Vec::new();
    let (mut faults, mut restores) = (0, 0);
    for step in 0..3000u32 {
        match random.below(8) {
            0 | 1 if copies.len() < SLOTS => {
                copies.push(c.content());
                assert!(c.delta.begin());
            }
            2 if !copies.is_empty() => {
                c.delta.commit();
                faults += c.delta.last_faults();
                copies.remove(0);
                // Between frames nothing runs before the next one begins.
                if copies.len() < SLOTS {
                    copies.push(c.content());
                    assert!(c.delta.begin());
                }
            }
            3 if !copies.is_empty() => {
                let before = c.content();
                let keep_armed = random.below(4) != 0;
                let restored = c.delta.restore(keep_armed);
                let want = copies.swap_remove(0);
                copies.clear();
                assert!(c.content() == want, "step {step}");
                for (page, (was, is)) in before.chunks(PAGE).zip(want.chunks(PAGE)).enumerate().take(USED as usize) {
                    assert!(was == is || restored.contains(&page_addr(page)), "page {page} at step {step}");
                }
                assert!(restored.is_sorted_by_key(|addr| addr.0));
                restores += 1;
            }
            4 if random.below(8) == 0 => {
                // The areas of the process change.
                let at = VAddr(LINEAR_HEAP_VADDR + random.below(USED) * PAGE_SIZE);
                let memory = PAddr(FCRAM_PADDR + (at.0 - LINEAR_HEAP_VADDR));
                c.space.unmap(at, PAGE_SIZE);
                c.space.map(at, PAGE_SIZE, memory);
                if copies.is_empty() && random.below(2) == 0 {
                    c.delta.forget_space();
                    c.delta.set_space(&c.table, &c.space);
                }
            }
            _ => {
                // Few pages often, others at times.
                let page = if random.below(2) == 0 { random.below(3) } else { random.below(USED) };
                let into = page * PAGE_SIZE + random.below(PAGE_SIZE / 4) * 4;
                let value = random.below(4);
                let at = match random.below(3) {
                    0 if page < 16 => ALIASES[0],
                    1 if page < 4 => ALIASES[1],
                    _ => LINEAR_HEAP_VADDR,
                };
                match random.below(5) {
                    0 => c.space.write(VAddr(at + into), value),
                    1 => assert!(c.memory.write_phys_from_gpu(PAddr(FCRAM_PADDR + into), &value.to_le_bytes())),
                    2 => c.space.write_block(VAddr(LINEAR_HEAP_VADDR + into.min(0x20000)), &[value as u8; 0x1800]),
                    _ if c.store(VAddr(at + into), value) => {}
                    _ => c.space.write(VAddr(at + into), value),
                }
            }
        }
    }
    assert!(restores > 100);
    assert_eq!(faults > 20, has_view, "{faults} faults");
}

/// What the JIT does with a store that faulted: it is carried out by the page table, and the ones after it are not to
/// fault again.
#[test]
fn a_store_carried_out_elsewhere_opens_its_page() {
    let mut c = console();
    let at = VAddr(LINEAR_HEAP_VADDR + 5 * PAGE_SIZE);
    c.space.write(at, 1u32);
    c.delta.begin();
    c.space.write(at, 2u32);
    if !c.store(at, 3) {
        return;
    }
    c.delta.commit();
    assert_eq!(c.delta.last_faults(), 0);
    // A fault, in effect, so it is copied ahead from now on.
    assert_eq!(c.delta.hot, [5]);
    c.delta.begin();
    // A long write needs no open page, and gets none.
    c.space.write_block(VAddr(at.0 + 2 * PAGE_SIZE), &[1; 64]);
    c.store(VAddr(at.0 + 2 * PAGE_SIZE), 7);
    // It shuts pages in a replay too, where nothing is kept.
    assert_eq!(c.delta.restore(true), [page_addr(7)]);
    assert_eq!(c.space.read::<u32>(at), 3);
    c.space.write(VAddr(at.0 + 4 * PAGE_SIZE), 1u32);
    c.store(VAddr(at.0 + 4 * PAGE_SIZE), 2);
    c.store(VAddr(at.0 + 6 * PAGE_SIZE), 2);
    assert_eq!(c.delta.dirty_pages(), 0);
    c.delta.begin();
    c.store(VAddr(at.0 + 4 * PAGE_SIZE), 3);
    c.store(VAddr(at.0 + 6 * PAGE_SIZE), 3);
    assert_eq!(c.delta.restore(false), [9, 11].map(page_addr));
    assert_eq!(c.space.read::<u32>(VAddr(at.0 + 4 * PAGE_SIZE)), 2);
}

/// All places of a page are shut again once it is not copied ahead any more: the first two are noted, and a third one
/// has everything looked at.
#[test]
fn a_page_shown_in_several_places_is_shut_in_all() {
    let mut c = console();
    if c.delta.log.view.load(Relaxed).is_null() {
        return;
    }
    let places = |page: u32| [LINEAR_HEAP_VADDR, ALIASES[0], ALIASES[1]].map(|at| VAddr(at + page * PAGE_SIZE));
    c.delta.begin();
    for page in [1, 9] {
        for at in places(page).into_iter().take(if page == 1 { 3 } else { 2 }) {
            c.store(at, 1);
        }
    }
    c.delta.commit();
    assert_eq!(c.delta.hot_pages(), 2);
    while c.delta.hot_pages() != 0 {
        c.delta.begin();
        c.delta.commit();
    }
    for page in [1, 9] {
        for at in places(page).into_iter().take(if page == 1 { 3 } else { 2 }) {
            c.delta.begin();
            c.store(at, 2);
            assert_eq!(c.delta.restore(true), [page_addr(page as usize)], "{at:?}");
            assert_eq!(c.space.read::<u32>(at), 1);
        }
    }
}

/// The decoder thread and the emulation thread at the same pages.
#[test]
fn threads_keep_a_page_once() {
    let mut c = console();
    let before = c.content();
    for _ in 0..50 {
        c.delta.begin();
        let memory = &c.memory;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                set_role(Role::Decoder);
                for page in 0..USED {
                    memory.write_phys_from_gpu(PAddr(FCRAM_PADDR + page * PAGE_SIZE), &[1; 16]);
                }
            });
            for page in 0..USED {
                c.space.write(VAddr(LINEAR_HEAP_VADDR + page * PAGE_SIZE + 0x800), 1u32);
            }
        });
        assert_eq!(c.delta.restore(true).len(), USED as usize);
        assert!(c.content() == before);
    }
}

/// Run-Ahead pauses, without a log, and the rasterizer gives back a page that it had when the view was looked at.
#[test]
fn a_page_given_back_in_a_pause_is_shut_again() {
    let mut c = console();
    let at = VAddr(LINEAR_HEAP_VADDR + 20 * PAGE_SIZE);
    c.memory.mark(page_addr(20), PAGE_SIZE, PageMark::Cached, true);
    c.delta.forget_space();
    c.delta.set_space(&c.table, &c.space);
    c.delta.begin();
    c.delta.end();
    c.memory.set_write_log(None);
    c.memory.mark(page_addr(20), PAGE_SIZE, PageMark::Cached, false);
    c.space.write(at, 1u32);

    c.memory.set_write_log(Some(c.delta.write_log()));
    c.delta.set_space(&c.table, &c.space);
    c.delta.begin();
    if c.store(at, 2) {
        assert_eq!(c.delta.restore(false), [page_addr(20)]);
        assert_eq!(c.space.read::<u32>(at), 1);
    }
}
