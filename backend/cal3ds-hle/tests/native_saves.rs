// SPDX-License-Identifier: GPL-3.0-or-later
//! A player's save is the same one in native and in emulated play: each opens what the other made, in one user folder, and
//! writes it back.

use cal3ds_common::files::{UserDirs, UserPath};
use cal3ds_fs::archive::{ArchiveFactory, ArchiveId, ArchivePath, FormatInfo, MediaType, Mode};
use cal3ds_fs::{ext_save, save, system_save};
use cal3ds_hle::cfg;
use std::path::PathBuf;
use std::sync::Arc;
use zakuro_core::services::host_archive::{self, HostArchive};

/// Of no game.
const TITLE: u64 = 0x0004_0000_0F70_0A00;
const EXT: u64 = 0xF700A;
const SHARED: u64 = 0xF700_000B;
const CONSOLE_HIGH: u64 = 0x48000 << 32;
const SYSTEM: (u32, u32) = (0, 0x0001_00AA);

struct Data(PathBuf);
impl Data {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("cal3ds-native-saves-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    /// What the app gives the emulation: `user_folder` of `crates/ctr-android` and `LibraryBridge.userDir`.
    fn dirs(&self) -> UserDirs {
        UserDirs::new(self.0.join("emulation"))
    }
}
impl Drop for Data {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One kind of data as each side finds it.
struct Kind {
    name: &'static str,
    native: Box<dyn Fn() -> HostArchive>,
    emulated: Arc<dyn ArchiveFactory>,
    path: ArchivePath,
}
fn kinds(data: &Data) -> Vec<Kind> {
    let dirs = data.dirs();
    // `user_dir` of `engine/core`: "user" in the data folder that both get.
    let user = data.0.join("user");
    assert_eq!(dirs.path(UserPath::Saves), user);
    let kind = |name, native: fn(&PathBuf) -> HostArchive, emulated, path| {
        let user = user.clone();
        Kind { name, native: Box::new(move || native(&user)), emulated, path }
    };
    let shared = || ext_save::factory(&dirs, ArchiveId::SharedExtSaveData, None);
    vec![
        kind("save", |user| HostArchive::save_data(user, TITLE), save::save_data(&dirs, None), ArchivePath::Empty),
        kind(
            "ext",
            |user| HostArchive::ext_data(user, EXT, false),
            ext_save::factory(&dirs, ArchiveId::ExtSaveData, None),
            ext_save::binary_path(MediaType::Sdmc, EXT),
        ),
        // The two games give the high word differently.
        kind(
            "shared",
            |user| HostArchive::ext_data(user, SHARED, true),
            shared(),
            ext_save::binary_path(MediaType::Nand, CONSOLE_HIGH | SHARED),
        ),
        kind(
            "shared, as on a console",
            |user| HostArchive::ext_data(user, CONSOLE_HIGH | (SHARED + 1), true),
            shared(),
            ext_save::binary_path(MediaType::Nand, SHARED + 1),
        ),
        kind(
            "system",
            |user| HostArchive::system_save_data(user, u64::from(SYSTEM.0) << 32 | u64::from(SYSTEM.1)),
            system_save::factory(&dirs),
            system_save::binary_path(SYSTEM.0, SYSTEM.1),
        ),
    ]
}
impl Kind {
    fn write_natively(&self, file: &str, text: &[u8]) {
        let archive = (self.native)();
        let host = archive.open_file(file, true).unwrap();
        host_archive::set_size(&host, 0).unwrap();
        host_archive::write_at(&host, 0, text, true).unwrap();
        archive.commit().unwrap();
    }
    fn read_natively(&self, file: &str) -> Vec<u8> {
        std::fs::read((self.native)().open_file(file, false).unwrap()).unwrap()
    }
    fn write_emulated(&self, file: &str, text: &[u8]) {
        let archive = self.emulated.open(&self.path, TITLE).unwrap();
        // Ext data takes no new sizes, so a file is made anew, as games do.
        let _ = archive.delete_file(&file.into());
        archive.create_file(&file.into(), text.len() as u64, 0).unwrap();
        let open = archive.open_file(&file.into(), Mode(3), 0).unwrap();
        assert_eq!(open.write(0, text, true, false), Ok(text.len()), "{}", self.name);
        open.close();
        archive.control(0, &[], &mut []).unwrap();
        archive.close();
    }
    fn read_emulated(&self, file: &str) -> Vec<u8> {
        let archive = self.emulated.open(&self.path, TITLE).unwrap();
        let open = archive.open_file(&file.into(), Mode::READ_ONLY, 0).unwrap();
        let mut text = vec![0; open.size() as usize];
        assert_eq!(open.read(0, &mut text), Ok(text.len()), "{}", self.name);
        text
    }
    /// Sizes, folders and files as both see them.
    fn agrees(&self) {
        let native = (self.native)().format_info().unwrap();
        if self.name != "system" {
            let emulated = self.emulated.format_info(&self.path, TITLE).unwrap();
            assert_eq!(
                (native.total_size, native.directories, native.files, native.duplicate_data),
                (emulated.total_size, emulated.directories, emulated.files, emulated.duplicate_data != 0),
                "{}",
                self.name
            );
        }
        let archive = self.emulated.open(&self.path, TITLE).unwrap();
        for entry in (self.native)().list("/box").unwrap() {
            let file = archive.open_file(&format!("/box/{}", entry.name).as_str().into(), Mode::READ_ONLY, 0).unwrap();
            assert_eq!(file.size(), entry.size, "{} {}", self.name, entry.name);
        }
    }
}

#[test]
fn a_native_save_goes_on_in_emulation_and_back() {
    let data = Data::new("native");
    for kind in kinds(&data) {
        let info =
            host_archive::FormatInfo { total_size: 0x8_0000, directories: 9, files: 0x1_0002, duplicate_data: true };
        (kind.native)().format(info).unwrap();
        (kind.native)().create_directory("/box").unwrap();
        kind.write_natively("/box/main", b"native");
        kind.agrees();
        assert_eq!(kind.read_emulated("/box/main"), b"native", "{}", kind.name);

        kind.write_emulated("/box/main", b"then emulated");
        kind.write_emulated("/box/new", b"one more");
        kind.agrees();
        assert_eq!(kind.read_natively("/box/main"), b"then emulated", "{}", kind.name);
        assert_eq!(kind.read_natively("/box/new"), b"one more", "{}", kind.name);

        kind.write_natively("/box/main", b"and native");
        assert_eq!(kind.read_emulated("/box/main"), b"and native", "{}", kind.name);
    }
}

#[test]
fn an_emulated_save_goes_on_natively_and_back() {
    let data = Data::new("emulated");
    let dirs = data.dirs();
    for kind in kinds(&data) {
        assert!(!(kind.native)().exists() && kind.emulated.open(&kind.path, TITLE).is_err(), "{}", kind.name);
        let info =
            FormatInfo { total_size: 0x8_0000, directories: 9, files: 0x1_0002, duplicate_data: 1, padding: [0; 3] };
        match kind.name {
            "save" => kind.emulated.format(&kind.path, &info, TITLE, (1, 1)).unwrap(),
            "system" => {
                let new = system_save::NewSystemSave { high: SYSTEM.0, low: SYSTEM.1, ..Default::default() };
                system_save::create(&dirs, None, &new).unwrap();
            }
            _ => ext_save::create(&dirs, None, &kind.path, &info, 0, 0, Some(b"icon")).unwrap(),
        }
        kind.emulated.open(&kind.path, TITLE).unwrap().create_directory(&"/box".into(), 0).unwrap();
        kind.write_emulated("/box/main", b"emulated");
        kind.agrees();
        assert_eq!(kind.read_natively("/box/main"), b"emulated", "{}", kind.name);

        kind.write_natively("/box/main", b"then native");
        assert_eq!(kind.read_emulated("/box/main"), b"then native", "{}", kind.name);
    }
}

#[test]
fn a_lost_record_of_the_sizes_loses_no_save() {
    let data = Data::new("record");
    for kind in kinds(&data) {
        (kind.native)().format(host_archive::FormatInfo::default()).unwrap();
        (kind.native)().create_directory("/box").unwrap();
        kind.write_natively("/box/main", b"save");
        let record = |entry: std::io::Result<std::fs::DirEntry>| entry.unwrap().path();
        for folder in ["savedata", "extdata", "extdata/shared", "nand/system-save"] {
            let Ok(entries) = std::fs::read_dir(data.0.join("user").join(folder)) else { continue };
            entries.map(record).filter(|p| p.extension().is_some()).for_each(|p| std::fs::remove_file(p).unwrap());
        }
        kind.agrees();
        assert_eq!(kind.read_emulated("/box/main"), b"save", "{}", kind.name);
    }
}

#[test]
fn a_rom_hack_has_a_save_of_its_own_in_both() {
    let files = Data::new("hack");
    // As `GameKey.dataDir` has them.
    let [game, hack] = ["data", "hacks/000400000F700A00-HARD"].map(|folder| Data(files.0.join(folder)));
    for (data, text) in [(&game, b"game"), (&hack, b"hack")] {
        for kind in kinds(data) {
            assert!(!(kind.native)().exists(), "{} is that of the other", kind.name);
            (kind.native)().format(host_archive::FormatInfo::default()).unwrap();
            kind.write_natively("/main", text);
        }
    }
    for (data, text) in [(&game, b"game"), (&hack, b"hack")] {
        kinds(data).iter().for_each(|kind| assert_eq!(kind.read_emulated("/main"), text, "{}", kind.name));
    }
}

#[test]
fn both_are_one_console() {
    let data = Data::new("console");
    let config = cfg::Config::open(&data.dirs());
    assert_eq!(config.console_id(), (0, zakuro_core::Config::default().console_id));
    assert_eq!(cfg::CONSOLE_HASH, zakuro_core::services::cfg::CONSOLE_HASH);
}
