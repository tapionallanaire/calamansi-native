// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::bundled_mods::tests::{Mods, make_ips};
use crate::services::testing::Rig;
use cal3ds_api::Settings;
use cal3ds_fs::ncch::ExHeader;
use cal3ds_kernel::process;

const TITLE: u64 = 0x0004_0000_0005_3F00;
const TEXT: u32 = 0x10_0000;
const RO: u32 = 0x10_2000;
const DATA: u32 = 0x10_3000;
/// Text of two pages, one of read-only data, one of data.
const SIZE: usize = 0x4000;

fn segments(data_size: u32) -> [Segment; 3] {
    let segment = |offset: u32, size| Segment { offset: offset as usize, address: TEXT + offset, size };
    [segment(0, 0x2000), segment(0x2000, 0x1000), segment(0x3000, data_size)]
}
/// No word is 0 but those from 0x1800 to 0x2000, the empty end of the text.
fn cartridge() -> Vec<u8> {
    (0..SIZE).map(|at| if (0x1800..0x2000).contains(&at) { 0 } else { at as u8 | 1 }).collect()
}
fn patched(changes: &[(usize, &[u8])]) -> Vec<u8> {
    let mut code = cartridge();
    for (at, bytes) in changes {
        code.resize(code.len().max(at + bytes.len()), 0);
        code[*at..at + bytes.len()].copy_from_slice(bytes);
    }
    code
}

/// A machine whose process is as a state left it that was made with `code`.
struct Title {
    rig: Rig,
    process: ObjId,
    space: AddressSpace,
}
impl Title {
    fn new(code: Vec<u8>, data_size: u32) -> Self {
        let mut rig = Rig::new();
        let segments =
            segments(data_size).map(|s| process::Segment { offset: s.offset, addr: VAddr(s.address), size: s.size });
        let set = CodeSet { program_id: TITLE, segments, entry: VAddr(TEXT), memory: code, ..CodeSet::default() };
        let process = rig.m.kernel.create_process(&rig.m.timing, set).id();
        rig.m.run_process(process, 48, 0x1000).unwrap();
        rig.m.kernel.code_changes.clear();
        let space = rig.m.kernel.get::<Process>(process).unwrap().vm.space.clone();
        Self { rig, process, space }
    }
    fn restore(&mut self, boot: BootCode) {
        self.rig.m.ext.insert(boot);
        restore(&mut self.rig.m);
    }
    fn memory(&self, at: u32, len: usize) -> Vec<u8> {
        let mut out = vec![0; len];
        self.space.read_block(VAddr(at), &mut out);
        out
    }
    fn code_set(&self) -> &CodeSet {
        let kernel = &self.rig.m.kernel;
        kernel.get(kernel.get::<Process>(self.process).unwrap().code_set.id()).unwrap()
    }
}
fn boot(patched: Vec<u8>, data_size: u32, written: &[(u32, u32)]) -> BootCode {
    BootCode {
        program_id: TITLE,
        segments: segments(data_size),
        patched,
        original: cartridge(),
        own_data_size: 0x1000,
        patch: "60 FPS".into(),
        written: written.into(),
    }
}

#[test]
fn the_patch_of_now_replaces_that_of_the_state() {
    let mut title =
        Title::new(patched(&[(0x10, &[0xA0; 4]), (0x20, &[0xA1; 4]), (0x2010, &[0xA2]), (0x3008, &[2])]), 0x1000);
    // What the game did since: code of its own, a value within the new patch, and data.
    title.space.write_block(VAddr(TEXT + 0x20), &[0x77]);
    title.space.write_block(VAddr(TEXT + 0x100), &[0x55; 8]);
    title.space.write_block(VAddr(TEXT + 0x1900), &[0x66; 4]);
    title.space.write_block(VAddr(DATA + 0x40), &[0x44]);

    let now = patched(&[(0x30, &[0xB0; 4]), (0x1900, &[1, 2, 0, 4]), (0x3040, &[8]), (0x3050, &[9])]);
    let mut expected = now.clone();
    expected[0x20] = 0x77;
    expected[0x100..0x108].fill(0x55);
    expected[0x3040] = 0x44;
    title.restore(boot(now.clone(), 0x1000, &[(0x30, 4), (0x1900, 4), (0x3040, 1), (0x3050, 1)]));
    assert!(title.memory(TEXT, SIZE) == expected);
    assert!(title.code_set().memory == now);
    let changes = [(0x10, 4), (0x21, 3), (0x30, 4), (0x1900, 4), (0x2010, 1)].map(|(at, len)| (VAddr(TEXT + at), len));
    assert_eq!(title.rig.m.kernel.code_changes, changes);

    // A second time there is nothing to do.
    title.rig.m.kernel.code_changes.clear();
    restore(&mut title.rig.m);
    assert!(title.memory(TEXT, SIZE) == expected);
    assert_eq!(title.rig.m.kernel.code_changes, []);
}

#[test]
fn the_memory_of_a_mod_is_mapped_and_filled() {
    let mut title = Title::new(cartridge(), 0x1000);
    let now = patched(&[(0x10, &[1; 4]), (0x4000, &[0xC0; 0x10])]);
    title.restore(boot(now.clone(), 0x3000, &[(0x10, 4), (0x4000, 0x10)]));
    let mut expected = now.clone();
    expected.resize(0x6000, 0);
    assert!(title.memory(TEXT, 0x6000) == expected);
    assert_eq!(title.code_set().segments[2].size, 0x3000);
    let changes = &title.rig.m.kernel.code_changes;
    assert_eq!(changes[..], [(VAddr(TEXT + 0x10), 4), (VAddr(DATA + 0x1000), 0x2000)]);

    // Another version of the mod: what this one left in its memory is gone.
    title.space.write_block(VAddr(DATA + 0x2000), &[5; 4]);
    let next = patched(&[(0x10, &[2; 4])]);
    title.restore(boot(next.clone(), 0x3000, &[(0x10, 4)]));
    expected = next;
    expected.resize(0x6000, 0);
    assert!(title.memory(TEXT, 0x6000) == expected);
    assert_eq!(title.code_set().memory.len(), 0x4010);

    // If the memory is not free, the state stays as it is.
    let mut title = Title::new(cartridge(), 0x1000);
    let at = VAddr(DATA + 0x2000);
    title.rig.m.kernel.heap_allocate(title.process, at, 0x1000, perm::READ, VmaState::Private, true).unwrap();
    title.rig.m.ext.insert(BundledMods::new(Default::default()));
    title.restore(boot(now, 0x3000, &[(0x10, 4)]));
    assert!(title.memory(TEXT, SIZE) == cartridge());
    let notice = title.rig.m.ext.get_mut::<BundledMods>().unwrap().take_notice().unwrap();
    assert_eq!(
        notice,
        "60 FPS is not in use after loading this save state: the memory it needs is not free in it. Start the game anew \
         to use it."
    );
}

#[test]
fn a_state_of_another_version_or_title_is_left_alone() {
    let now = patched(&[(0x10, &[1; 4])]);
    let written = &[(0x10, 4)];
    let untouched = |change: fn(&mut BootCode)| {
        let mut title = Title::new(cartridge(), 0x1000);
        let mut boot = boot(now.clone(), 0x1000, written);
        change(&mut boot);
        title.restore(boot);
        title.memory(TEXT, SIZE) == cartridge()
    };
    assert!(!untouched(|_| ()));
    assert!(untouched(|boot| boot.program_id = 0));
    assert!(untouched(|boot| boot.program_id += 1));
    assert!(untouched(|boot| boot.segments[0].size += 0x1000));
    assert!(untouched(|boot| boot.segments[2].address += 0x1000));

    let state = |len: usize| {
        let mut code = vec![0; 0x5_0000];
        code[..len].fill(1);
        let segment = process::Segment { offset: 0, addr: VAddr(TEXT), size: 0x5_0000 };
        CodeSet { segments: [segment, Default::default(), Default::default()], memory: code, ..CodeSet::default() }
    };
    let kept = BootCode {
        segments: [Segment { offset: 0, address: TEXT, size: 0x5_0000 }, Segment::default(), Segment::default()],
        original: vec![0; 0x5_0000],
        ..boot(vec![], 0, &[])
    };
    assert!(kept.is_same_version(&state(MAX_PATCHED_BYTES)));
    assert!(!kept.is_same_version(&state(MAX_PATCHED_BYTES + 1)));
}

#[test]
fn stretches_that_are_not_known_are_found_by_comparing() {
    let places = |changes: &[(usize, &[u8])]| {
        let ours = boot(patched(changes), 0x1000, &[]).patched_places();
        assert_eq!(ours.len(), 0x3000);
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for at in (0..ours.len()).filter(|&at| ours[at]) {
            match runs.last_mut() {
                Some((_, end)) if *end == at => *end += 1,
                _ => runs.push((at, at + 1)),
            }
        }
        runs
    };
    // Whole words. Between words of the cartridge that are not zero, nothing is joined.
    assert_eq!(places(&[(0x11, &[0]), (0x18, &[0])]), [(0x10, 0x14), (0x18, 0x1C)]);
    assert_eq!(places(&[(0x1804, &[1]), (0x1C08, &[1])]), [(0x1804, 0x1C0C)]);
    assert_eq!(places(&[(0x1804, &[1]), (0x1C0C, &[1])]), [(0x1804, 0x1808), (0x1C0C, 0x1C10)]);
    // Data is not code.
    assert_eq!(places(&[(0x2FFF, &[0]), (0x3000, &[9])]), [(0x2FFC, 0x3000)]);
    assert_eq!(ips_stretches(&make_ips(&[(1, &[1, 2]), (9, &[3])])), [(1, 2), (9, 1)]);
}

#[test]
fn values_of_mods_change_with_them() {
    let folder = Mods::new("values");
    let hash = "f5a5fd42d16a20302798ef6ed309979b43003d2320d9f0e8ea9831a92759fb4b";
    let rules = format!(
        "code_hash = {hash}\n\
         state = 103100 4 1 2\n\
         state = 103104 2 1 2\n\
         state = [103200]+8 1 1 2\n\
         state = [103204]+8 1 1 2\n\
         state = [103208]+0 4 1 2\n\
         state = 10310C 4 3 7 when 103200 4 !0\n\
         state = 103110 4 3 7 when 103204 4 !0\n\
         state = 103114 4 3 7 when [103204]+0 4 0\n"
    );
    folder.add("fps60", &rules, &[("code.ips", &make_ips(&[(0x10, &[0xFE])]))]);
    let mut mods = folder.open();
    let settings = Settings { fps_mod: "fps60".into(), ..Settings::default() };
    assert!(mods.begin(&settings, TITLE, &ExHeader::default(), &[0; 64]).active);

    let mut title = Title::new(cartridge(), 0x1000);
    title.rig.m.ext.insert(mods);
    let words = [
        (0x100, 2),           // The game's: changed.
        (0x104, 0xFFFF_0005), // Neither's: left.
        (0x10C, 0x55),        // Set whatever it is.
        (0x110, 0x55),        // The condition does not hold.
        (0x114, 0x55),        // The condition cannot be looked at.
        (0x200, DATA + 0x300),
        (0x204, 0),
        (0x208, 0x3000_0000), // Not mapped.
        (0x308, 0xAABB_CC02),
    ];
    for (at, word) in words {
        title.space.write(VAddr(DATA + at), word);
    }
    title.restore(boot(patched(&[(0x10, &[0xFE])]), 0x1000, &[(0x10, 1)]));
    let read = |at| title.space.read::<u32>(VAddr(DATA + at));
    assert_eq!([0x100, 0x104, 0x10C, 0x110, 0x114].map(read), [1, 0xFFFF_0005, 3, 0x55, 0x55]);
    assert_eq!(read(0x308), 0xAABB_CC01);
}
