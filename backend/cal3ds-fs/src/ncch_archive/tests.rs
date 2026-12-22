use super::*;
use crate::ncch::tests::{Folder, ROMFS, TITLE, image};
use crate::romfs_file;
use crate::smdh::Smdh;

const NAND: Option<MediaType> = Some(MediaType::Nand);

fn code(result: KResult<Box<dyn ArchiveFile>>) -> ResultCode {
    result.err().unwrap()
}
fn whole(file: &dyn ArchiveFile) -> Vec<u8> {
    let mut data = vec![0; file.size() as usize];
    assert_eq!(file.read(0, &mut data), Ok(data.len()));
    data
}
fn section(name: &str) -> [u8; 8] {
    let mut section = [0; 8];
    section[..name.len()].copy_from_slice(name.as_bytes());
    section
}

/// Content is `<title>-<index>` in the folder.
fn factory(folder: &Folder, sources: &Arc<NcchSources>) -> NcchFactory {
    let mut titles = Titles::new(&folder.dirs(), sources, Arc::default());
    titles.content_path = |dirs, media, title, index| {
        dirs.path(files::UserPath::User).join(format!("{}-{title:016X}-{index}", media as u32))
    };
    NcchFactory { titles: Arc::new(titles), artic: None }
}
fn sources(change: impl FnOnce(&mut Settings)) -> Arc<NcchSources> {
    let mut settings = Settings::default();
    change(&mut settings);
    Arc::new(NcchSources { settings: RwLock::new(Arc::new(settings)), ..Default::default() })
}

#[test]
fn paths() {
    let path = archive_path(0x0004_009B_0001_0202, MediaType::GameCard);
    assert_eq!(format!("{path:?}"), "[Binary: 020201009b0004000200000000000000]");
    let path = file_path(true, 3, NcchPart::ExeFs, section("icon"));
    assert_eq!(format!("{path:?}"), "[Binary: 01000000030000000200000069636f6e00000000]");
}

#[test]
fn own_title() {
    let timing = Arc::new(AtomicBool::new(false));
    let titles = Arc::new(SelfNcch::new(timing.clone()));
    let open = |kind: u32, name: &str| {
        let path = [kind.to_le_bytes().as_slice(), &section(name)].concat();
        let archive = titles.factory().open(&ArchivePath::Empty, TITLE).unwrap();
        archive.open_file(&ArchivePath::Binary(path), Mode(0), 0)
    };
    assert_eq!(code(open(0, "")), errors::ROMFS_NOT_FOUND);
    assert_eq!(code(open(2, "icon")), errors::EXEFS_SECTION_NOT_FOUND);

    let icon = Some(Arc::new(vec![1, 2, 3]));
    titles.register(TITLE, SelfNcchData { icon, romfs: Some(Arc::new(vec![4; 5])), ..Default::default() });
    let banner = Some(Arc::new(vec![6]));
    titles.register(TITLE, SelfNcchData { banner, update_romfs: Some(Arc::new(vec![7; 8])), ..Default::default() });
    assert_eq!(whole(&*open(0, "").unwrap()), [4; 5]);
    assert_eq!(whole(&*open(5, "").unwrap()), [7; 8]);
    assert_eq!(whole(&*open(2, "banner").unwrap()), [6]);
    assert_eq!(code(open(2, "logo")), errors::EXEFS_SECTION_NOT_FOUND);
    assert_eq!(code(open(2, ".code")), errors::INVALID_PATH);
    assert_eq!(code(open(1, "")), errors::COMMAND_NOT_ALLOWED);
    assert_eq!(code(open(3, "")), errors::INVALID_PATH);

    // All of a section, or nothing.
    let icon = open(2, "icon").unwrap();
    assert_eq!(whole(&*icon), [1, 2, 3]);
    assert_eq!(icon.read(0, &mut [0; 4]), Err(errors::INCORRECT_EXEFS_READ_SIZE));
    assert_eq!(icon.read(1, &mut [0; 2]), Err(errors::UNSUPPORTED_OPEN_FLAGS));
    assert_eq!(icon.write(0, &[0], true, true), Err(errors::UNSUPPORTED_OPEN_FLAGS));

    // The setting counts when a file is opened.
    let before = open(0, "").unwrap();
    timing.store(true, Ordering::Relaxed);
    assert_eq!(before.delays(), romfs_delays(false));
    assert_eq!(open(5, "").unwrap().delays(), romfs_delays(true));

    let archive = titles.open(&ArchivePath::Empty, TITLE).unwrap();
    for path in [ArchivePath::Empty, "/icon".into(), ArchivePath::Binary(vec![0; 13]), ArchivePath::Binary(vec![0; 11])]
    {
        assert_eq!(code(archive.open_file(&path, Mode(0), 0)), errors::INVALID_PATH, "{path:?}");
    }
    assert_eq!(archive.delete_file(&ArchivePath::Empty), Err(errors::UNSUPPORTED_OPEN_FLAGS));
    assert_eq!(titles.format_info(&ArchivePath::Empty, TITLE), Err(errors::INVALID_PATH));
}

#[test]
fn installed_titles() {
    let folder = Folder::new("installed");
    let mut icon = vec![0; Smdh::SIZE];
    icon[..4].copy_from_slice(b"SMDH");
    icon[0x2018] = 1;
    let sections: &[(&str, &[u8])] = &[(".code", b"old"), ("icon", &icon)];
    folder.put(&format!("0-{TITLE:016X}-0"), &image(TITLE, sections));
    folder.put(&format!("0-{:016X}-0", TITLE | 0x2000_0000), &image(TITLE, &[(".code", b"new")]));
    folder.put(&format!("1-{TITLE:016X}-2"), &image(TITLE, &[(".code", b"content 2")]));
    let old_3ds = sources(|settings| (settings.is_new_3ds, settings.apply_region_free_patch) = (false, false));
    let open = |sources: &Arc<NcchSources>, media, index, part, name: &str| {
        let archive = factory(&folder, sources).open(&archive_path(TITLE, media), 0).unwrap();
        archive.open_file(&file_path(false, index, part, section(name)), Mode::READ_ONLY, 0)
    };
    use MediaType::{Nand, Sdmc};

    assert_eq!(whole(&*open(&old_3ds, Nand, 0, NcchPart::Code, ".code").unwrap()), b"old");
    assert_eq!(whole(&*open(&sources(|_| {}), Nand, 0, NcchPart::ExeFs, ".code").unwrap()), b"new");
    assert_eq!(whole(&*open(&sources(|_| {}), Sdmc, 2, NcchPart::Code, ".code").unwrap()), b"content 2");
    assert_eq!(code(open(&old_3ds, Sdmc, 0, NcchPart::Code, ".code")), errors::NOT_FOUND);
    assert_eq!(code(open(&old_3ds, Nand, 0, NcchPart::ExeFs, "banner")), errors::NOT_FOUND);
    assert!(whole(&*open(&old_3ds, Nand, 0, NcchPart::RomFs, "").unwrap()).starts_with(ROMFS));

    assert_eq!(whole(&*open(&old_3ds, Nand, 0, NcchPart::ExeFs, "icon").unwrap()), icon);
    let region_free = sources(|settings| settings.is_new_3ds = false);
    let file = open(&region_free, Nand, 0, NcchPart::ExeFs, "icon").unwrap();
    assert_eq!(Smdh::new(&whole(&*file)).unwrap().regions().len(), 7);
    // Parts of a section can be read here.
    let mut end = [9; 4];
    assert_eq!(file.read(Smdh::SIZE as u64 - 2, &mut end), Ok(2));
    assert_eq!(end, [0, 0, 9, 9]);
    assert_eq!(file.read(Smdh::SIZE as u64 + 1, &mut end), Ok(0));
    assert_eq!((file.write(0, &[1], true, true), file.set_size(0)), (Ok(0), false));

    // Mods count here as well.
    folder.put(&format!("load/mods/{TITLE:016X}/external/a/icon.bin"), b"icon of a mod");
    let with_mod = sources(|settings| (settings.is_new_3ds, settings.external_mods) = (false, "a".into()));
    assert_eq!(whole(&*open(&with_mod, Nand, 0, NcchPart::ExeFs, "icon").unwrap()), b"icon of a mod");
}

#[test]
fn card_and_bundle() {
    let folder = Folder::new("card");
    let sources = sources(|_| {});
    let open = |title: u64, media| {
        let archive = factory(&folder, &sources).open(&archive_path(title, media), 0).unwrap();
        archive.open_file(&file_path(false, 0, NcchPart::Code, section(".code")), Mode::READ_ONLY, 0)
    };
    assert_eq!(code(open(TITLE, MediaType::GameCard)), errors::NOT_FOUND);
    *sources.game_card.write() = Some(folder.put("card", &image(TITLE, &[(".code", b"card")])));
    assert_eq!(whole(&*open(TITLE, MediaType::GameCard).unwrap()), b"card");
    assert_eq!(code(open(TITLE + 1, MediaType::GameCard)), errors::NOT_FOUND);

    *sources.bundled.write() = Some(Box::new(|media, title, index| {
        let found = (media, title, index) == (MediaType::Sdmc, TITLE, 0);
        found.then(|| Arc::new(image(TITLE, &[(".code", b"bundle")])) as Arc<dyn RandomRead>)
    }));
    assert_eq!(whole(&*open(TITLE, MediaType::Sdmc).unwrap()), b"bundle");
    assert_eq!(code(open(TITLE, MediaType::Nand)), errors::NOT_FOUND);
    // Installed goes first.
    folder.put(&format!("1-{TITLE:016X}-0"), &image(TITLE, &[(".code", b"installed")]));
    assert_eq!(whole(&*open(TITLE, MediaType::Sdmc).unwrap()), b"installed");
}

#[test]
fn replacements() {
    let folder = Folder::new("replacements");
    let sources = sources(|_| {});
    let factory = factory(&folder, &sources);
    let open = |title: u64, media: Option<u32>| {
        let mut path = archive_path(title, MediaType::Nand).as_binary();
        path[8..12].copy_from_slice(&media.unwrap_or(0).to_le_bytes());
        let archive = factory.open(&ArchivePath::Binary(path), 0).unwrap();
        archive.open_file(&file_path(false, 0, NcchPart::RomFs, [0; 8]), Mode::READ_ONLY, 0)
    };
    for (title, file, size) in [
        (0x0004_009B_0001_0202, "CFL_Res.dat", 73448),
        (0x0004_009B_0001_0402, "CN/country_LZ.bin", 100),
        (0x0004_00DB_0001_0302, "16.txt", 22),
    ] {
        let data = whole(&*open(title, None).unwrap());
        assert_eq!(romfs_file::find(&data, &file.split('/').collect::<Vec<_>>()).unwrap().len(), size, "{file}");
        assert_eq!(factory.titles.read_shared_romfs(title), Ok(data));
        // Also from a kind of storage that does not exist, but not from a card.
        assert!(open(title, Some(7)).is_ok());
        assert_eq!(code(open(title, Some(2))), errors::NOT_FOUND);
    }
    // It takes the place of whatever could not be read, not only of the RomFS.
    let mii = whole(&*open(0x0004_009B_0001_0202, None).unwrap());
    let archive = factory.open(&archive_path(0x0004_009B_0001_0202, MediaType::Nand), 0).unwrap();
    for kind in [1, 2, 9] {
        let mut path = file_path(false, 0, NcchPart::RomFs, section("icon")).as_binary();
        path[8] = kind;
        let file = archive.open_file(&ArchivePath::Binary(path), Mode::READ_ONLY, 0).unwrap();
        assert!(whole(&*file) == mii, "{kind}");
    }
    for title in [0x0004_009B_0001_4002, 0x0004_009B_0001_4102, 0x0004_009B_0001_4202, 0x0004_009B_0001_4302] {
        assert_eq!(code(open(title, None)), errors::NOT_FOUND);
        *sources.shared_font.write() = Some(Arc::new(vec![1, 2]));
        assert_eq!(whole(&*open(title, None).unwrap()), [1, 2]);
        *sources.shared_font.write() = None;
    }
    assert_eq!(code(open(0x0004_009B_0001_5302, None)), errors::NOT_FOUND);

    // What is installed goes first.
    folder.put("0-0004009B00010202-0", &image(0x0004_009B_0001_0202, &[]));
    let content = Content { media: NAND, title_id: 0x0004_009B_0001_0202, index: 0 };
    assert!(factory.titles.romfs(content).unwrap().size() < 0x1000);
}

#[test]
fn what_the_archive_refuses() {
    let folder = Folder::new("refuses");
    let factory = factory(&folder, &sources(|_| {}));
    for path in [ArchivePath::Empty, "/a".into(), ArchivePath::Binary(vec![0; 12])] {
        assert_eq!(factory.open(&path, 0).err(), Some(errors::INVALID_PATH));
    }
    let archive = factory.open(&archive_path(TITLE, MediaType::Nand), 0).unwrap();
    assert_eq!(code(archive.open_file(&ArchivePath::Binary(vec![0; 12]), Mode(0), 0)), errors::INVALID_PATH);
    let mut path = file_path(false, 0, NcchPart::RomFs, [0; 8]).as_binary();
    path[8] = 9;
    assert_eq!(code(archive.open_file(&ArchivePath::Binary(path), Mode(0), 0)), errors::NOT_FOUND);
    // From the C++: NoData, FS, Canceled, Status and NotAuthorized, FS, NotSupported, Permanent.
    assert_eq!(archive.delete_file(&ArchivePath::Empty), Err(ResultCode(0xC920_47EF)));
    assert_eq!(archive.create_file(&ArchivePath::Empty, 1, 0), Err(NOT_AUTHORIZED));
    assert_eq!(archive.create_directory(&ArchivePath::Empty, 0), Err(ResultCode::UNKNOWN));
    assert_eq!(factory.format_info(&ArchivePath::Empty, 0), Err(ResultCode::UNKNOWN));
    assert!(!factory.is_slow() && archive.free_bytes() == 0);
}
