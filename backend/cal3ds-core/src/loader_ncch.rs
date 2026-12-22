// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/loader/ncch.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-app-loaders`: Application loaders: identification and bundles, NCCH, 3DSX, ELF.
//!
//! CCI and CXI titles, installed ones too, with update, mods and plugins. Collects the mods as `ModSources`, keeps the
//! code for `cal3ds_hle::boot_code`, and registers the content with `fs`.
//!
//! The code of a title comes about in this order: `.code` of the update or else of the title, room for the .bss of the
//! title or of its built-in mod, the patches of the user, and then the built-in mod if it goes with those.
//! [`code_to_boot`] does the same without starting anything, for whoever has to know whether native code fits.
//!
//! Where this differs from the C++:
//!
//! - Built-in mods are for applications only. The C++ asks for one with each module and applet that it starts, and so takes
//!   the display rate of the running title away.
//! - The region comes from the update's icon, or else from the title's. The C++ does not look at the second.
//! - A damaged header is an error where the C++ ends the program or asks for gigabytes.

use crate::loader::{MAX_IMAGE, register_program, run, set_limit, title_of};
use cal3ds_api::regions::PAGE_SIZE;
use cal3ds_api::{KRef, Settings, VAddr};
use cal3ds_common::files::{self, UserDirs};
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::ncch::{
    CodePatchInfo, ExHeader, ModSources, Ncch, NcchHeader, Partition, open_container, ranges_overlap,
};
use cal3ds_fs::ncch_archive::SelfNcchData;
use cal3ds_fs::patch::{apply_ips, ips_ranges};
use cal3ds_fs::romfs::RomFs;
use cal3ds_fs::smdh::Smdh;
use cal3ds_fs::title_paths::content_path;
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_hle::am_install::BundledCias;
use cal3ds_hle::boot_code::{self, BootCode};
use cal3ds_hle::bundled_mods::{BundledMods, Use};
use cal3ds_hle::fs::{Fs, ProductInfo};
use cal3ds_hle::loader_api::{AppLoader, FileType};
use cal3ds_hle::system_titles;
use cal3ds_kernel::Machine;
use cal3ds_kernel::objects::{LimitCategory, LimitType, ResourceLimit};
use cal3ds_kernel::process::{CodeSet, MemoryMode, New3dsCapabilities, New3dsMemoryMode, Process, Segment};
use cal3ds_net::room::GameInfo;
use cal3ds_net::room_member::RoomMember;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(test)]
mod tests;

/// High halves of title ids.
const UPDATE: u64 = 0x0004_000E;
const DLP_CHILD: u64 = 0x0004_0001;

/// Without the settings: see [`crate::loader::open_with`].
pub fn open(path: &Path, dirs: &UserDirs) -> LoadResult<Box<dyn AppLoader>> {
    Ok(Box::new(NcchLoader::open(path, dirs, "")?))
}
/// Loose mods in `load/mods/<title>`, then the managed ones that are on, in their order.
pub fn mod_sources(dirs: &UserDirs, title_id: u64, external: &str) -> ModSources {
    ModSources::for_title(dirs, title_id, external)
}

/// The code of a title as it is when it starts.
#[derive(Clone, Debug)]
pub struct TitleCode {
    /// `memory` is the image of all three segments, with the .bss.
    pub code: CodeSet,
    /// What changed the code, for the user. Empty if nothing did, but for a mod that replaces the whole `.code`.
    pub patched_by: String,
    pub has_update: bool,
}
impl TitleCode {
    /// SHA-256 of the image.
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(&self.code.memory).into()
    }
}
/// What [`AppLoader::load`] would start with these settings. `bundled_mods` is the folder with the mods of the app.
pub fn code_to_boot(path: &Path, dirs: &UserDirs, settings: &Settings, bundled_mods: &Path) -> LoadResult<TitleCode> {
    let mut loader = NcchLoader::open(path, dirs, &settings.external_mods)?;
    loader.base()?;
    loader.uses_update = loader.open_update().is_ok();
    let image = loader.image(settings, &mut BundledMods::new(bundled_mods.to_owned()))?;
    Ok(TitleCode { code: image.code, patched_by: image.patched_by, has_update: loader.uses_update })
}

/// A container with what mods replace in it.
struct Content {
    ncch: Ncch,
    mods: ModSources,
    /// The extended header without mods, and whether a file beside the title has it.
    own_exheader: (Option<ExHeader>, bool),
}
impl Content {
    fn new(ncch: Ncch, dirs: &UserDirs, external_mods: &str) -> Self {
        let own_exheader = (ncch.exheader.clone(), ncch.exheader_overridden);
        let mut content = Self { ncch, mods: ModSources::default(), own_exheader };
        content.find_mods(dirs, external_mods);
        content
    }
    /// Also takes back what mods that are off now had replaced.
    fn find_mods(&mut self, dirs: &UserDirs, external_mods: &str) {
        (self.ncch.exheader, self.ncch.exheader_overridden) = self.own_exheader.clone();
        self.mods = self.ncch.find_mods(dirs, external_mods);
    }
    fn section(&self, name: &str) -> LoadResult<Vec<u8>> {
        self.ncch.exefs_section_with(name, Some(&self.mods))
    }
    fn romfs(&self) -> LoadResult<Arc<dyn RomFs>> {
        self.ncch.romfs(Some(&self.mods))
    }
    /// Data without one counts as a title that asks for nothing.
    fn exheader(&self) -> ExHeader {
        self.ncch.exheader.clone().unwrap_or_default()
    }
}

/// The parts of a program before it runs.
struct Image {
    code: CodeSet,
    category: LimitCategory,
    exheader: ExHeader,
    /// Of an application.
    kept: Option<BootCode>,
    patched_by: String,
}

pub struct NcchLoader {
    path: PathBuf,
    dirs: UserDirs,
    external_mods: String,
    memory_mode: Option<MemoryMode>,
    /// That of an encrypted title can be read, too.
    header: LoadResult<(NcchHeader, FileType)>,
    base: LoadResult<Content>,
    update: Option<Content>,
    /// From the start on the code, icon and so on are those of the update.
    uses_update: bool,
    /// What came in one file with the title.
    bundle: Option<BundledCias>,
    is_loaded: bool,
}
impl NcchLoader {
    /// Only fails if there is no such file. What else is wrong with it is told by what needs it.
    pub fn open(path: &Path, dirs: &UserDirs, external_mods: &str) -> LoadResult<Self> {
        let file = files::open_random(path).map_err(|error| {
            log::error!("could not open {}: {error}", path.display());
            LoadError::Error
        })?;
        let file = open_container(file);
        let title = file.clone().and_then(|file| Partition::open(file, 0));
        let kind = |title: &Partition| if title.is_ncsd { FileType::Cci } else { FileType::Cxi };
        let base = file.and_then(|file| Ncch::from_file(file, path.to_owned(), 0));
        Ok(Self {
            path: path.to_owned(),
            dirs: dirs.clone(),
            external_mods: external_mods.to_owned(),
            memory_mode: None,
            header: title.map(|title| (title.header, kind(&title))),
            base: base.map(|ncch| Content::new(ncch, dirs, external_mods)),
            update: None,
            uses_update: false,
            bundle: None,
            is_loaded: false,
        })
    }
    /// `SetKernelMemoryModeOverride`
    pub fn with_memory_mode(self, memory_mode: Option<MemoryMode>) -> Self {
        Self { memory_mode, ..self }
    }

    fn title_id(&self) -> LoadResult<u64> {
        self.header.map(|(header, _)| header.program_id())
    }
    fn base(&self) -> LoadResult<&Content> {
        self.base.as_ref().map_err(|error| *error)
    }
    /// The one whose code runs.
    fn shown(&self) -> LoadResult<&Content> {
        let base = self.base()?;
        Ok(self.update.as_ref().filter(|_| self.uses_update).unwrap_or(base))
    }

    /// An installed update, or the one that came with the title.
    fn open_update(&mut self) -> LoadResult<&Content> {
        if self.update.is_none() {
            let title_id = self.title_id()?;
            if title_id >> 32 == DLP_CHILD {
                return Err(LoadError::NotUsed);
            }
            let update_id = UPDATE << 32 | title_id & 0xFFFF_FFFF;
            let installed = content_path(&self.dirs, MediaType::Sdmc, update_id, 0, false);
            // An empty path is the top folder of the storage of Android.
            let installed = (!installed.as_os_str().is_empty() && files::exists(&installed)).then_some(installed);
            let ncch = installed.map_or(Err(LoadError::NotUsed), |path| Ncch::open(&path, 0));
            let ncch = ncch.or_else(|error| self.open_bundled_update(update_id).unwrap_or(Err(error)))?;
            self.update = Some(Content::new(ncch, &self.dirs, &self.external_mods));
        }
        self.update.as_ref().ok_or(LoadError::NotUsed)
    }
    /// `am` may not be there yet, so this looks into the bundle itself. `None` if it has no update.
    fn open_bundled_update(&mut self, update_id: u64) -> Option<LoadResult<Ncch>> {
        self.base().ok().filter(|base| base.ncch.is_bundle())?;
        let path = &self.path;
        let bundle = self.bundle.get_or_insert_with(|| {
            let mut bundle = BundledCias::default();
            bundle.register(path);
            bundle
        });
        let file = bundle.open_content(update_id, MediaType::Sdmc, 0)?;
        Some(Ncch::from_file(file, path.clone(), 0))
    }

    /// The code with all patches, and where it goes.
    fn image(&self, settings: &Settings, bundled: &mut BundledMods) -> LoadResult<Image> {
        // Whatever is wrong with the code, the C++ gives no reason.
        let shown = self.shown()?;
        let mut code = shown.section(".code").map_err(|_| LoadError::Error)?;
        let exheader = shown.ncch.exheader.clone().ok_or(LoadError::Error)?;
        let program_id = self.title_id()?;
        if is_gba_virtual_console(&code) {
            log::error!("Encountered unsupported GBA Virtual Console code section.");
            return Err(LoadError::GbaTitle);
        }
        let category = LimitCategory::ALL.get(usize::from(exheader.resource_limit_category)).copied();
        let category = category.ok_or(LoadError::InvalidFormat)?;
        let is_application = category == LimitCategory::Application;

        // The app's built-in mod for this title, if it fits this version: its .bss, its patch, its display rate.
        let built_in =
            if is_application { bundled.begin(settings, program_id, &exheader, &code) } else { Use::default() };
        let segments = place_segments(&exheader, exheader.bss_size.max(built_in.bss_size))?;
        let bss_size = segments[2].size - exheader.data[1] * PAGE_SIZE;
        // All that is mapped, also with the larger data of an extended header from a mod (Project Restoration).
        let mapped_end = segments[2].offset + segments[2].size as usize;
        code.resize(mapped_end.max(code.len() + bss_size as usize), 0);

        // Those of the user come first, and the built-in mod goes on top.
        let original = code.clone();
        let external = shown.ncch.patch_code(&mut code, &shown.mods)?;
        external.notices.iter().for_each(|notice| bundled.add_notice(notice.clone()));
        let after_bps = external.used_bps.then(|| code.clone());
        let built_in_ranges = ips_ranges(&built_in.ips);
        let has_own_header = shown.ncch.exheader_overridden;
        let is_in_the_way = conflicts(&external, &built_in_ranges, &code, &original, has_own_header);
        if is_in_the_way {
            log::warn!("Built-in mod {} skipped: its patch overlaps an external code patch", built_in.name);
            let name = &built_in.name;
            bundled.add_notice(format!("{name} was not applied because it conflicts with an external code patch."));
            bundled.cancel();
        } else if !built_in.ips.is_empty() {
            apply_ips(&built_in.ips, &mut code).ok_or(LoadError::Patches)?;
        }
        let uses_built_in = built_in.active && !is_in_the_way;

        let patched_by = match (uses_built_in, external.applied) {
            (true, true) => format!("{} + external mod", built_in.name),
            (true, false) => built_in.name,
            (false, true) => "The code patch from the load/mods folder".to_owned(),
            (false, false) => String::new(),
        };
        // What this start made of the code, for states that were saved with other code.
        let kept = is_application.then(|| {
            // The title's own data ends where it was linked to end: its data, then its .bss, each as long as the header
            // says, to the end of that page. The pages as they are mapped, those of the data rounded up and then those
            // of the .bss, end a page later where both are cut short. A mod that keeps its state from the next page on,
            // as those of Ocarina of Time do, had a page of it taken for the game's, and a state saved with another
            // mod brought the values of that page along.
            let own_data = exheader.data[2].saturating_add(exheader.bss_size).div_ceil(PAGE_SIZE);
            let mut written = external.ips_ranges;
            if uses_built_in {
                written.extend(built_in_ranges);
            }
            BootCode {
                program_id,
                segments: segments.map(|segment| boot_code::Segment {
                    offset: segment.offset,
                    address: segment.addr.0,
                    size: segment.size,
                }),
                patched: code.clone(),
                // A BPS patch makes another program of it (Project Restoration). Only what is written on top of that
                // counts, so that a state goes with and without a built-in mod.
                original: after_bps.unwrap_or(original),
                own_data_size: own_data.saturating_mul(PAGE_SIZE).min(segments[2].size),
                patch: patched_by.clone(),
                written,
            }
        });
        let code = CodeSet { name: exheader.name.clone(), program_id, segments, entry: segments[0].addr, memory: code };
        Ok(Image { code, category, exheader, kept, patched_by })
    }

    fn start(&mut self, m: &mut Machine) -> LoadResult<KRef> {
        if m.ext.get::<BundledMods>().is_none() {
            m.ext.insert(BundledMods::new(PathBuf::new()));
        }
        let settings = m.settings.clone();
        let image = m.with_ext(|bundled: &mut BundledMods, _| self.image(&settings, bundled));
        let Image { code, category, exheader, kept, .. } = image.ok_or(LoadError::Error)??;
        if let Some(kept) = kept {
            m.ext.insert(kept);
        }

        let program_id = code.program_id;
        let process = m.kernel.create_process(&m.timing, code);
        let id = process.id();
        set_limit(m, &process, category);
        if category == LimitCategory::Application {
            // The process manager goes by the launch flags, but the category is close enough.
            m.kernel.apply_app_max_cpu(&mut m.timing, id, exheader.core1_multi.into(), exheader.core1_max_cpu);
            // To a title that knows nothing of the New 3DS, the process manager lies about how much memory there is. So
            // the limit is not the size of the region:
            // https://github.com/LumaTeam/Luma3DS/blob/e2778a45/sysmodules/pm/source/launch.c#L237
            if settings.is_new_3ds && new_3ds_mode(exheader.new_3ds_mode) == New3dsMemoryMode::Legacy {
                const MIB: i32 = 1 << 20;
                let commit = match self.memory_mode()? {
                    Some(MemoryMode::Prod) => 64 * MIB,
                    Some(MemoryMode::Dev1) => 96 * MIB,
                    Some(MemoryMode::Dev2) => 80 * MIB,
                    _ => 0,
                };
                let limit = m.kernel.limit(category);
                if let Some(limit) = limit.and_then(|limit| m.kernel.get_mut::<ResourceLimit>(limit)) {
                    limit.max[LimitType::Commit as usize] = commit;
                }
            }
        }
        m.kernel.parse_kernel_caps(id, &exheader.kernel_caps);
        let Some(new) = m.kernel.get_mut::<Process>(id) else { return Err(LoadError::Error) };
        new.ideal_processor = exheader.ideal_processor;

        let process_id = new.id;
        let ext_data_id = self.ext_data_id().unwrap_or(0);
        register_program(m, &process, program_id, ext_data_id, &self.path);
        let header = &self.shown()?.ncch.header;
        let product = ProductInfo {
            code: header.product_code,
            maker: u16::from_le_bytes(header.maker_code),
            remaster: exheader.remaster_version,
        };
        m.with::<Fs, _>(|fs, _| fs.register_product(process_id, product));

        run(m, &process, exheader.priority.into(), exheader.stack_size)?;
        Ok(process)
    }

    /// Unpacks the RomFS to a folder, without the files of mods.
    pub fn dump_romfs(&self, to: &Path) -> LoadResult {
        let base = self.base()?;
        base.ncch.dump_romfs(to, Some(&base.mods))
    }
    pub fn dump_update_romfs(&mut self, to: &Path) -> LoadResult {
        let update = self.open_update()?;
        update.ncch.dump_romfs(to, Some(&update.mods))
    }
}

impl AppLoader for NcchLoader {
    fn file_type(&self) -> FileType {
        self.header.map_or(FileType::Unknown, |(_, kind)| kind)
    }
    fn path(&self) -> &Path {
        &self.path
    }
    fn load(&mut self, m: &mut Machine) -> LoadResult<KRef> {
        if self.is_loaded {
            return Err(LoadError::AlreadyLoaded);
        }
        self.base()?;
        if self.external_mods != m.settings.external_mods {
            self.external_mods.clone_from(&m.settings.external_mods);
            for content in self.base.iter_mut().chain(&mut self.update) {
                content.find_mods(&self.dirs, &self.external_mods);
            }
        }
        let program_id = self.title_id()?;
        log::info!("Program ID: {program_id:016X}");
        self.uses_update = self.open_update().is_ok();
        if let Some(room) = m.ext.get::<Arc<RoomMember>>().cloned() {
            room.send_game(&GameInfo { name: self.title(false).unwrap_or_default(), id: program_id });
        }
        self.is_loaded = true;

        let process = self.start(m)?;
        let shown = SelfNcchData {
            icon: self.icon(false).ok().map(Arc::new),
            logo: self.logo().ok().map(Arc::new),
            banner: self.banner().ok().map(Arc::new),
            romfs: self.romfs().ok(),
            update_romfs: self.update_romfs().ok(),
        };
        m.with::<Fs, _>(|fs, _| fs.archives().self_ncch().register(program_id, shown));
        Ok(process)
    }

    fn preferred_regions(&mut self) -> Vec<u32> {
        // The order is that of the regions' numbers. The magic of the icon does not matter.
        const REGION_LOCKOUT: usize = 0x2018;
        const REGIONS: u32 = 7;
        // After the start `icon` knows only the update's.
        if let Ok(icon) = self.icon(true).or_else(|_| self.base()?.section("icon"))
            && icon.len() >= Smdh::SIZE
        {
            let lockout = u32::from_le_bytes(*icon[REGION_LOCKOUT..].first_chunk().unwrap());
            return (0..REGIONS).filter(|region| lockout >> region & 1 != 0).collect();
        }
        self.title_id().ok().and_then(system_titles::region_of).into_iter().collect()
    }
    fn core_version(&mut self) -> LoadResult<Option<u32>> {
        Ok(Some(self.shown()?.exheader().core_version))
    }
    fn memory_mode(&mut self) -> LoadResult<Option<MemoryMode>> {
        let mode = self.shown()?.exheader().system_mode;
        Ok(Some(self.memory_mode.unwrap_or_else(|| old_3ds_mode(mode))))
    }
    fn set_memory_mode(&mut self, mode: MemoryMode) {
        self.memory_mode = Some(mode);
    }
    fn new_3ds_capabilities(&mut self) -> LoadResult<New3dsCapabilities> {
        let exheader = self.shown()?.exheader();
        Ok(New3dsCapabilities {
            l2_cache: exheader.new_3ds_flags & 1 != 0,
            clock_804mhz: exheader.new_3ds_flags & 2 != 0,
            memory_mode: new_3ds_mode(exheader.new_3ds_mode),
        })
    }
    fn is_new_3ds_exclusive(&mut self) -> bool {
        let icon = self.icon(false).ok().and_then(|icon| Smdh::new(&icon));
        icon.is_some_and(|smdh| smdh.is_new_3ds_exclusive())
    }
    fn is_executable(&mut self) -> LoadResult<bool> {
        Ok(self.shown()?.ncch.header.is_executable())
    }
    fn code(&mut self) -> LoadResult<Vec<u8>> {
        self.shown()?.section(".code")
    }
    fn icon(&mut self, prefer_update: bool) -> LoadResult<Vec<u8>> {
        if prefer_update
            && let Ok(update) = self.open_update()
            && let Ok(icon) = update.section("icon")
        {
            return Ok(icon);
        }
        self.shown()?.section("icon")
    }
    fn banner(&mut self) -> LoadResult<Vec<u8>> {
        self.shown()?.section("banner")
    }
    fn logo(&mut self) -> LoadResult<Vec<u8>> {
        self.shown()?.section("logo")
    }
    /// Of an encrypted title too.
    fn program_id(&mut self) -> LoadResult<u64> {
        self.title_id()
    }
    fn ext_data_id(&mut self) -> LoadResult<u64> {
        self.base()?.ncch.ext_data_id()
    }
    fn romfs(&mut self) -> LoadResult<Arc<dyn RomFs>> {
        self.base()?.romfs()
    }
    /// That of the title if the update has none.
    fn update_romfs(&mut self) -> LoadResult<Arc<dyn RomFs>> {
        self.update.as_ref().map_or(Err(LoadError::NotUsed), Content::romfs).or_else(|_| self.base()?.romfs())
    }
    fn title(&mut self, prefer_update: bool) -> LoadResult<String> {
        title_of(&self.icon(prefer_update).unwrap_or_default())
    }
}
/// Text, read-only data, data, one behind the other in the image. `bss_size` comes behind the pages of the data: whether
/// the console adds it to the data's size in bytes is not known.
fn place_segments(exheader: &ExHeader, bss_size: u32) -> LoadResult<[Segment; 3]> {
    let bss_pages = u64::from(bss_size.div_ceil(PAGE_SIZE));
    let parts = [(exheader.text, 0), (exheader.rodata, 0), (exheader.data, bss_pages)];
    let mut end = 0u64;
    let mut segments = [Segment::default(); 3];
    for (segment, ([address, pages, _], more)) in segments.iter_mut().zip(parts) {
        let size = (u64::from(pages) + more) * u64::from(PAGE_SIZE);
        if end + size > MAX_IMAGE as u64 {
            log::error!("The extended header asks for {size:#X} bytes of memory");
            return Err(LoadError::InvalidFormat);
        }
        *segment = Segment { offset: end as usize, addr: VAddr(address), size: size as u32 };
        end += size;
    }
    Ok(segments)
}

/// Whether the built-in mod, which writes `ranges`, would spoil what the user's patches did.
///
/// A BPS patch can move everything, so its ranges say nothing. The places that a mod changes by a few bytes have to be as
/// they were in the original, or the mod does not know them. Longer ones are its own code in free room. A patch that has an
/// extended header of its own is one that the built-in mods were made to go with.
fn conflicts(external: &CodePatchInfo, ranges: &[(u32, u32)], code: &[u8], original: &[u8], own_header: bool) -> bool {
    const HOOK_SIZE: u32 = 16;
    if external.used_bps {
        let hooks = ranges.iter().filter(|(_, len)| *len <= HOOK_SIZE);
        !own_header
            && hooks.map(|&(at, len)| at as usize..at as usize + len as usize).any(|range| {
                matches!((code.get(range.clone()), original.get(range)), (Some(now), Some(then)) if now != then)
            })
    } else {
        ranges_overlap(&external.ips_ranges, ranges)
    }
}

/// The end of the code of one of these has the start of a GBA ROM's footer.
fn is_gba_virtual_console(code: &[u8]) -> bool {
    code.last_chunk::<0x10>().is_some_and(|footer| footer.starts_with(b".CAA\x01\0\0\0"))
}

fn old_3ds_mode(raw: u8) -> MemoryMode {
    match raw {
        0 => MemoryMode::Prod,
        2 => MemoryMode::Dev1,
        3 => MemoryMode::Dev2,
        4 => MemoryMode::Dev3,
        5 => MemoryMode::Dev4,
        6 => MemoryMode::NewProd,
        7 => MemoryMode::NewDev1,
        _ => {
            log::error!("The title asks for memory mode {raw}, which does not exist");
            MemoryMode::Prod
        }
    }
}
fn new_3ds_mode(raw: u8) -> New3dsMemoryMode {
    match raw {
        0 => New3dsMemoryMode::Legacy,
        1 => New3dsMemoryMode::Prod,
        2 => New3dsMemoryMode::Dev1,
        3 => New3dsMemoryMode::Dev2,
        _ => {
            // Not the old mode: that has a limit of its own.
            log::error!("The title asks for New 3DS memory mode {raw}, which does not exist");
            New3dsMemoryMode::Prod
        }
    }
}
