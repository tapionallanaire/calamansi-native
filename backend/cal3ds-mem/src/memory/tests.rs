// SPDX-License-Identifier: GPL-3.0-or-later
// Ported in part from azahar-rf src/tests/core/memory. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-memory`: tests. The guard is a stand-in with byte-exact ranges, and the GPU one that
//! remembers its calls.

use super::*;
use crate::gpu_guard::{ArmRequest, GpuUse, GuardedMarks};
use cal3ds_common::logging::checked::{Role, set_role};
use std::collections::HashMap;
use std::sync::Weak;
use std::sync::atomic::AtomicUsize;

/// Small deterministic generator (xorshift64*).
struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, end: u32) -> u32 {
        (self.next() >> 32) as u32 % end
    }
}

type Ranges = Vec<std::ops::Range<u32>>;

fn touches(ranges: &Ranges, addr: PAddr, len: u32) -> bool {
    ranges.iter().any(|r| r.start < addr.0 + len && r.end > addr.0)
}

#[derive(Default)]
struct Guard {
    memory: OnceLock<Weak<GuestMemory>>,
    state: Mutex<GuardState>,
}
#[derive(Default)]
struct GuardState {
    covered: Ranges,
    written: Ranges,
    late: Ranges,
    /// Pages.
    newer: Vec<u32>,
    referenced: Vec<(std::ops::Range<u32>, GpuWait)>,
    marks: HashMap<u32, GuardedMarks>,
    calls: Vec<String>,
}

impl GuardRules for Arc<Guard> {
    fn set_page_marks(&self, addr: PAddr, marks: GuardedMarks) {
        self.state.lock().marks.insert(addr.0, marks);
    }
    fn set_plugin_framebuffer(&self, _shown: bool) {}
    fn describe(&self, _addr: PAddr) -> u32 {
        0
    }
    fn note_holds_newer(&self, addr: PAddr, len: u32, newer: bool) {
        let pages = addr.0 >> PAGE_BITS..=(addr.0 + len - 1) >> PAGE_BITS;
        let have = &mut self.state.lock().newer;
        have.retain(|page| !pages.contains(page));
        have.extend(pages.filter(|_| newer));
    }
    fn holds_newer(&self, addr: PAddr) -> bool {
        self.state.lock().newer.contains(&(addr.0 >> PAGE_BITS))
    }
    fn touches_covered(&self, addr: PAddr, len: u32) -> bool {
        touches(&self.state.lock().covered, addr, len)
    }
    fn touches_gpu_written(&self, addr: PAddr, len: u32) -> bool {
        touches(&self.state.lock().written, addr, len)
    }
    fn write_wait_on_reference(&self, addr: PAddr, len: u32) -> Option<GpuWait> {
        self.state.lock().referenced.iter().find(|(r, _)| r.start < addr.0 + len && r.end > addr.0).map(|(_, w)| *w)
    }
    fn is_exempt_read(&self, addr: PAddr, len: u32) -> bool {
        self.state.lock().late.iter().any(|r| r.start <= addr.0 && r.end >= addr.0 + len)
    }
    fn want_volatile(&self, addr: PAddr, len: u32) {
        self.state.lock().calls.push(format!("volatile {:x}+{len:x}", addr.0));
    }
    fn note_wait_for_gpu_written(&self, addr: PAddr, len: u32) {
        self.state.lock().calls.push(format!("gpu-written {:x}+{len:x}", addr.0));
    }
    fn disarm_range(&self, addr: PAddr, len: u32, written: bool) {
        self.state.lock().calls.push(format!("release {:x}+{len:x} {written}", addr.0));
        let memory = self.memory.get().and_then(Weak::upgrade).unwrap();
        memory.mark(addr, len, PageMark::Armed, false);
        memory.mark(addr, len, PageMark::Shut, false);
    }
}

fn guarded(memory: &Arc<GuestMemory>) -> Arc<Guard> {
    let guard = Arc::<Guard>::default();
    guard.memory.set(Arc::downgrade(memory)).unwrap();
    assert!(memory.test_guard.set(Box::new(guard.clone())).is_ok());
    guard
}

/// Remembers its calls. `newer` is what a surface holds: a flush of any of it puts it into memory.
#[derive(Default)]
struct Gpu {
    calls: Mutex<Vec<String>>,
    pending: AtomicBool,
    memory: OnceLock<Weak<GuestMemory>>,
    newer: Mutex<Option<(u32, Vec<u8>)>>,
}
impl Gpu {
    fn call(&self, text: String) {
        self.calls.lock().push(text);
    }
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.calls.lock())
    }
    fn write_back(&self, addr: u32, len: u32) {
        let newer = self.newer.lock().take_if(|(start, data)| addr < *start + data.len() as u32 && *start < addr + len);
        if let Some((start, data)) = newer {
            assert!(self.memory.get().unwrap().upgrade().unwrap().write_phys_from_gpu(PAddr(start), &data));
        }
    }
}
impl RasterizerHooks for Gpu {
    fn flush(&self, addr: PAddr, len: u32) {
        self.call(format!("flush {:x}+{len:x}", addr.0));
        self.write_back(addr.0, len);
    }
    fn invalidate(&self, addr: PAddr, len: u32) {
        self.call(format!("invalidate {:x}+{len:x}", addr.0));
    }
    fn flush_and_invalidate(&self, addr: PAddr, len: u32) {
        self.call(format!("flush+invalidate {:x}+{len:x}", addr.0));
        self.write_back(addr.0, len);
    }
    fn has_pending(&self) -> bool {
        self.pending.load(Ordering::Relaxed)
    }
    fn wait_idle(&self, why: GpuWait) {
        self.call(format!("wait {why:?}"));
        self.pending.store(false, Ordering::Relaxed);
    }
    fn note_access(&self, why: GpuWait) {
        self.call(format!("note {why:?}"));
    }
    fn note_game_access(&self, addr: PAddr, len: u32, write: bool) {
        self.call(format!("game {:x}+{len:x} {write}", addr.0));
    }
    fn read_reg(&self, addr: VAddr) -> u32 {
        self.call(format!("read reg {:x}", addr.0));
        0x1234_5678
    }
    fn write_reg(&self, addr: VAddr, value: u32) {
        self.call(format!("write reg {:x} = {value:x}", addr.0));
    }
}

struct Console {
    memory: Arc<GuestMemory>,
    space: AddressSpace,
    guard: Arc<Guard>,
    gpu: Arc<Gpu>,
}

/// Main memory and VRAM mapped where games have them.
fn console() -> Console {
    let memory = GuestMemory::new(true).unwrap();
    let guard = guarded(&memory);
    let gpu = Arc::<Gpu>::default();
    gpu.memory.set(Arc::downgrade(&memory)).unwrap();
    let table = PageTable::new();
    memory.register_table(&table);
    let space = memory.space(&table);
    space.map(VAddr(LINEAR_HEAP_VADDR), 0x10_0000, PAddr(FCRAM_PADDR));
    space.map(VAddr(NEW_LINEAR_HEAP_VADDR), 0x10_0000, PAddr(FCRAM_PADDR));
    space.map(VAddr(VRAM_VADDR), VRAM_SIZE, PAddr(VRAM_PADDR));
    memory.bind_rasterizer(gpu.clone());
    Console { memory, space, guard, gpu }
}

const LINEAR: u32 = LINEAR_HEAP_VADDR;

#[test]
fn shared_between_threads() {
    fn check<T: Send + Sync>() {}
    check::<GuestMemory>();
    check::<AddressSpace>();
}

/// `memory.IsValidVirtualAddress`, without the kernel around it.
#[test]
fn only_what_is_mapped_is_valid() {
    let memory = GuestMemory::new(true).unwrap();
    let space = memory.space(&PageTable::new());
    for addr in [
        PROCESS_IMAGE_VADDR,
        HEAP_VADDR,
        LINEAR_HEAP_VADDR,
        VRAM_VADDR,
        CONFIG_MEMORY_VADDR,
        SHARED_PAGE_VADDR,
        TLS_AREA_VADDR,
    ] {
        assert!(!space.is_mapped(VAddr(addr), 1));
        assert_eq!(space.try_read::<u32>(VAddr(addr)), None);
        assert_eq!(space.read::<u32>(VAddr(addr)), 0);
        assert_eq!(space.to_phys(VAddr(addr)), None);
    }
    space.map(VAddr(CONFIG_MEMORY_VADDR), CONFIG_MEMORY_SIZE + SHARED_PAGE_SIZE, PAddr(AXI_WRAM_PADDR));
    space.map(VAddr(VRAM_VADDR), VRAM_SIZE, PAddr(VRAM_PADDR));
    assert!(space.is_mapped(VAddr(CONFIG_MEMORY_VADDR), 0x2000));
    assert!(!space.is_mapped(VAddr(CONFIG_MEMORY_VADDR), 0x2001));
    assert!(space.is_mapped(VAddr(VRAM_VADDR), VRAM_SIZE));
    // The kernel does not map IO, and neither does this.
    space.map(VAddr(IO_AREA_VADDR), IO_AREA_SIZE, PAddr(IO_AREA_PADDR));
    assert!(!space.is_mapped(VAddr(IO_AREA_VADDR), 1));

    let cleared = memory.space(&PageTable::new());
    cleared.map(VAddr(VRAM_VADDR), PAGE_SIZE, PAddr(VRAM_PADDR));
    cleared.set_watchpoint(VAddr(VRAM_VADDR), 4, true);
    cleared.clear();
    assert!(!cleared.is_mapped(VAddr(VRAM_VADDR), 1));
    assert_eq!(cleared.to_phys(VAddr(VRAM_VADDR)), None);
    // The old watch does not stand in the way of a new one.
    cleared.map(VAddr(VRAM_VADDR), PAGE_SIZE, PAddr(VRAM_PADDR));
    cleared.set_watchpoint(VAddr(VRAM_VADDR), 4, true);
    assert_eq!(cleared.table.kind(VRAM_VADDR), PageKind::Watchpoint);

    space.unmap(VAddr(CONFIG_MEMORY_VADDR), CONFIG_MEMORY_SIZE);
    assert!(!space.is_mapped(VAddr(CONFIG_MEMORY_VADDR), 1));
    assert!(space.is_mapped(VAddr(SHARED_PAGE_VADDR), 1));
    assert_eq!(space.to_phys(VAddr(SHARED_PAGE_VADDR + 5)), Some(PAddr(AXI_WRAM_PADDR + 0x1005)));
}

/// `MemorySystem cross-page scalar Read/Write splits cleanly across page boundaries`.
#[test]
fn scalars_across_pages() {
    let memory = GuestMemory::new(true).unwrap();
    let space = memory.space(&PageTable::new());
    // Next to each other in the process and not in memory.
    let (a, b) = (PAddr(FCRAM_PADDR + 0x50000), PAddr(FCRAM_PADDR + 0x54000));
    let guard = a.offset(PAGE_SIZE);
    memory.write_phys(guard, &[0xAA; PAGE]);
    let base = VAddr(HEAP_VADDR);
    space.map(base, PAGE_SIZE, a);
    space.map(base.offset(PAGE_SIZE), PAGE_SIZE, b);
    let bytes = |addr: PAddr, offset: u32| memory.phys(addr, PAGE_SIZE).unwrap().read::<u8>(offset as usize).unwrap();

    let at = base.offset(PAGE_SIZE - 2);
    space.write(at, 0x1122_3344u32);
    assert_eq!([bytes(a, 0xFFE), bytes(a, 0xFFF), bytes(b, 0), bytes(b, 1)], [0x44, 0x33, 0x22, 0x11]);
    assert_eq!([bytes(guard, 0), bytes(guard, 1)], [0xAA; 2]);
    assert_eq!(space.read::<u32>(at), 0x1122_3344);

    let at = base.offset(PAGE_SIZE - 4);
    space.write(at, 0x0102_0304_0506_0708u64);
    assert_eq!([bytes(a, 0xFFC), bytes(b, 3), bytes(guard, 0)], [8, 1, 0xAA]);
    assert_eq!(space.read::<u64>(at), 0x0102_0304_0506_0708);
    assert!(space.write_exclusive(at, 7u64, 0x0102_0304_0506_0708));
    assert!(!space.write_exclusive(at, 9u64, 0x0102_0304_0506_0708));
    assert_eq!(space.read::<u64>(at), 7);

    // The part beyond the last mapped page reads as zero and is not written.
    let at = base.offset(2 * PAGE_SIZE - 2);
    space.write(at, u32::MAX);
    assert_eq!(space.try_read::<u32>(at), Some(0xFFFF));
}

#[test]
fn physical_ranges() {
    let memory = GuestMemory::new(true).unwrap();
    let ends = [
        (FCRAM_PADDR, FCRAM_N3DS_SIZE),
        (VRAM_PADDR, VRAM_SIZE),
        (N3DS_EXTRA_RAM_PADDR, N3DS_EXTRA_RAM_SIZE),
        (DSP_RAM_PADDR, DSP_RAM_SIZE),
    ];
    let (pool, size) = memory.host_pool();
    assert_eq!((pool.as_ptr() as usize % PAGE, size % PAGE), (0, 0));
    for (start, size) in ends {
        let all = memory.phys(PAddr(start), size).unwrap();
        assert_eq!(all.len(), size as usize);
        assert_eq!(memory.phys_of_host(all.as_ptr()), Some(PAddr(start)));
        assert_eq!(memory.phys_of_host(unsafe { all.as_ptr().add(size as usize - 1) }), Some(PAddr(start + size - 1)));
        assert!(memory.phys(PAddr(start), size + 1).is_none());
        assert!(memory.phys(PAddr(start + size - 4), 5).is_none());
        assert_eq!(memory.phys_len_from(PAddr(start + size - 4)), 4);
        // An open right bound is fine as such.
        assert!(memory.phys(PAddr(start + size), 0).is_some());
        assert!(memory.phys(PAddr(start - 1), 1).is_none());
        assert_eq!(memory.phys_len_from(PAddr(start - 1)), 0);
    }
    assert_eq!(memory.phys_len_from(PAddr(VRAM_PADDR_END)), 0);
    assert_eq!(memory.phys_of_host([0u8].as_ptr()), None);

    let slice = memory.phys(PAddr(VRAM_PADDR), 16).unwrap();
    assert!(memory.write_phys(PAddr(VRAM_PADDR + 4), &[1, 2, 3, 4]));
    assert_eq!(slice.read::<u32>(4), Some(0x0403_0201));
    assert_eq!(slice.read::<u32>(13), None);
    let mut out = [9; 4];
    assert!(slice.copy_to(2, &mut out) && out == [0, 0, 1, 2]);
    assert!(!slice.copy_to(14, &mut out) && out == [0, 0, 1, 2]);
    assert!(slice.sub(17, 0).is_none() && slice.sub(usize::MAX, 2).is_none());
    assert_eq!(slice.sub(16, 0).unwrap().len(), 0);
}

#[test]
fn fixed_translation() {
    for (virt, phys) in [
        (LINEAR_HEAP_VADDR, FCRAM_PADDR),
        (LINEAR_HEAP_VADDR_END - 1, FCRAM_PADDR_END - 1),
        (NEW_LINEAR_HEAP_VADDR_END - 1, FCRAM_N3DS_PADDR_END - 1),
        (VRAM_VADDR + 5, VRAM_PADDR + 5),
        (IO_AREA_VADDR_END - 1, IO_AREA_PADDR_END - 1),
        (N3DS_EXTRA_RAM_VADDR, N3DS_EXTRA_RAM_PADDR),
        (DSP_RAM_VADDR, DSP_RAM_PADDR),
    ] {
        assert_eq!(linear_to_phys(VAddr(virt)), Some(PAddr(phys)));
        assert_eq!(phys_to_linear(PAddr(phys)), Some(VAddr(virt)));
    }
    assert_eq!(linear_to_phys(VAddr(NEW_LINEAR_HEAP_VADDR)), Some(PAddr(FCRAM_PADDR)));
    assert_eq!(linear_to_phys(VAddr(HEAP_VADDR)), None);
    assert_eq!(phys_to_linear(PAddr(FCRAM_N3DS_PADDR_END)), None);
}

/// Every operation against a plain array, with pages that show the same memory, pages that are not mapped,
/// and marks that come and go.
#[test]
fn behaves_like_an_array_of_bytes() {
    let Console { memory, space, guard, .. } = console();
    // What the guard knows only decides who hears of an access, never its result.
    guard.state.lock().covered = vec![FCRAM_PADDR + 0x100..FCRAM_PADDR + 0x2340];
    let other = memory.space(&PageTable::new());
    memory.register_table(&other.table);
    // Windows of both processes on eight pages of memory. Page 3 of each is a hole.
    let heap = |page: u32| [5, 0, 2, 9, 2, 7][page as usize];
    for page in [0, 1, 2, 4, 5] {
        space.map(VAddr(HEAP_VADDR + page * PAGE_SIZE), PAGE_SIZE, PAddr(FCRAM_PADDR + heap(page) * PAGE_SIZE));
    }
    other.map(VAddr(LINEAR), 0x8000, PAddr(FCRAM_PADDR));
    other.unmap(VAddr(LINEAR + 0x3000), PAGE_SIZE);

    let mut model = vec![0u8; 0x8000];
    let spaces = [&space, &other];
    // Where a byte of a window is in memory.
    let place = |window: usize, addr: u32| -> Option<usize> {
        let (page, offset) = (addr / PAGE_SIZE, (addr % PAGE_SIZE) as usize);
        match window {
            0 => (page < 6 && page != 3).then(|| heap(page) as usize * PAGE + offset),
            1 => (page < 8).then(|| page as usize * PAGE + offset),
            _ => (page < 8 && page != 3).then(|| page as usize * PAGE + offset),
        }
    };
    let windows = [(0, HEAP_VADDR, 0x6000), (0, LINEAR, 0x8000), (1, LINEAR, 0x8000)];
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    for step in 0..60_000 {
        let window = random.below(3) as usize;
        let (process, base, size) = windows[window];
        let near_a_border = random.below(2) == 0;
        let at = if near_a_border {
            (random.below(size >> 12) * PAGE_SIZE + 0xFF8 + random.below(8)) % size
        } else {
            random.below(size)
        };
        let (space, addr) = (spaces[process], VAddr(base + at));
        let value = random.next();
        // Its first page decides whether an access is refused as a whole.
        let read = |model: &[u8], len: u32| {
            let len = if place(window, at).is_some() { len } else { 0 };
            (0..len).fold(0u64, |v, i| v | u64::from(place(window, at + i).map_or(0, |p| model[p])) << (8 * i))
        };
        // The window ends at 0x8000 for the array but goes on in the linear heap.
        let fits = |len: u32| at + len <= size;
        match random.below(12) {
            0 if fits(1) => assert_eq!(u64::from(space.read::<u8>(addr)), read(&model, 1), "{step}"),
            1 if fits(2) => assert_eq!(u64::from(space.read::<u16>(addr)), read(&model, 2), "{step}"),
            2 if fits(4) => assert_eq!(u64::from(space.read::<u32>(addr)), read(&model, 4), "{step}"),
            3 if fits(8) => assert_eq!(space.read::<u64>(addr), read(&model, 8), "{step} {window} {at:#x}"),
            n @ 4..=6 => {
                let len = [1, 4, 8][n as usize - 4];
                if fits(len) {
                    match len {
                        1 => space.write(addr, value as u8),
                        4 => space.write(addr, value as u32),
                        _ => space.write(addr, value),
                    }
                    for i in 0..len {
                        if place(window, at).is_some()
                            && let Some(p) = place(window, at + i)
                        {
                            model[p] = (value >> (8 * i)) as u8;
                        }
                    }
                }
            }
            7 => {
                let len = random.below(0x2800).min(size - at);
                let mut out = vec![0xEE; len as usize];
                space.read_block(addr, &mut out);
                for (i, byte) in out.iter().enumerate() {
                    assert_eq!(*byte, place(window, at + i as u32).map_or(0, |p| model[p]), "{step}");
                }
            }
            8 => {
                let len = random.below(0x2800).min(size - at);
                let data: Vec<u8> = (0..len).map(|i| (value >> (i % 57)) as u8).collect();
                let zero = random.below(3) == 0;
                if zero {
                    space.zero_block(addr, len)
                } else {
                    space.write_block(addr, &data)
                }
                for i in 0..len {
                    if let Some(p) = place(window, at + i) {
                        model[p] = if zero { 0 } else { data[i as usize] };
                    }
                }
            }
            9 => {
                // From the linear heap of one process to the lower half of the other's.
                let (from, to) = (0x5000 + random.below(0x2000), random.below(0x1800));
                let len = random.below(0x1000);
                spaces[0].copy_block(spaces[1], VAddr(LINEAR + to), VAddr(LINEAR + from), len);
                model.copy_within(from as usize..(from + len) as usize, to as usize);
            }
            10 => {
                let mark = [PageMark::Cached, PageMark::Readable, PageMark::Watched, PageMark::Armed, PageMark::Shut]
                    [random.below(5) as usize];
                let on = random.below(2) == 0;
                memory.mark(PAddr(FCRAM_PADDR + random.below(0x7000)), random.below(0x1000) + 1, mark, on);
            }
            _ => {
                let expected = if random.below(2) == 0 { read(&model, 4) as u32 } else { value as u32 };
                let aligned = at & 3 == 0;
                if fits(4) && aligned && place(window, at).is_some() {
                    let stored = space.write_exclusive(addr, !expected, expected);
                    assert_eq!(stored, u64::from(expected) == read(&model, 4), "{step}");
                    if stored {
                        let p = place(window, at).unwrap();
                        model[p..p + 4].copy_from_slice(&(!expected).to_le_bytes());
                    }
                }
            }
        }
    }
    let mut end = vec![0; model.len()];
    assert!(memory.phys(PAddr(FCRAM_PADDR), 0x8000).unwrap().copy_to(0, &mut end));
    assert!(end == model);
}

#[test]
fn marks_decide_kind_and_pointer() {
    let Console { memory, space, guard, .. } = console();
    let page = PAddr(FCRAM_PADDR + 0x3000);
    let (low, high) = (LINEAR + 0x3000, NEW_LINEAR_HEAP_VADDR + 0x3000);
    let mut random = Random(77);
    let mut have = [false; 5];
    let marks = [PageMark::Cached, PageMark::Readable, PageMark::Watched, PageMark::Armed, PageMark::Shut];
    for _ in 0..500 {
        let which = random.below(5) as usize;
        have[which] = random.below(2) == 0;
        memory.mark(page.offset(random.below(PAGE_SIZE)), 1, marks[which], have[which]);
        have[1] &= have[0];
        let special = have[0] || have[2] || have[3] || have[4];
        for addr in [low, high] {
            assert_eq!(space.table.kind(addr), if special { PageKind::Cached } else { PageKind::Memory });
            assert_eq!(space.table.ptr(addr).is_null(), special);
            assert_eq!(space.to_phys(VAddr(addr + 7)), Some(page.offset(7)));
            assert_eq!(space.table.kind(addr + PAGE_SIZE), PageKind::Memory);
            let through = if have[0] { have[1] } else { have[2] || have[3] };
            assert_eq!(reads_through(space.table.kind(addr), memory.marks.get(addr)), through && !have[4]);
        }
        let told = GuardedMarks { watched: have[2], armed: have[3], shut: have[4] };
        assert_eq!(guard.state.lock().marks[&page.0], told);
        assert_eq!(memory.describe_page(VAddr(low)), have.iter().rev().fold(0, |bits, on| bits << 1 | u32::from(*on)));
    }
    // A table that is mapped while pages are marked shows it at once; the program's own memory does not.
    memory.mark(page, 1, PageMark::Cached, true);
    let late = memory.space(&PageTable::new());
    late.map(VAddr(low), PAGE_SIZE, page);
    late.map(VAddr(HEAP_VADDR), PAGE_SIZE, page);
    assert_eq!([late.table.kind(low), late.table.kind(HEAP_VADDR)], [PageKind::Cached, PageKind::Memory]);
    // Unmapped pages stay so.
    memory.register_table(&late.table);
    memory.mark(PAddr(VRAM_PADDR), 1, PageMark::Cached, true);
    assert_eq!(late.table.kind(VRAM_VADDR), PageKind::Unmapped);
}

#[test]
fn what_the_gpu_hears_of() {
    let Console { memory, space, guard, gpu } = console();
    let base = PAddr(FCRAM_PADDR + 0x5000);
    let at = |offset: u32| VAddr(LINEAR + 0x5000 + offset);
    space.write(at(0), 1u8);
    assert!(gpu.take().is_empty(), "a plain page");

    // A surface in the middle of the page.
    memory.mark(base, PAGE_SIZE, PageMark::Cached, true);
    guard.state.lock().covered = vec![base.0 + 0x410..base.0 + 0x800];
    space.write(at(0x400), 1u64);
    assert!(gpu.take().is_empty(), "beside the surface, in the same cell");
    space.write(at(0x40C), 1u64);
    let write = ["wait WriteSurface", "game 2000540c+8 true", "invalidate 2000540c+8"];
    assert_eq!(gpu.take(), write);
    // Nothing is known of the page yet, so a read beside the surface lets the rasterizer look at it.
    space.read::<u32>(at(0));
    assert_eq!(gpu.take(), ["wait ReadGpuNewer", "game 20005000+4 false", "flush 20005000+4"]);
    guard.state.lock().newer = vec![base.0 >> PAGE_BITS];
    for n in 1..=256 {
        space.read::<u32>(at(0));
        assert_eq!(gpu.take().len(), if n == 256 { 3 } else { 0 }, "one read in 256");
    }
    space.read::<u32>(at(0x7FE));
    assert_eq!(gpu.take()[0], "wait ReadGpuNewer");
    // Given late, unless the range goes on after that.
    guard.state.lock().late = vec![base.0 + 0x500..base.0 + 0x600];
    space.read::<u32>(at(0x5FC));
    assert!(gpu.take().is_empty());
    space.read::<u32>(at(0x5FE));
    assert_eq!(gpu.take().len(), 3);
    // Readable: no reads, all writes. And the rasterizer looks at it anew.
    memory.mark(base, PAGE_SIZE, PageMark::Readable, true);
    assert!(guard.state.lock().newer.is_empty());
    space.read::<u32>(at(0x700));
    assert!(gpu.take().is_empty());
    space.write(at(0x700), 0u8);
    assert_eq!(gpu.take()[0], "wait WriteSurface");
    memory.mark(base, PAGE_SIZE, PageMark::Cached, false);

    // Watched: writes only.
    guard.state.lock().covered.clear();
    memory.mark(base, PAGE_SIZE, PageMark::Watched, true);
    space.write(at(0), 0u8);
    assert_eq!(gpu.take()[0], "wait WriteWatched");
    space.read::<u8>(at(0));
    assert_eq!(gpu.take()[0], "wait ReadWatched");
    assert_eq!((memory.take_announced(), memory.take_announced()), ([5, 3], [0, 0]));
    memory.mark(base, PAGE_SIZE, PageMark::Watched, false);
}

#[test]
fn what_queued_work_uses() {
    let Console { memory, space, guard, gpu } = console();
    let base = PAddr(VRAM_PADDR + 0x5000);
    let at = |offset: u32| VAddr(VRAM_VADDR + 0x5000 + offset);
    let guard_calls = || std::mem::take(&mut guard.state.lock().calls);

    // Armed: what queued work reads.
    guard.state.lock().referenced = vec![(base.0 + 0x100..base.0 + 0x180, GpuWait::WriteIndexData)];
    memory.mark(base, PAGE_SIZE, PageMark::Armed, true);
    gpu.pending.store(true, Ordering::Relaxed);
    space.read::<u32>(at(0x100));
    assert!(gpu.take().is_empty() && guard_calls().is_empty(), "reads of armed pages are free");
    space.write(at(0x200), 0u32);
    assert_eq!(gpu.take(), ["note WriteBesideReference"]);
    assert_eq!(guard_calls(), ["volatile 18005200+4"]);
    assert_eq!(space.table.kind(at(0).0), PageKind::Cached, "still armed for what is queued");
    space.write(at(0x140), 0u32);
    assert_eq!(gpu.take(), ["wait WriteIndexData", "game 18005140+4 true", "invalidate 18005140+4"]);
    assert_eq!(guard_calls(), ["release 18005140+4 true"]);
    assert_eq!(space.table.kind(at(0).0), PageKind::Memory, "free until the next hand-over");
    // Nothing queued: free without a wait.
    memory.mark(base, PAGE_SIZE, PageMark::Armed, true);
    space.write(at(0x200), 0u32);
    assert_eq!(
        (gpu.take(), guard_calls()),
        (vec!["note WriteBesideReference".into()], vec!["release 18005200+4 true".into()])
    );

    // Shut: what queued work writes.
    guard.state.lock().written = vec![base.0 + 0x410..base.0 + 0x480];
    memory.mark(base, PAGE_SIZE, PageMark::Shut, true);
    gpu.pending.store(true, Ordering::Relaxed);
    space.write(at(0x40C), 0u32);
    space.read::<u32>(at(0x480));
    assert_eq!(gpu.take(), ["note BesideGpuWritten"; 2]);
    space.write(at(0x40E), 0u32);
    assert_eq!(gpu.take(), ["wait WriteGpuWritten", "game 1800540e+4 true", "invalidate 1800540e+4"]);
    assert_eq!(guard_calls(), ["gpu-written 1800540e+4", "release 1800540e+4 true"]);
    memory.mark(base, PAGE_SIZE, PageMark::Shut, true);
    space.read::<u8>(at(0x410));
    assert_eq!(gpu.take()[0], "wait ReadGpuWritten");
}

#[test]
fn reads_see_what_the_gpu_drew() {
    let Console { memory, space, guard, gpu } = console();
    let base = PAddr(FCRAM_PADDR + 0x7000);
    let newer = |space: &AddressSpace| {
        guard.state.lock().covered = vec![base.0..base.0 + 0x2000];
        memory.mark(base, 0x2000, PageMark::Cached, true);
        space.zero_block(VAddr(LINEAR + 0x7000), 0x2000);
        *gpu.newer.lock() = Some((base.0, vec![0x5A; 0x2000]));
    };
    newer(&space);
    assert_eq!(space.read::<u32>(VAddr(LINEAR + 0x7FFE)), 0x5A5A_5A5A);
    newer(&space);
    let mut out = [0; 0x30];
    space.read_block(VAddr(NEW_LINEAR_HEAP_VADDR + 0x7FF0), &mut out);
    assert_eq!(out, [0x5A; 0x30]);
    newer(&space);
    space.copy_block(&space, VAddr(VRAM_VADDR), VAddr(LINEAR + 0x8000), 4);
    assert_eq!(space.read::<u32>(VAddr(VRAM_VADDR)), 0x5A5A_5A5A);
    newer(&space);
    space.flush_gpu(VAddr(LINEAR + 0x7000), 1, false);
    assert_eq!(memory.phys(base, 4).unwrap().read::<u32>(0), Some(0x5A5A_5A5A));
    // A new mapping writes surfaces back first, except within a checkpoint.
    newer(&space);
    gpu.take();
    space.unmap(VAddr(LINEAR + 0x7000), PAGE_SIZE);
    assert_eq!(
        gpu.take(),
        ["wait MapPages", "wait WriteSurface", "game 20007000+1000 true", "flush+invalidate 20007000+1000"]
    );
    assert_eq!(memory.phys(base, 4).unwrap().read::<u32>(0), Some(0x5A5A_5A5A));
    memory.set_checkpoint_mode(true);
    space.map(VAddr(LINEAR + 0x7000), PAGE_SIZE, base);
    assert_eq!(gpu.take()[3], "invalidate 20007000+1000");
}

#[test]
fn device_writes_are_announced() {
    let Console { memory, guard, gpu, .. } = console();
    // Across the end of the smaller heap: the second half has only the larger one.
    let border = FCRAM_PADDR_END - 8;
    assert!(memory.write_phys(PAddr(border), &[1; 16]));
    assert!(gpu.take().is_empty());
    memory.mark(PAddr(border), 16, PageMark::Cached, true);
    guard.state.lock().covered = vec![border..border + 16];
    assert!(memory.write_phys(PAddr(border), &[2; 16]));
    assert_eq!(
        gpu.take().into_iter().filter(|c| c.starts_with("inv")).collect::<Vec<_>>(),
        ["invalidate 27fffff8+8", "invalidate 28000000+8"]
    );
    assert!(memory.write_phys_from_gpu(PAddr(border), &[3; 16]));
    assert!(gpu.take().is_empty());

    let mut write = memory.begin_write(PAddr(border), 4).unwrap();
    assert_eq!(gpu.take().len(), 3, "before");
    write.write(1, &[7, 8]);
    assert!(gpu.take().is_empty());
    drop(write);
    assert_eq!(gpu.take().len(), 3, "after");
    assert_eq!(memory.phys(PAddr(border), 4).unwrap().read::<[u8; 4]>(0), Some([3, 7, 8, 3]));
    assert!(memory.begin_write(PAddr(FCRAM_N3DS_PADDR_END - 2), 4).is_none());
}

#[test]
fn luma_alias_goes_past_the_page_table() {
    let Console { memory, space, guard, gpu } = console();
    let page = PAddr(FCRAM_PADDR + 0x9000);
    memory.mark(page, 1, PageMark::Cached, true);
    guard.state.lock().covered = vec![page.0..page.0 + 0x1000];
    space.write(VAddr(0x8000_0000 | page.0), 0xABCD_1234u32);
    assert_eq!(gpu.take()[2], "invalidate 20009000+4");
    assert_eq!(space.read::<u32>(VAddr(0x8000_0000 | page.0)), 0xABCD_1234);
    assert!(gpu.take().is_empty());
    assert_eq!(space.read::<u32>(VAddr(0xAFFF_FFFE)), 0, "past the end");

    let register = VAddr(0x8000_0000 | (IO_AREA_PADDR + 0x30_0478));
    space.write(register, 0x55u32);
    assert_eq!(space.read::<u32>(register), 0x1234_5678);
    assert_eq!(space.read::<u8>(register), 0x78);
    assert_eq!(gpu.take(), ["write reg 1ef00478 = 55", "read reg 1ef00478", "read reg 1ef00478"]);
    assert_eq!(space.try_read::<u32>(VAddr(0xC000_0000)), None, "no alias");
}

#[test]
fn plugin_framebuffer_has_its_own_marks() {
    let Console { memory, space, gpu, guard, .. } = console();
    let frame = PAddr(FCRAM_PADDR + 0x2_0000);
    memory.set_plugin_framebuffer(Some(frame));
    space.map(VAddr(PLUGIN_3GX_FB_VADDR), 0x2000, frame);
    gpu.take();
    memory.mark(frame.offset(0x1000), 1, PageMark::Cached, true);
    guard.state.lock().covered = vec![frame.0 + 0x1000..frame.0 + 0x2000];
    assert_eq!(space.table.kind(PLUGIN_3GX_FB_VADDR + 0x1000), PageKind::Cached);
    assert_eq!(space.table.kind(LINEAR + 0x2_1000), PageKind::Memory);
    space.write(VAddr(PLUGIN_3GX_FB_VADDR + 0x1004), 3u32);
    assert_eq!(gpu.take()[2], "invalidate 20021004+4");
    assert_eq!(space.read::<u32>(VAddr(LINEAR + 0x2_1004)), 3);
}

#[test]
fn watchpoints_are_counted_and_told() {
    let Console { memory, space, .. } = console();
    let told = Arc::new(Mutex::new(Vec::new()));
    let log = told.clone();
    space.set_watch_handler(Some(Arc::new(move |addr, len, kind| log.lock().push((addr.0, len, kind)))));
    let base = LINEAR + 0xA000;
    let addr = VAddr(base + 0xFFC);
    space.write(addr, 5u32);
    space.set_watchpoint(addr, 8, true);
    space.set_watchpoint(addr, 4, true);
    assert_eq!([space.table.kind(base), space.table.kind(base + PAGE_SIZE)], [PageKind::Watchpoint; 2]);
    assert_eq!(space.read::<u32>(addr), 5);
    space.write(addr, 6u32);
    assert!(space.write_exclusive(addr, 7u32, 6));
    assert_eq!(space.to_phys(addr), Some(PAddr(FCRAM_PADDR + 0xAFFC)));
    // The rasterizer's marks come and go meanwhile.
    memory.mark(PAddr(FCRAM_PADDR + 0xA000), 1, PageMark::Watched, true);
    assert_eq!(space.table.kind(base), PageKind::CachedWatchpoint);
    assert_eq!(space.read::<u32>(addr), 7);
    memory.mark(PAddr(FCRAM_PADDR + 0xA000), 1, PageMark::Watched, false);
    assert_eq!(space.table.kind(base), PageKind::Watchpoint);
    space.read_block(addr, &mut [0; 8]);
    use AccessKind::*;
    let at = addr.0;
    assert_eq!(std::mem::take(&mut *told.lock()), [(at, 4, Read), (at, 4, Write), (at, 4, Write), (at, 4, Read)]);

    space.set_watchpoint(addr, 8, false);
    assert_eq!([space.table.kind(base), space.table.kind(base + PAGE_SIZE)], [PageKind::Watchpoint, PageKind::Memory]);
    space.set_watchpoint(addr, 4, false);
    assert_eq!(space.table.kind(base), PageKind::Memory);
    assert_eq!(space.read::<u32>(addr), 7);
    assert!(told.lock().is_empty());

    // Unmapped accesses are told too; a watch there is refused.
    space.set_watchpoint(VAddr(0x100), 4, true);
    space.read::<u16>(VAddr(0x100));
    space.write(VAddr(0x100), 1u8);
    assert!(space.write_exclusive(VAddr(0x100), 1u32, 0));
    assert_eq!(*told.lock(), [(0x100, 2, Read), (0x100, 1, Write), (0x100, 4, Write)]);
}

#[test]
fn strings_end_at_a_zero_or_the_limit() {
    let Console { space, .. } = console();
    space.write_block(VAddr(LINEAR + 0xFFE), b"name\0rest");
    assert_eq!(space.read_c_string(VAddr(LINEAR + 0xFFE), 20), b"name");
    assert_eq!(space.read_c_string(VAddr(LINEAR + 0xFFE), 3), b"nam");
}

struct Log(Mutex<Vec<(u32, u32)>>);
impl WriteLog for Log {
    fn before_write(&self, addr: PAddr, len: u32) {
        self.0.lock().push((addr.0, len));
    }
    fn view_made_writable(&self, _: *const u8, _: *mut u8, offset: usize, len: usize) {
        self.0.lock().push((offset as u32 | 1 << 31, len as u32));
    }
}

#[test]
fn run_ahead_hears_of_every_write() {
    let Console { memory, space, .. } = console();
    let log = Arc::new(Log(Mutex::default()));
    space.write(VAddr(LINEAR), 1u32);
    memory.set_write_log(Some(log.clone()));
    space.write(VAddr(LINEAR + 4), 1u32);
    space.write_block(VAddr(LINEAR + 0xFFF), &[1, 2]);
    space.zero_block(VAddr(NEW_LINEAR_HEAP_VADDR + 0x10), 3);
    space.write_exclusive(VAddr(LINEAR + 8), 1u32, 0);
    memory.write_phys(PAddr(VRAM_PADDR), &[1]);
    memory.write_phys_from_gpu(PAddr(VRAM_PADDR + 1), &[1]);
    memory.mark(PAddr(FCRAM_PADDR), 1, PageMark::Cached, true);
    space.write(VAddr(LINEAR + 12), 1u8);
    // Once, before the bytes change; not when it ends.
    memory.begin_write(PAddr(VRAM_PADDR + 8), 4).unwrap().write(0, &[1; 4]);
    let (f, v) = (FCRAM_PADDR, VRAM_PADDR);
    let want = [
        (f + 4, 4),
        (f + 0xFFF, 1),
        (f + 0x1000, 1),
        (f + 0x10, 3),
        (f + 8, 4),
        (v, 1),
        (v + 1, 1),
        (f + 12, 1),
        (v + 8, 4),
    ];
    assert_eq!(std::mem::take(&mut *log.0.lock()), want);
    memory.set_write_log(None);
    space.write(VAddr(LINEAR + 4), 1u32);
    assert!(log.0.lock().is_empty());
}

#[test]
fn states_bring_memory_back() {
    let make = |new_3ds: bool| {
        let memory = GuestMemory::new(new_3ds).unwrap();
        guarded(&memory);
        for (i, (_, region)) in memory.regions().into_iter().enumerate() {
            let addr = memory.phys_of_host(region.as_ptr()).unwrap();
            memory.write_phys(addr.offset(region.len() as u32 - 1), &[i as u8 + 1]);
        }
        memory.set_plugin_framebuffer(Some(PAddr(FCRAM_PADDR + 0x1000)));
        memory
    };
    // An Old 3DS, because it is the smaller one.
    let memory = make(false);
    let sizes: Vec<_> = memory.regions().iter().map(|(addr, region)| (addr.0, region.len() as u32)).collect();
    assert_eq!(
        sizes,
        [(FCRAM_PADDR, FCRAM_SIZE), (VRAM_PADDR, VRAM_SIZE), (DSP_RAM_PADDR, DSP_RAM_SIZE), (AXI_WRAM_PADDR, 0x2000)]
    );
    assert_eq!(GuestMemory::new(true).unwrap().regions().len(), 5);
    let mut state = Vec::new();
    memory.save(&mut StateWriter::new(&mut state, StateMode::SaveState));

    let loaded = GuestMemory::new(true).unwrap();
    guarded(&loaded);
    let table = PageTable::new();
    loaded.register_table(&table);
    loaded.mark(PAddr(VRAM_PADDR), 1, PageMark::Watched, true);
    loaded.reset_for_state_load();
    assert!(loaded.tables.lock().is_empty() && loaded.marks.get(VRAM_VADDR) == 0);
    let short = &state[..state.len() - 1];
    assert_eq!(loaded.load(&mut StateReader::new(short, StateMode::SaveState)), Err(StateError::Truncated));
    loaded.load(&mut StateReader::new(&state, StateMode::SaveState)).unwrap();
    assert_eq!(loaded.plugin_framebuffer(), Some(PAddr(FCRAM_PADDR + 0x1000)));
    for (i, (addr, size)) in sizes.into_iter().enumerate() {
        assert_eq!(loaded.phys(PAddr(addr + size - 1), 1).unwrap().read::<u8>(0), Some(i as u8 + 1));
    }

    let mut checkpoint = Vec::new();
    memory.save(&mut StateWriter::new(&mut checkpoint, StateMode::RunAhead));
    assert!(checkpoint.len() < 64);
    memory.set_plugin_framebuffer(None);
    memory.load(&mut StateReader::new(&checkpoint, StateMode::RunAhead)).unwrap();
    assert!(memory.plugin_framebuffer().is_some());
}

/// The decoder thread marks and unmarks pages under accesses of the emulation thread.
#[test]
fn marks_change_under_accesses() {
    let Console { memory, space, .. } = console();
    let stop = AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            let mut on = false;
            while !stop.load(Ordering::Relaxed) {
                on = !on;
                memory.mark(PAddr(FCRAM_PADDR), 0x3000, PageMark::Watched, on);
            }
        });
        for i in 0..200_000u32 {
            let addr = VAddr(LINEAR + i * 4 % 0x3000);
            space.write(addr, i);
            assert_eq!(space.try_read::<u32>(addr), Some(i));
            assert!(space.write_exclusive(addr, !i, i));
            if i % 64 == 0 {
                let mut out = [0; 4];
                space.read_block(addr, &mut out);
                assert_eq!(u32::from_le_bytes(out), !i);
            }
        }
        stop.store(true, Ordering::Relaxed);
    });
}

/// The view shows what the table says, page by page.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn the_host_view_follows_the_table() {
    use cal3ds_common::host::memory_view::{ACCESS_READ, ACCESS_WRITE};
    #[derive(Default)]
    struct Mirror(HashMap<usize, (usize, bool)>);
    impl ViewMirror for Arc<Mutex<Mirror>> {
        fn map(&mut self, offset: usize, backing_offset: usize, len: usize, writable: bool) {
            for page in (0..len).step_by(PAGE) {
                self.lock().0.insert(offset + page, (backing_offset + page, writable));
            }
        }
        fn unmap(&mut self, offset: usize, len: usize) {
            self.lock().0.retain(|at, _| *at < offset || *at >= offset + len);
        }
        fn reset(&mut self) {
            self.lock().0.clear();
        }
    }

    let Console { memory, space, .. } = console();
    memory.mark(PAddr(FCRAM_PADDR), 0x2000, PageMark::Watched, true);
    let view = space.host_view().expect("a view");
    assert_eq!(view.base.as_ptr() as u64 % (1 << 32), 0);
    assert_eq!(space.host_view().unwrap().base, view.base);
    let mirror = Arc::new(Mutex::new(Mirror::default()));
    space.set_view_mirror(Some(Box::new(mirror.clone())));
    let log = Arc::new(Log(Mutex::default()));
    memory.set_write_log(Some(log.clone()));

    let check = || {
        let pool = memory.host_pool().0.as_ptr() as usize;
        for page in (LINEAR >> 12..(LINEAR >> 12) + 0x110).chain([0, HEAP_VADDR >> 12, VRAM_VADDR >> 12, 0xFFFFF]) {
            let addr = page << 12;
            let access = unsafe { *view.access.add(page as usize) };
            let marks = memory.marks.get(addr);
            let want = match space.table.kind(addr) {
                PageKind::Memory => ACCESS_READ | ACCESS_WRITE,
                kind if reads_through(kind, marks) => ACCESS_READ,
                _ => 0,
            };
            assert_eq!(access, want, "{addr:#x}");
            let shown = mirror.lock().0.get(&(addr as usize)).copied();
            assert_eq!(shown.is_some(), want != 0);
            if let Some((backing_offset, writable)) = shown {
                assert_eq!(writable, want & ACCESS_WRITE != 0);
                let phys = space.to_phys(VAddr(addr)).unwrap();
                assert_eq!(memory.phys_of_host((pool + backing_offset) as *const u8), Some(phys));
                // Through the view and through the pool: the same bytes.
                let seen = unsafe { view.base.as_ptr().add(addr as usize + 8).cast::<u32>().read_volatile() };
                assert_eq!(Some(seen), memory.phys(phys.offset(8), 4).unwrap().read(0));
            }
        }
    };
    for page in 0..0x100 {
        memory.write_phys(PAddr(FCRAM_PADDR + page * PAGE_SIZE + 8), &page.to_le_bytes());
    }
    check();
    let mut random = Random(4242);
    for _ in 0..300 {
        let (start, len) = (random.below(0x20) * PAGE_SIZE, (random.below(8) + 1) * PAGE_SIZE);
        let on = random.below(2) == 0;
        let virt = VAddr(LINEAR + start);
        match random.below(7) {
            0 => space.unmap(virt, len),
            1 => space.map(virt, len, PAddr(FCRAM_PADDR + start)),
            2 => space.set_watchpoint(virt, PAGE_SIZE, on),
            n => {
                let mark = [PageMark::Cached, PageMark::Readable, PageMark::Watched, PageMark::Shut][n as usize - 3];
                memory.mark(PAddr(FCRAM_PADDR + start), len, mark, on);
            }
        }
        check();
    }
    space.map(VAddr(HEAP_VADDR), PAGE_SIZE, PAddr(FCRAM_PADDR + 0x5_0000));
    assert!(log.0.lock().contains(&(HEAP_VADDR | 1 << 31, PAGE_SIZE)));
    unsafe { view.base.as_ptr().add(HEAP_VADDR as usize).cast::<u32>().write_volatile(0xFEED) };
    assert_eq!(space.read::<u32>(VAddr(HEAP_VADDR)), 0xFEED);
    assert_eq!(memory.phys(PAddr(FCRAM_PADDR + 0x5_0000), 4).unwrap().read::<u32>(0), Some(0xFEED));
    space.clear();
    assert!(mirror.lock().0.is_empty());
    assert!((0..PAGE_COUNT).all(|page| unsafe { *view.access.add(page) } == 0));
    space.map(VAddr(HEAP_VADDR), PAGE_SIZE, PAddr(FCRAM_PADDR + 0x5_0000));
    assert_eq!(unsafe { view.base.as_ptr().add(HEAP_VADDR as usize).cast::<u32>().read_volatile() }, 0xFEED);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn a_descriptor_only_when_asked() {
    assert_eq!(GuestMemory::new(true).unwrap().backing_descriptor(), None);
    let memory = GuestMemory::with_descriptor(true).unwrap();
    let (fd, size) = memory.backing_descriptor().unwrap();
    assert_eq!(size, memory.host_pool().1);
    memory.write_phys(PAddr(FCRAM_PADDR + 0x1000), &[0x77]);
    let again = unsafe { libc::mmap(null_mut(), PAGE, libc::PROT_READ, libc::MAP_SHARED, fd, 0x1000) };
    assert_eq!(unsafe { *again.cast::<u8>() }, 0x77);
    unsafe { libc::munmap(again, PAGE) };
    memory.close_backing_descriptor();
    assert_eq!(memory.backing_descriptor(), None);
    assert!(memory.write_guard().is_some());
}

/// A client that opens its page at the first store, as Run-Ahead does.
struct Opener {
    page: usize,
    faults: AtomicUsize,
    writes: AtomicUsize,
}
impl Opener {
    fn protect(&self, open: bool) {
        #[cfg(unix)]
        unsafe {
            let how = if open { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_NONE };
            assert_eq!(libc::mprotect(self.page as *mut _, PAGE, how), 0);
        }
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, PAGE_READWRITE, VirtualProtect};
            let mut old = 0;
            let how = if open { PAGE_READWRITE } else { PAGE_NOACCESS };
            assert_ne!(VirtualProtect(self.page as *const _, PAGE, how, &mut old), 0);
        }
    }
}
impl FaultClient for Opener {
    fn fault(&self, addr: *const u8, write: bool, context: *mut std::ffi::c_void) -> bool {
        if addr as usize & !(PAGE - 1) != self.page || context.is_null() {
            return false;
        }
        self.faults.fetch_add(1, Ordering::Relaxed);
        self.writes.fetch_add(usize::from(write), Ordering::Relaxed);
        self.protect(true);
        true
    }
}

#[test]
fn faults_go_to_the_client_that_knows_them() {
    let memory = GuestMemory::new(false).unwrap();
    let page = |n: u32| memory.phys(PAddr(DSP_RAM_PADDR + n * PAGE_SIZE), PAGE_SIZE).unwrap().as_ptr() as usize;
    let clients: Vec<_> = (0..3)
        .map(|n| Arc::new(Opener { page: page(n), faults: AtomicUsize::new(0), writes: AtomicUsize::new(0) }))
        .collect();
    let handles: Vec<Arc<dyn FaultClient>> = clients.iter().map(|c| c.clone() as _).collect();
    for (client, handle) in clients.iter().zip(&handles) {
        add_fault_client(handle.clone());
        client.protect(false);
    }
    // Knows the page of the first one too, and is asked before it.
    let early = Arc::new(Opener { page: page(0), faults: AtomicUsize::new(0), writes: AtomicUsize::new(0) });
    let early_handle: Arc<dyn FaultClient> = early.clone();
    unsafe {
        (clients[2].page as *mut u32).write_volatile(9);
        assert_eq!((clients[0].page as *const u32).read_volatile(), 0);
    }
    let count = |n: usize| (clients[n].faults.load(Ordering::Relaxed), clients[n].writes.load(Ordering::Relaxed));
    assert_eq!([count(0), count(1), count(2)], [(1, 0), (0, 0), (1, 1)]);
    add_fault_client_first(early_handle.clone());
    clients[0].protect(false);
    assert_eq!(unsafe { (clients[0].page as *const u32).read_volatile() }, 0);
    assert_eq!((count(0), early.faults.load(Ordering::Relaxed)), ((1, 0), 1));
    for handle in handles.iter().chain([&early_handle]) {
        remove_fault_client(handle);
    }
    drop(handles);
    assert!(clients.iter().all(|client| Arc::strong_count(client) == 1));
    clients[1].protect(true);
    assert_eq!(unsafe { (clients[2].page as *const u32).read_volatile() }, 9);
}

/// The real guard and the real pages: arming, the wait of a write, the copy the decoder reads, a late write.
#[test]
fn the_decoder_reads_what_was_there_at_the_hand_over() {
    set_role(Role::Emulation);
    let memory = GuestMemory::new(true).unwrap();
    let gpu = Arc::<Gpu>::default();
    let table = PageTable::new();
    memory.register_table(&table);
    let space = memory.space(&table);
    let page = PAddr(FCRAM_PADDR + 0x5000);
    let at = VAddr(LINEAR + 0x5000);
    space.map(at, PAGE_SIZE, page);
    memory.bind_rasterizer(gpu.clone());
    memory.guard.track_references(true);
    let hand_over = |serial| {
        gpu.pending.store(true, Ordering::Relaxed);
        memory.guard.arm(&ArmRequest {
            serial,
            for_list: true,
            for_transfer: false,
            queued_before: serial - 1,
            done: serial - 1,
            source: None,
            written: &[],
            narrow: false,
        })
    };
    let decoder_reads = || memory.gpu_read(page, 8, GpuUse::VertexData).unwrap().read::<u64>(0);

    space.write(at, 1u64);
    assert_eq!(decoder_reads(), Some(1));
    assert!(hand_over(1).snapshot.is_none());
    assert_eq!(table.kind(at.0), PageKind::Cached);
    // The page is armed: the write waits for the decoder, and the page is the game's until the next hand-over.
    space.write(at, 2u64);
    assert!(gpu.take().contains(&"wait WriteVertexData".into()));
    assert_eq!(table.kind(at.0), PageKind::Memory);

    // Now it is known to be written all the time, so the decoder gets a copy, and nothing waits.
    let armed = hand_over(2);
    assert_eq!((armed.snapshot_pages, armed.snapshot_bytes), (1, PAGE_SIZE.into()));
    space.write(at, 3u64);
    assert!(gpu.take().is_empty());
    memory.guard.use_snapshot(armed.snapshot);
    let copy = memory.gpu_read(page.offset(4), 12, GpuUse::VertexData).unwrap();
    assert_eq!((copy.len(), copy.read::<u32>(12)), (12, None));
    assert_eq!(decoder_reads(), Some(2));
    memory.guard.use_snapshot(None);
    assert_eq!(decoder_reads(), Some(3));

    memory.guard.exempt_reads(page, 8);
    memory.guard.post_late_write(page, vec![4; 8]);
    assert_eq!(space.read::<u64>(at), 3);
    memory.guard.apply_late_writes(&memory);
    assert_eq!(space.read::<u64>(at), 0x0404_0404_0404_0404);

    // Quiet for long enough, the page is armed again. A state that is loaded then finds neither marks nor references.
    for _ in 0..40 {
        memory.guard.apply_late_writes(&memory);
        hand_over(3);
    }
    assert_ne!(memory.describe_page(at), 0);
    memory.guard.disarm_all();
    assert_eq!(memory.describe_page(at), 0);
    hand_over(4);
    assert_ne!(memory.describe_page(at), 0);
    memory.reset_for_state_load();
    assert_eq!(memory.describe_page(at), 0);
    assert!(hand_over(5).snapshot.is_none());
    assert_eq!(memory.describe_page(at), 0);
    assert_eq!(decoder_reads(), Some(0x0404_0404_0404_0404));
}

/// With the real guard: every access that its table lets the native runner make by itself is one the rasterizer
/// would not have been told of.
#[test]
fn the_runners_table_agrees_with_what_is_announced() {
    set_role(Role::Emulation);
    let mut random = Random(0xC0FFEE);
    let mut alone = [0; 2];
    let mut handed = 0;
    let table = PageTable::new();
    for round in 0..150 {
        let memory = GuestMemory::with_descriptor(true).unwrap();
        let gpu = Arc::<Gpu>::default();
        memory.register_table(&table);
        let space = memory.space(&table);
        memory.bind_rasterizer(gpu.clone());
        let (base, virt, page) = match round % 2 {
            0 => (FCRAM_PADDR + 0x4000, LINEAR + 0x4000, 4),
            _ => (VRAM_PADDR + 0x4000, VRAM_VADDR + 0x4000, (FCRAM_N3DS_SIZE >> PAGE_BITS) as usize + 4),
        };
        space.map(VAddr(virt), PAGE_SIZE, PAddr(base));
        memory.guard.track_references(true);

        let [first, second, written, read] = std::array::from_fn(|_| {
            let start = random.below(PAGE_SIZE);
            (PAddr(base + start), (1 + random.below(0x300)).min(PAGE_SIZE - start))
        });
        let bits = random.next();
        let has = |bit: u32| bits >> bit & 1 != 0;
        memory.mark(PAddr(base), 1, PageMark::Cached, true);
        for (_, (addr, len)) in [(0, first), (1, second)].into_iter().filter(|(bit, _)| has(*bit)) {
            memory.guard.set_surface_cells(addr, len, true);
        }
        if has(2) {
            memory.note_gpu_written(written.0, written.1);
        }
        if has(3) {
            memory.guard.note_gpu_read(read.0, read.1, GpuUse::Texture);
        }
        memory.guard.arm(&ArmRequest {
            serial: 1,
            for_list: true,
            for_transfer: true,
            queued_before: 0,
            done: 0,
            source: None,
            written: &[],
            narrow: false,
        });
        if has(4) {
            memory.mark(PAddr(base), 1, PageMark::Watched, true);
        }
        if has(5) {
            memory.guard.note_holds_newer(PAddr(base), 1, true);
        }
        if has(6) {
            memory.guard.exempt_reads(second.0, second.1);
        }

        let layout = memory.write_guard().unwrap();
        let pool = memory.host_pool().0.as_ptr();
        // SAFETY: inside the pool, by the layout.
        let word = |at: usize| unsafe { pool.add(at).cast::<u64>().read() };
        let slot_of = |cell: u32| {
            let key = page as u64 * 64 + u64::from(cell) + 1;
            (0..layout.edge_slots).map(|slot| layout.edge_offset + slot * 40).find(|&slot| word(slot) == key)
        };
        for _ in 0..40 {
            let offset = random.below(PAGE_SIZE);
            let (cell, byte) = (offset / 64, offset % 64);
            for (which, write) in [(0, true), (1, false)] {
                // An access may let go of the page.
                gpu.pending.store(true, Ordering::Relaxed);
                let described = memory.describe_page(VAddr(virt + offset));
                let mut hands_over = word(layout.offset + page * 16 + which * 8) >> cell & 1 != 0;
                assert_eq!(described >> (8 + which) & 1 != 0, hands_over);
                if hands_over && let Some(slot) = slot_of(cell) {
                    hands_over = word(slot + 24 + which * 8) >> byte & 1 != 0;
                }
                if hands_over {
                    handed += 1;
                    continue;
                }
                gpu.take();
                // One in 256 is announced for no reason.
                memory.unannounced_reads.store(0, Ordering::Relaxed);
                if write {
                    space.write(VAddr(virt + offset), 0u8);
                } else {
                    space.read::<u8>(VAddr(virt + offset));
                }
                let calls = gpu.take();
                assert!(
                    calls.is_empty() || calls == ["note BesideGpuWritten"],
                    "{round} {bits:#x} {write} {offset:#x} {described:#x} {calls:?}"
                );
                alone[which] += 1;
            }
        }
        memory.unregister_table(&table);
        space.clear();
    }
    assert!(alone[0] > 300 && alone[1] > 300 && handed > 300, "{alone:?} {handed}");
}
