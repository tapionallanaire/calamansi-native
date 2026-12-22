// SPDX-License-Identifier: GPL-3.0-or-later
//! Titles made here, with updates, mods and damage.

use super::*;
use crate::loader::testing::{Folder, cia, code, exheader, ips, machine, ncch, ncsd, put, put_words, smdh};
use cal3ds_api::{State, StateMode, StateWriter};
use cal3ds_common::container::{Z3dsMetadata, create_tar};

const GAME: u64 = 0x0004_0000_0F70_0000;
const UPDATE_ID: u64 = 0x0004_000E_0F70_0000;

/// SHA-256 as mods name it.
fn hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
/// Changes bytes of the extended header.
fn with(change: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut data = exheader(GAME);
    change(&mut data);
    data
}
fn game(header: &[u8]) -> Vec<u8> {
    ncch(GAME, header, &[(".code", &code()), ("icon", &smdh("Game")), ("banner", b"banner")])
}
fn load(m: &mut Machine, path: &Path, dirs: &UserDirs) -> LoadResult<KRef> {
    open(path, dirs)?.load(m)
}
fn code_set<'a>(m: &'a Machine, process: &KRef) -> &'a CodeSet {
    m.kernel.get(m.kernel.get::<Process>(process.id()).unwrap().code_set.id()).unwrap()
}
fn commit_limit(m: &Machine) -> i32 {
    let limit = m.kernel.limit(LimitCategory::Application).unwrap();
    m.kernel.get::<ResourceLimit>(limit).unwrap().max[LimitType::Commit as usize]
}
/// The mod of the app for the code of [`code`], with a patch.
fn built_in(folder: &Folder, patch: &[u8], more: &str) -> PathBuf {
    let place = format!("built-in/{GAME:016X}/fps60");
    let ini = format!("[mod]\nname = 60 FPS\nrefresh = 2\ncode_hash = {}\n{more}", hex(&code()));
    folder.put(&format!("{place}/mod.ini"), ini.as_bytes());
    folder.put(&format!("{place}/code.ips"), patch);
    folder.0.join("built-in")
}
fn sixty() -> Settings {
    Settings { fps_mod: "fps60".into(), is_new_3ds: false, ..Settings::default() }
}
fn install(dirs: &UserDirs, data: &[u8]) {
    let path = content_path(dirs, MediaType::Sdmc, UPDATE_ID, 0, false);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

#[test]
fn a_title_runs() {
    let folder = Folder::new("ncch");
    let dirs = folder.dirs();
    let path = folder.put("game.cci", &ncsd(&game(&exheader(GAME))));
    let mut loader = open(&path, &dirs).unwrap();
    assert_eq!((loader.file_type(), loader.path()), (FileType::Cci, &*path));
    assert_eq!((loader.program_id(), loader.ext_data_id()), (Ok(GAME), Ok(0x1234)));
    assert_eq!((loader.core_version(), loader.memory_mode()), (Ok(Some(0x45)), Ok(Some(MemoryMode::Dev1))));
    assert_eq!((loader.is_executable(), loader.code().unwrap() == code()), (Ok(true), true));
    assert_eq!((loader.title(false).unwrap(), loader.preferred_regions()), ("Game".into(), vec![2, 5]));
    assert_eq!((loader.banner().unwrap(), loader.romfs().is_err()), (b"banner".to_vec(), true));

    let mut m = machine(&folder, Settings { is_new_3ds: false, ..Settings::default() });
    let limit_before = commit_limit(&m);
    let process = loader.load(&mut m).unwrap();
    assert_eq!(loader.load(&mut m).err(), Some(LoadError::AlreadyLoaded));

    let set = code_set(&m, &process);
    assert_eq!((&*set.name, set.program_id, set.entry.0), ("Process", GAME, 0x10_0000));
    let place = |segment: Segment| (segment.offset, segment.addr.0, segment.size);
    assert_eq!(
        set.segments.map(place),
        [(0, 0x10_0000, 0x2000), (0x2000, 0x10_2000, 0x1000), (0x3000, 0x10_3000, 0x2000)]
    );
    let new = m.kernel.get::<Process>(process.id()).unwrap();
    let byte = |at| new.vm.space.read::<u8>(VAddr(at));
    assert_eq!([0x10_0000, 0x10_1FFF, 0x10_2000, 0x10_3FFF, 0x10_4000].map(byte), [0xC1, 0xC2, 0x40, 0xDA, 0]);
    assert_eq!((new.ideal_processor, new.kernel_version), (1, 0x22C));
    let limit = m.kernel.get::<ResourceLimit>(new.resource_limit.as_ref().unwrap().id()).unwrap();
    assert_eq!((limit.max[LimitType::CpuTime as usize], commit_limit(&m)), (40, limit_before));

    let id = new.id;
    m.with::<Fs, _>(|fs, _| {
        let program = fs.program(id).unwrap();
        assert_eq!((program.program_id, program.media, &program.path), (GAME, MediaType::GameCard, &path));
        // Only programs are told about their product, so look for it in a state: code, maker and remaster version.
        let mut state = Vec::new();
        fs.save(&mut StateWriter::new(&mut state, StateMode::SaveState));
        let product = b"CTR-P-TEST\0\0\0\0\0\0\x30\x31\x07\0";
        assert!(state.windows(product.len()).any(|window| window == product));
    })
    .unwrap();

    let kept = m.ext.get::<BootCode>().unwrap();
    assert_eq!((kept.program_id, &*kept.patch, kept.written.len()), (GAME, "", 0));
    // 0x700 of data and 0x900 of .bss are one page, although two are mapped.
    assert_eq!((kept.own_data_size, kept.segments[2].size), (0x1000, 0x2000));
    assert!(kept.patched == kept.original && kept.patched.len() == 0x5000);
}

#[test]
fn memory_of_a_new_3ds() {
    let folder = Folder::new("ncch-new");
    let dirs = folder.dirs();
    // Memory mode of the Old 3DS, and that of the New 3DS.
    for (old, new, limit) in [(0, 0, 64), (2, 0, 96), (3, 0, 80), (4, 0, 0), (9, 0, 64), (0, 1, -1), (0, 9, -1)] {
        let header = with(|data| put(data, 0x20C, &[3, new, 1 | old << 4]));
        let path = folder.put("game.cxi", &game(&header));
        let mut m = machine(&folder, Settings::default());
        let before = commit_limit(&m);
        let mut loader = open(&path, &dirs).unwrap();
        let caps = loader.new_3ds_capabilities().unwrap();
        assert_eq!((caps.l2_cache, caps.clock_804mhz), (true, true));
        assert_eq!(caps.memory_mode == New3dsMemoryMode::Legacy, new == 0);
        loader.load(&mut m).unwrap();
        assert_eq!(commit_limit(&m), if limit < 0 { before } else { limit << 20 }, "{old} {new}");
    }
    // The mode from outside counts here, too.
    let path = folder.put("game.cxi", &game(&exheader(GAME)));
    let mut m = machine(&folder, Settings::default());
    let mode = Some(MemoryMode::Dev2);
    NcchLoader::open(&path, &dirs, "").unwrap().with_memory_mode(mode).load(&mut m).unwrap();
    assert_eq!(commit_limit(&m), 80 << 20);
}

#[test]
fn damaged_titles() {
    let folder = Folder::new("ncch-damaged");
    let dirs = folder.dirs();
    let mut m = machine(&folder, sixty());
    let mut start = |data: &[u8]| load(&mut m, &folder.put("bad.cxi", data), &dirs).err();

    // Sizes: more than there is memory, and sums that do not fit in 32 bits.
    for (at, value) in [(0x14, 0x20_0000), (0x24, u32::MAX), (0x34, 0xF_FFFF), (0x3C, u32::MAX), (0x3C, 0x7FFF_FFFF)] {
        let header = with(|data| put_words(data, at, &[value]));
        assert_eq!(start(&game(&header)), Some(LoadError::InvalidFormat), "{at:X} {value:X}");
    }
    assert_eq!(start(&game(&with(|data| data[0x36F] = 4))), Some(LoadError::InvalidFormat));
    assert_eq!(start(&ncch(GAME, &exheader(GAME), &[("icon", b"")])), Some(LoadError::Error));
    let mut cut = game(&exheader(GAME));
    cut.truncate(0x1000);
    assert_eq!(start(&cut), Some(LoadError::Error));

    let mut gba = code();
    let end = gba.len();
    put(&mut gba, end - 0x10, b".CAA\x01\0\0\0");
    assert_eq!(start(&ncch(GAME, &exheader(GAME), &[(".code", &gba)])), Some(LoadError::GbaTitle));
    gba[end - 0xC] = 2;
    assert!(!is_gba_virtual_console(&gba) && !is_gba_virtual_console(b".CAA"));

    // The header of an encrypted title can be read, and nothing else.
    let mut encrypted = game(&exheader(GAME));
    encrypted[0x18F] = 0;
    assert_eq!(start(&encrypted), Some(LoadError::Encrypted));
    let mut loader = open(&folder.0.join("bad.cxi"), &dirs).unwrap();
    assert_eq!((loader.file_type(), loader.program_id()), (FileType::Cxi, Ok(GAME)));
    assert_eq!(
        (loader.code().err(), loader.title(true).err()),
        (Some(LoadError::Encrypted), Some(LoadError::InvalidFormat))
    );
}

#[test]
fn data_without_an_extended_header() {
    let folder = Folder::new("ncch-data");
    let mut data = ncch(GAME, &[], &[("icon", &smdh("Data"))]);
    put_words(&mut data, 0x180, &[0]);
    put_words(&mut data, 0x1A0, &[1]);
    let mut loader = open(&folder.put("data.cxi", &data), &folder.dirs()).unwrap();
    assert_eq!((loader.core_version(), loader.memory_mode()), (Ok(Some(0)), Ok(Some(MemoryMode::Prod))));
    assert_eq!(loader.title(false).unwrap(), "Data");
}

#[test]
fn updates() {
    let folder = Folder::new("ncch-update");
    let dirs = folder.dirs();
    let path = folder.put("game.cxi", &game(&exheader(GAME)));
    let mut newer = code();
    newer[0] = 0x99;
    let header = with(|data| {
        put(data, 0x1C8, &UPDATE_ID.to_le_bytes());
        put(data, 0x200, &UPDATE_ID.to_le_bytes());
        put_words(data, 0x208, &[0x50]);
    });
    let update = ncch(UPDATE_ID, &header, &[(".code", &newer), ("icon", &smdh("Update"))]);

    // Before the start only what asks for it is of the update.
    install(&dirs, &update);
    let mut loader = open(&path, &dirs).unwrap();
    assert_eq!((loader.title(false).unwrap(), loader.title(true).unwrap()), ("Game".into(), "Update".into()));
    assert_eq!(loader.core_version(), Ok(Some(0x45)));
    let mut m = machine(&folder, sixty());
    let process = loader.load(&mut m).unwrap();
    assert_eq!((loader.title(false).unwrap(), loader.core_version()), ("Update".into(), Ok(Some(0x50))));
    let set = code_set(&m, &process);
    assert_eq!((set.memory[0], set.program_id), (0x99, GAME));

    // It also decides about the code that the app looks for.
    let boot = code_to_boot(&path, &dirs, &sixty(), Path::new("")).unwrap();
    assert!(boot.has_update && boot.patched_by.is_empty() && boot.code.memory == set.memory);
    assert_eq!(boot.hash(), <[u8; 32]>::from(Sha256::digest(&set.memory)));

    // One that is damaged is as good as none. What a bundle has comes second.
    let cia = folder.put("update.cia", &cia(UPDATE_ID, 1, &update, &[]));
    let bundle = folder.0.join("all.bcxi");
    let files = [(path.clone(), "game.cxi".to_owned()), (cia, "update.cia".to_owned())];
    let mut metadata = Z3dsMetadata::default();
    metadata.add("mainfile", "game.cxi");
    create_tar(&bundle, &files, metadata, &mut |_, _| true).unwrap();
    install(&dirs, b"text");
    assert!(!code_to_boot(&path, &dirs, &sixty(), Path::new("")).unwrap().has_update);
    let boot = code_to_boot(&bundle, &dirs, &sixty(), Path::new("")).unwrap();
    assert!(boot.has_update && boot.code.memory[0] == 0x99);

    // Download play has the number of its title, but not its update.
    let child = DLP_CHILD << 32 | GAME & 0xFFFF_FFFF;
    install(&dirs, &update);
    let path = folder.put("child.cxi", &ncch(child, &exheader(child), &[(".code", &code())]));
    assert!(!code_to_boot(&path, &dirs, &sixty(), Path::new("")).unwrap().has_update);
}

#[test]
fn a_built_in_mod() {
    let folder = Folder::new("ncch-built-in");
    let dirs = folder.dirs();
    let path = folder.put("game.cxi", &game(&exheader(GAME)));
    // One byte of the code, and some in the .bss that only the mod has.
    let mods = built_in(&folder, &ips(&[(8, &[1]), (0x6000, &[2; 20])]), "bss = 0x2100\n");
    let mut m = machine(&folder, sixty());
    m.ext.insert(BundledMods::new(mods.clone()));
    let process = load(&mut m, &path, &dirs).unwrap();
    let set = code_set(&m, &process);
    assert_eq!((set.segments[2].size, set.memory.len()), (0x4000, 0x7000));
    assert_eq!((set.memory[7], set.memory[8], set.memory[0x6000]), (0xC1, 1, 2));
    assert_eq!(m.ext.get::<BundledMods>().unwrap().refresh_multiplier(), 2);
    let kept = m.ext.get::<BootCode>().unwrap();
    assert_eq!((&*kept.patch, &kept.written), ("60 FPS", &vec![(8, 1), (0x6000, 20)]));
    assert_eq!((kept.own_data_size, kept.original[8]), (0x1000, 0xC1));

    let boot = code_to_boot(&path, &dirs, &sixty(), &mods).unwrap();
    assert!(boot.patched_by == "60 FPS" && boot.code.memory == set.memory);
    let without = code_to_boot(&path, &dirs, &Settings::default(), &mods).unwrap();
    assert!(without.patched_by.is_empty() && without.hash() != boot.hash());

    // A system module that starts later leaves the title's rate and code alone.
    let module = 0x0004_0130_0000_1000;
    let mut header = exheader(module);
    header[0x36F] = 3;
    let module = folder.put("module.cxi", &ncch(module, &header, &[(".code", &code())]));
    load(&mut m, &module, &dirs).unwrap();
    assert_eq!(m.ext.get::<BundledMods>().unwrap().refresh_multiplier(), 2);
    assert_eq!(m.ext.get::<BootCode>().unwrap().program_id, GAME);
}

/// Changes one byte.
fn bps_patch(from: &[u8], at: usize, value: u8) -> Vec<u8> {
    fn number(out: &mut Vec<u8>, mut value: usize) {
        while value > 0x7F {
            out.push(value as u8 & 0x7F);
            value = (value >> 7) - 1;
        }
        out.push(value as u8 | 0x80);
    }
    let mut to = from.to_vec();
    to[at] = value;
    let mut out = b"BPS1".to_vec();
    // Sizes, no metadata, and then: as it was, one byte from here, as it was.
    for value in [from.len(), to.len(), 0, (at - 1) << 2, 1] {
        number(&mut out, value);
    }
    out.push(value);
    number(&mut out, (to.len() - at - 2) << 2);
    out.extend(crc32fast::hash(from).to_le_bytes());
    out.extend(crc32fast::hash(&to).to_le_bytes());
    out.extend(crc32fast::hash(&out).to_le_bytes());
    out
}

#[test]
fn patches_of_the_user_come_first() {
    let folder = Folder::new("ncch-patches");
    let dirs = folder.dirs();
    let path = folder.put("game.cxi", &game(&exheader(GAME)));
    let mods = built_in(&folder, &ips(&[(8, &[1, 1])]), "");
    let loose = format!("user/load/mods/{GAME:016X}/code.ips");
    let boot = |m: &mut Machine| {
        let process = load(m, &path, &dirs)?;
        let memory = code_set(m, &process).memory[8..12].to_vec();
        let kept = m.ext.get::<BootCode>().unwrap();
        Ok((memory, kept.patch.clone(), kept.written.clone()))
    };
    let start = || {
        let mut m = machine(&folder, sixty());
        m.ext.insert(BundledMods::new(mods.clone()));
        m
    };

    // Side by side.
    folder.put(&loose, &ips(&[(10, &[2])]));
    let expected = (vec![1, 1, 2, 0xC1], "60 FPS + external mod".to_owned(), vec![(10, 1), (8, 2)]);
    assert_eq!(boot(&mut start()), Ok(expected));

    // At the same place.
    folder.put(&loose, &ips(&[(9, &[2])]));
    let mut m = start();
    let expected = (vec![0xC1, 2, 0xC1, 0xC1], "The code patch from the load/mods folder".to_owned(), vec![(9, 1)]);
    assert_eq!(boot(&mut m), Ok(expected));
    let bundled = m.ext.get_mut::<BundledMods>().unwrap();
    assert_eq!(bundled.refresh_multiplier(), 1);
    assert_eq!(
        bundled.take_notice().as_deref(),
        Some("60 FPS was not applied because it conflicts with an external code patch.")
    );

    // A BPS patch makes another program, which is what the built-in mod is compared with from then on.
    std::fs::remove_file(folder.0.join(&loose)).unwrap();
    let bps = loose.replace("code.ips", "code.bps");
    let mut from = code();
    from.resize(0x5000, 0);
    let mut m = start();
    folder.put(&bps, &bps_patch(&from, 11, 3));
    assert_eq!(boot(&mut m), Ok((vec![1, 1, 0xC1, 3], "60 FPS + external mod".to_owned(), vec![(8, 2)])));
    let kept = m.ext.get::<BootCode>().unwrap();
    assert_eq!((&kept.original[8..12], kept.patched[8]), (&[0xC1, 0xC1, 0xC1, 3][..], 1));
    folder.put(&bps, &bps_patch(&from, 9, 3));
    let (memory, patch, written) = boot(&mut start()).unwrap();
    assert_eq!((memory, written.len()), (vec![0xC1, 3, 0xC1, 0xC1], 0));
    assert_eq!(patch, "The code patch from the load/mods folder");

    // One that does not fit is not left out quietly.
    folder.put(&loose, &ips(&[(0x5000, &[2])]));
    assert_eq!(boot(&mut start()), Err(LoadError::Patches));
}

#[test]
fn a_built_in_mod_over_a_bps_patch() {
    let external = |used_bps| CodePatchInfo { used_bps, ips_ranges: vec![(100, 4)], ..CodePatchInfo::default() };
    let original = [0; 200];
    let mut code = original;
    code[8] = 1;
    code[40] = 1;
    let clash = |ranges: &[(u32, u32)], own| conflicts(&external(true), ranges, &code, &original, own);
    assert!(clash(&[(0, 4), (6, 4)], false), "a hook in code that is different now");
    assert!(!clash(&[(6, 4)], true), "made for this patch");
    assert!(!clash(&[(0, 4), (9, 16), (32, 17), (196, 16)], false), "same, long, or past the end");
    assert!(clash(&[(25, 16)], false), "16 bytes are still a hook");
    assert!(conflicts(&external(false), &[(103, 1)], &code, &original, true));
    assert!(!conflicts(&external(false), &[(6, 4), (104, 1)], &code, &original, false));
}

#[test]
fn an_extended_header_of_a_mod() {
    let folder = Folder::new("ncch-header");
    let dirs = folder.dirs();
    let path = folder.put("game.cxi", &game(&exheader(GAME)));
    // A page more of data than there is in the file, and another memory mode.
    let header = with(|data| {
        put_words(data, 0x34, &[2, 0x1700]);
        data[0x20E] = 0x31;
    });
    folder.put(&format!("user/load/mods/{GAME:016X}/external/big/exheader.bin"), &header);
    let mode = |external| NcchLoader::open(&path, &dirs, external).unwrap().memory_mode();
    assert_eq!((mode(""), mode("big")), (Ok(Some(MemoryMode::Dev1)), Ok(Some(MemoryMode::Dev2))));

    // `open` does not know the setting, `load` does.
    let mut m = machine(&folder, Settings { external_mods: "big".into(), ..sixty() });
    let mut loader = open(&path, &dirs).unwrap();
    let process = loader.load(&mut m).unwrap();
    assert_eq!(loader.memory_mode(), Ok(Some(MemoryMode::Dev2)));
    let set = code_set(&m, &process);
    assert_eq!((set.segments[2].size, set.memory.len()), (0x3000, 0x6000));
    assert_eq!(m.ext.get::<BootCode>().unwrap().own_data_size, 0x2000);

    // And the other way round: the mod was turned off in between.
    let mut m = machine(&folder, sixty());
    let mut loader = NcchLoader::open(&path, &dirs, "big").unwrap();
    let process = loader.load(&mut m).unwrap();
    assert_eq!((loader.memory_mode(), code_set(&m, &process).memory.len()), (Ok(Some(MemoryMode::Dev1)), 0x5000));
}

/// Puts a RomFS behind the title: a header of 0x1000 bytes, and then `content`.
fn with_romfs(mut title: Vec<u8>, content: &[u8]) -> Vec<u8> {
    let start = title.len();
    title.resize(start + 0x1000, 0);
    title.extend(content);
    title.resize(title.len().next_multiple_of(0x200), 0);
    let size = title.len() - start;
    put_words(&mut title, 0x1B0, &[start as u32 / 0x200, size as u32 / 0x200]);
    title
}

#[test]
fn what_an_update_does_not_have_is_the_titles() {
    let folder = Folder::new("ncch-parts");
    let dirs = folder.dirs();
    let first = |romfs: LoadResult<Arc<dyn RomFs>>| {
        let mut data = [0; 4];
        assert_eq!(romfs.unwrap().read(0, &mut data), 4);
        data
    };
    let path = folder.put("game.cxi", &with_romfs(game(&exheader(GAME)), b"base"));
    let update = ncch(UPDATE_ID, &exheader(UPDATE_ID), &[(".code", &code()), ("logo", b"logo")]);
    let mut m = machine(&folder, sixty());

    install(&dirs, &with_romfs(update.clone(), b"new!"));
    let mut loader = NcchLoader::open(&path, &dirs, "").unwrap();
    assert_eq!(loader.preferred_regions(), [2, 5]);
    loader.load(&mut m).unwrap();
    assert_eq!((first(loader.romfs()), first(loader.update_romfs())), (*b"base", *b"new!"));
    assert_eq!((loader.logo().unwrap(), loader.icon(false).err()), (b"logo".to_vec(), Some(LoadError::NotUsed)));
    // It has no icon, and the title still says where it belongs.
    assert_eq!(loader.preferred_regions(), [2, 5]);

    install(&dirs, &update);
    let mut loader = NcchLoader::open(&path, &dirs, "").unwrap();
    loader.load(&mut m).unwrap();
    assert_eq!(first(loader.update_romfs()), *b"base");
}
