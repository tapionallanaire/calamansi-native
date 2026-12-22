// SPDX-License-Identifier: GPL-3.0-or-later
// Ported in part from azahar-rf src/tests/core/memory/gpu_guard.cpp.
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-gpu-guard`: tests of the guard on pages of their own instead of `GuestMemory`.

use super::*;
use cal3ds_api::regions::{FCRAM_N3DS_PADDR_END, FCRAM_PADDR, VRAM_PADDR};
use std::sync::mpsc;

const PAGES: usize = 64;
const BASE: PAddr = PAddr(FCRAM_PADDR + 0x10000);

/// `PAGES` pages from `BASE`, and the marks of all.
struct Host {
    guard: GpuGuard,
    ram: Vec<AtomicU8>,
    marks: Mutex<HashMap<u32, GuardedMarks>>,
    runs: Mutex<Vec<(PAddr, u32, bool)>>,
}

impl PageHost for Host {
    fn mark(&self, addr: PAddr, len: u32, mark: PageMark, on: bool) {
        assert_eq!((addr.0 | len) & PAGE_MASK, 0);
        self.runs.lock().push((addr, len, on));
        for part in page_parts(addr, len) {
            let addr = cell_page_address(part.page);
            let mut marks = self.marks.lock();
            let marks = marks.entry(addr.0).or_default();
            let flag = match mark {
                PageMark::Armed => &mut marks.armed,
                PageMark::Shut => &mut marks.shut,
                _ => panic!("not a mark of the guard"),
            };
            assert_ne!(*flag, on, "{addr:?} is marked twice");
            *flag = on;
            self.guard.set_page_marks(addr, *marks);
        }
    }
    fn page(&self, addr: PAddr) -> Option<NonNull<u8>> {
        let at = addr.0.checked_sub(BASE.0)? as usize;
        (at < self.ram.len()).then(|| self.at(at))
    }
}

impl Host {
    fn new() -> Self {
        let host = Self {
            guard: GpuGuard::new(),
            ram: zeroed(PAGES * PAGE_SIZE as usize).into_vec(),
            marks: Mutex::default(),
            runs: Mutex::default(),
        };
        host.guard.track_references(true);
        host.guard.set_reader_is_transfer(false);
        host
    }
    fn at(&self, offset: usize) -> NonNull<u8> {
        NonNull::from(&self.ram[offset..]).cast()
    }
    fn fill(&self, addr: PAddr, len: u32, value: u8) {
        let at = (addr.0 - BASE.0) as usize;
        self.ram[at..at + len as usize].iter().for_each(|byte| byte.store(value, Relaxed));
    }
    fn arm(&self, request: ArmRequest<'_>) -> ArmedReads {
        self.guard.arm_on(self, &request)
    }
    fn write(&self, addr: PAddr, len: u32) {
        self.guard.disarm_range_on(self, addr, len, true);
    }
    fn vblank(&self) {
        self.guard.apply_late_writes_by(|_, _| ());
    }
    fn read(&self, addr: PAddr, len: u32) -> Vec<u8> {
        let direct = self.at((addr.0 - BASE.0) as usize);
        let from = self.guard.read_instead(addr, len, direct).unwrap_or(direct);
        let mut out = vec![0; len as usize];
        // SAFETY: `len` bytes of memory or of a copy.
        unsafe { copy_guest(from, NonNull::from(&mut out[..]).cast(), len as usize) };
        out
    }
    fn marks(&self, addr: PAddr) -> GuardedMarks {
        self.marks.lock().get(&addr.0).copied().unwrap_or_default()
    }
    fn is_armed(&self, addr: PAddr) -> bool {
        self.marks(addr).armed
    }
    fn is_shut(&self, addr: PAddr) -> bool {
        self.marks(addr).shut
    }
    /// Makes pages volatile that the decoder read as `what`.
    fn make_volatile(&self, pages: &[PAddr], what: GpuUse) {
        pages.iter().for_each(|&page| self.guard.note_gpu_read(page, 64, what));
        assert!(self.arm(list(1, 0)).snapshot.is_none());
        for &page in pages {
            assert!(self.is_armed(page));
            self.write(page, 64);
            assert!(!self.is_armed(page) && self.guard.is_volatile(page, 1));
        }
    }
    fn broken(&self) -> u32 {
        self.guard.checks.broken.load(Relaxed)
    }
}

fn page(number: u32) -> PAddr {
    BASE.offset(number * PAGE_SIZE)
}

fn list(queued_before: u64, done: u64) -> ArmRequest<'static> {
    ArmRequest {
        serial: queued_before + 1,
        for_list: true,
        for_transfer: false,
        queued_before,
        done,
        source: None,
        written: &[],
        narrow: false,
    }
}

#[test]
fn page_parts_split_by_page_and_leave_gaps_out() {
    let parts = |addr, len| page_parts(PAddr(addr), len).map(|p| (p.page, p.first, p.last)).collect::<Vec<_>>();
    assert_eq!(parts(FCRAM_PADDR + 0xFFF, 0), []);
    assert_eq!(parts(FCRAM_PADDR + 0xFFF, 1), [(0, 0xFFF, 0xFFF)]);
    assert_eq!(parts(FCRAM_PADDR + 0xFFF, 0x1002), [(0, 0xFFF, 0xFFF), (1, 0, 0xFFF), (2, 0, 0)]);
    assert_eq!(parts(VRAM_PADDR - 1, 2), [(FCRAM_PAGES, 0, 0)]);
    assert_eq!(parts(FCRAM_N3DS_PADDR_END - 1, 2), [(FCRAM_PAGES - 1, 0xFFF, 0xFFF)]);
    assert_eq!(parts(u32::MAX, 2), []);
    for page in [0, FCRAM_PAGES - 1, FCRAM_PAGES, GPU_CELL_PAGES - 1] {
        assert_eq!(cell_page(cell_page_address(page)), Some(page));
    }
    assert_eq!((cell_mask(63, 64), cell_mask(0, 4095), byte_mask(0, 63), byte_mask(3, 3)), (3, !0, !0, 8));
    assert_eq!(page_span(PAddr(VRAM_PADDR), 0x0800_0001), None, "VRAM comes after FCRAM");
}

#[test]
fn arm_promote_snapshot_and_stitched_reads() {
    let host = Host::new();
    host.fill(page(0), PAGE_SIZE, 0x11);
    host.fill(page(1), PAGE_SIZE, 0x22);
    host.make_volatile(&[page(0)], GpuUse::VertexData);

    host.fill(page(0), PAGE_SIZE, 0xAA);
    let armed = host.arm(list(2, 1));
    assert_eq!((armed.snapshot_pages, armed.snapshot_bytes), (1, 0x1000));
    host.fill(page(0), PAGE_SIZE, 0x55);

    host.guard.use_snapshot(armed.snapshot);
    assert_eq!(host.read(page(0).offset(16), 32), [0xAA; 32]);
    assert_eq!(host.read(page(1), 16), [0x22; 16]);
    let stitched = host.read(page(0).offset(PAGE_SIZE - 8), 16);
    assert_eq!((&stitched[..8], &stitched[8..]), (&[0xAA; 8][..], &[0x22; 8][..]));
    host.guard.use_snapshot(None);
    assert_eq!(host.read(page(0), 1), [0x55]);

    let figures = host.guard.take_figures();
    assert_eq!(figures.first_reads_as, [0, 1, 0, 0, 0]);
    assert_eq!((figures.snapshot_given, figures.snapshot_reads), (1, 1));
    assert_eq!((figures.volatile_pages, figures.copied_bytes), (1, 0x1000));
    assert_eq!((figures.volatile.read, figures.volatile.runs), ([1, 0, 0, 0], 1));
    assert_eq!(host.guard.take_figures().snapshot_given, 0);
}

#[test]
fn a_run_of_copies_is_read_in_one_piece() {
    let host = Host::new();
    host.make_volatile(&[page(3), page(1), page(2), page(9)], GpuUse::Texture);
    (0..12).for_each(|i| host.fill(page(i), PAGE_SIZE, i as u8));
    let snapshot = host.arm(list(2, 1)).snapshot;
    (0..12).for_each(|i| host.fill(page(i), PAGE_SIZE, 0xFF));
    host.guard.use_snapshot(snapshot);
    let direct = host.at(0x1004);
    let copy = host.guard.read_instead(page(1).offset(4), 0x2FFC, direct).unwrap();
    assert_eq!(host.guard.decoder.lock().stitched.len(), 0);
    // SAFETY: three pages of the copy, less four bytes.
    let bytes = unsafe { std::slice::from_raw_parts(copy.as_ptr(), 0x2FFC) };
    assert_eq!((bytes[0], bytes[0xFFB], bytes[0xFFC], bytes[0x2FFB]), (1, 1, 2, 3));
    // Memory, three copies, memory.
    let mixed = host.read(page(0).offset(0xFFF), 0x3002);
    assert_eq!((mixed[0], mixed[1], mixed[0x1001], mixed[0x3000], mixed[0x3001]), (0xFF, 1, 2, 3, 0xFF));
    assert_eq!(host.guard.decoder.lock().stitched.len(), 1);
}

#[test]
fn narrow_copies_learn_from_a_read_without_one() {
    let host = Host::new();
    let (a, b) = (page(16), page(17));
    host.make_volatile(&[a, b], GpuUse::VertexData);
    let narrow = |queued, done| {
        assert!(host.guard.begin_wanted_copies());
        host.guard.want_copy(a, 64);
        host.arm(ArmRequest { narrow: true, ..list(queued, done) })
    };
    let armed = narrow(2, 1);
    assert_eq!(armed.snapshot.as_ref().unwrap().pages, [cell_page(a).unwrap() as u32]);
    host.guard.use_snapshot(armed.snapshot);
    host.read(b, 32);
    host.guard.use_snapshot(None);
    let figures = host.guard.take_figures();
    assert_eq!((figures.narrow_passes, figures.snapshot_misses), (1, 1));
    assert_eq!(narrow(3, 2).snapshot_pages, 2);

    // For 600 VBlanks, and then it is told apart again. (Written all the time, so that it stays volatile.)
    for vblank in 0..=ALWAYS_COPIED_FOR {
        assert_eq!(narrow(4, 4).snapshot_pages, if vblank < ALWAYS_COPIED_FOR { 2 } else { 1 });
        host.fill(a, 1, vblank as u8);
        host.fill(b, 1, vblank as u8);
        host.vblank();
    }

    // Textures are always copied: a list's draws do not tell them.
    let host = Host::new();
    host.make_volatile(&[a], GpuUse::Texture);
    assert!(!host.guard.begin_wanted_copies());
    assert_eq!(host.arm(ArmRequest { narrow: true, ..list(2, 1) }).snapshot_pages, 1);
}

#[test]
fn quiet_pages_are_armed_again_and_later_each_time() {
    let host = Host::new();
    let p = page(8);
    host.make_volatile(&[p], GpuUse::IndexData);
    let vblanks_until_armed = || {
        let mut vblanks = 0;
        while !host.is_armed(p) {
            host.arm(list(4, 4));
            host.vblank();
            vblanks += 1;
            assert!(vblanks < 5000);
        }
        vblanks
    };
    // A zero checksum is no page's, so the first look finds a change and the second none.
    assert_eq!(vblanks_until_armed(), 17);
    assert_eq!(host.guard.take_figures().volatile.armed_again, 1);
    assert_eq!(host.guard.take_figures().volatile_pages, 0);
    for looks in [2, 4, 8, 16, 32, 64, 64] {
        host.write(p, 4);
        // Read by the decoder now and then: else it would be forgotten.
        let mut vblanks = 0;
        while !host.is_armed(p) {
            host.guard.use_snapshot(host.arm(list(4, 4)).snapshot);
            host.read(p, 4);
            host.guard.use_snapshot(None);
            host.vblank();
            vblanks += 1;
        }
        assert_eq!(vblanks, 16 * looks + 1);
        assert_eq!(host.guard.take_figures().volatile.written_again, 1);
    }
    (0..=CALM_AFTER).for_each(|_| host.vblank());
    host.write(p, 4);
    assert_eq!(vblanks_until_armed(), 17, "one look is enough after a calm time");
}

#[test]
fn a_page_nobody_reads_is_forgotten_and_noted_anew() {
    let host = Host::new();
    let p = page(0);
    host.make_volatile(&[p], GpuUse::VertexData);
    for vblank in 0..FORGET_AFTER + 40 {
        host.fill(p, 1, vblank as u8);
        host.arm(list(4, 4));
        host.vblank();
    }
    let figures = host.guard.take_figures();
    assert_eq!((figures.volatile.forgotten, figures.volatile_pages), (1, 0));
    host.guard.note_gpu_read(p, 64, GpuUse::VertexData);
    host.arm(list(5, 5));
    assert!(!host.is_armed(p), "noted already, as far as the decoder knows");
    host.guard.set_reader_is_transfer(false);
    host.guard.note_gpu_read(p, 64, GpuUse::VertexData);
    host.arm(list(6, 6));
    assert!(host.is_armed(p));
}

#[test]
fn a_volatile_page_stays_armed_for_queued_work() {
    let host = Host::new();
    let p = page(5);
    host.guard.note_gpu_read(p, 64, GpuUse::Texture);
    host.arm(list(3, 0));
    host.guard.want_volatile(p.offset(0x800), 4);
    assert!(host.is_armed(p) && host.guard.is_volatile(p, 1));
    assert_eq!(host.arm(list(4, 3)).snapshot_pages, 1);
    assert!(host.is_armed(p), "command 4 was handed over without a copy");
    host.guard.disarm_on(&host, 3);
    assert!(host.is_armed(p));
    host.guard.disarm_on(&host, 4);
    assert!(!host.is_armed(p));
    host.arm(list(5, 4));
    assert!(!host.is_armed(p));

    let q = page(6);
    host.guard.note_gpu_read(q, 64, GpuUse::Texture);
    host.arm(list(6, 5));
    host.guard.want_volatile(q, 4);
    host.arm(list(7, 6));
    assert!(host.is_armed(q));
    host.arm(list(8, 7));
    assert!(!host.is_armed(q), "arming frees it too");
}

#[test]
fn lists_and_transfers_are_armed_apart() {
    let host = Host::new();
    let (by_list, by_transfer, source) = (page(0), page(1), page(2));
    host.guard.note_gpu_read(by_list, 4, GpuUse::Texture);
    host.guard.set_reader_is_transfer(true);
    host.guard.note_gpu_read(by_transfer, 4, GpuUse::Other);
    let transfer =
        ArmRequest { for_list: false, for_transfer: true, source: Some((source.offset(0xF00), 0x200)), ..list(1, 0) };
    host.arm(transfer);
    assert_eq!([by_list, by_transfer, source, page(3)].map(|p| host.is_armed(p)), [false, true, true, true]);
    assert_eq!(*host.runs.lock(), [(by_transfer, 3 * PAGE_SIZE, true)], "marked in one run");
    host.arm(list(2, 0));
    assert!(host.is_armed(by_list));
    // A read frees nothing that is only armed.
    host.guard.disarm_range_on(&host, by_list, 4, false);
    assert!(host.is_armed(by_list));
}

#[test]
fn main_memory_and_vram_are_marked_apart() {
    let host = Host::new();
    let written = [(PAddr(FCRAM_N3DS_PADDR_END - PAGE_SIZE), PAGE_SIZE), (PAddr(VRAM_PADDR), PAGE_SIZE + 1)];
    host.arm(ArmRequest { for_list: false, written: &written, ..list(1, 0) });
    let runs = [(written[0].0, PAGE_SIZE, true), (written[1].0, 2 * PAGE_SIZE, true)];
    assert_eq!(*host.runs.lock(), runs);
}

#[test]
fn shut_pages_come_back_until_the_gpu_is_done_with_them() {
    let host = Host::new();
    let p = page(7);
    host.guard.note_gpu_written(p.offset(32), 64);
    host.arm(list(1, 0));
    assert!(host.is_shut(p));
    assert!(host.guard.touches_gpu_written(p.offset(40), 4));
    assert!(!host.guard.touches_gpu_written(p, 32) && !host.guard.touches_gpu_written(p.offset(96), 32));
    host.guard.note_wait_for_gpu_written(p.offset(40), 4);
    host.guard.disarm_range_on(&host, p, 4, false);
    assert!(!host.is_shut(p));
    host.arm(list(2, 0));
    assert!(host.is_shut(p));

    // Noted anew every 120 VBlanks as long as the GPU writes there.
    for _ in 0..2 * WRITTEN_FOR {
        host.vblank();
        host.guard.set_reader_is_transfer(false);
        host.guard.note_gpu_written(p.offset(32), 64);
        host.arm(list(3, 0));
    }
    host.write(p, 4);
    host.arm(list(4, 0));
    assert!(host.is_shut(p));

    (0..2 * WRITTEN_FOR).for_each(|_| host.vblank());
    host.guard.note_wait_for_gpu_written(p, 4);
    host.write(p, 4);
    host.arm(list(5, 0));
    assert!(!host.is_shut(p), "the game's again");
    let figures = host.guard.take_figures().gpu_written;
    assert_eq!((figures.waited, figures.given_back, figures.beside_surfaces), ([1, 0, 1], 1, 2));
    assert_eq!((figures.most[0].addr, figures.most[0].times, figures.most[1].times), (p, 2, 0));
}

#[test]
fn disarm_all_frees_every_page_for_one_hand_over() {
    let host = Host::new();
    host.guard.note_gpu_read(page(0), 4, GpuUse::Texture);
    host.guard.note_gpu_written(PAddr(VRAM_PADDR), 4);
    host.arm(list(1, 0));
    host.guard.disarm_all_on(&host);
    assert!(host.marks.lock().values().all(|marks| *marks == GuardedMarks::default()));
    host.arm(list(2, 0));
    assert!(host.is_armed(page(0)) && host.is_shut(PAddr(VRAM_PADDR)));
}

#[test]
fn without_tracking_nothing_is_armed() {
    let host = Host::new();
    host.guard.track_references(false);
    host.guard.note_gpu_read(page(0), 4, GpuUse::Texture);
    host.guard.note_gpu_written(page(1), 4);
    host.arm(list(1, 0));
    assert!(host.runs.lock().is_empty());
    assert_eq!(host.guard.write_counts(page(1), 4), WriteCounts { cpu: 0, gpu: 1 });
}

#[test]
fn a_write_wait_is_told_by_what_was_read() {
    let host = Host::new();
    host.guard.note_gpu_read(page(0).offset(64), 64, GpuUse::IndexData);
    let wait = |offset, len| host.guard.write_wait_on_reference(page(0).offset(offset), len);
    assert_eq!(wait(0, 64), None);
    assert_eq!(wait(60, 8), Some(GpuWait::WriteIndexData));
    host.guard.note_gpu_read(page(0), 4, GpuUse::CalledList);
    assert_eq!(wait(0, 4), Some(GpuWait::WriteCalledList));
}

struct Table {
    host: Host,
    words: Box<[AtomicU64]>,
}

impl Table {
    fn new() -> Self {
        let table = Self { host: Host::new(), words: zeroed(GUARD_WORDS) };
        let words = NonNull::from(&table.words[..]).cast();
        // SAFETY: nothing uses the guard after the table is dropped.
        unsafe { table.host.guard.attach_guard_words(words) };
        table
    }
    fn words(&self, addr: PAddr) -> (u64, u64) {
        let page = cell_page(addr).unwrap();
        (self.words[2 * page].load(Relaxed), self.words[2 * page + 1].load(Relaxed))
    }
}

#[test]
fn guard_words_say_what_has_to_come_to_the_emulator() {
    let table = Table::new();
    let (guard, p) = (&table.host.guard, page(4));
    assert_eq!(table.words(p), (!0, !0), "nothing is known");
    guard.set_surface_cells(p.offset(128), 128, true);
    assert_eq!(table.words(p), (0b1100, !0));
    guard.note_holds_newer(p, 4, true);
    assert_eq!(table.words(p), (0b1100, 0b1100));

    let marks = |watched, armed, shut| {
        guard.set_page_marks(p, GuardedMarks { watched, armed, shut });
        table.words(p)
    };
    assert_eq!(marks(false, true, false), (!0, 0b1100));
    assert_eq!(marks(true, false, false), (!0, !0));
    guard.add_gpu_written(PagePart { page: cell_page(p).unwrap(), first: 0, last: 63 });
    assert_eq!(marks(false, false, true), (0b1101, 0b1101));
    assert_eq!(marks(false, true, true), (!0, !0));
    assert_eq!(marks(false, false, false), (0b1100, 0b1100));

    guard.set_plugin_framebuffer(true);
    assert_eq!(marks(false, false, false), (!0, !0));
    guard.set_plugin_framebuffer(false);
    guard.clear_surface_cells();
    assert_eq!(table.words(p), (0, !0));
    assert_eq!(guard.describe(p), 128 | 512 | 2048);
    guard.reset();
    assert_eq!(table.words(p), (!0, !0));
}

#[test]
fn guard_words_of_cells_in_part_and_late_ranges() {
    let table = Table::new();
    let (guard, p) = (&table.host.guard, page(4));
    let number = cell_page(p).unwrap();
    guard.note_holds_newer(p, 1, true);
    guard.set_surface_cells(p.offset(16), 16 + 64 * 3, true); // Cells 0 (in part), 1, 2, 3 (in part)
    assert_eq!(table.words(p), (0b1111, 0b1111));
    let slot = guard.cells.find_edge(number, 0).unwrap();
    assert_eq!((slot.for_write.load(Relaxed), slot.for_read.load(Relaxed)), (byte_mask(16, 63), byte_mask(16, 63)));

    // Late from byte 24 to the end of cell 2: whole cells by their bit, the others by the byte.
    guard.exempt_reads(p.offset(24), 192 - 24);
    assert_eq!(table.words(p), (0b1111, 0b1001));
    assert_eq!((slot.for_write.load(Relaxed), slot.for_read.load(Relaxed)), (byte_mask(16, 63), byte_mask(16, 23)));
    guard.exempt_reads(p.offset(16), 8);
    assert_eq!(table.words(p), (0b1111, 0b1000), "no byte of cell 0 is left");
    (0..=late_writes::RANGE_VBLANKS).for_each(|_| table.host.vblank());
    assert_eq!(table.words(p), (0b1111, 0b1111), "the ranges are over");
}

#[test]
fn late_writes_reach_memory_at_the_vblank() {
    let host = Host::new();
    let p = page(3).offset(0x100);
    host.guard.exempt_reads(p, 128);
    host.guard.post_late_write(p, vec![0x7E; 64]);
    host.guard.post_late_write(page(20), vec![1; 4]);
    let mut writes = vec![];
    host.guard.apply_late_writes_by(|addr, data| writes.push((addr, data.len())));
    assert_eq!(writes, [(p, 64)]);
    assert!(host.guard.is_exempt_read(p, 64) && !host.guard.is_exempt_read(p, 256));
    assert_eq!(host.guard.take_figures().late_writes, 1);
}

#[test]
fn an_unannounced_write_is_found() {
    let host = Host::new();
    let (a, b, gpus) = (page(0), page(1), page(2));
    [a, b, gpus].iter().for_each(|&p| host.guard.note_gpu_read(p, 4, GpuUse::Texture));
    host.guard.note_gpu_written(gpus, 4);
    host.arm(list(1, 0));
    host.arm(list(2, 0));
    assert_eq!(host.broken(), 0);
    host.fill(gpus, 1, 1);
    host.arm(list(3, 0));
    assert_eq!(host.broken(), 0, "the GPU writes there");
    host.fill(a, 1, 1);
    host.arm(list(4, 0));
    assert_eq!(host.broken(), 1);
    host.fill(b, 1, 1);
    host.write(b, 4);
    assert_eq!(host.broken(), 2);
    // Announced, it is fine.
    host.fill(b, 1, 2);
    host.arm(list(5, 0));
    assert_eq!(host.broken(), 2);
}

#[test]
fn reset_forgets_everything() {
    let host = Host::new();
    host.make_volatile(&[page(0)], GpuUse::VertexData);
    let armed = host.arm(list(2, 1));
    host.guard.use_snapshot(armed.snapshot.clone());
    host.guard.note_cpu_written(page(0), 4);
    host.guard.set_surface_cells(page(0), 4, true);
    host.guard.reset();
    host.fill(page(0), 1, 9);
    assert_eq!(host.read(page(0), 1), [9]);
    assert!(!host.guard.is_volatile(page(0), 1) && !host.guard.touches_covered(page(0), 4));
    assert_eq!(host.guard.write_counts(page(0), 4), WriteCounts::default());
    host.guard.track_references(true);
    host.guard.note_gpu_read(page(0), 64, GpuUse::VertexData);
    host.arm(list(1, 0));
    assert!(host.is_armed(page(0)));
}

/// The race the guard is for: the emulation thread writes as fast as it can, the decoder is behind and has to
/// see memory as it was at each hand-over. Announced writes to armed pages wait, those to volatile ones do not.
#[test]
fn the_decoder_sees_memory_as_it_was_handed_over() {
    const ROUNDS: u64 = 20_000;
    const USED: u32 = 6;
    let host = Host::new();
    let done = AtomicU64::new(0);
    let waits = AtomicU32::new(0);
    std::thread::scope(|scope| {
        let (queue, work) = mpsc::sync_channel::<(u64, [u8; USED as usize], Option<Arc<GpuSnapshot>>)>(8);
        let (host, done) = (&host, &done);
        scope.spawn(move || {
            for (serial, expected, snapshot) in work {
                host.guard.set_reader_is_transfer(false);
                host.guard.use_snapshot(snapshot);
                for i in 0..USED {
                    let start = page(i).offset(serial as u32 * 52 % 0xF00);
                    host.guard.note_gpu_read(start, 128, GpuUse::Texture);
                    let got = host.read(start, 128);
                    // The first time nothing holds the page yet: see `GuardFigures::first_reads`.
                    if serial > 1 {
                        assert_eq!(got, [expected[i as usize]; 128], "command {serial}, page {i}");
                    }
                }
                host.guard.use_snapshot(None);
                done.store(serial, std::sync::atomic::Ordering::Release);
            }
        });
        let done = || done.load(std::sync::atomic::Ordering::Acquire);
        let mut content = [0u8; USED as usize];
        for serial in 1..=ROUNDS {
            let snapshot = host.arm(list(serial - 1, done())).snapshot;
            queue.send((serial, content, snapshot)).unwrap();
            while serial == 1 && done() < 1 {
                std::thread::yield_now();
            }
            // Some pages each time, others seldom, one never.
            for i in (0..USED - 1).filter(|i| serial % (1 << (2 * i)) == 0) {
                if host.is_armed(page(i)) {
                    waits.fetch_add(1, Relaxed);
                    while done() < serial {
                        std::thread::yield_now();
                    }
                    host.write(page(i), PAGE_SIZE);
                }
                content[i as usize] = content[i as usize].wrapping_add(1);
                host.fill(page(i), PAGE_SIZE, content[i as usize]);
            }
            if serial % 4 == 0 {
                host.vblank();
            }
        }
    });
    assert_eq!(host.broken(), 0);
    let waits = waits.load(Relaxed);
    assert!(waits > 0 && u64::from(waits) < ROUNDS / 10, "{waits} waits");
}

/// Marks and cells are changed by both threads. The words computed last have to agree with the marks.
#[test]
fn guard_words_settle_after_a_race() {
    let table = Table::new();
    let (guard, p) = (&table.host.guard, page(4));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..20_000u32 {
                guard.set_surface_cells(p.offset(i % 64), 200, i % 2 == 0);
            }
            guard.set_surface_cells(p, PAGE_SIZE, false);
            guard.set_surface_cells(p.offset(8), 8, true);
        });
        for i in 0..20_000u32 {
            guard.set_page_marks(p, GuardedMarks { watched: i % 3 == 0, armed: i % 2 == 0, shut: i % 5 == 0 });
            let _ = guard.touches_covered(p, 300);
        }
        guard.set_page_marks(p, GuardedMarks::default());
    });
    assert_eq!(table.words(p), (1, !0));
    let slot = guard.cells.find_edge(cell_page(p).unwrap(), 0).unwrap();
    assert_eq!(slot.for_write.load(Relaxed), 0xFF00);
}

#[test]
fn a_moved_slice_keeps_its_length() {
    let (from, to) = ([1u8; 5], [2u8; 5]);
    let word = std::ptr::without_provenance::<u8>(from.len());
    let slice = [[from.as_ptr(), word], [word, from.as_ptr()]]
        .iter()
        // SAFETY: two words, neither of them null, and `moved_to` checks the size.
        .map(|words| unsafe { std::mem::transmute_copy::<[*const u8; 2], GuestSlice<'_>>(words) })
        .find(|slice| slice.as_ptr() == from.as_ptr())
        .unwrap();
    let moved = moved_to(slice, NonNull::from(&to).cast());
    assert_eq!((moved.as_ptr(), moved.len()), (to.as_ptr(), to.len()));
}
