// SPDX-License-Identifier: GPL-3.0-or-later
//! Files of each type under right and wrong names, and bundles made and read again.

use super::testing::{Folder, cia, code, exheader, ncch, ncsd, put, smdh};
use super::*;
use cal3ds_common::container::{TarArchive, compress_z3ds};
use cal3ds_kernel::process::MemoryMode;

const GAME: u64 = 0x0004_0000_0F70_0000;
const UPDATE: u64 = 0x0004_000E_0F70_0000;

fn title(program_id: u64, name: &str) -> Vec<u8> {
    ncch(program_id, &exheader(program_id), &[(".code", &code()), ("icon", &smdh(name))])
}
fn compress(folder: &Folder, name: &str, data: Vec<u8>, magic: [u8; 4]) -> PathBuf {
    let path = folder.0.join(name);
    compress_z3ds(&data, &path, magic, &mut |_, _| true).unwrap();
    path
}
fn title_info(info: &FileInfo) -> TitleInfo {
    let value = &info.metadata.iter().find(|(key, _)| key == "titleinfo").unwrap().1;
    bytemuck::pod_read_unaligned(value)
}

#[test]
fn names() {
    for (name, kind) in [
        ("axf", FileType::Elf),
        (".ELF", FileType::Elf),
        ("3ds", FileType::Cci),
        (".zcci", FileType::Cci),
        ("bcci", FileType::Cci),
        (".App", FileType::Cxi),
        ("zcxi", FileType::Cxi),
        ("bcxi", FileType::Cxi),
        ("z3dsx", FileType::Threedsx),
        ("zcia", FileType::Cia),
        ("bcia", FileType::Cia),
        ("", FileType::Unknown),
        ("zip", FileType::Unknown),
    ] {
        assert_eq!(guess_from_extension(name), kind, "{name}");
    }
    assert_eq!(type_name(FileType::Cci, true, false), "NCSD (Z)");
    assert_eq!(type_name(FileType::Cxi, true, true), "NCCH (B)");
    assert_eq!(type_name(FileType::Threedsx, false, true), "3DSX");
    assert_eq!(type_name(FileType::Cia, false, false), "CIA");
}

#[test]
fn content_says_more_than_the_name() {
    let folder = Folder::new("identify");
    let dirs = folder.dirs();
    let kind = |path: &Path| identify(&files::open_random(path).unwrap());
    let game = title(GAME, "Game");
    let mut encrypted = game.clone();
    encrypted[0x18F] = 0;
    let three = |data: &[u8]| [b"3DSX", data].concat();
    for (name, data, expected) in [
        ("a.elf", ncsd(&game), FileType::Cci),
        ("a.3ds", game.clone(), FileType::Cxi),
        ("b.3ds", encrypted, FileType::Cxi),
        ("a.cxi", three(&[0; 40]), FileType::Threedsx),
        ("b.cxi", b"\x7FELF".to_vec(), FileType::Elf),
        ("empty", vec![], FileType::Unknown),
        ("short", vec![7; 0x102], FileType::Unknown),
    ] {
        let path = folder.put(name, &data);
        assert_eq!(kind(&path), expected, "{name}");
        if expected != FileType::Unknown {
            assert_eq!(open(&path, &dirs).unwrap().file_type(), expected, "{name}");
        }
    }
    assert_eq!(kind(&compress(&folder, "c", three(&[0; 40]), *b"3DSX")), FileType::Threedsx);
    assert_eq!(kind(&compress(&folder, "d", ncsd(&game), *b"NCSD")), FileType::Cci);

    // What nobody can start.
    let error = |path: &Path| open(path, &dirs).err();
    assert_eq!(error(&folder.put("a.cia", &cia(GAME, 0, &game, &[]))), Some(LoadError::InvalidFormat));
    assert_eq!(error(&folder.0.join("empty")), Some(LoadError::InvalidFormat));
    assert_eq!(error(&folder.0.join("missing.cci")), Some(LoadError::Error));
    // The name decides about what is not known, and the loader finds out.
    let path = folder.put("text.cxi", &[7; 0x400]);
    let mut loader = open(&path, &dirs).unwrap();
    assert_eq!((loader.file_type(), loader.program_id()), (FileType::Unknown, Err(LoadError::Error)));
    assert_eq!(loader.memory_mode(), Err(LoadError::Error));
}

#[test]
fn a_memory_mode_from_outside() {
    let folder = Folder::new("memory-mode");
    let path = folder.put("a.cxi", &title(GAME, "Game"));
    let mode = |mode| open_with(&path, &folder.dirs(), "", mode).unwrap().memory_mode();
    assert_eq!(mode(None), Ok(Some(MemoryMode::Dev1)));
    assert_eq!(mode(Some(MemoryMode::Dev2)), Ok(Some(MemoryMode::Dev2)));
    for path in [folder.put("a.3dsx", b"3DSX"), folder.put("a.elf", b"\x7FELF")] {
        let mode = |mode| open_with(&path, &folder.dirs(), "", mode).unwrap().memory_mode();
        assert_eq!(
            (mode(None), mode(Some(MemoryMode::Dev2))),
            (Ok(Some(MemoryMode::Dev1)), Ok(Some(MemoryMode::Dev2)))
        );
    }
}

#[test]
fn addresses_of_artic() {
    let find = |path: &str| artic_address(Path::new(path)).map(|(setup, address)| (setup as u8, address.to_owned()));
    assert_eq!(find("articbase://10.0.0.1:99"), Some((Setup::None as u8, "10.0.0.1:99".into())));
    assert_eq!(find("articinio://host"), Some((Setup::Old3ds as u8, "host".into())));
    assert_eq!(find("articinin://host"), Some((Setup::New3ds as u8, "host".into())));
    assert_eq!(find("games/articbase://"), None);
    assert_eq!(file_info(Path::new("articbase://host")).unwrap().kind, FileType::Artic);
}

#[test]
fn information() {
    let folder = Folder::new("info");
    let game = title(GAME, "Game");
    let info = |name: &str, data: &[u8]| file_info(&folder.put(name, data));
    let extensions = |info: &FileInfo| [info.compressed_extension, info.bundle_extension, info.plain_extension];
    let flags = |info: &FileInfo| [info.can_compress, info.can_bundle, info.compressed, info.bundled];

    let cxi = info("a.cxi", &game).unwrap();
    assert_eq!((cxi.kind, &cxi.underlying_magic, cxi.frame_size), (FileType::Cxi, b"NCCH", 256 << 10));
    assert_eq!((extensions(&cxi), flags(&cxi)), (["zcxi", "bcxi", "cxi"], [true, true, false, false]));
    let of_title = title_info(&cxi);
    assert_eq!((of_title.title_id, of_title.size, of_title.kind), (GAME, game.len() as u64, 0));

    let cci = file_info(&compress(&folder, "a.zcci", ncsd(&game), *b"NCSD")).unwrap();
    assert_eq!((cci.kind, &cci.underlying_magic), (FileType::Cci, b"NCSD"));
    assert_eq!((extensions(&cci), flags(&cci)), (["zcci", "bcci", "cci"], [true, true, true, false]));
    assert_eq!(title_info(&cci).title_id, GAME);

    // As in the C++, the tools do not take an encrypted title.
    let mut encrypted = game.clone();
    encrypted[0x18F] = 0;
    let encrypted = info("b.cxi", &encrypted).unwrap();
    assert_eq!((flags(&encrypted), encrypted.metadata.len()), ([false; 4], 0));
    let broken = info("c.cxi", b"text").unwrap();
    assert_eq!((flags(&broken), broken.metadata.len()), ([false; 4], 0));

    let homebrew = file_info(&compress(&folder, "a.z3dsx", [&b"3DSX"[..], &[0; 40]].concat(), *b"3DSX")).unwrap();
    assert_eq!((extensions(&homebrew), flags(&homebrew)), (["z3dsx", "", "3dsx"], [true, false, true, false]));
    assert_eq!(flags(&info("a.elf", b"\x7FELF").unwrap()), [false; 4]);

    let data = cia(GAME, 5, &game, &smdh("Installed"));
    let plain = info("a.cia", &data).unwrap();
    assert_eq!((plain.kind, &plain.underlying_magic, plain.frame_size), (FileType::Cia, b"CIA\0", 32 << 20));
    assert_eq!((extensions(&plain), flags(&plain)), (["zcia", "bcia", "cia"], [true, true, false, false]));
    assert_eq!((title_info(&plain).title_id, title_info(&plain).version), (GAME, 5));
    assert_eq!(plain.metadata[1], ("smdh".into(), smdh("Installed")));
    assert_eq!(flags(&file_info(&compress(&folder, "a.zcia", data, *b"CIA\0")).unwrap()), [true, true, true, false]);

    assert_eq!(info("b.cia", b"text").err(), Some(LoadError::InvalidFormat));
    assert_eq!(info("text", b"text").err(), Some(LoadError::InvalidFormat));
    assert_eq!(file_info(&folder.0.join("missing")).err(), Some(LoadError::Error));
}

#[test]
fn bundles() {
    let folder = Folder::new("bundle");
    let dirs = folder.dirs();
    let game = folder.put("game.cxi", &title(GAME, "Game: the/first\n"));
    let new = title(UPDATE, "Better game");
    let update = folder.put("update.cia", &cia(UPDATE, 3, &new, &smdh("Better game")));
    let again = folder.put("again.cia", &cia(UPDATE, 3, &new, &smdh("Better game")));
    let nameless = compress(&folder, "x.zcia", cia(UPDATE + 1, 3, &new, &[]), *b"CIA\0");
    let out = folder.0.join("all.bcxi");
    let mut last = (0, 0);
    let others = [update.clone(), again, nameless];
    create_bundle(&out, &game, &others, &mut |done, total| {
        last = (done, total);
        true
    })
    .unwrap();
    assert!(last.0 == last.1 && last.1 > 0, "{last:?}");

    let tar = TarArchive::open(files::open_random(&out).unwrap()).unwrap().unwrap();
    let names: Vec<_> = tar.files().iter().map(|file| file.name.clone()).filter(|name| name.contains('.')).collect();
    let expected = [
        "000400000F700000 - Game_ the_first_.cxi",
        "0004000E0F700000 - Better game.cia",
        "0004000E0F700000 - Better game (1).cia",
    ];
    assert_eq!(names[..3], expected);
    // Compressed CIAs do not say what is in them.
    assert_eq!(names[3], "0000000000000000.zcia");

    // It is the title, and brings its update.
    let info = file_info(&out).unwrap();
    assert_eq!((info.kind, info.bundled, info.can_compress), (FileType::Cxi, true, false));
    let mut loader = open(&out, &dirs).unwrap();
    assert_eq!((loader.program_id(), loader.title(false).unwrap()), (Ok(GAME), "Game: the/first\n".into()));
    assert_eq!(loader.title(true).unwrap(), "Better game");

    let refused =
        |main: &Path, others: &[PathBuf]| create_bundle(&folder.0.join("no"), main, others, &mut |_, _| true).err();
    assert_eq!(refused(&out, &[]), Some(LoadError::InvalidFormat));
    assert_eq!(refused(&game, std::slice::from_ref(&out)), Some(LoadError::InvalidFormat));
    assert_eq!(refused(&folder.put("a.elf", b"\x7FELF"), &[]), Some(LoadError::InvalidFormat));
    let stopped = create_bundle(&folder.0.join("no"), &game, &[update], &mut |_, _| false);
    assert_eq!(stopped, Err(LoadError::Error));
}

#[test]
fn names_in_bundles_fit() {
    let folder = Folder::new("bundle-names");
    // A title that is too long, of letters with one and three bytes.
    let mut icon = smdh("");
    for (i, unit) in "aあ".repeat(32).encode_utf16().enumerate() {
        put(&mut icon, 0x208 + i * 2, &unit.to_le_bytes());
    }
    let path = folder.put("a.cxi", &ncch(GAME, &exheader(GAME), &[("icon", &icon)]));
    let info = file_info(&path).unwrap();
    let mut names: Vec<String> = Vec::new();
    for _ in 0..100 {
        let name = name_in_bundle(&path, &info, |name| names.iter().any(|other| other == name));
        assert!(name.len() <= MAX_TAR_NAME && name.starts_with("000400000F700000 - aあa") && name.ends_with(".cxi"));
        assert!(!names.contains(&name));
        names.push(name);
    }
    assert!((MAX_TAR_NAME - 2..=MAX_TAR_NAME).contains(&names[99].len()), "{}", names[99]);
}
