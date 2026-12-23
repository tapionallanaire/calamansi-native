// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys/ncch_container.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-ncch-container`: NCSD, NCCH and ExeFS container, code patches and external mods, SMDH, NCCH and SelfNCCH archives.
//!
//! NCCH and NCSD: headers, ExeFS sections, extended header, RomFS, and overrides from the mods folder.
//!
//! Titles encrypted with the keys of the console are refused ([`LoadError::Encrypted`]), as in the C++. What the
//! emulator installed encrypted with its own key ([`crate::unique`]) opens like any other file.
//!
//! What replaces parts of a title comes from two places: the mods, which the caller finds with [`ModSources::for_title`],
//! and files beside the title, which [`Ncch`] finds by itself: `<file>.exheader`, `<file>.exefs`, `<file>.exefsdir/` and
//! `<file>.romfs`. A mod goes first.
//!
//! Where this differs from the C++:
//!
//! - An override of the extended header that is too short is left out. The C++ keeps the part of it that it has read, and
//!   the same goes for the header of `<file>.exefs`.
//! - A file that cannot be opened is an error even if there is a file beside it that could replace part of it.

use crate::layered::{RomFsMod, layered};
use crate::patch::{self, PatchError};
use crate::romfs::{self, RomFs};
use crate::unique::{is_unique_crypto, open_unique_crypto};
use crate::{LoadError, LoadResult};
use cal3ds_common::container::{TarArchive, open_z3ds, sub_file};
use cal3ds_common::files::{self, FileLayer, RandomRead, UserDirs, UserPath};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Offsets and sizes are in units of this, except in prototypes.
const MEDIA_UNIT: u64 = 0x200;
const EXHEADER_SIZE: usize = 0x800;

/// The first 0x200 bytes of an NCCH.
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct NcchHeader {
    pub signature: [u8; 0x100],
    pub magic: [u8; 4],
    pub content_size: u32,
    pub partition_id: [u8; 8],
    pub maker_code: [u8; 2],
    pub version: u16,
    pub reserved0: [u8; 4],
    pub program_id: [u8; 8],
    pub reserved1: [u8; 0x10],
    pub logo_hash: [u8; 0x20],
    pub product_code: [u8; 0x10],
    pub exheader_hash: [u8; 0x20],
    pub exheader_size: u32,
    pub reserved2: [u8; 4],
    /// Flag 3 is the second key slot, 4 the platform, 5 the content type, 6 the unit size, 7 crypto.
    pub flags: [u8; 8],
    pub plain_offset: u32,
    pub plain_size: u32,
    pub logo_offset: u32,
    pub logo_size: u32,
    pub exefs_offset: u32,
    pub exefs_size: u32,
    pub exefs_hash_size: u32,
    pub reserved3: [u8; 4],
    pub romfs_offset: u32,
    pub romfs_size: u32,
    pub romfs_hash_size: u32,
    pub reserved4: [u8; 4],
    pub exefs_hash: [u8; 0x20],
    pub romfs_hash: [u8; 0x20],
}
const _: () = assert!(size_of::<NcchHeader>() == 0x200);

impl NcchHeader {
    pub fn program_id(&self) -> u64 {
        u64::from_le_bytes(self.program_id)
    }
    /// Has data but no code, unless it is executable too.
    pub fn is_data(&self) -> bool {
        self.flags[5] & 1 != 0
    }
    pub fn is_executable(&self) -> bool {
        self.flags[5] & 2 != 0
    }
    /// Application, system update, manual, child, trial.
    pub fn content_type(&self) -> u8 {
        self.flags[5] >> 2 & 7
    }
    pub fn is_encrypted(&self) -> bool {
        self.flags[7] & 4 == 0
    }
    /// Of `content_size`. 0 if the header is damaged.
    pub fn content_unit(&self) -> u32 {
        1u32.checked_shl(self.flags[6].into()).map_or(0, |units| units.wrapping_mul(0x200))
    }
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct ExeFsSection {
    name: [u8; 8],
    offset: u32,
    size: u32,
}
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct ExeFsHeader {
    sections: [ExeFsSection; 8],
    reserved: [u8; 0x80],
    hashes: [[u8; 0x20]; 8],
}
const _: () = assert!(size_of::<ExeFsHeader>() == 0x200);

/// What the emulator uses of the extended header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExHeader {
    /// All 0x800 bytes, for `fs:USER` and process creation.
    pub raw: Vec<u8>,
    pub name: String,
    pub compressed_code: bool,
    pub sd_application: bool,
    pub remaster_version: u16,
    /// Address, pages, size of code, read-only data and data.
    pub text: [u32; 3],
    pub rodata: [u32; 3],
    pub data: [u32; 3],
    pub stack_size: u32,
    pub bss_size: u32,
    pub save_data_size: u64,
    pub jump_id: u64,
    pub program_id: u64,
    pub core_version: u32,
    /// L2 cache, 804 MHz.
    pub new_3ds_flags: u8,
    pub new_3ds_mode: u8,
    pub ideal_processor: u8,
    pub system_mode: u8,
    pub priority: u8,
    pub core1_max_cpu: u8,
    pub core1_multi: bool,
    pub ext_save_data_id: u64,
    pub access_info: [u8; 7],
    pub other_attributes: u8,
    pub services: Vec<String>,
    pub resource_limit_category: u8,
    pub kernel_caps: [u32; 28],
}
impl ExHeader {
    /// The extra save data of the title. [`LoadError::NotUsed`] if there is none that it could be.
    pub fn ext_data_id(&self) -> LoadResult<u64> {
        if self.other_attributes >> 1 == 0 {
            return Ok(self.ext_save_data_id);
        }
        // With extended access there are up to six ids of 20 bits. The best guess is that the first is the main save.
        let ids = [0x240, 0x230].map(|at| u64_at(&self.raw, at));
        let ids = ids.into_iter().flat_map(|ids| [40, 20, 0].map(|shift| ids >> shift & 0xF_FFFF));
        ids.into_iter().find(|id| *id != 0).ok_or(LoadError::NotUsed)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodePatchInfo {
    pub applied: bool,
    pub used_bps: bool,
    pub ips_ranges: Vec<(u32, u32)>,
    pub names: Vec<String>,
    /// About mods that were left out. For the user: `BundledMods::add_notice`.
    pub notices: Vec<String>,
}

/// Finds the NCCH or NCSD in a file: the file itself, or what is in a bundle, compressed or encrypted with the key of this
/// console, in any order.
pub fn open_container(file: Arc<dyn RandomRead>) -> LoadResult<Arc<dyn RandomRead>> {
    let is_container = |file: &dyn RandomRead| {
        let mut magic = [0; 4];
        file.read_exact_at(0x100, &mut magic).is_ok() && matches!(&magic, b"NCSD" | b"NCCH")
    };
    let mut file = file;
    if is_container(&*file) {
        return Ok(file);
    }
    if let Ok(Some(tar)) = TarArchive::open(file.clone()) {
        let extensions = [".cci", ".zcci", ".3ds", ".cxi", ".zcxi", ".app"];
        let title = tar.files().iter().find(|entry| extensions.iter().any(|extension| entry.name.ends_with(extension)));
        if let Some(entry) = title {
            file = tar.open_file(&entry.name).map_err(failed)?;
        }
    }
    while !is_container(&*file) {
        file = if is_unique_crypto(&*file) {
            open_unique_crypto(file).map_err(failed)?
        } else {
            open_z3ds(file).map_err(failed)?.ok_or(LoadError::Error)?
        };
    }
    Ok(file)
}

/// An NCCH of which only the header was read. Enough to say what a title is, also of an encrypted one.
pub struct Partition {
    pub header: NcchHeader,
    /// Place in the NCSD, 0 without one.
    pub offset: u64,
    pub is_ncsd: bool,
    /// The NCCH alone.
    pub file: Arc<dyn RandomRead>,
}
impl Partition {
    /// `index` counts the partitions of an NCSD: 0 the title, 1 its manual, 2 the child for download play, 6 and 7 updates of
    /// the console. A file that is no NCSD has only one, whatever `index` says.
    pub fn open(file: Arc<dyn RandomRead>, index: u32) -> LoadResult<Self> {
        let mut file = open_container(file)?;
        let mut header: NcchHeader = read_pod(&*file, 0)?;
        let (mut offset, is_ncsd) = (0, &header.magic == b"NCSD");
        if is_ncsd {
            // The C++ ends the program at an index above 7, which a game may ask for.
            let entry = usize::try_from(index).ok().filter(|index| *index < 8).ok_or(LoadError::Error)?;
            let [start, size]: [u32; 2] = read_pod(&*file, 0x120 + entry as u64 * 8)?;
            offset = u64::from(start) * MEDIA_UNIT;
            file = sub_file(file, offset, u64::from(size) * MEDIA_UNIT).map_err(failed)?;
            header = read_pod(&*file, 0)?;
        }
        if &header.magic != b"NCCH" {
            return Err(LoadError::InvalidFormat);
        }
        Ok(Self { header, offset, is_ncsd, file })
    }
}

pub struct Ncch {
    pub header: NcchHeader,
    pub exheader: Option<ExHeader>,
    /// It is not the one of the title.
    pub exheader_overridden: bool,
    /// Partition in the file.
    pub offset: u64,
    pub is_ncsd: bool,
    /// Where files beside the title are looked for. Nowhere if it is empty.
    pub path: PathBuf,
    file: Arc<dyn RandomRead>,
    exefs: Option<(Arc<dyn RandomRead>, ExeFsHeader)>,
    /// Counts in bytes instead of media units, and has another ExeFS.
    is_prototype: bool,
}

impl Ncch {
    /// Opens a file, unpacks Z3DS and bundles, and finds the partition of an NCSD.
    pub fn open(path: &Path, partition: u32) -> LoadResult<Self> {
        let file = files::open_random(path).map_err(|error| {
            log::warn!("could not open {}: {error}", path.display());
            LoadError::Error
        })?;
        Self::from_file(file, path.to_owned(), partition)
    }
    pub fn from_file(file: Arc<dyn RandomRead>, path: PathBuf, partition: u32) -> LoadResult<Self> {
        let Partition { header, offset, is_ncsd, file } = Partition::open(file, partition)?;
        log::debug!("NCCH {} of {:?}", path.display(), file.layers());
        if header.is_encrypted() {
            return Err(LoadError::Encrypted);
        }
        let is_prototype = u64::from(header.content_size) == file.len();
        let mut ncch = Self {
            header,
            exheader: None,
            exheader_overridden: false,
            offset,
            is_ncsd,
            path,
            file,
            exefs: None,
            is_prototype,
        };

        // System archives and DLC have none. Prototypes do not say how large theirs is.
        if header.exheader_size != 0 || is_prototype {
            let raw: [u8; EXHEADER_SIZE] = read_pod(&*ncch.file, size_of::<NcchHeader>() as u64)?;
            ncch.set_exheader(&raw)?;
            if let Some(path) = ncch.beside(".exheader") {
                ncch.override_exheader(&path);
            }
        }
        let mut tainted = ncch.exheader_overridden;
        // DLC can have one without an extended header.
        if header.exefs_size != 0 {
            let exefs = ncch.part(header.exefs_offset, header.exefs_size)?;
            let header = read_pod(&*exefs, 0)?;
            ncch.exefs = Some((exefs, header));
        }
        if let Some(path) = ncch.beside(".exefs").filter(|path| files::exists(path)) {
            if let Ok(exefs) = files::open_random(&path)
                && let Ok(header) = read_pod(&*exefs, 0)
            {
                log::debug!("the ExeFS is taken from {}", path.display());
                ncch.exefs = Some((exefs, header));
                tainted = true;
            }
        } else if ncch.beside(".exefsdir").is_some_and(|path| files::is_dir(&path)) {
            tainted = true;
        }
        tainted |= ncch.beside(".romfs").is_some_and(|path| files::exists(&path));
        if tainted {
            log::warn!("{} has parts that were replaced, so it may not work as expected", ncch.path.display());
        }
        if !(ncch.exefs.is_some() || ncch.has_romfs() || tainted) {
            return Err(LoadError::Error);
        }
        Ok(ncch)
    }

    /// The mods for this title, and takes the extended header from them if one has it. `external` is the setting
    /// `external_mods`.
    pub fn find_mods(&mut self, dirs: &UserDirs, external: &str) -> ModSources {
        let mods = ModSources::for_title(dirs, self.program_id(), external);
        self.use_exheader(&mods);
        mods
    }
    /// Only if the title has an extended header itself.
    pub fn use_exheader(&mut self, mods: &ModSources) {
        if let (Some(_), Some(path)) = (&self.exheader, &mods.exheader) {
            self.override_exheader(path);
        }
    }

    pub fn program_id(&self) -> u64 {
        self.header.program_id()
    }
    /// The extra save data of the title. [`LoadError::NotUsed`] if there is none that it could be.
    pub fn ext_data_id(&self) -> LoadResult<u64> {
        self.exheader.as_ref().ok_or(LoadError::NotUsed)?.ext_data_id()
    }

    /// `.code`, `icon`, `banner` or `logo`, unpacked. [`LoadError::NotUsed`] if the title does not have it.
    pub fn exefs_section(&self, name: &str) -> LoadResult<Vec<u8>> {
        self.exefs_section_with(name, None)
    }
    /// The same with what mods replace. For `.code` these are whole files; [`patch_code`](Self::patch_code) has the patches.
    pub fn exefs_section_with(&self, name: &str, mods: Option<&ModSources>) -> LoadResult<Vec<u8>> {
        if name == ".code" && self.is_prototype {
            let mut code = Vec::new();
            for part in [".text", ".ro", ".rw"] {
                code.extend(self.exefs_section_with(part, mods)?);
            }
            return Ok(code);
        }
        let replacement = match name {
            ".code" => Some("code.bin"),
            "icon" => Some("icon.bin"),
            "banner" => Some("banner.bnr"),
            "logo" => Some("logo.bcma.lz"),
            _ => None,
        };
        if let Some(replacement) = replacement {
            let beside = self.beside(".exefsdir");
            let folders = mods.into_iter().flat_map(|mods| &mods.exefs).chain(&beside);
            for path in folders.map(|folder| folder.join(replacement)) {
                if let Ok(data) = files::read(&path) {
                    log::warn!("{} replaces {name}", path.display());
                    return Ok(data);
                }
            }
        }
        let Some((exefs, header)) = &self.exefs else {
            return Err(if replacement.is_some() { LoadError::NotUsed } else { LoadError::Error });
        };

        // Since firmware 5.0.0-11 the logo is between the access descriptor and the plain region.
        if name == "logo" {
            if self.header.logo_offset != 0 && self.header.logo_size != 0 {
                return read_vec(&*self.part(self.header.logo_offset, self.header.logo_size)?, 0, None);
            }
            log::info!("looking for the logo in the ExeFS");
        }

        let name_of = |section: &ExeFsSection| {
            let len = section.name.iter().position(|&byte| byte == 0).unwrap_or(8);
            section.name[..len] == *name.as_bytes()
        };
        let section = header.sections.iter().find(|section| name_of(section)).ok_or(LoadError::NotUsed)?;
        let (offset, size) = (u64::from(section.offset), u64::from(section.size));
        log::debug!("{name} is at {offset:#x} of the ExeFS, {size:#x} bytes");
        let data = if self.is_prototype {
            read_vec(&**exefs, offset, Some(size.next_multiple_of(0x10)))?
        } else {
            read_vec(&**exefs, offset + size_of::<ExeFsHeader>() as u64, Some(size))?
        };
        if name == ".code" && self.exheader.as_ref().is_some_and(|exheader| exheader.compressed_code) {
            return decompress_code(&data);
        }
        Ok(data)
    }
    pub fn has_exefs(&self) -> bool {
        self.exefs.is_some()
    }

    /// The RomFS, below `mods` if there are any. [`LoadError::NotUsed`] if the title has none.
    ///
    /// A whole image from a mod or beside the title takes its place, and then no files of mods are put over it.
    pub fn romfs(&self, mods: Option<&ModSources>) -> LoadResult<Arc<dyn RomFs>> {
        self.romfs_with(mods, true)
    }
    fn romfs_with(&self, mods: Option<&ModSources>, layers: bool) -> LoadResult<Arc<dyn RomFs>> {
        let beside = self.beside(".romfs");
        for path in mods.into_iter().flat_map(|mods| &mods.romfs_images).chain(&beside) {
            if let Ok(file) = files::open_random(path) {
                log::warn!("{} replaces the RomFS; files of mods are not put over it", path.display());
                return Ok(romfs::from_file(file));
            }
        }
        if !self.has_romfs() {
            log::debug!("a RomFS is wanted of an NCCH that has none");
            return Err(LoadError::NotUsed);
        }
        // Behind the header of the hash tree, whose level 3 comes first.
        const START: u64 = 0x1000;
        let region = self.part(self.header.romfs_offset, self.header.romfs_size)?;
        let size = region.len().checked_sub(START).ok_or(LoadError::Error)?;
        let base = romfs::from_file(sub_file(region, START, size).map_err(failed)?);
        Ok(match mods {
            Some(mods) if layers && !self.is_prototype => layered(base, &mods.romfs),
            _ => base,
        })
    }
    pub fn has_romfs(&self) -> bool {
        self.header.romfs_offset != 0 && self.header.romfs_size != 0
    }
    /// Unpacks the RomFS to a folder, without files of mods but with a whole image that replaces it. Not of a title that
    /// was installed encrypted, which are those from the eShop.
    pub fn dump_romfs(&self, to: &Path, mods: Option<&ModSources>) -> LoadResult {
        if self.file.layers().contains(&FileLayer::Crypto) {
            log::error!("{}: the RomFS of eShop titles cannot be dumped", self.path.display());
            return Err(LoadError::Encrypted);
        }
        let romfs = self.romfs_with(mods, false)?;
        romfs::dump(romfs, to).map_err(|error| {
            log::error!("could not dump the RomFS: {error}");
            LoadError::Error
        })
    }

    /// The code patches of the mods folder, in order. One that writes where an earlier one did ([`patch::ips_ranges`])
    /// is left out with a notice, before it changes anything, and so is a BPS patch behind any other: it is made for one
    /// version of the whole code.
    ///
    /// `code` must have its final size, with `.bss`: patches reach into it. After an error it may be patched in part.
    ///
    /// [`patch::ips_ranges`]: crate::patch::ips_ranges
    pub fn patch_code(&self, code: &mut Vec<u8>, mods: &ModSources) -> LoadResult<CodePatchInfo> {
        let mut info = CodePatchInfo::default();
        // Beside the title is the last place of the loose patches, of which only one is used.
        let beside = || {
            let path = self.beside(".exefsdir").and_then(|folder| first_patch(&[folder]))?;
            Some(("exefsdir".to_owned(), path))
        };
        let loose = mods.loose_code.clone().or_else(beside);
        for (name, path) in mods.code.iter().chain(&loose) {
            if !files::exists(path) {
                continue;
            }
            let data = files::read(path).map_err(|error| {
                log::error!("could not read {}: {error}", path.display());
                LoadError::Patches
            })?;
            let mut skip = |why: &str| {
                log::warn!("{} is not used: {why}", path.display());
                info.notices.push(format!("External mod {name} was skipped because {why}."));
            };
            if path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("bps")) {
                if info.applied {
                    skip("another code patch is already active");
                    continue;
                }
                patch::bps(&data, code).map_err(|error| {
                    log::error!("{}: {error:?}", path.display());
                    match error {
                        PatchError::Damaged => LoadError::Patches,
                        PatchError::WrongSource => LoadError::PatchesInvalidTitle,
                    }
                })?;
                info.used_bps = true;
            } else {
                let ranges = patch::ips_ranges(&data);
                if ranges_overlap(&info.ips_ranges, &ranges) {
                    skip("it patches the same code as another mod");
                    continue;
                }
                info.ips_ranges.extend(patch::apply_ips(&data, code).ok_or(LoadError::Patches)?);
            }
            log::info!("the code was patched with {}", path.display());
            info.applied = true;
            info.names.push(name.clone());
        }
        Ok(info)
    }

    pub fn is_compressed_file(&self) -> bool {
        self.file.layers().contains(&FileLayer::Z3ds)
    }
    /// It came with its update or DLC in one file.
    pub fn is_bundle(&self) -> bool {
        self.file.layers().contains(&FileLayer::Tar)
    }

    fn beside(&self, suffix: &str) -> Option<PathBuf> {
        let mut path = self.path.clone().into_os_string();
        if path.is_empty() {
            return None;
        }
        path.push(suffix);
        Some(path.into())
    }
    /// A part whose place is in the header.
    fn part(&self, offset: u32, size: u32) -> LoadResult<Arc<dyn RandomRead>> {
        let unit = if self.is_prototype { 1 } else { MEDIA_UNIT };
        sub_file(self.file.clone(), u64::from(offset) * unit, u64::from(size) * unit).map_err(failed)
    }
    fn override_exheader(&mut self, path: &Path) {
        let Ok(file) = files::open_random(path) else { return };
        let Ok(raw) = read_pod::<[u8; EXHEADER_SIZE]>(&*file, 0) else { return };
        log::info!("the extended header is taken from {}", path.display());
        if self.set_exheader(&raw).is_ok() {
            self.exheader_overridden = true;
            if self.exheader.as_ref().is_some_and(|exheader| exheader.jump_id != exheader.program_id) {
                log::warn!("its jump id is not its program id, so it may be encrypted");
            }
        }
    }
    fn set_exheader(&mut self, raw: &[u8]) -> LoadResult {
        let mut raw = raw.to_vec();
        if self.is_prototype {
            raw[PRIORITY] = 0x30;
            raw[RESOURCE_LIMIT_CATEGORY] = 0;
        }
        self.exheader = Some(parse_exheader(&raw)?);
        Ok(())
    }
}

/// What changes a title. Each list is searched when it is used, so files may come and go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModSources {
    /// First to last; the last wins.
    pub romfs: Vec<RomFsMod>,
    /// Whole images. The first that exists is used, and then none of `romfs`.
    pub romfs_images: Vec<PathBuf>,
    /// `code.ips` or `code.bps` of each managed mod, with its name for the log, first to last.
    pub code: Vec<(String, PathBuf)>,
    /// The patch that belongs to no managed mod. It comes last.
    pub loose_code: Option<(String, PathBuf)>,
    /// Folders for `code.bin`, `icon.bin`, `banner.bnr` and `logo.bcma.lz`. The first that has the file is used.
    pub exefs: Vec<PathBuf>,
    pub exheader: Option<PathBuf>,
}
impl ModSources {
    /// What the user has for a title: the managed mods that are on, `load/mods/<title>`, and the patches of Luma on the SD
    /// card. An update has the mods of its title.
    ///
    /// `external` is the setting `external_mods`: ids joined by `+`, in the order of their layers.
    pub fn for_title(dirs: &UserDirs, program_id: u64, external: &str) -> Self {
        let loose = dirs.path(UserPath::LoadDir).join("mods").join(format!("{:016X}", mod_id(program_id)));
        let managed: Vec<(&str, PathBuf)> = external
            .split('+')
            .filter(|id| !id.is_empty() && !id.contains(['/', '\\']) && !id.contains(".."))
            .map(|id| (id, loose.join("external").join(id)))
            .filter(|(_, folder)| files::exists(folder))
            .collect();

        let mut mods = Self::default();
        let romfs_of = |folder: &Path| RomFsMod { files: folder.join("romfs"), patches: folder.join("romfs_ext") };
        mods.romfs.push(romfs_of(&loose));
        for (id, folder) in &managed {
            mods.romfs.push(romfs_of(folder));
            mods.romfs_images.push(folder.join("romfs.bin"));
            let places = [folder.join("exefs"), folder.clone()];
            mods.code.extend(first_patch(&places).map(|path| ((*id).to_owned(), path)));
            mods.exefs.extend(places);
        }
        let places = [loose.join("exefs"), loose.clone()];
        mods.loose_code = first_patch(&places).map(|path| ("load/mods".to_owned(), path)).or_else(|| {
            const SYSTEM_MODULE: u32 = 0x0004_0130;
            let luma = dirs.path(UserPath::Sdmc).join("luma");
            let path = if (program_id >> 32) as u32 & SYSTEM_MODULE == SYSTEM_MODULE {
                luma.join("sysmodules").join(format!("{program_id:016X}.ips"))
            } else {
                luma.join("titles").join(format!("{program_id:016X}")).join("code.ips")
            };
            files::exists(&path).then(|| ("luma".to_owned(), path))
        });
        mods.exefs.extend(places);

        let mut exheaders =
            managed.iter().map(|(_, folder)| folder).chain([&loose]).map(|path| path.join("exheader.bin"));
        mods.exheader = exheaders.find(|path| files::size(path).is_ok_and(|size| size >= EXHEADER_SIZE as u64));
        mods
    }
}

/// `GetModId`: the title whose folder has the mods. An update uses those of its title.
pub fn mod_id(program_id: u64) -> u64 {
    const UPDATE: u64 = 0xE_0000_0000;
    if program_id & 0xFF_0000_0000 == UPDATE { program_id & !UPDATE } else { program_id }
}

/// `code.ips` before `code.bps`, and one folder after the other.
fn first_patch(folders: &[PathBuf]) -> Option<PathBuf> {
    let files = folders.iter().flat_map(|folder| ["code.ips", "code.bps"].map(|name| folder.join(name)));
    files.into_iter().find(|path| files::exists(path))
}

/// Whether two patches write the same bytes. For the patches that come with the app too.
pub fn ranges_overlap(a: &[(u32, u32)], b: &[(u32, u32)]) -> bool {
    a.iter().any(|&(a, a_len)| b.iter().any(|&(b, b_len)| a < b + b_len && b < a + a_len))
}

const PRIORITY: usize = 0x20F;
const RESOURCE_LIMIT_CATEGORY: usize = 0x36F;

pub fn parse_exheader(data: &[u8]) -> Result<ExHeader, LoadError> {
    let raw = data.get(..EXHEADER_SIZE).ok_or(LoadError::InvalidFormat)?;
    let word = |at: usize| u32::from_le_bytes(*raw[at..].first_chunk().unwrap());
    let segment = |at: usize| [word(at), word(at + 4), word(at + 8)];
    let text = |bytes: &[u8]| {
        let len = bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..len]).into_owned()
    };
    // 32 names, and two more since firmware 9.3.
    let services =
        raw[0x250..0x360].as_chunks::<8>().0.iter().map(|name| text(name)).filter(|name| !name.is_empty()).collect();
    let header = ExHeader {
        name: text(&raw[..8]),
        compressed_code: raw[0x0D] & 1 != 0,
        sd_application: raw[0x0D] & 2 != 0,
        remaster_version: u16::from_le_bytes([raw[0x0E], raw[0x0F]]),
        text: segment(0x10),
        stack_size: word(0x1C),
        rodata: segment(0x20),
        data: segment(0x30),
        bss_size: word(0x3C),
        save_data_size: u64_at(raw, 0x1C0),
        jump_id: u64_at(raw, 0x1C8),
        program_id: u64_at(raw, 0x200),
        core_version: word(0x208),
        new_3ds_flags: raw[0x20C],
        new_3ds_mode: raw[0x20D],
        ideal_processor: raw[0x20E] & 3,
        system_mode: raw[0x20E] >> 4,
        priority: raw[PRIORITY],
        core1_max_cpu: raw[0x210] & 0x7F,
        core1_multi: raw[0x210] & 0x80 != 0,
        ext_save_data_id: u64_at(raw, 0x230),
        access_info: *raw[0x248..].first_chunk().unwrap(),
        other_attributes: raw[0x24F],
        services,
        resource_limit_category: raw[RESOURCE_LIMIT_CATEGORY],
        kernel_caps: std::array::from_fn(|i| word(0x370 + i * 4)),
        raw: raw.to_vec(),
    };
    log::debug!(
        "{} {:016X}: code at {:#x}, {:#x} bytes, compressed: {}; stack {:#x}, bss {:#x}; core version {}, priority {:#x}, \
         resource limit {}, system mode {}",
        header.name,
        header.program_id,
        header.text[0],
        header.text[2],
        header.compressed_code,
        header.stack_size,
        header.bss_size,
        header.core_version,
        header.priority,
        header.resource_limit_category,
        header.system_mode
    );
    Ok(header)
}

/// More than any console has memory for. A damaged file may ask for 4 GiB.
const MAX_CODE: usize = 0x1000_0000;

/// The LZ of `.code` (backwards). What is not compressed is at the start and stays there.
pub fn decompress_code(data: &[u8]) -> LoadResult<Vec<u8>> {
    let footer: [u8; 8] = *data.last_chunk().ok_or(LoadError::InvalidFormat)?;
    let [places, grows]: [u32; 2] = bytemuck::cast(footer);
    // From the end of `data`: where the compressed part starts, and where it ends.
    let (top, bottom, grows) = (places as usize >> 24, places as usize & 0xFF_FFFF, grows as usize);
    let end = data.len().checked_sub(bottom).ok_or(LoadError::InvalidFormat)?;
    let mut at = data.len().checked_sub(top).ok_or(LoadError::InvalidFormat)?;
    let size = data.len() + grows;
    if size > MAX_CODE {
        return Err(LoadError::InvalidFormat);
    }

    let mut out = vec![0; size];
    out[..data.len()].copy_from_slice(data);
    let mut to = size;
    while at > end {
        at -= 1;
        let control = data[at];
        for bit in (0..8).rev() {
            if at <= end || to == 0 {
                break;
            }
            if control >> bit & 1 == 0 {
                at -= 1;
                to -= 1;
                out[to] = data[at];
                continue;
            }
            at = at.checked_sub(2).ok_or(LoadError::InvalidFormat)?;
            let pair = usize::from(u16::from_le_bytes([data[at], data[at + 1]]));
            let (len, distance) = ((pair >> 12) + 3, (pair & 0xFFF) + 3);
            // Byte by byte: it may repeat what it has just written.
            if to < len || to + distance > size {
                return Err(LoadError::InvalidFormat);
            }
            for _ in 0..len {
                to -= 1;
                out[to] = out[to + distance];
            }
        }
    }
    Ok(out)
}

fn failed(error: std::io::Error) -> LoadError {
    log::error!("could not read a title: {error}");
    LoadError::Error
}
fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(*data[at..].first_chunk().unwrap())
}
fn read_pod<T: bytemuck::Pod>(file: &dyn RandomRead, offset: u64) -> LoadResult<T> {
    let mut value = T::zeroed();
    file.read_exact_at(offset, bytemuck::bytes_of_mut(&mut value)).map_err(|_| LoadError::Error)?;
    Ok(value)
}
/// To the end without a length. The size comes from the file, so it is checked before there is room for it.
fn read_vec(file: &dyn RandomRead, offset: u64, len: Option<u64>) -> LoadResult<Vec<u8>> {
    let rest = file.len().checked_sub(offset).ok_or(LoadError::Error)?;
    let len = len.unwrap_or(rest);
    if len > rest {
        return Err(LoadError::Error);
    }
    let mut data = vec![0; usize::try_from(len).map_err(|_| LoadError::MemoryAllocationFailed)?];
    file.read_exact_at(offset, &mut data).map_err(|_| LoadError::Error)?;
    Ok(data)
}

#[cfg(test)]
pub(crate) mod tests;
