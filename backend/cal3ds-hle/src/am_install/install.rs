// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! CIA files that the user picked: installs them, and says beforehand whether that would work.

use super::bundle::is_cia_name;
use super::writer::content_ranges;
use super::{CiaWriter, TitleInfo, codes};
use cal3ds_api::{KResult, ResultCode};
use cal3ds_common::container::{TarArchive, open_z3ds, z3ds_inner_magic};
use cal3ds_common::files::{self, RandomRead, UserDirs};
use cal3ds_fs::LoadError;
use cal3ds_fs::ncch::{Ncch, NcchHeader};
use cal3ds_fs::smdh::Smdh;
use cal3ds_fs::title::Cia;
use cal3ds_fs::title_paths::media_type;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InstallStatus {
    Success,
    FailedToOpen,
    NotFound,
    Aborted,
    Invalid,
    Encrypted,
    /// A bundle: only installing it shows whether its files are good.
    CannotCheckBundle,
}

/// Of one step of the installation. The user can cancel after each.
const STEP: u64 = 1 << 20;

/// [`install_cia_with`] without compression.
pub fn install_cia(dirs: &UserDirs, path: &Path, progress: &mut dyn FnMut(u64, u64) -> bool) -> InstallStatus {
    install_cia_with(dirs, path, false, progress)
}
/// Installs a CIA, compressed or not, or all those of a bundle. `compress` is the setting `compress_cia_installs`.
///
/// Progress gets done and total bytes, of each CIA anew, and returns `false` to stop. The title is not installed then, and
/// neither is a version of it that was there before: the new one is written over it.
pub fn install_cia_with(
    dirs: &UserDirs,
    path: &Path,
    compress: bool,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> InstallStatus {
    let name = path.display();
    log::info!("Installing {name}...");
    if !files::exists(path) {
        log::error!("File {name} does not exist!");
        return InstallStatus::NotFound;
    }
    let Ok(file) = files::open_random(path) else {
        log::error!("Could not open {name}");
        return InstallStatus::Invalid;
    };
    let mut install = |file, name: &str| {
        let result = install_one(dirs, file, compress, progress);
        match &result {
            Ok(()) => log::info!("Installed {name} successfully."),
            Err(status) => log::error!("{name} was not installed: {status:?}"),
        }
        result.err().unwrap_or(InstallStatus::Success)
    };
    let Ok(Some(archive)) = TarArchive::open(file.clone()) else {
        return install(file, &name.to_string());
    };
    if archive.files().is_empty() {
        log::error!("Failed to parse the bundle");
        return InstallStatus::Invalid;
    }
    for entry in archive.files() {
        if !is_cia_name(&entry.name) {
            log::warn!("Skipping unknown file {}", entry.name);
            continue;
        }
        let Ok(file) = archive.open_file(&entry.name) else { return InstallStatus::Invalid };
        let status = install(file, &format!("{name}:{}", entry.name));
        if status != InstallStatus::Success {
            return status;
        }
    }
    InstallStatus::Success
}

fn install_one(
    dirs: &UserDirs,
    file: Arc<dyn RandomRead>,
    compress: bool,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<(), InstallStatus> {
    let file = open_z3ds(file.clone()).map_err(|_| InstallStatus::Invalid)?.unwrap_or(file);
    let cia = Cia::open(file.clone()).map_err(|_| InstallStatus::Invalid)?;
    if cia.tmd.has_encrypted_content(Some(&cia.layout)) {
        return Err(InstallStatus::Encrypted);
    }
    // Contents can be encrypted although the metadata does not say so. Look before anything is written, so that what is
    // installed of this title stays.
    for (offset, size) in content_ranges(&cia.layout, &cia.tmd) {
        if size >= size_of::<NcchHeader>() as u64
            && ncch_header(&*file, offset).is_some_and(|header| &header.magic == b"NCCH" && header.is_encrypted())
        {
            return Err(InstallStatus::Encrypted);
        }
    }

    let mut writer = CiaWriter::new(dirs, media_type(cia.tmd.title_id), false);
    writer.set_compression(compress);
    let total = file.len();
    let mut buffer = vec![0; total.min(STEP) as usize];
    let mut done = 0;
    while done < total {
        let step = &mut buffer[..(total - done).min(STEP) as usize];
        let result = match file.read_exact_at(done, step) {
            Ok(()) => writer.write(done, step),
            // The C++ would try for ever.
            Err(error) => {
                log::error!("Could not read the CIA: {error}");
                return Err(InstallStatus::Aborted);
            }
        };
        if let Err(code) = result {
            log::error!("CIA file installation aborted with error code {code:?}");
            return Err(match code {
                codes::NOT_AUTHORIZED => InstallStatus::Encrypted,
                _ => InstallStatus::Aborted,
            });
        }
        done += step.len() as u64;
        if !progress(done, total) {
            writer.cancel();
            return Err(InstallStatus::Aborted);
        }
    }
    if !writer.close() {
        // The file ends in the middle of a content. The C++ calls that a success and deletes the title.
        return Err(InstallStatus::Aborted);
    }
    // One that is not an NCCH itself, but has one in it.
    let encrypted = |path| matches!(Ncch::open(path, 0), Err(LoadError::Encrypted));
    if writer.installed_contents().any(encrypted) { Err(InstallStatus::Encrypted) } else { Ok(()) }
}

/// Status, whether the file is compressed, and whether it is a bundle.
pub fn check_cia(path: &Path) -> (InstallStatus, bool, bool) {
    if !files::exists(path) {
        log::error!("File {} does not exist!", path.display());
        return (InstallStatus::NotFound, false, false);
    }
    let Ok(file) = files::open_random(path) else { return (InstallStatus::Invalid, false, false) };
    if let Ok(Some(archive)) = TarArchive::open(file.clone()) {
        // Nothing else is in one, but for what the program that made it says about it.
        let is_bundle = archive.files().iter().any(|entry| is_cia_name(&entry.name))
            && archive.files().iter().all(|entry| is_cia_name(&entry.name) || entry.name == "metadata");
        let status = if is_bundle { InstallStatus::CannotCheckBundle } else { InstallStatus::Invalid };
        return (status, false, is_bundle);
    }
    let is_compressed = matches!(z3ds_inner_magic(&*file), Ok(Some(_)));
    (check_one(file).err().unwrap_or(InstallStatus::Success), is_compressed, false)
}
fn check_one(file: Arc<dyn RandomRead>) -> Result<(), InstallStatus> {
    let file = open_z3ds(file.clone()).map_err(|_| InstallStatus::Invalid)?.unwrap_or(file);
    let cia = Cia::open(file.clone()).map_err(|_| InstallStatus::Invalid)?;
    if cia.tmd.has_encrypted_content(Some(&cia.layout)) {
        return Err(InstallStatus::Encrypted);
    }
    for (offset, size) in content_ranges(&cia.layout, &cia.tmd) {
        // Dumps of DLC often have a part of it only.
        if size == 0 {
            continue;
        }
        let header = ncch_header(&*file, offset).filter(|header| &header.magic == b"NCCH");
        if header.ok_or(InstallStatus::Invalid)?.is_encrypted() {
            return Err(InstallStatus::Encrypted);
        }
    }
    Ok(())
}
fn ncch_header(file: &dyn RandomRead, offset: u64) -> Option<NcchHeader> {
    let mut header: NcchHeader = bytemuck::Zeroable::zeroed();
    file.read_exact_at(offset, bytemuck::bytes_of_mut(&mut header)).ok()?;
    Some(header)
}

/// For the list of games. Not for a compressed file.
pub fn cia_info(path: &Path) -> KResult<(TitleInfo, Option<Smdh>)> {
    let cia = files::open_random(path).ok().and_then(|file| Cia::open(file).ok());
    let cia = cia.ok_or_else(|| {
        log::error!("{} is no CIA file", path.display());
        ResultCode::UNKNOWN
    })?;
    let info =
        TitleInfo { size: cia.tmd.combined_size(Some(&cia.layout)), ..super::info_of(cia.tmd.title_id, &cia.tmd) };
    Ok((info, cia.smdh))
}
