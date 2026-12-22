// SPDX-License-Identifier: GPL-3.0-or-later
//! The cases of `src/tests/core/memory/vm_manager.cpp`, and comparisons with simple models of the same thing.

use super::*;
use crate::errors::*;
use crate::objects::{Thread, ThreadStatus};
use crate::timing::{CLOCK_HZ, MAX_SLICE, ms_to_cycles};
use cal3ds_api::{ResultCode, State, StateMode, StateReader, StateWriter};
use cal3ds_common::speculation;
use cal3ds_mem::GuestMemory;

const RW: u32 = perm::READ | perm::WRITE;
const RAM: PAddr = PAddr(FCRAM_PADDR);
const HEAP: VAddr = VAddr(HEAP_VADDR);

struct Random(u64);
impl Random {
    fn below(&mut self, end: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as u32 % end
    }
}

fn vm() -> VmManager {
    let mem = GuestMemory::new(false).unwrap();
    let table = new_page_table();
    mem.register_table(&table);
    VmManager::new(mem.space(&table))
}
fn area(vm: &VmManager, at: VAddr) -> (u32, u32, VmaState, u32) {
    let area = vm.find(at).unwrap();
    (area.base.0, area.size, area.state, area.permissions)
}

mod vm_manager {
    use super::*;

    fn mapped() -> VmManager {
        let mut vm = vm();
        vm.map(HEAP, RAM, PAGE_SIZE, RW, VmaState::Private).unwrap();
        vm
    }

    #[test]
    fn map() {
        let vm = mapped();
        let expected =
            Vma { base: HEAP, size: PAGE_SIZE, backing: Some(RAM), permissions: RW, state: VmaState::Private };
        assert_eq!(vm.find(HEAP), Some(&expected));
        assert_eq!(vm.find(HEAP.offset(0xFFF)), Some(&expected));
        assert_eq!(vm.space.to_phys(HEAP.offset(4)), Some(RAM.offset(4)));
        assert_eq!(area(&vm, VAddr(0)), (0, HEAP_VADDR, VmaState::Free, 0));
        assert_eq!(vm.find(VAddr(VmManager::MAX_ADDRESS)), None);
        assert!(vm.find(VAddr(VmManager::MAX_ADDRESS - 1)).is_some());
    }

    #[test]
    fn unmap() {
        let mut vm = mapped();
        assert_eq!(vm.unmap(HEAP, PAGE_SIZE), Ok(()));
        assert_eq!(vm.find(HEAP), Some(&Vma { size: VmManager::MAX_ADDRESS, ..Vma::default() }));
        assert!(!vm.space.is_mapped(HEAP, 1));
        assert_eq!(vm.unmap(HEAP, PAGE_SIZE), Err(INVALID_ADDRESS_STATE));
    }

    /// A checkpoint does not have the page table.
    #[test]
    fn a_change_aborts_a_frame_of_run_ahead() {
        let mut vm = mapped();
        let areas: Vec<Vma> = vm.areas().copied().collect();
        speculation::set_active(true);
        assert_eq!(vm.unmap(VAddr(0), PAGE_SIZE), Err(INVALID_ADDRESS_STATE));
        assert!(!speculation::take_abort());
        vm.unmap(HEAP, PAGE_SIZE).unwrap();
        assert!(speculation::take_abort());
        vm.map(HEAP, RAM, PAGE_SIZE, RW, VmaState::Private).unwrap();
        assert!(speculation::take_abort());
        vm.restore(&areas);
        assert!(!speculation::take_abort());
        speculation::set_active(false);
    }

    #[test]
    fn permissions() {
        let mut vm = mapped();
        assert_eq!(vm.reprotect(HEAP, PAGE_SIZE, perm::EXECUTE), Ok(()));
        assert_eq!(area(&vm, HEAP).3, perm::EXECUTE);
        assert!(vm.take_code_changes().is_empty());
        assert_eq!(vm.reprotect(HEAP, PAGE_SIZE, RW), Ok(()));
        assert_eq!(vm.take_code_changes(), [(HEAP, PAGE_SIZE)]);
        assert_eq!(vm.unmap(HEAP, PAGE_SIZE), Ok(()));
    }

    #[test]
    fn state() {
        use VmaState::{Aliased, Locked, Private};
        let change = |target, expected, new| {
            let mut vm = mapped();
            let result = vm.change_state(target, PAGE_SIZE, expected, new);
            let now = area(&vm, HEAP);
            (result, now.2, now.3)
        };
        let after = (Aliased, perm::EXECUTE);
        assert_eq!(change(VAddr(0xFFFF_FFFF), (Locked, RW), after), (Err(INVALID_ADDRESS), Private, RW));
        assert_eq!(change(HEAP, (Private, 0), (Locked, perm::WRITE)), (Ok(()), Locked, perm::WRITE));
        assert_eq!(change(HEAP, (Private, RW), after), (Ok(()), Aliased, perm::EXECUTE));
        assert_eq!(change(HEAP, (Private, perm::EXECUTE), after), (Err(INVALID_ADDRESS_STATE), Private, RW));
        assert_eq!(change(HEAP, (Locked, RW), after), (Err(INVALID_ADDRESS_STATE), Private, RW));
        assert_eq!(INVALID_ADDRESS_STATE, ResultCode(0xE0A0_1BF5));
    }
}

#[test]
fn bad_ranges_are_refused_and_change_nothing() {
    let mut vm = vm();
    let mut map = |at, size| vm.map(VAddr(at), RAM, size, RW, VmaState::Private);
    assert_eq!(map(0x1001, PAGE_SIZE), Err(MISALIGNED_ADDRESS));
    assert_eq!(map(0x1000, 0x10), Err(MISALIGNED_SIZE));
    assert_eq!(map(0x1000, 0), Err(MISALIGNED_SIZE));
    assert_eq!(map(0x4000_0000, PAGE_SIZE), Err(INVALID_ADDRESS));
    assert_eq!(map(0x3FFF_F000, 0x2000), Err(INVALID_ADDRESS_STATE));
    assert_eq!(map(0x3FFF_F000, 0xFFFF_F000), Err(INVALID_ADDRESS_STATE));
    assert_eq!(vm.areas().count(), 1);
    // One free page in the middle.
    vm.map(HEAP, RAM, PAGE_SIZE, RW, VmaState::Private).unwrap();
    vm.map(HEAP.offset(0x2000), RAM, PAGE_SIZE, RW, VmaState::Private).unwrap();
    assert_eq!(vm.unmap(HEAP, 0x3000), Err(INVALID_ADDRESS_STATE));
    assert_eq!(vm.map(HEAP.offset(0x1000), RAM, 0x2000, RW, VmaState::Private), Err(INVALID_ADDRESS_STATE));
    assert_eq!(vm.backing_blocks(HEAP, 0x3000), Err(INVALID_ADDRESS_STATE));
    assert_eq!(vm.areas().count(), 5);
}

#[test]
fn a_new_area_leaves_the_permissions_of_its_neighbour_alone() {
    let mut vm = vm();
    vm.map(HEAP, RAM, PAGE_SIZE, RW, VmaState::Private).unwrap();
    vm.map(HEAP.offset(PAGE_SIZE), RAM.offset(PAGE_SIZE), PAGE_SIZE, perm::READ, VmaState::Private).unwrap();
    assert_eq!(area(&vm, HEAP), (HEAP_VADDR, PAGE_SIZE, VmaState::Private, RW));
    vm.reprotect(HEAP.offset(PAGE_SIZE), PAGE_SIZE, RW).unwrap();
    assert_eq!(area(&vm, HEAP), (HEAP_VADDR, 2 * PAGE_SIZE, VmaState::Private, RW));
}

#[test]
fn map_to_free_takes_the_first_place_that_is_large_enough() {
    let mut vm = vm();
    let base = VAddr(IPC_MAPPING_VADDR);
    let mut map = |region, size| vm.map_to_free(base, region, RAM, size, VmaState::Shared);
    assert_eq!(map(0x8000, 0x3000), Ok(base));
    assert_eq!(map(0x8000, 0x1000), Ok(base.offset(0x3000)));
    assert_eq!(map(0x8000, 0x5000), Err(OUT_OF_MEMORY));
    vm.unmap(base.offset(0x1000), 0x2000).unwrap();
    // The hole that is too small is passed over.
    assert_eq!(vm.map_to_free(base, 0x8000, RAM, 0x3000, VmaState::Shared), Ok(base.offset(0x4000)));
    assert_eq!(vm.map_to_free(base, 0x8000, RAM, 0x2000, VmaState::Shared), Ok(base.offset(0x1000)));
    assert_eq!(OUT_OF_MEMORY, ResultCode(0xD860_07F3));
}

/// Same results as a list with an entry for each page.
#[test]
fn areas_agree_with_a_list_of_pages() {
    const PAGES: u32 = 24;
    type Page = Option<(u32, u32, VmaState)>;
    let mut random = Random(5);
    let mut vm = vm();
    let mut pages: Vec<Page> = vec![None; PAGES as usize];
    let states = [VmaState::Private, VmaState::Locked];
    let mut checkpoint = (Vec::new(), Vec::new());
    for step in 0..6000 {
        let first = random.below(PAGES);
        let count = 1 + random.below((PAGES - first).min(6));
        let (at, size) = (HEAP.offset(first * PAGE_SIZE), count * PAGE_SIZE);
        let range = first as usize..(first + count) as usize;
        let (state, permissions) = (states[random.below(2) as usize], random.below(8));
        let all_mapped = pages[range.clone()].iter().all(Option::is_some);
        let ok_if = |ok: bool| if ok { Ok(()) } else { Err(INVALID_ADDRESS_STATE) };
        match random.below(5) {
            0 | 1 => {
                // Often what follows from the address, so that areas join.
                let from = if random.below(3) == 0 { random.below(PAGES) } else { first };
                let ok = pages[range.clone()].iter().all(Option::is_none);
                let result = vm.map(at, RAM.offset(from * PAGE_SIZE), size, permissions, state);
                assert_eq!(result, ok_if(ok));
                if ok {
                    range.zip(from..).for_each(|(page, from)| pages[page] = Some((from, permissions, state)));
                }
            }
            2 => {
                assert_eq!(vm.unmap(at, size), ok_if(all_mapped));
                if all_mapped {
                    pages[range].fill(None);
                }
            }
            3 => {
                assert_eq!(vm.reprotect(at, size, permissions), ok_if(all_mapped));
                if all_mapped {
                    pages[range].iter_mut().flatten().for_each(|page| page.1 = permissions);
                }
            }
            _ => {
                let new = (states[random.below(2) as usize], random.below(8));
                let fits = |page: &Page| page.is_some_and(|(_, p, s)| s == state && p & permissions == permissions);
                let ok = pages[range.clone()].iter().all(fits);
                assert_eq!(vm.change_state(at, size, (state, permissions), new), ok_if(ok));
                if ok {
                    pages[range].iter_mut().flatten().for_each(|page| (page.2, page.1) = new);
                }
            }
        }
        if step % 50 == 10 {
            checkpoint = (vm.areas().copied().collect(), pages.clone());
        } else if step % 50 == 20 {
            let changes = vm.changes();
            vm.restore(&checkpoint.0);
            pages.clone_from(&checkpoint.1);
            assert_eq!(vm.changes(), changes);
        }

        let mut end = 0;
        let mut last: Option<Vma> = None;
        for area in vm.areas() {
            assert_eq!(area.base.0, end);
            end += area.size;
            if let Some(last) = last {
                let same_memory = match (last.backing, area.backing) {
                    (Some(a), Some(b)) => a.offset(last.size) == b,
                    (a, b) => a == b,
                };
                assert!(!same_memory || (last.permissions, last.state) != (area.permissions, area.state));
            }
            last = Some(*area);
        }
        assert_eq!(end, VmManager::MAX_ADDRESS);
        for (index, page) in (0..).zip(&pages) {
            let at = HEAP.offset(index * PAGE_SIZE);
            let area = vm.find(at).unwrap();
            let memory = page.map(|(from, ..)| RAM.offset(from * PAGE_SIZE));
            assert_eq!(area.backing.map(|backing| backing.offset(at.0 - area.base.0)), memory);
            assert_eq!(vm.space.to_phys(at), memory);
            let (permissions, state) = page.map_or((0, VmaState::Free), |(_, p, s)| (p, s));
            assert_eq!((area.permissions, area.state), (permissions, state));
        }
    }
}

#[test]
fn heap_from_the_top_and_linear_from_the_bottom() {
    let mut region = MemoryRegion::new(RAM, 0x8000);
    assert_eq!(region.allocate_heap(0x2000), [(RAM.offset(0x6000), 0x2000)]);
    assert_eq!(region.allocate_heap(0x3000), [(RAM.offset(0x3000), 0x3000)]);
    assert_eq!(region.allocate_linear_any(0x1000), Some(RAM));
    assert_eq!(region.allocate_linear_any(0x3000), None);
    assert_eq!(region.allocate_heap(0x3000), []);
    assert_eq!(region.used, 0x6000);
    region.free(RAM.offset(0x6000), 0x2000);
    // Two holes: the higher one first, but in the order of addresses.
    assert_eq!(region.allocate_heap(0x3000), [(RAM.offset(0x2000), 0x1000), (RAM.offset(0x6000), 0x2000)]);
    assert_eq!(region.allocate_linear_top(0x1000), Some(RAM.offset(0x1000)));
    assert_eq!((region.used, region.allocate_linear_top(0x1000)), (0x8000, None));
    // Not allocated, twice, or not here.
    region.free(RAM.offset(0x6000), 0x1000);
    region.free(RAM.offset(0x5000), 0x2000);
    region.free(RAM.offset(0x7000), 0x2000);
    assert_eq!(region.used, 0x7000);
    assert!(!region.allocate_linear(0x5000, 0x2000));
    assert!(region.allocate_linear(0x6000, 0x1000));
    assert_eq!(region.allocate_heap(0), []);
    assert_eq!(region.used, 0x8000);
}

/// Same results as a list with an entry for each page.
#[test]
fn a_region_agrees_with_a_list_of_pages() {
    const PAGES: usize = 40;
    let mut random = Random(9);
    let mut region = MemoryRegion::new(RAM, PAGES as u32 * PAGE_SIZE);
    let mut taken = [false; PAGES];
    let mut held: Vec<(PAddr, u32)> = Vec::new();
    let page_of = |addr: PAddr| ((addr.0 - FCRAM_PADDR) / PAGE_SIZE) as usize;
    for _ in 0..20_000 {
        let count = 1 + random.below(6) as usize;
        let size = count as u32 * PAGE_SIZE;
        let free_run = |start: &usize| start + count <= PAGES && taken[*start..start + count].iter().all(|t| !t);
        let got = match random.below(6) {
            0 => {
                let mut expected: Vec<usize> = (0..PAGES).rev().filter(|page| !taken[*page]).take(count).collect();
                expected.reverse();
                if expected.len() < count {
                    expected.clear();
                }
                let blocks = region.allocate_heap(size);
                let pages: Vec<usize> = blocks
                    .iter()
                    .flat_map(|&(at, len)| (0..(len / PAGE_SIZE) as usize).map(move |i| page_of(at) + i))
                    .collect();
                assert_eq!(pages, expected);
                blocks
            }
            1 => {
                let addr = region.allocate_linear_any(size);
                assert_eq!(addr.map(page_of), (0..PAGES).find(free_run));
                addr.map(|addr| (addr, size)).into_iter().collect()
            }
            2 => {
                let addr = region.allocate_linear_top(size);
                assert_eq!(addr.map(page_of), (0..PAGES).rev().find(free_run));
                addr.map(|addr| (addr, size)).into_iter().collect()
            }
            3 => {
                let start = random.below(PAGES as u32) as usize;
                let ok = region.allocate_linear(start as u32 * PAGE_SIZE, size);
                assert_eq!(ok, free_run(&start));
                if ok { vec![(RAM.offset(start as u32 * PAGE_SIZE), size)] } else { Vec::new() }
            }
            _ if !held.is_empty() => {
                let (addr, len) = held.swap_remove(random.below(held.len() as u32) as usize);
                region.free(addr, len);
                taken[page_of(addr)..][..(len / PAGE_SIZE) as usize].fill(false);
                Vec::new()
            }
            _ => Vec::new(),
        };
        for &(addr, len) in &got {
            taken[page_of(addr)..][..(len / PAGE_SIZE) as usize].fill(true);
        }
        held.extend(got);
        assert_eq!(region.used, taken.iter().filter(|t| **t).count() as u32 * PAGE_SIZE);
    }
}

#[test]
fn sets_of_blocks() {
    let mut blocks = Vec::new();
    for (at, len) in [(0x4000, 0x1000), (0x1000, 0x1000), (0x2000, 0x1000), (0x7000, 0), (0x3800, 0x1000)] {
        add_block(&mut blocks, PAddr(at), len);
    }
    assert_eq!(blocks, [(PAddr(0x1000), 0x2000), (PAddr(0x3800), 0x1800)]);
    remove_block(&mut blocks, PAddr(0x1800), 0x2800);
    assert_eq!(blocks, [(PAddr(0x1000), 0x800), (PAddr(0x4000), 0x1000)]);
    remove_block(&mut blocks, PAddr(0x4400), 0x100);
    assert_eq!(blocks, [(PAddr(0x1000), 0x800), (PAddr(0x4000), 0x400), (PAddr(0x4500), 0xB00)]);
    remove_block(&mut blocks, PAddr(0), 0x8000);
    assert_eq!(blocks, []);
}

struct Rig {
    k: Kernel,
    t: Timing,
}

impl Rig {
    fn new(mode: MemoryMode) -> Self {
        let mut k = Kernel::new(GuestMemory::new(mode.is_new_3ds()).unwrap(), 2);
        k.init_memory(mode, Some(1000));
        k.init_resource_limits();
        Self { k, t: Timing::new(2, 100, 1_000_000) }
    }
    fn process(&mut self, caps: &[u32]) -> ObjId {
        let segment = |offset, addr, size| Segment { offset, addr: VAddr(addr), size };
        let code = CodeSet {
            name: "program".into(),
            program_id: 0x0004_0000_0001_2300,
            segments: [
                segment(0, 0x10_0000, 0x2000),
                segment(0x2000, 0x10_2000, 0x1000),
                // Shorter in the file than in memory.
                segment(0x3000, 0x10_3000, 0x2000),
            ],
            entry: VAddr(0x10_0000),
            memory: (0..0x3800u32).map(|i| (i >> 8) as u8 + 1).collect(),
        };
        let id = self.k.create_process(&self.t, code).id();
        self.k.parse_kernel_caps(id, caps);
        let limit = self.k.limit(LimitCategory::Application).and_then(|limit| self.k.strong(limit));
        self.k.get_mut::<Process>(id).unwrap().resource_limit = limit;
        id
    }
    fn started(&mut self) -> ObjId {
        let id = self.process(&[]);
        self.k.start_process(&mut self.t, id, 48, 0x4000).unwrap();
        id
    }
    fn get(&self, id: ObjId) -> &Process {
        self.k.get(id).unwrap()
    }
    fn area(&self, id: ObjId, at: u32) -> (u32, u32, VmaState, u32) {
        area(&self.get(id).vm, VAddr(at))
    }
    fn used(&self) -> [u32; 3] {
        [0, 1, 2].map(|region| self.k.memory.regions[region].used)
    }
    fn committed(&self) -> i32 {
        let limit = self.k.limit(LimitCategory::Application).unwrap();
        self.k.get::<ResourceLimit>(limit).unwrap().current[LimitType::Commit as usize]
    }
    fn page(&self, page: PAddr) -> Vec<u8> {
        let mut bytes = vec![0; PAGE_SIZE as usize];
        self.k.mem.phys(page, PAGE_SIZE).unwrap().copy_to(0, &mut bytes);
        bytes
    }
}

#[test]
fn layouts_of_both_consoles() {
    use MemoryMode::*;
    let cases = [
        (Prod, 0, [64 << 20, 44 << 20, 20 << 20]),
        (Dev1, 2, [96 << 20, 12 << 20, 20 << 20]),
        (Dev2, 3, [80 << 20, 28 << 20, 20 << 20]),
        (Dev3, 4, [72 << 20, 36 << 20, 20 << 20]),
        (Dev4, 5, [32 << 20, 76 << 20, 20 << 20]),
        (NewProd, 6, [124 << 20, 100 << 20, 32 << 20]),
        (NewDev1, 7, [178 << 20, 46 << 20, 32 << 20]),
    ];
    let mem = GuestMemory::new(true).unwrap();
    for (mode, layout, sizes) in cases {
        let mut k = Kernel::new(mem.clone(), 2);
        k.init_memory(mode, None);
        let mut base = RAM;
        for (id, size) in [RegionId::Application, RegionId::System, RegionId::Base].into_iter().zip(sizes) {
            let region = k.region_mut(id);
            assert_eq!((region.base, region.size, region.used), (base, size, 0));
            assert_eq!(region.allocate_linear_any(size), Some(base));
            base = base.offset(size);
        }
        let page = mem.phys(k.memory.config_page, PAGE_SIZE).unwrap();
        assert_eq!(page.read::<u32>(0x30), Some(layout));
        assert_eq!(page.read::<[u32; 3]>(0x40), Some(sizes));
    }
}

#[test]
fn a_new_3ds_reports_the_memory_an_old_title_expects() {
    let mut rig = Rig::new(MemoryMode::NewProd);
    let legacy = New3dsCapabilities::default();
    let new = New3dsCapabilities { memory_mode: New3dsMemoryMode::Prod, ..legacy };
    const TITLE: u64 = 0x0004_0000_0001_2300;
    rig.k.apply_memory_layout(TITLE, MemoryMode::Dev2, new);
    rig.k.apply_memory_layout(0x0004_0030_0001_2300, MemoryMode::Dev2, legacy);
    rig.k.apply_memory_layout(0x0004_0130_0001_2300, MemoryMode::Dev2, legacy);
    assert_eq!(rig.k.reported_app_memory(), 124 << 20);
    rig.k.apply_memory_layout(TITLE, MemoryMode::Dev2, legacy);
    assert_eq!(rig.k.reported_app_memory(), 80 << 20);
    rig.k.restore_memory_layout(0x0004_0130_0001_2300);
    assert_eq!(rig.k.reported_app_memory(), 80 << 20);
    rig.k.restore_memory_layout(TITLE);
    assert_eq!(rig.k.reported_app_memory(), 124 << 20);

    let mut old = Rig::new(MemoryMode::Prod);
    old.k.apply_memory_layout(TITLE, MemoryMode::Dev2, legacy);
    assert_eq!(old.k.reported_app_memory(), 64 << 20);
}

#[test]
fn configuration_page_byte_by_byte() {
    let rig = Rig::new(MemoryMode::NewProd);
    let mut expected = vec![0; PAGE_SIZE as usize];
    let fields: [(usize, &[u8]); 13] = [
        (0x02, &[0x3A, 2]),
        (0x08, &[0x02, 0x80, 0, 0, 0x30, 0x01, 0x04, 0]),
        (0x10, &[2]),
        (0x14, &[1, 0, 1]),
        (0x18, &[0x50, 0xF4]),
        (0x30, &[6]),
        (0x40, &[0, 0, 0xC0, 0x07]),
        (0x44, &[0, 0, 0x40, 0x06]),
        (0x48, &[0, 0, 0, 0x02]),
        (0x60, &[0, 0, 0x3A, 2]),
        (0x64, &[2]),
        (0x68, &[0x50, 0xF4]),
        (0x6C, &[0]),
    ];
    for (at, bytes) in fields {
        expected[at..at + bytes.len()].copy_from_slice(bytes);
    }
    assert!(rig.page(rig.k.memory.config_page) == expected);
}

#[test]
fn shared_page_byte_by_byte() {
    let mut rig = Rig::new(MemoryMode::Prod);
    let page = rig.k.memory.shared_page;
    let since_1900 = 3_155_673_600_000 + 1_000_000;
    // 1,000,000 ticks before the start are 3 ms.
    assert_eq!(rig.k.console_time_ms(&rig.t), since_1900 + 3);
    rig.k.update_time_page(&rig.t);
    let mut expected = vec![0; PAGE_SIZE as usize];
    (expected[0], expected[4], expected[0x86]) = (1, 1, 1);
    (expected[0x66], expected[0x67], expected[0x85]) = (3, 2, 0x14);
    for (at, value) in [(0x40, since_1900 + 3), (0x48, 1_000_000), (0x50, CLOCK_HZ)] {
        expected[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    assert!(rig.page(page) == expected);

    rig.k.set_mac_address([1, 2, 3, 4, 5, 6]);
    rig.k.set_wifi_link_level(1);
    rig.k.set_wifi_state(7);
    rig.k.set_battery(true, false, 3);
    assert_eq!(rig.k.battery(), (true, false, 3));
    rig.k.set_battery(false, true, 4);
    assert_eq!(rig.k.battery(), (false, true, 4));
    rig.k.set_3d_slider(0.5, true);
    expected[0x60..0x68].copy_from_slice(&[1, 2, 3, 4, 5, 6, 1, 7]);
    expected[0x80..0x86].copy_from_slice(&[0, 0, 0, 0x3F, 1, 0x11]);
    assert!(rig.page(page) == expected);
}

/// Lets time pass on core 0.
fn pass(t: &mut Timing, mut cycles: i64) {
    while cycles > 0 {
        let slice = cycles.min(MAX_SLICE);
        t.begin_slice(0, slice);
        t.idle();
        assert_eq!(t.pop_due(0), None);
        cycles -= slice;
    }
}

#[test]
fn the_time_in_the_shared_page_changes_places() {
    let mut rig = Rig::new(MemoryMode::Prod);
    let start = rig.k.console_time_since_2000_ms(&rig.t);
    let page = rig.k.memory.shared_page;
    let time_at = |rig: &Rig, offset| rig.k.mem.phys(page.offset(offset), 8).unwrap().read::<u64>(0).unwrap();
    let counter = |rig: &Rig| rig.k.mem.phys(page, 4).unwrap().read::<u32>(0).unwrap();
    for round in 1..6u32 {
        rig.k.update_time_page(&rig.t);
        assert_eq!(counter(&rig), round);
        let place = if round % 2 == 1 { 0x40 } else { 0x20 };
        assert_eq!(time_at(&rig, place), rig.k.console_time_ms(&rig.t));
        let expected = start + u64::from(round - 1) * 10_000;
        assert!(rig.k.console_time_since_2000_ms(&rig.t).abs_diff(expected) <= u64::from(round));
        pass(&mut rig.t, ms_to_cycles(10_000));
    }
}

#[test]
fn kernel_capabilities() {
    let mut rig = Rig::new(MemoryMode::Prod);
    let id = rig.process(&[
        0xFFFF_FFFF,
        0xE123_4567,
        // SVCs 1, 2 and 23, then 24 and 127; an entry for a group that there is no room for; then the first group again.
        0xF080_0006,
        0xF100_0001,
        0xF500_0080,
        0xF7FF_FFFF,
        0xF000_0008,
        0xFE00_0200,
        0xFF00_8203,
        // A range, one that ends before it starts, half a range before something else, a page.
        0xFF91_F000,
        0xFF81_F600,
        0xFF81_F600,
        0xFF91_F000,
        0xFF81_0000,
        0xFFE1_EC10,
        0xFC00_022C,
        0xFFA0_0000,
        0xFF81_0000,
    ]);
    let process = rig.get(id);
    assert_eq!(process.svc_access, 1 << 3 | 1 << 23 | 1 << 24 | 1 << 127);
    assert_eq!((process.handle_table_size, process.flags.0, process.kernel_version), (0x200, 0x8203, 0x22C));
    let mapping =
        |address, size, read_only, unknown| AddressMapping { address: VAddr(address), size, read_only, unknown };
    let expected = [
        mapping(0x1F00_0000, 0x60_0000, true, false),
        mapping(0x1F60_0000, 0, false, true),
        mapping(0x1EC1_0000, 0x1000, false, false),
    ];
    assert_eq!(process.address_mappings, expected);
    assert_eq!((process.id, process.linear_area()), (11, NEW_LINEAR_HEAP_VADDR));

    rig.k.parse_kernel_caps(id, &[0xFFE1_0000; 9]);
    assert_eq!(rig.get(id).address_mappings.len(), 8);
    rig.k.set_3dsx_kernel_caps(id);
    let process = rig.get(id);
    assert_eq!((process.svc_access, process.kernel_version, process.address_mappings.len()), (u128::MAX, 0x23A, 3));
}

#[test]
fn a_program_starts_and_ends() {
    let mut rig = Rig::new(MemoryMode::Prod);
    // All of VRAM, a part of DSP memory to read, an IO page; memory from the base region.
    let caps = [0xFF81_F000, 0xFF81_F600, 0xFF91_FF50, 0xFF91_FF58, 0xFFE1_EC10, 0xFF00_0300];
    let id = rig.process(&caps);
    let thread = rig.k.start_process(&mut rig.t, id, 48, 0x4000).unwrap().id();
    assert_eq!((rig.k.process_by_id(11), rig.k.process_by_id(12)), (Some(id), None));

    assert_eq!(rig.area(id, 0x10_0000), (0x10_0000, 0x2000, VmaState::Code, perm::READ | perm::EXECUTE));
    assert_eq!(rig.area(id, 0x10_2000), (0x10_2000, 0x1000, VmaState::Code, perm::READ));
    assert_eq!(rig.area(id, 0x10_3000), (0x10_3000, 0x2000, VmaState::Private, RW));
    assert_eq!(rig.area(id, 0x0FFF_FFFF), (0x0FFF_C000, 0x4000, VmaState::Locked, RW));
    // Neighbours in memory, but two areas.
    assert_eq!(rig.area(id, CONFIG_MEMORY_VADDR), (CONFIG_MEMORY_VADDR, 0x1000, VmaState::Shared, perm::READ));
    assert_eq!(rig.area(id, SHARED_PAGE_VADDR), (SHARED_PAGE_VADDR, 0x1000, VmaState::Shared, perm::READ));
    assert_eq!(rig.area(id, TLS_AREA_VADDR), (TLS_AREA_VADDR, 0x1000, VmaState::Locked, RW));
    assert_eq!(rig.area(id, VRAM_VADDR), (VRAM_VADDR, VRAM_SIZE, VmaState::Io, RW));
    assert_eq!(rig.area(id, 0x1FF5_0000), (0x1FF5_0000, 0x8000, VmaState::Static, perm::READ));
    assert_eq!(rig.area(id, 0x1EC1_0000).2, VmaState::Free);
    let space = rig.get(id).vm.space.clone();
    assert_eq!(
        [0x10_0000, 0x10_1F00, 0x10_2000, 0x10_37FF, 0x10_3800].map(|at| space.read::<u8>(VAddr(at))),
        [1, 0x20, 0x21, 0x38, 0]
    );
    assert_eq!(space.read::<u32>(VAddr(CONFIG_MEMORY_VADDR + 8)), 0x8002);
    assert_eq!(space.read::<u8>(VAddr(SHARED_PAGE_VADDR + 4)), 1);

    let started = rig.k.get::<Thread>(thread).unwrap();
    assert_eq!(
        (started.status, started.tls, started.context.r[15]),
        (ThreadStatus::Ready, VAddr(TLS_AREA_VADDR), 0x10_0000)
    );
    // The segments and the stack from the top of the base region, the thread's page from its start.
    assert_eq!(rig.used(), [0, 0, 0xA000]);
    assert_eq!((rig.get(id).memory_used, rig.committed()), (0xA000, 0x9000));
    assert_eq!(rig.get(id).holding, [(PAddr(FCRAM_PADDR_END - 0x9000), 0x9000)]);
    assert_eq!(rig.get(id).holding_tls, [(PAddr(FCRAM_PADDR_END - 0x140_0000), 0x1000)]);
    assert_eq!(rig.k.linear_heap(id), 0x1AC0_0000..0x1C00_0000);

    let own = rig.k.strong(id).unwrap();
    rig.k.open_handle(id, own).unwrap();
    rig.k.terminate_process(&mut rig.t, id);
    assert_eq!((rig.used(), rig.committed()), ([0; 3], 0));
    assert_eq!((rig.get(id).status, rig.get(id).memory_used), (ProcessStatus::Exited, 0));
    assert_eq!((rig.k.threads().count(), rig.k.process_by_id(11)), (0, None));
    rig.k.terminate_process(&mut rig.t, id);
}

#[test]
fn a_program_without_a_valid_entry_does_not_start() {
    let mut rig = Rig::new(MemoryMode::Prod);
    let id = rig.process(&[]);
    let code = rig.get(id).code_set.id();
    rig.k.get_mut::<CodeSet>(code).unwrap().entry = VAddr(0x0700_0000);
    assert!(rig.k.start_process(&mut rig.t, id, 48, 0x4000).is_err());
    let limit = rig.k.limit(LimitCategory::Application).unwrap();
    assert_eq!(rig.k.get::<ResourceLimit>(limit).unwrap().current[LimitType::Thread as usize], 0);
    rig.k.terminate_process(&mut rig.t, id);
    assert_eq!((rig.used(), rig.committed()), ([0; 3], 0));
}

#[test]
fn the_heap_may_be_in_pieces_and_comes_zeroed() {
    let mut rig = Rig::new(MemoryMode::Prod);
    let id = rig.started();
    let alloc = |rig: &mut Rig, at: u32, size| {
        rig.k.heap_allocate(id, VAddr(at), size, RW, VmaState::Private, false).map(|addr| addr.0)
    };
    assert_eq!(alloc(&mut rig, 0x07FF_F000, 0x2000), Err(INVALID_ADDRESS));
    assert_eq!(alloc(&mut rig, 0x0FFF_F000, 0x2000), Err(INVALID_ADDRESS));
    assert_eq!(alloc(&mut rig, 0x0800_0000, 0xFFFF_F000), Err(INVALID_ADDRESS));
    assert_eq!(alloc(&mut rig, 0x0FFF_B000, 0x2000), Err(INVALID_ADDRESS_STATE));
    assert_eq!(alloc(&mut rig, 0x0800_0000, 0x0500_0000), Err(OUT_OF_HEAP_MEMORY));
    let before = (rig.used(), rig.committed(), rig.get(id).holding.clone());
    assert_eq!(alloc(&mut rig, 0x0800_0000, 0x3000), Ok(0x0800_0000));
    assert_eq!(alloc(&mut rig, 0x0900_0000, 0x1000), Ok(0x0900_0000));
    let space = rig.get(id).vm.space.clone();
    space.write(VAddr(0x0800_1234), 0xDEAD_BEEF_u32);
    assert_eq!(rig.k.heap_free(id, VAddr(0x0800_1000), 0x1000), Ok(()));
    assert_eq!(rig.k.heap_free(id, VAddr(0x0800_1000), 0x1000), Err(INVALID_ADDRESS_STATE));
    assert_eq!(rig.k.heap_free(id, VAddr(0x0800_1000), 0), Ok(()));
    assert_eq!(rig.k.heap_free(id, VAddr(0x0700_0000), 0), Err(INVALID_ADDRESS));

    // The hole is the higher part, so it is the second page.
    assert_eq!(alloc(&mut rig, 0x0A00_0000, 0x2000), Ok(0x0A00_0000));
    let blocks = rig.get(id).vm.backing_blocks(VAddr(0x0A00_0000), 0x2000).unwrap();
    assert_eq!(blocks.len(), 2);
    assert!(blocks[0].0 < blocks[1].0);
    assert_eq!(space.read::<u32>(VAddr(0x0A00_1234)), 0);
    for (at, size) in [(0x0800_0000, 0x1000), (0x0800_2000, 0x1000), (0x0900_0000, 0x1000), (0x0A00_0000, 0x2000)] {
        assert_eq!(rig.k.heap_free(id, VAddr(at), size), Ok(()));
    }
    assert_eq!((rig.used(), rig.committed(), rig.get(id).holding.clone()), before);
}

#[test]
fn the_linear_heap_shows_physical_memory_in_order() {
    for (kernel_version, area) in [(0x22B, LINEAR_HEAP_VADDR), (0x22C, NEW_LINEAR_HEAP_VADDR)] {
        let mut rig = Rig::new(MemoryMode::Prod);
        // From the system region, which does not begin at the start of FCRAM.
        let id = rig.process(&[0xFF00_0200, 0xFC00_0000 | kernel_version]);
        rig.k.start_process(&mut rig.t, id, 48, 0x4000).unwrap();
        let before = (rig.used(), rig.committed());
        let base = area + 0x0400_0000;
        assert_eq!(rig.k.linear_heap(id), base..base + 0x02C0_0000);
        let mut alloc = |at, size| rig.k.linear_allocate(id, VAddr(at), size, RW).map(|addr| addr.0);
        assert_eq!(alloc(0, 0x3000), Ok(base));
        assert_eq!(alloc(0, 0x1000), Ok(base + 0x3000));
        assert_eq!(alloc(base + 0x3000, 0x1000), Err(INVALID_ADDRESS_STATE));
        assert_eq!(alloc(base + 0x8000, 0x1000), Ok(base + 0x8000));
        assert_eq!(alloc(base - 0x1000, 0x1000), Err(INVALID_ADDRESS));
        assert_eq!(alloc(base + 0x02BF_F000, 0x2000), Err(INVALID_ADDRESS));
        assert_eq!(alloc(0, 0x0300_0000), Err(OUT_OF_HEAP_MEMORY));
        assert_eq!(rig.area(id, base), (base, 0x4000, VmaState::Continuous, RW));
        let vm = &rig.get(id).vm;
        assert_eq!(vm.space.to_phys(VAddr(base + 0x8010)), Some(PAddr(FCRAM_PADDR + 0x0400_8010)));

        assert_eq!(rig.k.linear_free(id, VAddr(base - 0x1000), 0x1000), Err(INVALID_ADDRESS));
        assert_eq!(rig.k.linear_free(id, VAddr(base + 0x4000), 0x1000), Err(INVALID_ADDRESS_STATE));
        assert_eq!(rig.k.linear_free(id, VAddr(base), 0x4000), Ok(()));
        assert_eq!(rig.k.linear_free(id, VAddr(base + 0x8000), 0x1000), Ok(()));
        assert_eq!((rig.used(), rig.committed()), before);
    }
}

#[test]
fn thread_local_storage_fills_the_first_hole() {
    let mut rig = Rig::new(MemoryMode::Prod);
    let id = rig.process(&[]);
    for slot in 0..17 {
        assert_eq!(rig.k.allocate_tls(id), Ok(VAddr(TLS_AREA_VADDR + slot * 0x200)));
    }
    assert_eq!((rig.get(id).tls_slots.as_slice(), rig.used()), (&[0xFF, 0xFF, 1][..], [0, 0, 0x3000]));
    let at = VAddr(TLS_AREA_VADDR + 0x1600);
    let space = rig.get(id).vm.space.clone();
    space.write(at, u32::MAX);
    rig.k.free_tls(id, at);
    rig.k.free_tls(id, VAddr(TLS_AREA_VADDR + 0x9000));
    rig.k.free_tls(id, VAddr(0));
    assert_eq!(rig.k.allocate_tls(id), Ok(at));
    assert_eq!(space.read::<u32>(at), 0);
    assert_eq!(rig.k.allocate_tls(id), Ok(VAddr(TLS_AREA_VADDR + 0x2200)));
}

#[test]
fn aliases() {
    let mut rig = Rig::new(MemoryMode::Prod);
    let id = rig.started();
    let (source, target) = (VAddr(0x0800_0000), VAddr(0x0A00_0000));
    rig.k.heap_allocate(id, source, 0x4000, RW, VmaState::Private, false).unwrap();
    let map = |rig: &mut Rig, to, from, size, privileged| rig.k.map_alias(id, to, from, size, RW, privileged);
    assert_eq!(map(&mut rig, target, VAddr(0x10_3000), 0x1000, false), Err(INVALID_ADDRESS));
    assert_eq!(map(&mut rig, source.offset(0x1000), source, 0x2000, false), Err(INVALID_ADDRESS_STATE));
    assert_eq!(map(&mut rig, source.offset(0x1000), source, 0x2000, true), Err(INVALID_ADDRESS));
    assert_eq!(map(&mut rig, source, source, 0x1000, false), Err(INVALID_ADDRESS_STATE));
    assert_eq!(map(&mut rig, source.offset(0x2000), source, 0x1000, false), Err(INVALID_ADDRESS_STATE));

    assert_eq!(map(&mut rig, target, source, 0x2000, false), Ok(()));
    assert_eq!(rig.area(id, source.0), (source.0, 0x2000, VmaState::Aliased, RW));
    assert_eq!(rig.area(id, target.0), (target.0, 0x2000, VmaState::Alias, RW));
    let space = rig.get(id).vm.space.clone();
    space.write(source.offset(0x1004), 77u32);
    assert_eq!(space.read::<u32>(target.offset(0x1004)), 77);
    // What is shown twice cannot be shown a third time.
    assert_eq!(map(&mut rig, target.offset(0x4000), source, 0x1000, false), Err(INVALID_ADDRESS_STATE));
    assert_eq!(rig.k.unmap_alias(id, target, source, 0x2000, perm::READ, false), Ok(()));
    assert_eq!(rig.area(id, source.0), (source.0, 0x2000, VmaState::Private, perm::READ));
    assert!(!space.is_mapped(target, 1));

    let (code, source) = (VAddr(0x0060_0000), source.offset(0x2000));
    let rx = perm::READ | perm::EXECUTE;
    assert_eq!(rig.k.map_alias(id, code, source, 0x1000, rx, true), Ok(()));
    assert_eq!(rig.area(id, source.0), (source.0, 0x1000, VmaState::Locked, 0));
    assert_eq!(rig.area(id, code.0), (code.0, 0x1000, VmaState::AliasCode, rx));
    assert_eq!(rig.k.unmap_alias(id, code, source, 0x1000, RW, true), Ok(()));
    assert_eq!(rig.k.map_alias(id, source, source, 0x1000, rx, true), Ok(()));
    assert_eq!(rig.area(id, source.0), (source.0, 0x1000, VmaState::AliasCode, rx));
    assert_eq!(rig.k.unmap_alias(id, source, source, 0x1000, RW, true), Ok(()));
    assert_eq!(rig.area(id, source.0), (source.0, 0x2000, VmaState::Private, RW));
}

#[test]
fn shared_memory_of_the_kernel() {
    let mut rig = Rig::new(MemoryMode::NewProd);
    let [a, b] = [rig.started(), rig.process(&[0xFC00_023A])];
    let used = rig.used();
    let create = |rig: &mut Rig, owner| {
        rig.k.create_shared_memory(owner, 0x2000, RW, perm::READ, VAddr(0), RegionId::System, "block").unwrap()
    };
    let block = create(&mut rig, Some(a));
    assert_eq!(rig.used(), [used[0], 0x2000, used[2]]);
    let other = perm::DONT_CARE;
    let map = |rig: &mut Rig, process, at, permissions, other| {
        rig.k.map_shared_memory(block.id(), process, VAddr(at), permissions, other)
    };
    assert_eq!(map(&mut rig, a, 0x1000_0000, RW, RW), Err(INVALID_COMBINATION));
    assert_eq!(map(&mut rig, b, 0x1000_0000, RW, other), Err(INVALID_COMBINATION));
    assert_eq!(map(&mut rig, a, 0x0700_0000, RW, other), Err(INVALID_ADDRESS));
    assert_eq!(map(&mut rig, a, 0x13FF_E000, RW, other), Err(INVALID_ADDRESS));
    assert_eq!(map(&mut rig, a, 0x1000_0000, RW, other), Ok(()));
    assert_eq!(map(&mut rig, a, 0x1000_1000, RW, other), Err(INVALID_ADDRESS_STATE));
    // Where the older linear heap shows it, whatever the process has.
    assert_eq!(map(&mut rig, b, 0, perm::READ, other), Ok(()));
    assert_eq!(rig.area(b, 0x1BC0_0000), (0x1BC0_0000, 0x2000, VmaState::Shared, perm::READ));
    rig.k.write_shared(block.id(), 0xFFE, &[1, 2, 3, 4]);
    assert_eq!(rig.get(b).vm.space.read::<u32>(VAddr(0x1BC0_0FFE)), 0x0403_0201);
    assert_eq!(rig.k.unmap_shared_memory(block.id(), a, VAddr(0x1000_0000)), Ok(()));
    assert_eq!(rig.k.unmap_shared_memory(block.id(), a, VAddr(0x1000_0000)), Err(INVALID_ADDRESS_STATE));
    drop(block);
    rig.k.collect(&mut rig.t);
    assert_eq!(rig.used(), used);

    // What was there before is gone.
    let block = create(&mut rig, None);
    let mut read = [9; 4];
    rig.k.read_shared(block.id(), 0xFFE, &mut read);
    assert_eq!(read, [0; 4]);
    let too_large = rig.k.create_shared_memory(None, 0x0800_0000, RW, RW, VAddr(0), RegionId::System, "large");
    assert_eq!(too_large, Err(OUT_OF_MEMORY));
}

#[test]
fn shared_memory_of_a_process() {
    let mut rig = Rig::new(MemoryMode::Prod);
    let [a, b] = [rig.started(), rig.process(&[])];
    let at = VAddr(0x0800_0000);
    let create = |rig: &mut Rig, at, mine, others| {
        rig.k.create_shared_memory(Some(a), 0x2000, mine, others, at, RegionId::Application, "block")
    };
    assert_eq!(create(&mut rig, at, RW, perm::READ), Err(INVALID_ADDRESS_STATE));
    rig.k.heap_allocate(a, at, 0x2000, RW, VmaState::Private, false).unwrap();
    let used = rig.used();
    let block = create(&mut rig, at, perm::READ, RW).unwrap();
    assert_eq!((rig.used(), rig.area(a, at.0)), (used, (at.0, 0x2000, VmaState::Locked, perm::READ)));
    let map = |rig: &mut Rig, permissions, other| {
        rig.k.map_shared_memory(block.id(), b, VAddr(0x1000_0000), permissions, other)
    };
    assert_eq!(map(&mut rig, RW, perm::DONT_CARE), Err(INVALID_COMBINATION));
    assert_eq!(map(&mut rig, perm::EXECUTE, perm::READ), Err(INVALID_COMBINATION));
    assert_eq!(map(&mut rig, RW, perm::WRITE), Err(WRONG_PERMISSION));
    assert_eq!(map(&mut rig, RW, perm::READ), Ok(()));
    rig.get(a).vm.space.write(at.offset(0x1FFC), 5u32);
    assert_eq!(rig.get(b).vm.space.read::<u32>(VAddr(0x1000_1FFC)), 5);
    drop(block);
    rig.k.collect(&mut rig.t);
    assert_eq!((rig.used(), rig.area(a, at.0)), (used, (at.0, 0x2000, VmaState::Private, RW)));
}

#[test]
fn shared_memory_of_applets() {
    let mut rig = Rig::new(MemoryMode::Prod);
    // A hole of one page at the top, so that it comes in two pieces.
    let region = rig.k.region_mut(RegionId::System);
    let top = region.allocate_heap(0x3000)[0].0;
    region.free(top.offset(0x2000), 0x1000);
    let id = rig.started();
    let block = rig.k.create_applet_shared_memory(0x10_0000, 0x2000, RW, RW, "applet");
    let shared = rig.k.get::<SharedMemory>(block.id()).unwrap();
    assert_eq!((shared.base, shared.blocks.len(), shared.owner), (VAddr(0x0810_0000), 2, None));
    let map = |rig: &mut Rig, other| rig.k.map_shared_memory(block.id(), id, VAddr(0x1000_0000), RW, other);
    assert_eq!(map(&mut rig, perm::DONT_CARE), Err(INVALID_COMBINATION));
    assert_eq!(map(&mut rig, RW), Ok(()));
    let data: Vec<u8> = (0..0x20).collect();
    rig.k.write_shared(block.id(), 0xFF0, &data);
    let mut read = vec![0; 0x20];
    rig.get(id).vm.space.read_block(VAddr(0x1000_0FF0), &mut read);
    assert_eq!(read, data);
    rig.k.read_shared(block.id(), 0xFF8, &mut read[..0x10]);
    assert_eq!(read[..0x10], data[8..0x18]);
    // The part that fits.
    rig.k.write_shared(block.id(), 0x1FF0, &data);
    rig.k.read_shared(block.id(), 0x1FF0, &mut read[..0x10]);
    assert_eq!(read[..0x10], data[..0x10]);
    drop(block);
    rig.k.collect(&mut rig.t);
    assert_eq!(rig.used()[1], 0x2000);
}

#[test]
fn a_state_brings_processes_and_their_memory_back() {
    let mut rig = Rig::new(MemoryMode::Prod);
    let id = rig.started();
    let at = VAddr(0x0800_0000);
    rig.k.heap_allocate(id, at, 0x3000, perm::READ, VmaState::Private, false).unwrap();
    rig.k.get_mut::<Process>(id).unwrap().vm.reprotect(at.offset(0x1000), 0x1000, RW).unwrap();
    rig.k.linear_allocate(id, VAddr(0), 0x2000, RW).unwrap();
    rig.k.update_time_page(&rig.t);
    let save = |rig: &Rig| {
        let mut out = Vec::new();
        let mut w = StateWriter::new(&mut out, StateMode::RunAhead);
        rig.k.save(&mut w);
        out
    };
    let state = save(&rig);
    let areas: Vec<Vma> = rig.get(id).vm.areas().copied().collect();
    let used = rig.used();

    rig.k.terminate_process(&mut rig.t, id);
    rig.k.load(&mut StateReader::new(&state, StateMode::RunAhead)).unwrap();
    assert!(save(&rig) == state);
    let vm = &rig.get(id).vm;
    assert!(vm.areas().eq(&areas));
    for area in areas.iter().filter(|area| area.backing.is_some()) {
        assert_eq!(vm.space.to_phys(area.base), area.backing);
        assert_eq!(vm.space.to_phys(area.base.offset(area.size - 1)), area.backing.map(|at| at.offset(area.size - 1)));
    }
    rig.k.heap_free(id, at, 0x3000).unwrap();
    rig.k.terminate_process(&mut rig.t, id);
    assert_eq!((used[0] > 0, rig.used(), rig.committed()), (true, [0; 3], 0));
}

mod machine {
    use super::*;
    use crate::machine::MachineParts;
    use crate::perf::PerfStats;
    use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, StereoFrame};
    use cal3ds_api::gpu::*;
    use cal3ds_api::host::{Display, Host, HostEvent, InputState, NativeWindow};
    use cal3ds_api::{Settings, StateError};

    /// GPU, DSP and frontend that do nothing.
    struct Nothing;
    #[rustfmt::skip]
    impl RasterizerHooks for Nothing {
        fn flush(&self, _: PAddr, _: u32) {}
        fn invalidate(&self, _: PAddr, _: u32) {}
        fn flush_and_invalidate(&self, _: PAddr, _: u32) {}
        fn has_pending(&self) -> bool { false }
        fn wait_idle(&self, _: GpuWait) {}
        fn note_access(&self, _: GpuWait) {}
        fn note_game_access(&self, _: PAddr, _: u32, _: bool) {}
        fn read_reg(&self, _: VAddr) -> u32 { 0 }
        fn write_reg(&self, _: VAddr, _: u32) {}
    }
    #[rustfmt::skip]
    impl GpuPort for Nothing {
        fn submit(&self, _: i64, _: &GxCommand) -> KResult { Ok(()) }
        fn set_buffer_swap(&self, _: u32, _: &FramebufferInfo) {}
        fn set_color_fill(&self, _: u32) {}
        fn vblank(&self, _: i64) {}
        fn end_frame(&self) {}
        fn completes_early(&self) -> bool { false }
        fn take_interrupts(&self, _: &mut Vec<RaisedInterrupt>) {}
        fn switch_disk_resources(&self, _: u64) {}
        fn disk_resources_load_crashed(&self) -> bool { false }
        fn apply_settings(&self, _: &Arc<Settings>, _: u64) {}
        fn reset_heuristics(&self, _: ResetReason) {}
        fn set_window(&self, _: Display, _: Option<NativeWindow>) {}
        fn resize(&self, _: Display, _: u32, _: u32, _: bool) {}
        fn set_visible(&self, _: Display, _: bool) {}
        fn redraw(&self) {}
        fn screenshot(&self) -> Option<Screenshot> { None }
        fn set_free_camera(&self, _: &[f32; 16], _: bool) {}
        fn last_gpu_time(&self) -> Option<u64> { None }
        fn want_gpu_time(&self, _: bool) {}
        fn set_run_ahead_suppressed(&self, _: bool) {}
        fn invalidate_run_ahead_pages(&self, _: &[PAddr]) {}
        fn save(&self, _: &mut StateWriter<'_>) {}
        fn load(&self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
        fn sync_next_vblank(&self, _: i64) {}
    }
    #[rustfmt::skip]
    impl State for Nothing {
        fn save(&self, _: &mut StateWriter<'_>) {}
        fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
    }
    #[rustfmt::skip]
    impl DspPort for Nothing {
        fn load_component(&mut self, _: &[u8]) {}
        fn unload_component(&mut self) {}
        fn recv_ready(&self, _: u32) -> bool { false }
        fn recv(&mut self, _: u32) -> u16 { 0 }
        fn set_semaphore(&mut self, _: u16) {}
        fn pipe_read(&mut self, _: DspPipe, _: usize) -> Vec<u8> { Vec::new() }
        fn pipe_readable(&self, _: DspPipe) -> usize { 0 }
        fn pipe_write(&mut self, _: DspPipe, _: &[u8]) {}
        fn tick(&mut self, _: f64) -> i64 { 0 }
        fn take_events(&mut self, _: &mut Vec<DspEvent>) {}
        fn output_csnd_frame(&mut self, _: &StereoFrame) {}
        fn set_run_ahead(&mut self, _: bool, _: u32) {}
        fn allow_mix_ahead(&mut self, _: bool) {}
        fn set_recording(&mut self, _: Option<cal3ds_api::dsp::Record>) {}
        fn apply_settings(&mut self, _: &Settings) {}
    }
    #[rustfmt::skip]
    impl Host for Nothing {
        fn input(&self) -> InputState { InputState::default() }
        fn event(&self, _: HostEvent) {}
    }

    /// What the hooks saw.
    #[derive(Default)]
    struct Seen(Vec<String>);
    fn note(m: &mut Machine, what: &str, id: ObjId) {
        let threads = m.kernel.threads_of(id).len();
        let process = m.kernel.get::<Process>(id).unwrap();
        let line = format!("{what} {:?} {threads} {:#X}", process.status, process.memory_used);
        m.ext.get_mut::<Seen>().unwrap().0.push(line);
    }

    #[test]
    fn hooks_and_the_hourly_update() {
        let rig = Rig::new(MemoryMode::Prod);
        let mem = rig.k.mem.clone();
        let parts = MachineParts {
            kernel: rig.k,
            mem: mem.clone(),
            gpu: Arc::new(Nothing),
            dsp: Box::new(Nothing),
            host: Arc::new(Nothing),
            settings: Arc::new(Settings { factor_3d: 25, ..Settings::default() }),
            pacing: Arc::default(),
            dirs: cal3ds_common::files::UserDirs::new(std::path::PathBuf::new()),
        };
        let mut m = Machine::new(parts, Timing::new(2, 100, 0), PerfStats::new(0, Arc::default()));
        m.register_kernel_events();
        m.start_shared_page();
        let page = mem.phys(m.kernel.memory.shared_page, PAGE_SIZE).unwrap();
        assert_eq!(page.read::<f32>(0x80), Some(0.25));
        m.run_events(0);
        assert_eq!(page.read::<u32>(0), Some(1));
        let hour = ms_to_cycles(3_600_000);
        let update = m.timing.register("SharedPage::UpdateTimeCallback");
        assert_eq!(m.timing.time_left(update, 0), Some(hour));

        m.ext.insert(Seen::default());
        m.hooks.process_run.push(|m, id| {
            note(m, "run", id);
            // As a plugin does.
            let vm = &mut m.kernel.get_mut::<Process>(id).unwrap().vm;
            vm.reprotect(VAddr(0x10_0000), 0x1000, perm::ALL).unwrap();
        });
        m.hooks.process_exit.push(|m, id| note(m, "exit", id));
        m.hooks.memory_changed.push(|m, id| note(m, "changed", id));
        let create = |m: &mut Machine, category| {
            let segment = Segment { offset: 0, addr: VAddr(0x10_0000), size: 0x1000 };
            let code = CodeSet {
                segments: [segment, Segment::default(), Segment::default()],
                entry: VAddr(0x10_0000),
                memory: vec![0; 0x1000],
                ..CodeSet::default()
            };
            let id = m.kernel.create_process(&m.timing, code).id();
            let limit = m.kernel.limit(category).and_then(|limit| m.kernel.strong(limit));
            m.kernel.get_mut::<Process>(id).unwrap().resource_limit = limit;
            id
        };
        m.ext.insert(DebugNextProcess);
        let module = create(&mut m, LimitCategory::Other);
        let thread = m.run_process(module, 48, 0x1000).unwrap();
        assert_eq!(m.kernel.get::<Thread>(thread.id()).unwrap().unscheduled, 0);
        assert_eq!(m.ext.get_mut::<Seen>().unwrap().0, ["run Created 0 0x2000", "changed Running 1 0x3000"]);
        assert_eq!(std::mem::take(&mut m.kernel.code_changes), [(VAddr(0x10_0000), 0x1000)]);
        m.pass_on_memory_changes();
        assert_eq!(m.ext.get_mut::<Seen>().unwrap().0.len(), 2);

        // The debugger waits for a program.
        let program = create(&mut m, LimitCategory::Application);
        let thread = m.run_process(program, 48, 0x1000).unwrap();
        assert_eq!(m.kernel.get::<Thread>(thread.id()).unwrap().unscheduled, unschedule::DEBUGGER);
        assert!(m.ext.get::<DebugNextProcess>().is_none());
        m.kernel.set_process_on(0, m.kernel.strong(program).unwrap());
        assert_eq!(m.kernel.current_process(), Some(program));

        m.exit_process(program);
        m.exit_process(program);
        assert_eq!(m.ext.get_mut::<Seen>().unwrap().0[4..], ["exit Exited 0 0x3000"]);
        assert_eq!(m.kernel.get::<Process>(program).unwrap().memory_used, 0);
        m.exit_process(module);
        assert_eq!([0, 1, 2].map(|i| m.kernel.memory.regions[i].used), [0; 3]);
    }
}
