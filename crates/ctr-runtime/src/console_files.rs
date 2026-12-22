//! Files the player takes from their own console or games: Miis, the models and textures Mii faces are drawn from
//! (CFL_Res.dat, which some games carry a copy of) and the shared font. They are Nintendo's, so none come with the app.
//! The engine reads the last two from `sysdata` in the data folder.

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use zakuro_core::services::{mii_selector, shared_font};
use zakuro_fs::RomImage;

pub(crate) const MII_RESOURCE: &str = "CFL_Res.dat";
pub(crate) const SHARED_FONT: &str = "shared_font.bin";
/// How the Mii resource file starts: its number of sections, its version, then where each section starts.
const SECTIONS: usize = 20;
const VERSION: u16 = 0x0509;

/// What the app shows as imported.
#[derive(Debug, Serialize)]
pub struct ConsoleFiles {
    pub miis: Vec<Mii>,
    pub mii_resource: bool,
    pub shared_font: bool,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Mii {
    /// Its file's name, which tells it apart from the others.
    pub id: String,
    pub name: String,
}

pub(crate) fn mii_folder(data_dir: &Path) -> PathBuf {
    data_dir.join("miis")
}

pub(crate) fn system_file(data_dir: &Path, name: &str) -> PathBuf {
    data_dir.join("sysdata").join(name)
}

/// Writes a file whole or not at all: a game may start, or the app end, at any time.
pub(crate) fn replace_file(path: &Path, data: &[u8]) -> Result<()> {
    let partial = path.with_extension("part");
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::File::create(&partial))
        // on the disk before it takes the old one's place
        .and_then(|mut file| file.write_all(data).and_then(|()| file.sync_all()))
        .and_then(|()| std::fs::rename(&partial, path))
        .with_context(|| format!("write {}", path.display()))
}

pub fn list(data_dir: &Path) -> ConsoleFiles {
    let mut miis: Vec<Mii> = std::fs::read_dir(mii_folder(data_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let id = entry.file_name().into_string().ok().filter(|name| name.ends_with(".ffsd"))?;
            Some(Mii { id, name: mii_selector::name_in_file(&std::fs::read(entry.path()).ok()?)? })
        })
        .collect();
    miis.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    ConsoleFiles { miis, mii_resource: system_file(data_dir, MII_RESOURCE).is_file(), shared_font: system_file(data_dir, SHARED_FONT).is_file() }
}

pub fn remove_mii(data_dir: &Path, id: &str) -> Result<()> {
    // only one of the list, so that no name reaches outside the folder
    ensure!(list(data_dir).miis.iter().any(|mii| mii.id == id), "No Mii {id} to remove.");
    std::fs::remove_file(mii_folder(data_dir).join(id)).with_context(|| format!("remove the Mii {id}"))
}

/// Takes a Mii, the shared font or the Mii resources out of a file the player picked: the thing itself, the system
/// archive that holds it, or a game with a copy. Says what it took.
pub fn import(data_dir: &Path, image: RomImage) -> Result<String> {
    if let Some(name) = mii_selector::name_in_file(image.data()) {
        // FNV-1a names it after its contents, so the same Mii is only there once
        let hash = image.data().iter().fold(0xCBF2_9CE4_8422_2325_u64, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3));
        let path = mii_folder(data_dir).join(format!("{hash:016x}.ffsd"));
        if path.is_file() {
            return Ok(format!("The Mii {name} was already here."));
        }
        replace_file(&path, image.data())?;
        return Ok(format!("The Mii {name} was imported."));
    }
    if let Some(font) = shared_font::block_from_file(image.data()).map_err(|e| anyhow!(e))? {
        replace_file(&system_file(data_dir, SHARED_FONT), &font)?;
        return Ok("The shared font was imported. Games use it from their next start.".to_owned());
    }
    match mii_resource(image)? {
        Some(resource) => {
            replace_file(&system_file(data_dir, MII_RESOURCE), &resource)?;
            Ok("The Mii assets were imported. Games show Mii faces from their next start.".to_owned())
        }
        None => bail!("This file has no Mii, Mii assets or shared font."),
    }
}

/// Whether data is a whole Mii resource file, by its header.
fn is_resource(data: &[u8]) -> bool {
    let half = |at: usize| data.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    if half(0) != Some(SECTIONS as u16) || half(2) != Some(VERSION) {
        return false;
    }
    let Some(starts) = data.get(4..4 + 4 * SECTIONS) else { return false };
    let starts: Vec<usize> = starts.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize).collect();
    starts[0] == 4 + 4 * SECTIONS && starts.windows(2).all(|pair| pair[0] < pair[1]) && starts[SECTIONS - 1] < data.len()
}

/// The Mii resource file in an image, itself or the copy in the archive or game it holds.
fn mii_resource(image: RomImage) -> Result<Option<Vec<u8>>> {
    if is_resource(image.data()) {
        return Ok(Some(image.data().to_vec()));
    }
    if zakuro_fs::NcchHeader::detect(image.data()) {
        let archived = zakuro_fs::data_archive::romfs_file(image.data(), MII_RESOURCE).context("The file can't be read")?;
        if let Some(data) = archived.filter(|data| is_resource(data)) {
            return Ok(Some(data));
        }
    }
    let title = zakuro_fs::Title::from_rom(image)
        .with_context(|| format!("Not a Mii, a font, {MII_RESOURCE} or a decrypted .3ds, .cci or .cia"))?;
    let Some(romfs) = &title.romfs else { return Ok(None) };
    let found = romfs
        .files_named(MII_RESOURCE)
        .iter()
        .filter_map(|file| title.read_romfs(file, 0, file.data_size as usize))
        .find(|data| is_resource(data))
        .map(<[u8]>::to_vec);
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource() -> Vec<u8> {
        let mut data = vec![0u8; 4 + 4 * SECTIONS + 8 * SECTIONS];
        data[..2].copy_from_slice(&(SECTIONS as u16).to_le_bytes());
        data[2..4].copy_from_slice(&VERSION.to_le_bytes());
        for i in 0..SECTIONS {
            data[4 + 4 * i..8 + 4 * i].copy_from_slice(&((4 + 4 * SECTIONS + 8 * i) as u32).to_le_bytes());
        }
        data
    }

    fn mii(name: &str) -> Vec<u8> {
        let mut data = vec![0u8; 0x60];
        data[0] = 3;
        for (at, unit) in name.encode_utf16().enumerate() {
            data[0x1A + at * 2..0x1C + at * 2].copy_from_slice(&unit.to_le_bytes());
        }
        let crc = data[..0x5E].iter().fold(0u16, |crc, &byte| {
            (0..8).fold(crc ^ u16::from(byte) << 8, |crc, _| if crc & 0x8000 != 0 { crc << 1 ^ 0x1021 } else { crc << 1 })
        });
        data[0x5E..].copy_from_slice(&crc.to_be_bytes());
        data
    }

    #[test]
    fn only_a_whole_mii_resource_is_one() {
        let good = resource();
        assert!(is_resource(&good));
        assert!(!is_resource(&good[..good.len() - 8]), "cut short");
        assert!(!is_resource(&good[..40]));
        assert!(!is_resource(&[0; 0x1000]));
    }

    #[test]
    fn files_go_where_the_engine_reads_them() {
        let data_dir = std::env::temp_dir().join(format!("calamansi-console-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data_dir);
        std::fs::create_dir_all(&data_dir).unwrap();
        let picked = data_dir.join("picked");
        let import = |data: &[u8]| {
            std::fs::write(&picked, data).unwrap();
            super::import(&data_dir, RomImage::open(&picked).unwrap())
        };

        import(&mii("Marth")).unwrap();
        assert!(import(&mii("Marth")).unwrap().contains("already"));
        import(&mii("Caeda")).unwrap();
        let mut broken = mii("Broken");
        broken[0x20] ^= 1;
        assert!(import(&broken).is_err());
        import(&resource()).unwrap();
        assert!(import(b"a picture, not a file of the console's").is_err());

        let files = list(&data_dir);
        assert_eq!(files.miis.iter().map(|mii| mii.name.as_str()).collect::<Vec<_>>(), ["Caeda", "Marth"]);
        assert_eq!((files.mii_resource, files.shared_font), (true, false));
        assert_eq!(std::fs::read(data_dir.join("sysdata/CFL_Res.dat")).unwrap(), resource());
        let owner = &files.miis[1].id;
        let loaded = mii_selector::ImportedMiis::load(&mii_folder(&data_dir), owner);
        assert!(loaded.owner.is_some() && loaded.others.len() == 1);

        assert!(remove_mii(&data_dir, "../sysdata/CFL_Res.dat").is_err());
        remove_mii(&data_dir, owner).unwrap();
        assert_eq!(list(&data_dir).miis.len(), 1);
        std::fs::remove_dir_all(&data_dir).unwrap();
    }
}
