// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! Where installed titles are. The archives need it, and `am` builds on it, so it is below both.
//!
//! A game card is a file that the user picked, not a folder of the console: here its paths are empty. Who has to do with
//! one takes it from `NcchSources::game_card`.

use crate::archive::MediaType;
use crate::save::{SDCARD_ID, SYSTEM_ID};
use crate::title::TitleMetadata;
use cal3ds_common::files::{self, UserDirs, UserPath};
use std::path::{Path, PathBuf};

/// The update of a title. The console replaces the whole upper half of the id too.
pub fn update_id(title_id: u64) -> u64 {
    0x0004_000E << 32 | title_id & 0xFFFF_FFFF
}

/// Where a title is installed, which its id says.
pub fn media_type(title_id: u64) -> MediaType {
    const PLATFORM_CTR: u64 = 0x0004;
    const CATEGORY_DLP: u64 = 0x0001;
    const CATEGORY_SYSTEM: u64 = 0x0010;
    const VARIATION_SYSTEM: u64 = 0x02;
    let category = title_id >> 32 & 0xFFFF;
    let on_nand = title_id >> 48 != PLATFORM_CTR
        || category & (CATEGORY_SYSTEM | CATEGORY_DLP) != 0
        || title_id & VARIATION_SYSTEM != 0;
    if on_nand { MediaType::Nand } else { MediaType::Sdmc }
}

/// The folder with all titles of a medium.
pub fn media_title_path(dirs: &UserDirs, media: MediaType) -> PathBuf {
    match media {
        MediaType::Nand => dirs.path(UserPath::Nand).join(SYSTEM_ID).join("title"),
        MediaType::Sdmc => dirs.path(UserPath::Sdmc).join("Nintendo 3DS").join(SYSTEM_ID).join(SDCARD_ID).join("title"),
        MediaType::GameCard => PathBuf::new(),
    }
}
/// The folder of a title, with its contents and its save data.
///
/// Titles of the DSi should be on a NAND of their own. They are with the others for now.
pub fn title_path(dirs: &UserDirs, media: MediaType, title_id: u64) -> PathBuf {
    if media == MediaType::GameCard {
        return PathBuf::new();
    }
    media_title_path(dirs, media).join(format!("{:08x}", title_id >> 32)).join(format!("{:08x}", title_id as u32))
}
/// The metadata of a title: the file it has, or the one to create. With `update` that of a version that is being installed
/// over it.
pub fn metadata_path(dirs: &UserDirs, media: MediaType, title_id: u64, update: bool) -> PathBuf {
    if media == MediaType::GameCard {
        log::error!("A game card has no title metadata");
        return PathBuf::new();
    }
    let folder = content_folder(dirs, media, title_id);
    // The number of the file is in the title databases, which we do not have. So look at the files that are there: the
    // lowest is that of the title, the highest that of the update that is being installed.
    let ids = files::list(&folder).unwrap_or_default();
    let ids = ids.iter().filter_map(|name| u32::from_str_radix(name.strip_suffix(".tmd")?, 16).ok());
    let (base, mut newest) =
        ids.fold((None, 0), |(base, newest), id| (Some(base.map_or(id, |base: u32| base.min(id))), newest.max(id)));
    let base = base.unwrap_or(0);
    // The update has no file yet.
    if base == newest {
        newest = newest.wrapping_add(1);
    }
    folder.join(format!("{:08x}.tmd", if update { newest } else { base }))
}
/// The file of the content at this position in the metadata. Empty if the metadata does not have so many, and
/// `00000000.app` without metadata.
pub fn content_path(dirs: &UserDirs, media: MediaType, title_id: u64, index: usize, update: bool) -> PathBuf {
    if media == MediaType::GameCard {
        return PathBuf::new();
    }
    let folder = content_folder(dirs, media, title_id);
    match TitleMetadata::load(&metadata_path(dirs, media, title_id, update)) {
        Ok(tmd) => content_path_in(&folder, &tmd, index).unwrap_or_else(|| {
            log::error!("Attempted to get the path of content {index:04x} of {title_id:016X}, which does not exist");
            PathBuf::new()
        }),
        Err(_) => folder.join("00000000.app"),
    }
}
/// The same for metadata that is loaded already. `folder` is the [`content_folder`].
pub fn content_path_in(folder: &Path, tmd: &TitleMetadata, index: usize) -> Option<PathBuf> {
    let file = format!("{:08x}.app", tmd.contents.get(index)?.id);
    // How the console decides this is not known. The second content of a program is usually its manual and not optional;
    // that of DLC is, and DLC has all its contents, the first too, in a folder of their own.
    let is_dlc = tmd.contents.get(1).is_some_and(|content| content.is_optional());
    Some(if is_dlc { folder.join("00000000").join(file) } else { folder.join(file) })
}
/// The part of [`title_path`] without save data. To uninstall a title is to delete this.
pub fn content_folder(dirs: &UserDirs, media: MediaType, title_id: u64) -> PathBuf {
    title_path(dirs, media, title_id).join("content")
}

pub fn ticket_folder(dirs: &UserDirs) -> PathBuf {
    dirs.path(UserPath::Nand).join("dbs").join("ticket.db")
}
pub fn ticket_path(dirs: &UserDirs, title_id: u64, ticket_id: u64) -> PathBuf {
    ticket_folder(dirs).join(format!("{title_id:016X}.{ticket_id:016X}.tik"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title::{Content, signature_type};

    const GAME: u64 = 0x0004_0000_0F70_0A00;

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("cal3ds-title-paths-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            Self(path)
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

    #[test]
    fn media_of_a_title() {
        for title in [GAME, 0x0004_000E_0F70_0A00, 0x0004_008C_0F70_0A00, 0x0004_8004_0000_1000] {
            assert_eq!(media_type(title), MediaType::Sdmc, "{title:X}");
        }
        for title in [0x0004_0130_0000_1002, 0x0004_0001_0000_1000, 0x0004_0000_0000_1002, 0x0004_8005_0000_1000, 0] {
            assert_eq!(media_type(title), MediaType::Nand, "{title:X}");
        }
        assert_eq!(update_id(GAME), 0x0004_000E_0F70_0A00);
        assert_eq!(update_id(0x0004_008C_FF70_0A00), 0x0004_000E_FF70_0A00);
    }

    #[test]
    fn folders_are_those_of_the_cpp() {
        let dirs = UserDirs::new("/data".into());
        let text = |path: PathBuf| path.to_string_lossy().replace('\\', "/");
        let id = "0".repeat(32);
        assert_eq!(
            text(title_path(&dirs, MediaType::Sdmc, GAME)),
            format!("/data/user/sdmc/Nintendo 3DS/{id}/{id}/title/00040000/0f700a00")
        );
        let title = 0x0004_0130_0000_1A02;
        assert_eq!(
            text(metadata_path(&dirs, MediaType::Nand, title, false)),
            format!("/data/user/nand/{id}/title/00040130/00001a02/content/00000000.tmd")
        );
        assert_eq!(
            text(content_path(&dirs, MediaType::Nand, title, 3, false)),
            format!("/data/user/nand/{id}/title/00040130/00001a02/content/00000000.app")
        );
        assert_eq!(
            text(ticket_path(&dirs, 0x0004_0000_0F70_0A00, 0xAB)),
            "/data/user/nand/dbs/ticket.db/000400000F700A00.00000000000000AB.tik"
        );
        assert_eq!(content_path(&dirs, MediaType::GameCard, GAME, 0, false), PathBuf::new());
    }

    #[test]
    fn number_of_the_metadata() {
        let folder = Folder::new("number");
        let dirs = folder.dirs();
        let name = |update| {
            let path = metadata_path(&dirs, MediaType::Sdmc, GAME, update);
            path.file_name().unwrap().to_string_lossy().into_owned()
        };
        let contents = content_folder(&dirs, MediaType::Sdmc, GAME);
        std::fs::create_dir_all(&contents).unwrap();
        assert_eq!((name(false), name(true)), ("00000000.tmd".into(), "00000001.tmd".into()));
        // The C++ throws at a name that is no number.
        for file in ["notes.tmd", "00000009.app", "0000000a.tmd"] {
            std::fs::write(contents.join(file), []).unwrap();
        }
        assert_eq!((name(false), name(true)), ("0000000a.tmd".into(), "0000000b.tmd".into()));
        std::fs::write(contents.join("0000000B.tmd"), []).unwrap();
        assert_eq!((name(false), name(true)), ("0000000a.tmd".into(), "0000000b.tmd".into()));
    }

    #[test]
    fn contents_by_position() {
        let folder = Folder::new("contents");
        let dirs = folder.dirs();
        let save = |update, ids: &[u32], kind| {
            let mut tmd = TitleMetadata::default();
            tmd.signature_type = signature_type::RSA_2048_SHA256;
            tmd.contents = ids.iter().map(|id| Content { id: *id, kind, ..Default::default() }).collect();
            tmd.save(&metadata_path(&dirs, MediaType::Sdmc, GAME, update)).unwrap();
        };
        let contents = content_folder(&dirs, MediaType::Sdmc, GAME);
        let path = |index, update| content_path(&dirs, MediaType::Sdmc, GAME, index, update);
        save(false, &[0x10, 0xAB], 0);
        save(true, &[0x20, 0x21], Content::OPTIONAL);
        assert_eq!((path(0, false), path(1, false)), (contents.join("00000010.app"), contents.join("000000ab.app")));
        assert_eq!(path(2, false), PathBuf::new());
        // All of DLC is one folder down. A single optional content does not make it DLC.
        assert_eq!(path(0, true), contents.join("00000000").join("00000020.app"));
        save(true, &[0x20], Content::OPTIONAL);
        assert_eq!(path(0, true), contents.join("00000020.app"));
    }
}
