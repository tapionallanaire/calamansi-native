// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/loader/loader.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-app-loaders`: Application loaders: identification and bundles, NCCH, 3DSX, ELF.
//!
//! Finds the loader for a file. Also the bundle format: a title with its update and DLC in one file.

use cal3ds_api::KRef;
use cal3ds_common::container::{Z3dsMetadata, Z3dsWriter, create_tar, z3ds_inner_magic};
use cal3ds_common::files::{self, FileLayer, RandomRead, UserDirs};
use cal3ds_fs::ncch::{Ncch, Partition, open_container};
use cal3ds_fs::smdh::Smdh;
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_hle::am_install::{InstallStatus, TitleInfo, check_cia, cia_info};
use cal3ds_hle::fs::{Fs, ProgramInfo};
use cal3ds_hle::loader_api::{AppLoader, FileInfo, FileType, Loaders};
use cal3ds_kernel::Machine;
use cal3ds_kernel::objects::LimitCategory;
use cal3ds_kernel::process::{CodeSet, MemoryMode, Process};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::loader_artic::Setup;
use crate::loader_ncch::NcchLoader;
use crate::{loader_3dsx, loader_artic, loader_elf};

#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;

/// The most memory that a program image may take: more than any console has. A damaged header can ask for 4 GiB.
pub(crate) const MAX_IMAGE: usize = 0x1000_0000;

/// By content. Compressed files count as what is in them.
pub fn identify(file: &Arc<dyn RandomRead>) -> FileType {
    let mut magic = [0; 4];
    let has_magic = file.read_exact_at(0, &mut magic).is_ok();
    if has_magic && (&magic == b"3DSX" || matches!(z3ds_inner_magic(&**file), Ok(Some([b'3', b'D', b'S', b'X'])))) {
        return FileType::Threedsx;
    }
    if has_magic && &magic == b"\x7FELF" {
        return FileType::Elf;
    }
    let container = open_container(file.clone());
    match container.is_ok_and(|container| container.read_exact_at(0x100, &mut magic).is_ok()) {
        true if &magic == b"NCSD" => FileType::Cci,
        true if &magic == b"NCCH" => FileType::Cxi,
        _ => FileType::Unknown,
    }
}
/// With or without the dot.
pub fn guess_from_extension(extension: &str) -> FileType {
    match extension.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "elf" | "axf" => FileType::Elf,
        "cci" | "zcci" | "bcci" | "3ds" => FileType::Cci,
        "cxi" | "app" | "zcxi" | "bcxi" => FileType::Cxi,
        "3dsx" | "z3dsx" => FileType::Threedsx,
        "cia" | "zcia" | "bcia" => FileType::Cia,
        _ => FileType::Unknown,
    }
}
/// `GetFileTypeString`: for the user.
pub fn type_name(kind: FileType, compressed: bool, bundled: bool) -> &'static str {
    let one_of = |names: [&'static str; 3]| names[if bundled { 2 } else { usize::from(compressed) }];
    match kind {
        FileType::Cci => one_of(["NCSD", "NCSD (Z)", "NCSD (B)"]),
        FileType::Cxi => one_of(["NCCH", "NCCH (Z)", "NCCH (B)"]),
        FileType::Cia => one_of(["CIA", "CIA (Z)", "CIA (B)"]),
        FileType::Elf => "ELF",
        FileType::Threedsx if compressed => "3DSX (Z)",
        FileType::Threedsx => "3DSX",
        FileType::Artic => "ARTIC",
        FileType::Unknown => "unknown",
    }
}

/// What the file is, by its content, or else by its name.
fn file_type(path: &Path) -> LoadResult<FileType> {
    let file = files::open_random(path).map_err(|error| {
        log::error!("Failed to load file {}: {error}", path.display());
        LoadError::Error
    })?;
    let text = path.to_string_lossy();
    let (found, named) = (identify(&file), guess_from_extension(files::extension(files::file_name(&text))));
    // The type of a CIA cannot be told from its content.
    if found != named && !(found == FileType::Unknown && named == FileType::Cia) {
        log::warn!("File {text} has a different type than its extension.");
    }
    Ok(if found == FileType::Unknown { named } else { found })
}

/// `articbase://` and the two setup titles, with what follows.
fn artic_address(path: &Path) -> Option<(Setup, &str)> {
    let schemes = [("articbase://", Setup::None), ("articinio://", Setup::Old3ds), ("articinin://", Setup::New3ds)];
    let path = path.to_str()?;
    schemes.into_iter().find_map(|(scheme, setup)| Some((setup, path.strip_prefix(scheme)?)))
}

/// [`LoadError::InvalidFormat`] for a file that no loader takes. A CIA is one of them: it has to be installed.
///
/// The loader does not know the settings before it loads. To start a title there is [`open_with`].
pub fn open(path: &Path, dirs: &UserDirs) -> LoadResult<Box<dyn AppLoader>> {
    open_with(path, dirs, "", None)
}
/// For the title that a session starts: what is asked of the loader before `load` depends on these.
///
/// `external_mods` is the setting of that name: such a mod can bring an extended header with another memory mode.
/// `memory_mode` stands in place of the one in the header (`SetKernelMemoryModeOverride`), for a plugin that wants more
/// memory.
pub fn open_with(
    path: &Path,
    dirs: &UserDirs,
    external_mods: &str,
    memory_mode: Option<MemoryMode>,
) -> LoadResult<Box<dyn AppLoader>> {
    if let Some((setup, address)) = artic_address(path) {
        // The client reads the port, 5543 without one.
        return loader_artic::open(address, setup, dirs);
    }
    let kind = file_type(path)?;
    log::debug!("Loading file {} as {}...", path.display(), type_name(kind, false, false));
    match kind {
        FileType::Threedsx => loader_3dsx::open_with(path, memory_mode),
        FileType::Elf => loader_elf::open_with(path, memory_mode),
        FileType::Cxi | FileType::Cci => {
            Ok(Box::new(NcchLoader::open(path, dirs, external_mods)?.with_memory_mode(memory_mode)))
        }
        FileType::Cia | FileType::Artic | FileType::Unknown => Err(LoadError::InvalidFormat),
    }
}
/// For `Machine::ext`.
pub const LOADERS: Loaders =
    Loaders { open: |path, dirs, settings| open_with(path, dirs, &settings.external_mods, None) };

/// An error if the file is nothing that the tools take.
pub fn file_info(path: &Path) -> LoadResult<FileInfo> {
    const FRAME_SIZE: usize = Z3dsWriter::<io::Empty>::DEFAULT_FRAME_SIZE;
    let mut info = FileInfo {
        kind: FileType::Unknown,
        can_compress: false,
        can_bundle: false,
        compressed: false,
        bundled: false,
        underlying_magic: [0; 4],
        compressed_extension: "",
        bundle_extension: "",
        plain_extension: "",
        metadata: Vec::new(),
        frame_size: FRAME_SIZE,
    };
    if artic_address(path).is_some() {
        info.kind = FileType::Artic;
        return Ok(info);
    }
    info.kind = file_type(path)?;
    let open = || files::open_random(path).map_err(|_| LoadError::Error);
    match info.kind {
        FileType::Elf => {}
        FileType::Threedsx => {
            info.can_compress = true;
            info.compressed = matches!(z3ds_inner_magic(&*open()?), Ok(Some(_)));
            info.underlying_magic = *b"3DSX";
            (info.compressed_extension, info.plain_extension) = ("z3dsx", "3dsx");
        }
        FileType::Cxi | FileType::Cci => {
            // One that is named so, but is something else, cannot be used for anything.
            // Nor can an encrypted one: it does not get smaller, and does not run from a bundle.
            let title = Partition::open(open()?, 0).ok().filter(|title| !title.header.is_encrypted());
            let Some(title) = title else { return Ok(info) };
            let layers = title.file.layers();
            info.bundled = layers.contains(&FileLayer::Tar);
            info.compressed = layers.contains(&FileLayer::Z3ds);
            info.can_compress = !info.bundled;
            info.can_bundle = true;
            info.underlying_magic = if title.is_ncsd { *b"NCSD" } else { *b"NCCH" };
            (info.compressed_extension, info.bundle_extension, info.plain_extension) =
                if title.is_ncsd { ("zcci", "bcci", "cci") } else { ("zcxi", "bcxi", "cxi") };
            let header = &title.header;
            let title_info = TitleInfo {
                title_id: header.program_id(),
                version: header.version,
                size: u64::from(header.content_size) * u64::from(header.content_unit()),
                ..TitleInfo::default()
            };
            info.metadata.push(("titleinfo".into(), bytemuck::bytes_of(&title_info).into()));
        }
        FileType::Cia | FileType::Artic | FileType::Unknown => {
            let (status, compressed, bundled) = check_cia(path);
            if !matches!(status, InstallStatus::Success | InstallStatus::CannotCheckBundle) {
                return Err(LoadError::InvalidFormat);
            }
            info.kind = FileType::Cia;
            (info.compressed, info.bundled) = (compressed, bundled);
            info.can_compress = !bundled;
            info.can_bundle = true;
            info.underlying_magic = *b"CIA\0";
            (info.compressed_extension, info.bundle_extension, info.plain_extension) = ("zcia", "bcia", "cia");
            info.frame_size = Z3dsWriter::<io::Empty>::CIA_FRAME_SIZE;
            if !bundled && let Ok((title_info, smdh)) = cia_info(path) {
                info.metadata.push(("titleinfo".into(), bytemuck::bytes_of(&title_info).into()));
                info.metadata.extend(smdh.map(|smdh| ("smdh".into(), smdh.raw().into())));
            }
        }
    }
    Ok(info)
}

/// The most bytes of a name in a tar archive, without the 0 at its end.
const MAX_TAR_NAME: usize = 99;
/// Room for ` (99)`.
const UNIQUE_SUFFIX_SIZE: usize = 5;

/// Progress gets done and total bytes, and returns `false` to stop.
pub fn create_bundle(
    out: &Path,
    main: &Path,
    others: &[PathBuf],
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> LoadResult<()> {
    let mut contents: Vec<(PathBuf, String)> = Vec::new();
    let mut metadata = Z3dsMetadata::default();
    for path in std::iter::once(main).chain(others.iter().map(PathBuf::as_path)) {
        let info = file_info(path)?;
        if !info.can_bundle || info.bundled {
            return Err(LoadError::InvalidFormat);
        }
        let taken = |name: &str| contents.iter().any(|(_, other)| other == name);
        let name = name_in_bundle(path, &info, taken);
        if contents.is_empty() {
            // The icon is not needed there.
            info.metadata.iter().filter(|(key, _)| key != "smdh").for_each(|(key, value)| metadata.add(key, value));
            metadata.add("mainfile", &name);
        }
        contents.push((path.to_owned(), name));
    }
    create_tar(out, &contents, metadata, progress).map_err(|error| {
        log::error!("Could not make the bundle {}: {error}", out.display());
        LoadError::Error
    })
}
/// `<title id> - <title>.<extension>`: the end says what the file is, so the title is what gets cut.
fn name_in_bundle(path: &Path, info: &FileInfo, taken: impl Fn(&str) -> bool) -> String {
    let value = |key: &str| info.metadata.iter().find(|(name, _)| name == key).map(|(_, value)| &value[..]);
    let title_id = value("titleinfo").map_or(0, |info| bytemuck::pod_read_unaligned::<TitleInfo>(info).title_id);
    let smdh = match value("smdh") {
        Some(smdh) => Smdh::new(smdh),
        None => Ncch::open(path, 0).and_then(|ncch| ncch.exefs_section("icon")).ok().and_then(|icon| Smdh::new(&icon)),
    };
    let extension = if info.compressed { info.compressed_extension } else { info.plain_extension };

    let mut name = format!("{title_id:016X}");
    if let Some(smdh) = smdh {
        const ENGLISH: u8 = 1;
        let mut title =
            smdh.short_title(ENGLISH).replace(|c: char| c.is_ascii_control() || "/\\:*?\"<>|".contains(c), "_");
        let mut room = MAX_TAR_NAME - (name.len() + " - .".len() + extension.len() + UNIQUE_SUFFIX_SIZE);
        if title.len() > room {
            while !title.is_char_boundary(room) {
                room -= 1;
            }
            title.truncate(room);
        }
        if !title.is_empty() {
            name = format!("{name} - {title}");
        }
    }
    let numbered = (1..).map(|i| format!("{name} ({i}).{extension}"));
    std::iter::once(format!("{name}.{extension}")).chain(numbered).find(|name| !taken(name)).unwrap()
}

/// A program without an extended header: a 3DSX, which `fs` is to know by its path, or an ELF.
pub(crate) fn start_homebrew(m: &mut Machine, code: CodeSet, path: Option<&Path>) -> LoadResult<KRef> {
    const PRIORITY: i32 = 48;
    const STACK_SIZE: u32 = 0x4000;
    let process = m.kernel.create_process(&m.timing, code);
    let id = process.id();
    m.kernel.set_3dsx_kernel_caps(id);
    set_limit(m, &process, LimitCategory::Application);
    m.kernel.apply_app_max_cpu(&mut m.timing, id, 1, 89);
    if let Some(path) = path {
        register_program(m, &process, 0, 0, path);
    }
    run(m, &process, PRIORITY, STACK_SIZE)?;
    Ok(process)
}
pub(crate) fn set_limit(m: &mut Machine, process: &KRef, category: LimitCategory) {
    let limit = m.kernel.limit(category).and_then(|limit| m.kernel.strong(limit));
    if let Some(process) = m.kernel.get_mut::<Process>(process.id()) {
        process.resource_limit = limit;
    }
}
/// The console does this with `fs:REG`. The C++ gives a 3DSX by the number of its object, which no program asks for.
pub(crate) fn register_program(m: &mut Machine, process: &KRef, program_id: u64, ext_data_id: u64, path: &Path) {
    let Some(process_id) = m.kernel.get::<Process>(process.id()).map(|process| process.id) else { return };
    let registered = m.with::<Fs, _>(|fs, _| {
        let info = ProgramInfo { program_id, ext_data_id, media: fs.media_of(path), path: path.to_owned() };
        fs.register_program(process_id, info);
    });
    if registered.is_none() {
        log::error!("There is no fs:USER to register {} with", path.display());
    }
}
pub(crate) fn run(m: &mut Machine, process: &KRef, priority: i32, stack: u32) -> LoadResult {
    m.run_process(process.id(), priority, stack).map(drop).map_err(|code| {
        log::error!("Could not start the program: {code:?}");
        LoadError::Error
    })
}
/// The name of a process that has none of its own: the file without folder and extension.
pub(crate) fn stem(path: &Path) -> String {
    let path = path.to_string_lossy();
    let name = files::file_name(&path);
    name.rfind('.').map_or(name, |at| &name[..at]).to_owned()
}
/// Data whose place and size come from the file.
pub(crate) fn read_part(file: &dyn RandomRead, offset: u64, size: u64) -> LoadResult<Vec<u8>> {
    if offset.checked_add(size).is_none_or(|end| end > file.len()) {
        return Err(LoadError::Error);
    }
    let mut data = vec![0; usize::try_from(size).map_err(|_| LoadError::MemoryAllocationFailed)?];
    file.read_exact_at(offset, &mut data).map_err(|_| LoadError::Error)?;
    Ok(data)
}
/// The short title in English.
pub(crate) fn title_of(icon: &[u8]) -> LoadResult<String> {
    Smdh::new(icon).map(|smdh| smdh.short_title(1)).ok_or(LoadError::InvalidFormat)
}
