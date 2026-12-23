// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-cheats-movie-y2r`: tests of the cheats. The C++ has none.

use super::*;
use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, StereoFrame};
use cal3ds_api::gpu::*;
use cal3ds_api::host::{Display, Host, HostEvent, InputState, NativeWindow};
use cal3ds_api::regions::{FCRAM_PADDR, HEAP_VADDR, PAGE_SIZE};
use cal3ds_api::{KResult, PAddr, Settings, State, StateError, StateReader, StateWriter, VAddr};
use cal3ds_kernel::Kernel;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::machine::MachineParts;
use cal3ds_kernel::perf::PerfStats;
use cal3ds_kernel::process::{CodeSet, MemoryMode, Segment, VmaState, perm};
use cal3ds_kernel::timing::{MAX_SLICE, Timing};
use cal3ds_mem::memory::PageTable;
use cal3ds_mem::{AddressSpace, GuestMemory};
use std::sync::Arc;

struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    }
    fn below(&mut self, end: u32) -> u32 {
        self.next() % end
    }
}

const BASE: u32 = HEAP_VADDR;

/// A page at [`BASE`].
fn page() -> AddressSpace {
    let memory = GuestMemory::new(false).unwrap();
    let table = PageTable::new();
    memory.register_table(&table);
    let space = memory.space(&table);
    space.map(VAddr(BASE), PAGE_SIZE, PAddr(FCRAM_PADDR));
    space
}
fn run(space: &AddressSpace, pad: u32, code: &str) -> (bool, Vec<(VAddr, u32)>) {
    let mut changes = Vec::new();
    let lines: Vec<_> = code.lines().map(Line::parse).collect();
    assert!(lines.iter().all(Line::is_code), "{code}");
    (gateway::run(&lines, space, pad, &mut changes), changes)
}
fn words<const N: usize>(space: &AddressSpace) -> [u32; N] {
    space.read(VAddr(BASE))
}

/// Memory after each of 400 random cheats is what `gateway_cheat.cpp` leaves, built for the PC with memory of its own and
/// the same generator, and it takes the same lines for codes. The cheats have all codes, some that do not exist, and lines
/// with a character that does not belong there, whose numbers are 0 in that build as far as the C++ leaves them unset. 0: does not end within the steps allowed.
#[test]
fn memory_is_as_the_cpp_leaves_it() {
    const CODES: [u32; 36] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 0xD0, 0xD0, 0xD0, 0xD0, 0xD0, 0xD1, 0xD1, 0xD2, 0xD3, 0xD4, 0xD5,
        0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xDB, 0xDC, 0xDD, 14, 0xDE, 15, 12,
    ];
    for (i, &expected) in HASHES.iter().enumerate() {
        let mut random = Random(i as u64 + 1);
        (0..8).for_each(|_| _ = random.next());
        let space = page();
        for at in (0..PAGE_SIZE).step_by(4) {
            space.write(VAddr(BASE + at), random.below(8));
        }
        let mut text = Vec::new();
        for _ in 0..5 + random.below(20) {
            let code = CODES[random.below(CODES.len() as u32) as usize];
            let address = BASE + random.below(0x200);
            let first = match code {
                0xD0.. => code << 24,
                12 => 0xC000_0000,
                _ => code << 28 | address,
            };
            let value = match code {
                3..=6 | 0xDC => random.below(8),
                7..=10 => random.below(8) | random.below(4) << 16,
                12 => random.below(6),
                14 => random.below(40),
                0xD3 => random.below(0x40),
                0xD6..=0xDB => BASE + random.below(0x200),
                0xDD => 1 << random.below(4),
                _ => random.next(),
            };
            let mut line = format!("{first:08X} {value:08X}").into_bytes();
            if random.below(12) == 0 {
                let at = random.below(17) as usize;
                line[at] = b" -+xXg0\t"[random.below(8) as usize];
            }
            if random.below(30) == 0 {
                line.pop();
            }
            text.push(String::from_utf8(line).unwrap());
        }
        text.extend((0..6).map(|_| "F0000000 00000000".to_owned()));
        let lines: Vec<_> = text.iter().map(|line| Line::parse(line)).collect();
        let mut changes = Vec::new();
        let ended = gateway::run(&lines, &space, random.next(), &mut changes);

        let mut memory = vec![0; PAGE_SIZE as usize];
        space.read_block(VAddr(BASE), &mut memory);
        let valid = lines.iter().map(|line| u8::from(line.is_code()));
        let hash = memory
            .into_iter()
            .chain(valid)
            .fold(0xCBF2_9CE4_8422_2325u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3));
        assert_eq!(if ended { hash } else { 0 }, expected, "case {i}: {text:#?}");
    }
}

#[test]
fn a_loop_writes_a_row() {
    let space = page();
    // One round more than it says.
    let code = "D5000000 00000007\nC0000000 00000003\nD6000000 08000000\nD4000000 00000001\nD1000000 00000000";
    let (ended, changes) = run(&space, 0, code);
    assert_eq!((ended, words(&space)), (true, [7, 8, 9, 10, 0]));
    assert_eq!(changes, [0, 4, 8, 12].map(|at| (VAddr(BASE + at), 4)));
    // Nothing is new now, so no code is translated again.
    assert_eq!(run(&space, 0, code), (true, vec![]));
}

#[test]
fn a_patch_copies_the_lines_behind_it() {
    let space = page();
    let code = "E8000001 0000000B\n03020100 07060504\nFB0A0908 FFFFFFFF\n08000010 00000001";
    run(&space, 0, code);
    assert_eq!(words(&space), [0x0201_0000, 0x0605_0403, 0x0A09_0807, 0, 1]);
    // In an if that does not hold the data is skipped, not carried out.
    let space = page();
    run(&space, 0, "58000000 00000001\nE8000000 00000008\nD0000000 08000000\nD0000000 00000000\n08000004 00000002");
    assert_eq!(words(&space), [0, 2]);
    // Data that is missing: the C++ reads whatever is behind its list.
    assert_eq!(run(&space, 0, "E8000000 FFFFFFFF\n00000001 00000001"), (true, vec![]));
}

#[test]
fn all_buttons_have_to_be_held() {
    for (pad, expected) in [(0, 0), (1, 0), (3, 5), (0xF000_0803, 5)] {
        let space = page();
        run(&space, pad, "DD000000 00000003\n08000000 00000005");
        assert_eq!(words(&space), [expected], "{pad:X}");
    }
}

#[test]
fn a_cheat_without_an_end_is_stopped() {
    // Round after round the D2 goes back to a loop that the if keeps from ending.
    let code = "C0000000 00000005\n58000000 00000001\nD2000000 00000000";
    assert_eq!(run(&page(), 0, code), (false, vec![]));
}

/// What the C++ writes when it has read this file.
#[test]
fn files_are_read_and_written_as_in_the_cpp() {
    let text = "\r\n[ A one ]\r\n * note\n*\n12345678 9ABCDEF0  \n*later\n[No code]\n*citra_enabled\n*gone\n[Two]\n\
                d3000000 000\x00000\nwrong\n\n[Three\n00000001 00000002\n*citra_enabled\n[\n[]\n*citra_enabled\n\
                00000003 00000004";
    let list = parse_file(text);
    assert_eq!(
        write_file(&list),
        "[ A one ]\n* note\n*\n*later\n12345678 9ABCDEF0\n\n[Two]\n*citra_enabled\nd3000000 000000\nwrong\n\n\
         [Thre]\n*citra_enabled\n00000001 00000002\n[\n\n[]\n*citra_enabled\n00000003 00000004\n\n"
    );
    assert_eq!(parse_file(&write_file(&list)), list);
    assert_eq!(list.iter().map(Cheat::first_error).collect::<Vec<_>>(), [None, Some(1), Some(2), None]);
    // The editor's text: an empty line is an error, but not part of the file.
    let typed = Cheat { code: "00000001 00000002\n\n".into(), ..list[0].clone() };
    assert_eq!(typed.first_error(), Some(2));
    assert_eq!(parse_file(&write_file(&[typed]))[0].code, "00000001 00000002\n");
    // A letter of more than one byte where the bracket should be.
    assert_eq!(parse_file("[é\n1")[0].name, "");
    assert!(parse_file("").is_empty());
}

/// GPU, DSP and frontend that do nothing.
struct Nothing;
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
struct Player;
impl Host for Player {
    /// Holds A.
    fn input(&self) -> InputState {
        InputState { buttons: 1, ..InputState::default() }
    }
    fn event(&self, _: HostEvent) {}
}

/// A user folder that is gone after the test.
struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!("cal3ds-cheats-{}-{name}", std::process::id())))
    }
    fn dirs(&self) -> UserDirs {
        UserDirs::new(self.0.clone())
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const TITLE: u64 = 0x0004_0000_0003_0800;

/// A program with a page of memory at [`BASE`], and its number.
fn machine(dirs: UserDirs) -> (Machine, u32) {
    let mem = GuestMemory::new(false).unwrap();
    let mut kernel = Kernel::new(mem.clone(), 2);
    kernel.init_memory(MemoryMode::Prod, Some(1000));
    kernel.init_resource_limits();
    let parts = MachineParts {
        kernel,
        mem,
        gpu: Arc::new(Nothing),
        dsp: Box::new(Nothing),
        host: Arc::new(Player),
        settings: Arc::default(),
        pacing: Arc::default(),
        dirs,
    };
    let mut m = Machine::new(parts, Timing::new(2, 100, 0), PerfStats::new(0, Arc::default()));
    m.register_kernel_events();
    m.title_id = TITLE;
    let entry = VAddr(0x10_0000);
    let segments = [Segment { offset: 0, addr: entry, size: 0x1000 }, Segment::default(), Segment::default()];
    let code = CodeSet { name: "game".into(), segments, entry, memory: vec![0; 0x1000], ..CodeSet::default() };
    let process = m.kernel.create_process(&m.timing, code).id();
    m.run_process(process, 48, 0x1000).unwrap();
    let rw = perm::READ | perm::WRITE;
    m.kernel.heap_allocate(process, VAddr(BASE), PAGE_SIZE, rw, VmaState::Private, false).unwrap();
    let id = m.kernel.get::<Process>(process).unwrap().id;
    (m, id)
}
fn wait(m: &mut Machine, ticks: i64) {
    let end = m.timing.ticks_of(0) + ticks;
    while m.timing.ticks_of(0) < end {
        let left = end - m.timing.ticks_of(0);
        m.timing.begin_slice(0, MAX_SLICE.min(left));
        m.timing.add_instructions(m.timing.downcount() as u64);
        m.run_events(0);
    }
}
fn word(m: &Machine, id: u32) -> u32 {
    let process = m.kernel.process_by_id(id).unwrap();
    m.kernel.get::<Process>(process).unwrap().vm.space.read(VAddr(BASE))
}
/// Counts how often it ran while A is held.
fn counter(enabled: bool) -> Cheat {
    let code = "DD000000 00000001\nD9000000 08000000\nD4000000 00000001\nD6000000 08000000\n".into();
    Cheat { name: "Counter".into(), comments: String::new(), code, enabled }
}

#[test]
fn cheats_run_every_50_million_ticks() {
    let folder = Folder::new("runs");
    Cheats::save(&folder.dirs(), TITLE, &[counter(true)]).unwrap();
    let (mut m, id) = machine(folder.dirs());
    install::<Hid>(&mut m);
    Cheats::install(&mut m);
    // Not before the process is known.
    wait(&mut m, 60_000_000);
    assert_eq!(word(&m, id), 0);
    m.ext.get_mut::<Cheats>().unwrap().connect(id);
    m.kernel.code_changes.clear();
    wait(&mut m, 1_000_000_000);
    assert_eq!(word(&m, id), 20);
    assert_eq!(m.kernel.code_changes, [(VAddr(BASE), 4); 20]);

    let mut state = Vec::new();
    m.timing.save(&mut StateWriter::new(&mut state, cal3ds_api::StateMode::SaveState));
    // Turned off in the editor.
    Cheats::save(&folder.dirs(), TITLE, &[counter(false)]).unwrap();
    m.with_ext::<Cheats, _>(|cheats, m| cheats.reload(&m.dirs, m.title_id));
    wait(&mut m, 200_000_000);
    assert_eq!(word(&m, id), 20);

    // A state brings its event along, so the pace stays the same.
    m.ext.get_mut::<Cheats>().unwrap().update(0, counter(true));
    m.timing.load(&mut StateReader::new(&state, cal3ds_api::StateMode::SaveState)).unwrap();
    wait(&mut m, 200_000_000);
    assert_eq!(word(&m, id), 24);

    m.ext.get_mut::<Cheats>().unwrap().connect(id + 100);
    wait(&mut m, 200_000_000);
    assert_eq!(word(&m, id), 24);
}

#[test]
fn the_list_outlives_a_reset_of_the_same_title() {
    let folder = Folder::new("list");
    assert_eq!(Cheats::load(&folder.dirs(), TITLE).unwrap(), []);
    let (mut m, _) = machine(folder.dirs());
    Cheats::install(&mut m);
    let cheats = m.ext.get_mut::<Cheats>().unwrap();
    cheats.add(counter(true));
    cheats.add(counter(false));
    cheats.remove(5);
    cheats.update(2, counter(true));
    assert_eq!(cheats.list, [counter(true), counter(false)]);
    cheats.remove(0);
    assert_eq!(cheats.list, [counter(false)]);
    let kept = m.ext.take::<Cheats>().unwrap();

    let (mut again, _) = machine(folder.dirs());
    again.ext.insert(*kept);
    Cheats::install(&mut again);
    assert_eq!(again.ext.get::<Cheats>().unwrap().list, [counter(false)]);
    let kept = again.ext.take::<Cheats>().unwrap();
    Cheats::save(&folder.dirs(), TITLE + 1, &[counter(true)]).unwrap();
    assert!(folder.0.join("cheats/0004000000030801.txt").is_file());

    let (mut other, _) = machine(folder.dirs());
    other.title_id = TITLE + 1;
    other.ext.insert(*kept);
    Cheats::install(&mut other);
    assert_eq!(other.ext.get::<Cheats>().unwrap().list, [counter(true)]);
}

#[rustfmt::skip]
const HASHES: [u64; 400] = [
    0x9A8F_3EE8_D996_649C, 0xF42D_FE40_3672_0832, 0x27D2_01E8_EB06_A45A, 0xDFC6_1596_FBB5_C3A4,
    0x832F_20C5_8586_F710, 0x0833_898F_BBB8_FB89, 0x2E16_BB1D_DB56_E464, 0x4AA6_442C_6E3E_3BBF,
    0x0F1A_4ABA_B77A_7B83, 0x92E8_1191_45CD_0850, 0xDDE1_EDC9_D387_C471, 0xC359_4A4D_CFD7_65E9,
    0xABE9_11BC_3064_34BB, 0x03DE_0604_307A_83AB, 0x89AC_1534_3BE5_2D08, 0x8073_F51F_886E_6F35,
    0x43DB_9A70_1731_44F3, 0xC8F9_F912_88CA_4718, 0x7595_0261_EC24_20E5, 0x4394_62A4_1837_E4B8,
    0x8530_9ADF_4524_0CB4, 0xF29A_2A06_A6EC_8E8D, 0xA730_222F_0E3D_5871, 0xD548_B3E0_E774_9CF6,
    0xB9D2_CAC4_6A1F_77F1, 0x1457_C317_75D3_3F63, 0xAE7B_7C24_E5B7_A217, 0x7A4A_ABC5_5775_3791,
    0x01C5_141F_0F2E_2CB6, 0x6CC0_F95F_12CA_84B6, 0xF4FA_8D43_C2CF_DA73, 0x95EA_147E_2AB7_8959,
    0xBEF9_DD2F_0DA9_E1BC, 0x6005_369E_D37C_DFF5, 0xF10E_2034_CD72_A97B, 0x93A3_2732_345C_4837,
    0x4820_CB1A_5879_077E, 0x5487_0522_23EB_3C66, 0xAFFE_6D6C_EBBB_5BDF, 0x5F3B_537C_0A94_6363,
    0xDA8E_C51C_8B26_B06B, 0x0B94_B9DF_E11A_7E8D, 0x4C73_B1DE_46CF_910D, 0x96EE_4068_53B0_84FF,
    0xE30C_A37A_5B5D_26BC, 0x75A7_5E15_E05F_13E9, 0x1294_A223_BF96_139C, 0x0F5A_1123_4C9E_B885,
    0xA947_AD14_640B_75CD, 0x6AE6_42FB_3C42_703F, 0x76A7_2AD0_2DD8_BE41, 0x7628_7A02_67CA_46BD,
    0xE7A9_D36A_8FB1_AE1C, 0xB11A_490F_2275_40C7, 0xC130_7A0F_78C5_4339, 0x9A66_FD5F_A0D2_7144,
    0x4BDF_8C49_5F52_F9ED, 0xD210_9075_613F_FE4F, 0xD679_70BF_7B6D_AA0E, 0xAEAA_55F7_BBCC_86EA,
    0x1E35_D7B9_2F60_804E, 0xE3E8_CEB2_1944_09D2, 0x134A_F91C_059A_31D1, 0x6F4E_DAF9_2353_5AA1,
    0x8865_8E89_7022_3B3C, 0xC736_489F_6DAE_38BA, 0xF1F2_6268_5335_42E5, 0x05DC_CDFC_2D92_F862,
    0x6C3F_832E_C61E_607A, 0x023F_F919_776D_2AA0, 0x5544_AA5B_BA08_B193, 0xE93E_B5C9_1AC9_1B4B,
    0xC38D_0CDF_9046_E5D4, 0xD4ED_1F02_62BD_0A30, 0x5103_4C91_9199_2C0F, 0xBBCE_511E_7867_C77F,
    0x1FA8_1CBA_CE5F_7486, 0x37B8_1E91_9DDA_B73C, 0x70D7_7C83_A1F6_F2CF, 0x05FF_4FBD_FB9B_FD13,
    0x208B_A4A9_CF96_CD51, 0xD7E5_31AA_E379_2ED1, 0xA9B6_E8D8_AC91_F46F, 0x5181_222A_6A80_E706,
    0x4E9A_B748_C065_9A4F, 0xFEB6_EE1D_69E9_A55F, 0x8F93_CC03_8F4D_A123, 0xE3DB_CA49_62CE_7DFF,
    0x035C_1482_2466_549D, 0xAAA9_7BC5_39A2_AE78, 0x2687_9582_4663_951C, 0xC996_8FB6_1367_C4D1,
    0x6E41_CF52_B100_1310, 0xB9C6_E86C_1C2B_2789, 0x1CE7_98D3_43EA_3A63, 0xFF3D_A4FE_8D17_D9F3,
    0xED4D_3EB3_DAAF_45C5, 0xFE55_CD5B_2FB6_37FB, 0xBB11_7D2A_2982_5B55, 0xC9D0_07C5_2E72_2E10,
    0x902A_CE88_1A85_80DE, 0x3AB8_D60C_B4E2_3076, 0xCA58_85EF_7D58_6F7B, 0x42D8_8DED_C61A_826C,
    0xE45B_3356_BFED_9C65, 0x5F14_40ED_C725_4360, 0x5A2F_43AB_4602_03E9, 0xAA4A_425A_CA32_14F0,
    0x240A_4CF6_683A_4FCC, 0x9D24_9865_3B1A_C245, 0x2F30_CCB6_8201_4883, 0x6968_F749_89D2_9A18,
    0xC0B2_F73B_E74D_3390, 0x5080_CB83_A10C_B196, 0xD17E_2D14_82FC_7138, 0x07CA_BDBC_259A_EF9A,
    0x2D30_7BB7_575C_CD32, 0x776B_4683_6BBA_E1CA, 0x8FDA_DE45_AB3C_D28B, 0x41CA_8129_C983_FDB0,
    0x27A7_EF17_1143_82AE, 0x2B11_1AD8_7BEA_F1EF, 0x3A21_9737_7E79_64BB, 0x18C7_E292_954C_FC0F,
    0x9123_435D_3B51_7B80, 0xE288_6D86_8FCC_E3F2, 0x30A8_2860_F66F_D8CC, 0x76C3_1FBC_F77B_E98E,
    0x135F_1C63_878A_E6B7, 0x2B42_5FD4_0C43_392E, 0xA40A_C438_1944_F0AA, 0x832C_D39C_A061_E5E8,
    0xE393_C5CA_2EBB_71A0, 0x8383_29EE_BF8F_6B97, 0x6CF8_04DA_8AE0_2666, 0x5DA3_F080_6514_46AC,
    0x4F1B_1B66_32AD_CAE8, 0xE3B3_D46A_F9FA_4916, 0xA4A5_D729_85CD_B28A, 0xC38C_3054_AD84_A25B,
    0x6600_793A_CC61_0CDE, 0x6538_BE32_2D92_448E, 0xEEA7_9BDF_AB15_A352, 0x3763_2B5C_AC1B_63AC,
    0x7A9F_9B1D_9BCA_37BE, 0x63B9_327A_9770_59EF, 0x776F_42F4_2395_F3D1, 0xDD23_12F5_41DE_9773,
    0x1529_4AE6_C9BA_A136, 0x308A_7EA2_0336_FAA9, 0x7EFB_D68F_93E2_7E68, 0xF76E_75E8_33C3_EA77,
    0xD54B_732F_3EA5_552C, 0xF13D_7594_4ECD_F8C6, 0x1FFC_FF24_EB52_A925, 0xB8FE_FCDB_CC0C_663B,
    0x08EE_A247_0E12_3354, 0x3A14_BB75_263D_0246, 0xD7B8_2D1A_8328_FFEB, 0xC6F8_81F5_F0A8_5E2A,
    0xAC25_CE27_EE9D_104E, 0x99B6_4BD2_ECAD_4204, 0xCC2F_F698_B213_8504, 0x76D6_049C_D653_0A56,
    0x248A_BED6_605A_2B7B, 0x23D6_F6A0_6112_F717, 0x63DE_7A65_C3B3_19FC, 0x7DA3_7613_4D6C_8A22,
    0x6500_E8A7_EE2D_938F, 0xD07B_2972_82C9_234A, 0xE537_EC49_9044_B8D8, 0xFF33_3686_631B_BDC2,
    0xA6CF_AF8D_7783_16E9, 0xC638_D010_6A3A_44DC, 0x1DE5_E5E5_1523_4FD2, 0xEFDC_7C6C_7FA1_B1E4,
    0x8440_C7DE_AFF3_C0B1, 0xE929_6EEB_D029_4159, 0x7C0D_9808_96C6_BFAF, 0x28AA_088E_FC68_AA64,
    0x4888_C47C_38EC_801B, 0x95AA_7717_11B1_27E0, 0x2196_CFF9_3554_B384, 0x58B7_7C58_9364_6160,
    0xF80C_643A_7D96_7865, 0x867F_5E6B_FEA7_B2CB, 0x5E63_28DB_16BB_B513, 0x8C9B_0132_13CC_1E07,
    0x73A9_4D0C_A73F_FB49, 0x2B1E_5395_3936_69A1, 0xD62A_EE85_A7E2_79BA, 0xFB3C_9213_D1F5_3DBC,
    0x024B_37FB_8A79_4997, 0x0D77_A8AE_22A5_C964, 0xCD2A_38EF_EDEA_B3B1, 0x9CFB_6B70_C07B_AF2B,
    0x5ACE_2634_C743_51D4, 0x96D5_FC62_BA0D_3A0A, 0xF9E0_121C_DAAD_3A32, 0x0D16_66E5_C07F_77DA,
    0xF495_2183_BCAC_47EA, 0xF0D8_3475_9813_D18D, 0x10F6_2D65_DF4E_EFF4, 0xEE41_4854_8688_BC23,
    0xFF70_4E43_6262_1BA6, 0xC9AF_6945_9304_764F, 0x9E48_2C5D_E3BB_6DDC, 0xB4D8_9006_6466_71B3,
    0x4EF4_3A76_B188_9575, 0xB0CC_2B3C_FFBD_41EB, 0x7AEA_7DA7_C8B2_931F, 0x8CC5_42A2_B3FB_734D,
    0xB85B_93FB_A47D_E752, 0xA073_6CCD_11B6_8CE0, 0x9DCD_691C_4937_A0D3, 0x626C_4465_8B79_D1D6,
    0x5848_30CE_450E_FDB8, 0x2BE4_5D37_E22F_B397, 0x9596_191F_D038_CB51, 0x3A7F_B6FB_C30F_4989,
    0x9D37_B2DD_C516_D2F2, 0xC23F_034E_1156_8E60, 0x8F71_5885_F30B_8460, 0x93FE_E9FE_C0B7_1A1F,
    0xF817_5671_5E13_1CCF, 0xD6D4_0E86_B7C4_472C, 0xB562_504F_8E0E_3A73, 0x911E_D453_D0B1_7A5C,
    0xF8D4_DF63_3722_E788, 0x6489_7761_C6BB_6529, 0xDF54_B2CA_EE37_4134, 0x7277_7BC4_EFEA_E0FD,
    0xE91F_4F52_F855_ED53, 0xF6E3_595F_11D0_86BE, 0x891F_B6BA_6AA9_B35E, 0x8578_8967_3534_F2E9,
    0x407F_632B_88A3_6ADF, 0xF572_14AD_B390_3A24, 0xB177_1A3F_3929_14C9, 0xED50_54A0_1BED_F866,
    0x27D1_9673_1CEA_D085, 0x59AE_B403_43ED_F08C, 0x0000_0000_0000_0000, 0x80B8_B8D4_DCF6_98C3,
    0x8F6B_10B3_3860_1FB2, 0x6C05_47E9_D9A5_DFB4, 0x8472_4447_90B0_8C5B, 0x685D_6522_58FF_655E,
    0xEE2B_D40D_DA4B_A6FC, 0xA1CD_ABDF_7519_7482, 0x5B9F_6758_8B0F_5226, 0x23F6_E355_CB1D_5682,
    0xE470_0AB2_FE35_466C, 0x8C5D_EB7C_C4AB_25CB, 0xAF7E_413E_3288_5A22, 0x8BC0_7229_1635_5C9D,
    0x7B2C_8ACF_CB12_E872, 0x993A_AF38_84A9_6C3C, 0x4885_021B_1EE6_2BF6, 0x5225_6B5C_E953_5362,
    0xB60A_D6C4_AD94_2F9E, 0xD5BF_5E0B_DB78_5F47, 0x9612_D1BA_2919_F905, 0x6D76_57A8_135F_F28F,
    0xA9A4_8082_ED9D_F312, 0x1EB8_461A_3662_D0D2, 0x2241_C1A9_F547_0AB2, 0xFDB1_4712_D709_E5B2,
    0xB29F_DD57_2800_E708, 0x1001_BA59_406F_ED5F, 0xA5D8_51EC_EC23_0D91, 0xD59A_11E2_7805_5827,
    0xE133_64BF_C81A_45DF, 0x8B94_C908_59E7_B3F4, 0x7B83_9280_D377_35AF, 0xB1D4_B74D_AE65_3DAF,
    0x3092_EF5E_7293_01B6, 0x882E_7B1E_A76D_87B8, 0xA155_B78A_07BB_D535, 0x01B9_BDE9_660E_50D7,
    0x4EF5_9B4A_5FDA_A890, 0xE25B_CD63_16F4_51F5, 0x7DE8_E209_9A24_514D, 0xA348_6065_09F5_4959,
    0x4A2B_ECA0_A05D_F828, 0x769C_E7E9_1C69_C5F9, 0x4371_73CA_D98D_43C1, 0xBDFC_D70A_F4E7_60E3,
    0x923B_9DE0_98B4_4C9E, 0x7DE1_541E_2268_3840, 0x666A_0960_50EC_AE70, 0xFE58_C692_9D18_1BC1,
    0xDF78_A1C5_5625_0D86, 0x4CA2_1C25_09CA_92F4, 0xC3DE_8275_43D1_8448, 0xB66D_DD3A_7DF9_FAD6,
    0xA662_C52C_134F_2B23, 0xD74A_0D20_E711_1157, 0xCF48_2962_A915_0F05, 0x638A_8CE0_7507_9F63,
    0x5EC8_5119_C2CB_69F1, 0x1F14_AB19_E7D4_5410, 0x9E2E_47A2_B71E_3FD7, 0x0676_BCF3_1E66_0771,
    0xAA36_C634_2946_A43C, 0x7419_07B3_6312_17B9, 0x20C7_7416_CDDF_7D76, 0x176A_6D62_3FDC_AAD8,
    0xDB29_FEAA_D6BF_F2CB, 0x5FED_D8BD_85C3_190E, 0x9DCE_05F9_F20F_F017, 0x93E2_C901_087F_49F1,
    0xB01D_A440_5F2B_2E81, 0xD097_B605_692C_35E1, 0x1522_73B5_C6BA_FE60, 0xFAA3_7D76_C3AE_64FB,
    0x63A2_0462_D1E3_E370, 0xF0BD_2E1A_B189_9F5F, 0x412E_0C06_ED09_6A2C, 0x4455_DC3F_0D0F_6ACE,
    0xC16C_F01F_6111_1268, 0x3620_4254_6182_414B, 0x3CDE_3DB3_3E5A_8DBC, 0x889F_CA94_928B_C70F,
    0x2B35_513C_9BDA_36D0, 0x9ED1_4FCF_A664_0D8E, 0xBAA8_0C75_91EC_BED0, 0xA30A_1F1F_7536_B050,
    0x8050_749A_F2C3_7695, 0xD207_2F66_17D4_B41A, 0x6160_D2B5_3302_34CA, 0xF5D6_6417_F828_ADCE,
    0x5B41_CA89_9B3F_99BB, 0x063B_9C84_936C_9A29, 0xEE0A_B038_B534_0EC1, 0xEF6C_DD5B_C293_20EA,
    0xAFC4_56E3_61CF_27CA, 0xB280_7990_525F_9584, 0x0000_0000_0000_0000, 0xC4E8_D2E8_D043_F451,
    0xA11E_4430_6F7D_F37C, 0xC3D0_8419_A467_B052, 0x4851_7873_5F44_44C7, 0x0000_0000_0000_0000,
    0xF3E9_AC08_E6A9_C874, 0x3D23_3FD3_5877_DF99, 0x906F_1B16_3925_E1C6, 0xC8D7_5222_8B5A_920E,
    0x5A79_2FE7_1772_5080, 0x108F_7EEA_5041_1B94, 0xD9B5_B37C_9CBE_D8CF, 0x2C34_F7C0_5380_4EDA,
    0x64BC_3CA6_FEC9_D20A, 0x2BF2_84D6_CFC5_1044, 0xCB70_60AD_5F1C_CD97, 0x0916_36BF_E6C1_0272,
    0x3F98_9317_6711_606D, 0x0000_0000_0000_0000, 0x316A_540F_FFE5_9477, 0xB11B_4B46_5E0E_D836,
    0x00D1_8C38_7546_14D1, 0x6079_EA9D_CE11_EDCF, 0xBE73_850A_0916_906B, 0x7B2D_0C0C_C34C_70F0,
    0xC7B3_3C5F_F210_1189, 0x27B3_E953_1737_D2F6, 0x01D8_0F94_CB10_CAFE, 0xE8A7_B44F_E949_CBC1,
    0x4763_E4DE_1609_9196, 0xC181_E23F_755B_83EF, 0x5A3F_12D3_B6FD_D608, 0xBB00_FF8B_5CDA_0DDF,
    0xB3E2_95AA_59CC_AEEF, 0x2BC4_A01C_EBF2_85C8, 0xAD27_D4C5_868F_5BE9, 0x2C3E_552D_FAED_0FDA,
    0x9F59_53DB_53AC_1DA2, 0x367D_E902_C892_8146, 0x087B_4BBF_EEB3_92A4, 0xABEA_23FE_6B64_82C9,
    0x4C43_17F7_8836_3D3F, 0xB4AC_624E_8D9D_FC69, 0xE2B0_EEB7_D1CA_E044, 0x845F_9A12_9A32_259E,
    0x4AD3_7429_6D7F_4CFB, 0x9628_B1E1_4061_1766, 0xBA3D_9803_44B5_30AC, 0x9AC9_57FA_F8F1_1DB1,
    0x46CB_56E5_6CA8_AB73, 0x4B29_7ADB_3589_E576, 0x0000_0000_0000_0000, 0x34DC_606A_8C46_1EA2,
    0xD92F_F330_14D4_97EB, 0xE585_7642_43F5_E4E7, 0xE093_BEF6_FFFE_9E94, 0x2267_0ED6_36F6_CE14,
    0xF848_E77A_E44A_9047, 0xA291_1353_D075_CAF3, 0x6959_57FD_FBCD_2AEB, 0x0B21_329D_958D_C3F6,
];
