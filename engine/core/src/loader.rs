//! turns a ROM into a running process

use zakuro_common::memory_map::*;
use zakuro_common::ConsoleModel;
use zakuro_fs::{ExHeader, MemoryType, Title};

use crate::memory::{self, MemoryState, Permission};
use crate::{Config, System};

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error(transparent)]
    Fs(#[from] zakuro_fs::FsError),
    #[error("the code image is too small for the segments the exheader describes")]
    ShortCodeImage,
    #[error("Native game code could not be loaded: {0}")]
    NativeLibrary(String),
    #[error("the game's code doesn't fit in its memory: {0}")]
    CodeDoesNotFit(String),
}

/// whether a title id is the same game's or its update's, which share the
/// low half.
fn same_game(title_id: u64, program_id: u64) -> bool {
    title_id & 0xFFFF_FFFF == program_id & 0xFFFF_FFFF
}

/// runs the title w/ the update at path if it's the title's, says whether it is
pub fn attach_update(title: &mut Title, path: &std::path::Path) -> bool {
    match zakuro_fs::Update::load(path) {
        Ok(update) if same_game(update.title_id, title.program_id()) => {
            log::info!("the update to v{} from {}", zakuro_fs::version_name(update.version), path.display());
            title.attach_update(update);
            true
        }
        Ok(update) => {
            log::warn!("{} updates {:016X}, not this game, it is left out", path.display(), update.title_id);
            false
        }
        Err(error) => {
            log::warn!("the update {} can't be read, {error}, playing without it", path.display());
            false
        }
    }
}

/// games whose DLC is under another title's unique ID, (program id, the
/// low half of the DLC's title id). Fire Emblem Fates Special Edition USA
/// asks for its DLC as Birthright's (0x1794): a getter at 0x1ACBD8 gives
/// the DLC module at 0x1CD22C the ID it mounts with.
const SHARED_DLC: &[(u64, u32)] = &[(0x0004_0000_0017_9800, 0x0017_9400)];

/// whether title_id is DLC the game program_id asks for: its own unique ID,
/// or the one SHARED_DLC names for it.
pub fn is_dlc_of(title_id: u64, program_id: u64) -> bool {
    let unique = SHARED_DLC.iter().find(|(game, _)| *game == program_id).map_or(program_id as u32, |&(_, low)| low);
    title_id as u32 == unique
}

/// the DLC at paths that belongs to the title
fn load_dlc(title: &Title, paths: &[std::path::PathBuf]) -> Vec<zakuro_fs::Dlc> {
    let mut found = Vec::new();
    for path in paths {
        match zakuro_fs::Dlc::load(path) {
            Ok(dlc) if is_dlc_of(dlc.title_id, title.program_id()) => {
                let held = dlc.contents.iter().filter(|content| content.offset.is_some()).count();
                log::info!("DLC v{} from {}, {held} of its {} contents", zakuro_fs::version_name(dlc.version), path.display(), dlc.contents.len());
                found.push(dlc);
            }
            Ok(dlc) => log::warn!("{} is DLC of {:016X}, not this game, it is left out", path.display(), dlc.title_id),
            Err(error) => log::warn!("the DLC {} can't be read, {error}, playing without it", path.display()),
        }
    }
    found
}

/// the main thread's stack ends where the shared memory region starts, like the retail kernel does
const STACK_TOP: u32 = SHARED_MEMORY_VADDR;

pub fn load(path: impl AsRef<std::path::Path>, mut config: Config) -> Result<System, LoadError> {
    let mut title = Title::load(path)?;
    log::info!("loaded {}", title.describe());
    let updated = config.update.as_ref().is_some_and(|update| attach_update(&mut title, update));
    crate::mods::lay(&mut title, config.data_dir.as_deref())?;
    let dlc = load_dlc(&title, &config.dlc);

    let exheader = &title.exheader;
    let region = match exheader.memory_type {
        MemoryType::Application => memory::MemoryRegion::Application,
        MemoryType::System => memory::MemoryRegion::System,
        MemoryType::Base => memory::MemoryRegion::Base,
    };

    // a title marked new 3DS only has to run as one, and a new 3DS is one all the way thru
    if title.ncch.platform() == 2 {
        config.new3ds = true;
    }
    if config.new3ds {
        config.model = ConsoleModel::New3ds;
    }
    let app_bytes = exheader.application_memory(config.new3ds);

    // the console's region follows the title's, so a european or japanese dump finds its localized files instead of the americas'
    config.region = crate::services::cfg::region_for_product_code(&title.ncch.product_code);

    let mut system = System::new(config);
    system.dlc = dlc;
    if let Some(data_dir) = &system.config.data_dir {
        let path = crate::cheats::path(data_dir, title.program_id());
        system.cheats = crate::cheats::load(&path);
        let on = system.cheats.iter().filter(|cheat| cheat.enabled).count();
        if !system.cheats.is_empty() {
            log::info!("{} cheats in {}, {on} of them on", system.cheats.len(), path.display());
        }
        for cheat in system.cheats.iter().filter(|cheat| cheat.enabled) {
            if let Some(why) = &cheat.unsupported {
                log::warn!("cheat {} is on but never runs: {why}", cheat.name);
            }
        }
    }
    let build = crate::enhancements::build(&title);
    let on = system.config.enhancements.get(&title.program_id()).cloned().unwrap_or_default();
    let enhancements = crate::enhancements::cheats(title.program_id(), &build, &on, system.config.resolution);
    if !enhancements.is_empty() {
        let on: Vec<&str> = enhancements.iter().filter(|cheat| cheat.enabled).map(|cheat| cheat.name.as_str()).collect();
        log::info!("{} enhancements for this build, {build}, on: {}", enhancements.len(), if on.is_empty() { "none".to_owned() } else { on.join(", ") });
    }
    system.cheats.extend(enhancements);
    system.tones = crate::enhancements::tones(title.program_id(), &build);
    system.gpu.set_squeezed(crate::enhancements::squeezed(title.program_id(), &build));
    system.gpu.set_held(crate::enhancements::held(title.program_id(), &build));
    system.gpu.set_dead_colors(crate::enhancements::dead_colors(title.program_id(), &build));
    system.gpu.skip_unshown_right_eye = !crate::enhancements::right_eye_drawn(title.program_id());
    system.memory = memory::Memory::new(system.config.new3ds, app_bytes);
    system.kernel = crate::kernel::Kernel::new(
        title.program_id(),
        region,
        linear_heap_base(exheader.kernel_version),
    );
    system.kernel.shared_device_memory = exheader.shared_device_memory;

    let app_mem_type = match app_bytes / (1024 * 1024) {
        124 => 6,
        178 => 7,
        _ => exheader.system_mode as u32,
    };
    map_special_pages(&mut system, app_bytes, app_mem_type);
    let modded = map_code(&mut system, &title)?;
    map_stack(&mut system, exheader.stack_size);

    system.kernel.heap_top = HEAP_VADDR;

    // the main thread starts at the beginning of .text
    let entry = exheader.text.address;
    let priority = exheader.main_thread_priority as u32;
    let main = system.kernel.create_thread(
        "main",
        entry,
        STACK_TOP,
        0,
        priority,
        exheader.ideal_processor as i32,
    );
    system.map_tls_page(main);
    system.kernel.reschedule_pending = true;

    log::info!(
        "entry 0x{entry:08X}, stack top 0x{STACK_TOP:08X}, priority {priority}, {} MiB app memory",
        app_bytes / (1024 * 1024)
    );

    // code reaching memory through views (memory::views) can't run on a system
    // of bigger pages, which can't make them: it runs code compiled with page
    // tables, and else the interpreter, even where native code is required
    let views = recomp_abi::view::supported();
    let mut without_views = false;
    let mut needs_views = |library: &crate::recompiled::Library| {
        let Err(error) = &views else { return false };
        if library.memory() != recomp_abi::Memory::Views {
            return false;
        }
        log::warn!("the recompiled code reaches memory through views, which this system can't make ({error}); build it again here, which compiles it with page tables. Interpreting everything.");
        without_views = true;
        true
    };
    if let Some(linked) = &system.config.linked {
        if linked.program_id() != title.program_id() {
            log::warn!(
                "the code linked in is for title {:016X}, not {:016X}, interpreting everything",
                linked.program_id(),
                title.program_id()
            );
        } else {
            match crate::recompiled::Library::linked(linked) {
                Ok(library) if needs_views(&library) => {}
                // code a mod or the update changed would keep running as recompiled and crash where the update moved stuff
                Ok(library) if (modded || updated) && !library.checks_itself() => log::warn!(
                    "{} changed the game's code and the code linked in can't tell where, which a program 3dsrecomp port makes now can, interpreting everything",
                    if modded { "a mod" } else { "the update" }
                ),
                Ok(mut library) => {
                    log::info!("running the recompiled code linked in, {}", library.describe());
                    let stale = library.check(&mut system.memory);
                    if stale > 0 {
                        log::warn!(
                            "{stale} functions changed since the game was recompiled, by a mod or in another version of the game, they run in the interpreter"
                        );
                    }
                    system.recompiled = Some(library);
                }
                Err(error) => log::warn!("could not use the code linked in, {error}, interpreting everything"),
            }
        }
    } else if let Some(path) = system.config.recompiled.clone().or_else(|| installed(&system, &title)) {
        let path = if path.is_dir() { path.join(recomp_abi::library_name(title.program_id())) } else { path };
        match crate::recompiled::Library::open(&path) {
            Ok(library) if needs_views(&library) => {}
            // code a mod or the update changed would go on running as it was
            // recompiled. a library that can't tell is older than recompiling
            // with the update, it was made from the game without it
            Ok(library) if (modded || updated) && !library.checks_itself() => {
                let reason = format!("{} changed the game's code, but this native library cannot verify changed functions. Rebuild it from the same game and update.", if modded { "A mod" } else { "An update" });
                if system.config.require_recompiled { return Err(LoadError::NativeLibrary(reason)); }
                log::warn!("{reason} Interpreting instead.");
            }
            Ok(mut library) => {
                log::info!("running recompiled code from {}, {}", path.display(), library.describe());
                if library.outdated() {
                    log::warn!("an older 3dsrecomp made {}, recompiling the game again brings the newest improvements", path.display());
                }
                let stale = library.check(&mut system.memory);
                if stale > 0 {
                    log::warn!(
                        "{stale} functions changed since the game was recompiled, by a mod or in another version of the game, they run in the interpreter"
                    );
                }
                system.recompiled = Some(library);
                let text = exheader_text(&title);
                system.hints = Some(crate::hints::Hints::new(&path, text));
            }
            Err(error) => {
                if system.config.require_recompiled {
                    return Err(LoadError::NativeLibrary(format!("{error}. Use an Android library built for this Zakuro (ABI {}).", recomp_abi::ABI)));
                }
                log::warn!("could not load {}, {error}, interpreting everything", path.display());
            }
        }
    }

    if system.config.require_recompiled && system.recompiled.is_none() && !without_views {
        return Err(LoadError::NativeLibrary("No compatible native library was supplied. Select this game's Android title.so or explicitly choose interpreter mode in Performance settings.".into()));
    }
    let mut on_gpu = false;
    if system.config.hardware_renderer {
        system.gpu.set_half_res_bottom(system.config.half_res_bottom);
        let (enabled, api) = match system.config.gles {
            true => (enable_gles(&mut system.gpu, system.config.resolution), "OpenGL ES"),
            false => (system.gpu.enable_hardware_renderer(system.config.resolution, system.config.device.clone(), Some(title.program_id())), "Vulkan"),
        };
        match enabled {
            Ok(name) => {
                log::info!("drawing on {name} through {api}");
                on_gpu = true;
            }
            Err(error) => log::warn!("{error}, {api} could not start, drawing in software"),
        }
    }
    if system.config.interpolate {
        match system.set_interpolation(true) {
            true => log::info!("frame interpolation on"),
            false => log::warn!("frame interpolation takes the 3D drawn on the GPU and shown with Vulkan, it is off"),
        }
    }
    if let Some(data_dir) = system.config.data_dir.as_deref().filter(|_| system.config.texture_packs) {
        if let Some(dir) = crate::mods::textures_resolved(data_dir, title.program_id()) {
            if !on_gpu {
                log::warn!("the texture pack in {} needs the 3D drawn on the GPU, it is left out", dir.display());
            } else if let Some(pack) = zakuro_gpu::pack::Pack::open(&dir) {
                system.gpu.set_texture_pack(Some(std::sync::Arc::new(pack)));
            }
        }
    }
    // HD movies the player imported from their own copy, drawn in place of
    // the title's movie frames, see zakuro_gpu::movie. on whenever they are
    // there: they are removed on their own, not by the texture packs' switch
    zakuro_gpu::movie::set(None);
    if let Some(data_dir) = system.config.data_dir.as_deref() {
        let dir = crate::mods::dir(data_dir, title.program_id()).join("movies");
        if dir.join("movies.json").exists() {
            match on_gpu {
                true => zakuro_gpu::movie::set(zakuro_gpu::movie::Movies::open(&dir).map(std::sync::Arc::new)),
                false => log::warn!("the HD movies in {} need the 3D drawn on the GPU, they are left out", dir.display()),
            }
        }
    }

    system.title = Some(title);
    Ok(system)
}

/// swaps a running game to the lib at path 3dsrecomp just built, between two steps while no recompiled code runs
/// the old lib goes first so the new file is the one loaded even where it took the old one's place
/// then the new one gets checked against memory and told where loaded modules are, like at boot
/// the game carries on from where it was, an error says why it can't
pub fn swap_recompiled(system: &mut System, path: &std::path::Path) -> Result<(), String> {
    if system.config.linked.is_some() || !system.config.find_recompiled {
        return Err("the game runs code linked in, or a library given to it, or nothing but the interpreter".to_owned());
    }
    let title = system.title.as_ref().ok_or("no game is running")?;
    let text = exheader_text(title);
    if let Some(hints) = &mut system.hints {
        hints.save();
    }
    system.hints = None;
    system.recompiled = None;
    let mut library = crate::recompiled::Library::open(path).map_err(|error| format!("could not load {}, {error}", path.display()))?;
    if !library.checks_itself() {
        let (_, modded) = crate::mods::code(title, system.config.data_dir.as_deref()).map_err(|error| error.to_string())?;
        if modded || title.update().is_some() {
            let what = if modded { "a mod" } else { "the update" };
            return Err(format!("{what} changed the game's code and {} can't tell where", path.display()));
        }
    }
    log::info!("running recompiled code from {} from here on, {}", path.display(), library.describe());
    let stale = library.check(&mut system.memory);
    if stale > 0 {
        log::warn!("{stale} functions changed since the game was recompiled, by a mod or in another version of the game, they run in the interpreter");
    }
    for module in &system.cro.modules {
        library.place(&module.name, module.base, &mut system.memory);
    }
    system.hints = Some(crate::hints::Hints::new(path, text));
    system.recompiled = Some(library);
    Ok(())
}

/// where the exe's code is
fn exheader_text(title: &Title) -> std::ops::Range<u32> {
    let text = &title.exheader.text;
    text.address..text.address + text.num_pages * PAGE_SIZE
}

/// the lib `3dsrecomp build` installed for the title, when the system should look for one
fn installed(system: &System, title: &Title) -> Option<std::path::PathBuf> {
    if !system.config.find_recompiled {
        return None;
    }
    let found = recomp_abi::installed(title.program_id());
    if found.is_none() {
        log::info!(
            "no recompiled code for {:016X}, interpreting, 3dsrecomp build makes it",
            title.program_id()
        );
    }
    found
}

fn map_special_pages(system: &mut System, app_bytes: u32, app_mem_type: u32) {
    let model = system.config.model;
    let sys = system
        .memory
        .phys
        .region_size(memory::MemoryRegion::System);
    let base = system.memory.phys.region_size(memory::MemoryRegion::Base);

    memory::config::init_config_mem(
        system.memory.phys.config_mem_mut(),
        model,
        app_mem_type,
        app_bytes,
        sys,
        base,
    );
    let slider = system.config.slider_3d;
    let clock = system.boot_clock;
    memory::config::init_shared_page(system.memory.phys.shared_page_mut(), model, slider, clock);

    // both pages are readonly to the guest and live in AXI WRAM
    system.memory.map(
        CONFIG_MEM_VADDR,
        AXI_WRAM_PADDR,
        CONFIG_MEM_SIZE,
        Permission::READ,
        MemoryState::Static,
    );
    system.memory.map(
        SHARED_PAGE_VADDR,
        AXI_WRAM_PADDR + (SHARED_PAGE_VADDR - CONFIG_MEM_VADDR),
        SHARED_PAGE_SIZE,
        Permission::READ,
        MemoryState::Static,
    );

    // VRAM gets mapped into every process
    system.memory.map(
        VRAM_VADDR,
        VRAM_PADDR,
        VRAM_SIZE,
        Permission::RW,
        MemoryState::Static,
    );
    // so does the DSP's memory
    system.memory.map(
        DSP_RAM_VADDR,
        DSP_RAM_PADDR,
        DSP_RAM_SIZE,
        Permission::RW,
        MemoryState::Static,
    );
}

/// where a title's code goes, from its exheader: the bytes its segments'
/// pages hold, and the BSS past .data's pages, where it starts and its size
/// in whole pages.
pub(crate) struct CodeLayout {
    pub paged: u32,
    pub bss_start: u32,
    pub bss_size: u32,
}

impl CodeLayout {
    /// the layout exheader describes, none when its numbers overflow or
    /// .text or .rodata says it is bigger than its pages, which no game's
    /// exheader does and a broken mod's can. .data may: a mod that grows the
    /// game's code leaves .data's pages as they were and makes its size
    /// reach over the old BSS (Fire Emblem Fates' code expansion does), and
    /// the BSS, which starts at the end of .data's pages, then holds it.
    pub(crate) fn of(exheader: &ExHeader) -> Option<CodeLayout> {
        let mut paged = 0u32;
        for (segment, ends_at_its_pages) in [(exheader.text, true), (exheader.rodata, true), (exheader.data, false)] {
            let bytes = segment.num_pages.checked_mul(PAGE_SIZE)?;
            if ends_at_its_pages && segment.size > bytes {
                return None;
            }
            segment.address.checked_add(bytes)?;
            paged = paged.checked_add(bytes)?;
        }
        let data = exheader.data;
        // BSS starts right where .data's bytes end, in the rest of its last
        // page; what does not fit there gets pages of its own
        let bss_start = data.address + data.num_pages * PAGE_SIZE;
        let bss_end = data.address.checked_add(data.size)?.checked_add(exheader.bss_size)?;
        let bss_size = match bss_end.checked_sub(bss_start) {
            Some(bytes) if bytes > 0 => bytes.checked_add(PAGE_SIZE - 1)? & !(PAGE_SIZE - 1),
            _ => 0,
        };
        bss_start.checked_add(bss_size)?;
        Some(CodeLayout { paged, bss_start, bss_size })
    }

    /// the most code the layout holds: the segments' pages, then the BSS,
    /// where the image goes on flat, as Luma3DS and Citra lay it.
    pub(crate) fn limit(&self) -> usize {
        self.paged as usize + self.bss_size as usize
    }
}

/// maps the code segments, says whether a mod changed them
fn map_code(system: &mut System, title: &Title) -> Result<bool, LoadError> {
    let (code, modded) = crate::mods::code(title, system.config.data_dir.as_deref())?;
    let exheader = &title.exheader;
    let layout = CodeLayout::of(exheader).ok_or_else(|| LoadError::CodeDoesNotFit("the exheader's segments overflow".to_owned()))?;
    if code.len() > layout.limit() {
        return Err(LoadError::CodeDoesNotFit(format!("0x{:X} bytes of code, room for 0x{:X}", code.len(), layout.limit())));
    }

    let segments = [
        (".text", exheader.text, Permission::RX, 0u32),
        (
            ".rodata",
            exheader.rodata,
            Permission::READ,
            exheader.text.num_pages * PAGE_SIZE,
        ),
        (
            ".data",
            exheader.data,
            Permission::RW,
            (exheader.text.num_pages + exheader.rodata.num_pages) * PAGE_SIZE,
        ),
    ];

    for (name, info, permission, source_offset) in segments {
        if info.num_pages == 0 {
            continue;
        }
        let mapped_size = info.num_pages * PAGE_SIZE;
        let block = system
            .memory
            .phys
            .allocate_top(system.kernel.memory_region, mapped_size)
            .ok_or_else(|| LoadError::CodeDoesNotFit(format!("no room in memory for {name}, 0x{mapped_size:X} bytes")))?;
        system.memory.map(
            info.address,
            block.addr,
            mapped_size,
            permission,
            MemoryState::Code,
        );

        // zero the whole mapped region first so the padding between the real size and the page aligned one is defined
        system.memory.zero_physical(block.addr, mapped_size);

        let start = source_offset as usize;
        let end = start + info.size as usize;
        code.get(start..end).ok_or(LoadError::ShortCodeImage)?;
        // the image's bytes to the end of the segment's pages like the console loads them, a mod's code included in the padding
        // writes go to physical memory, .text and .rodata are about to show up to the guest w/o write permission
        let paged = &code[start..code.len().min(start + mapped_size as usize)];
        system.memory.write_physical(block.addr, paged);

        log::debug!(
            "mapped {name} at 0x{:08X}, 0x{:X} bytes in 0x{mapped_size:X}",
            info.address,
            info.size
        );
    }

    // the BSS past .data's pages must start zeroed
    let CodeLayout { paged, bss_start, bss_size } = layout;
    if bss_size > 0 {
        let block = system
            .memory
            .phys
            .allocate_top(system.kernel.memory_region, bss_size)
            .ok_or_else(|| LoadError::CodeDoesNotFit(format!("no room in memory for .bss, 0x{bss_size:X} bytes")))?;
        system.memory.map(
            bss_start,
            block.addr,
            bss_size,
            Permission::RW,
            MemoryState::Private,
        );
        system.memory.zero_physical(block.addr, bss_size);
        log::debug!("mapped .bss at 0x{bss_start:08X}, 0x{bss_size:X} bytes");
        // the image goes on past .data's pages into the BSS, flat, as Luma3DS
        // and Citra lay it, where mods made with Magikoopa put their code, in
        // BSS their exheader.bin makes bigger. the code was checked to fit
        if let Some(tail) = code.get(paged as usize..).filter(|tail| !tail.is_empty()) {
            system.memory.write_physical(block.addr, tail);
            log::info!("0x{:X} bytes of code past .data, from a mod, are in the BSS at 0x{bss_start:08X}", tail.len());
        }
    }

    if modded {
        // where an address is in the image, which goes on flat from .text
        // through the BSS
        let image_offset = |addr: u32| {
            let mut before = 0;
            for (_, info, _, source_offset) in segments {
                let within = addr.wrapping_sub(info.address);
                if within < info.num_pages * PAGE_SIZE {
                    return Some((source_offset + within) as usize);
                }
                before = source_offset + info.num_pages * PAGE_SIZE;
            }
            let within = addr.wrapping_sub(bss_start);
            (within < bss_size).then(|| (before + within) as usize)
        };
        let original = title.code()?;
        let byte = |image: &[u8], at: usize| image.get(at).copied().unwrap_or(0);
        let changed = |addr: u32| image_offset(addr).is_some_and(|at| byte(&code, at) != byte(&original, at));
        drop_enhancements_over_changed_code(&mut system.cheats, changed);
    }

    Ok(modded)
}

/// takes out the enhancements whose code writes where a mod changed the
/// game's code. they were made for the game's own code: over a mod's they
/// would patch instructions that are no longer the ones they replace, or put
/// a cave in the padding the mod put its own code in (Fates' Combat 60 fps
/// and the V.O.W. Edition hack both use 0x610200). the player is told the
/// enhancement can't be used, as for one made for another build.
fn drop_enhancements_over_changed_code(cheats: &mut Vec<crate::cheats::Cheat>, changed: impl Fn(u32) -> bool) {
    cheats.retain(|cheat| {
        let over = cheat.builtin.then(|| cheat.fixed_writes().into_iter().find(|&(addr, bytes)| (0..bytes).any(|i| changed(addr.wrapping_add(i))))).flatten();
        if let Some((addr, _)) = over {
            log::warn!("enhancement {} is left out, it writes at 0x{addr:08X}, where a mod changed the game's code", cheat.name);
        }
        over.is_none()
    });
}

fn map_stack(system: &mut System, stack_size: u32) {
    let size = zakuro_common::bits::align_up(stack_size.max(0x4000), PAGE_SIZE);
    let base = STACK_TOP - size;
    let block = system
        .memory
        .phys
        .allocate_top(system.kernel.memory_region, size)
        .expect("FCRAM for the main stack");
    system.memory.map(
        base,
        block.addr,
        size,
        Permission::RW,
        MemoryState::Locked,
    );
    system.memory.zero_physical(block.addr, size);
    log::debug!("mapped the main stack at 0x{base:08X}, 0x{size:X} bytes");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the test game's id, no real game has it
    const PROGRAM_ID: u64 = 0x0004_0000_0FF3_DE01;

    fn put(out: &mut [u8], at: usize, bytes: &[u8]) {
        out[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// writes a decrypted .cxi whose code is all text and has no RomFS
    fn rom(test: &str, code: &[u8]) -> std::path::PathBuf {
        // NCCH header, exheader after it, ExeFS at 0x600 w/ .code as its only file
        let mut out = vec![0; 0x800];
        put(&mut out, 0x100, b"NCCH");
        put(&mut out, 0x118, &PROGRAM_ID.to_le_bytes());
        out[0x18F] = 0x04;
        put(&mut out, 0x1A0, &3u32.to_le_bytes());
        put(&mut out, 0x210, &[0x0010_0000, 1, code.len() as u32].map(u32::to_le_bytes).concat());
        put(&mut out, 0x600, b".code");
        put(&mut out, 0x60C, &(code.len() as u32).to_le_bytes());
        out.extend_from_slice(code);
        let path = std::env::temp_dir().join(format!("zakuro-loader-{}-{test}.cxi", std::process::id()));
        std::fs::write(&path, out).unwrap();
        path
    }

    #[test]
    fn new3ds_extended_memory_reaches_allocator_and_config_page() {
        let rom = rom("extended-memory", &[0; 8]);
        let mut bytes = std::fs::read(&rom).unwrap();
        bytes[0x40D] = 2; // ExHeader ACI+0x0D, 178 MiB mode.
        bytes[0x40E] = 0x30; // Old3DS 80 MiB fallback.
        std::fs::write(&rom, bytes).unwrap();
        for (new3ds, mib) in [(false, 80), (true, 178)] {
            let mut system = load(&rom, Config { new3ds, ..Config::default() }).unwrap();
            assert_eq!(system.memory.phys.region_size(memory::MemoryRegion::Application), mib * 1024 * 1024);
            let page = system.memory.phys.config_mem_mut();
            assert_eq!(u32::from_le_bytes(page[0x40..0x44].try_into().unwrap()), mib * 1024 * 1024);
            assert_eq!(u32::from_le_bytes(page[0x30..0x34].try_into().unwrap()), if new3ds { 7 } else { 3 });
        }
        std::fs::remove_file(rom).unwrap();
    }

    #[test]
    fn required_native_code_reports_loader_error_instead_of_silent_fallback() {
        let rom = rom("required-native", &[0; 8]);
        let missing = rom.with_extension("missing-native-library");
        let config = Config {
            recompiled: Some(missing.clone()),
            require_recompiled: true,
            ..Config::default()
        };
        match load(&rom, config) {
            Err(LoadError::NativeLibrary(reason)) => {
                assert!(reason.contains("Android library"), "{reason}");
                assert!(reason.contains(&format!("ABI {}", recomp_abi::ABI)), "{reason}");
            }
            _ => panic!("required native code must fail with an actionable error"),
        }
        let system = load(&rom, Config { recompiled: Some(missing), ..Config::default() }).unwrap();
        assert!(system.recompiled.is_none(), "desktop's optional AOT fallback must remain available");
        std::fs::remove_file(rom).unwrap();
    }

    /// a mod's code past .data, in a BSS its exheader.bin grows, is in memory once the game loads, like Magikoopa mods put it
    #[test]
    fn code_a_mod_puts_past_data_lands_in_the_bss() {
        let rom = rom("bss-code", &[0; 8]);
        let data_dir = std::env::temp_dir().join(format!("zakuro-loader-{}-bss-code", std::process::id()));
        let mods = crate::mods::dir(&data_dir, PROGRAM_ID);
        std::fs::create_dir_all(&mods).unwrap();
        // the text in one page, then two BSS pages right after
        let mut exheader = vec![0; 0x400];
        put(&mut exheader, 0x10, &[0x0010_0000u32, 1, 8].map(u32::to_le_bytes).concat());
        put(&mut exheader, 0x20, &[0x0010_1000u32, 0, 0].map(u32::to_le_bytes).concat());
        put(&mut exheader, 0x30, &[0x0010_1000u32, 0, 0].map(u32::to_le_bytes).concat());
        put(&mut exheader, 0x3C, &0x2000u32.to_le_bytes());
        std::fs::write(mods.join("exheader.bin"), &exheader).unwrap();
        // the text, a stub in its padding, and code past it
        let mut code = vec![0; 0x1000];
        put(&mut code, 0x800, &[0x22; 4]);
        code.extend_from_slice(&[0x11; 16]);
        std::fs::write(mods.join("code.bin"), &code).unwrap();

        let config = Config { data_dir: Some(data_dir.clone()), ..Config::default() };
        let mut system = load(&rom, config).unwrap();
        let mut read = [0; 16];
        system.memory.read_bytes(0x0010_1000, &mut read);
        assert_eq!(read, [0x11; 16]);
        let mut stub = [0; 4];
        system.memory.read_bytes(0x0010_0800, &mut stub);
        assert_eq!(stub, [0x22; 4]);

        std::fs::remove_dir_all(data_dir).unwrap();
        std::fs::remove_file(rom).unwrap();
    }

    /// a mod whose exheader.bin leaves .data's pages alone and makes its size
    /// reach over the old BSS has its code in memory there, and its BSS past
    /// that, the way Fire Emblem Fates' code expansion lays it.
    #[test]
    fn code_in_a_data_segment_grown_past_its_pages_lands_after_them() {
        let rom = rom("grown-data", &[0; 8]);
        let data_dir = std::env::temp_dir().join(format!("zakuro-loader-{}-grown-data", std::process::id()));
        let mods = crate::mods::dir(&data_dir, PROGRAM_ID);
        std::fs::create_dir_all(&mods).unwrap();
        // the text in one page, .data in one page but three pages long, and
        // 0x10 bytes of BSS after those three
        let mut exheader = vec![0; 0x400];
        put(&mut exheader, 0x10, &[0x0010_0000u32, 1, 8].map(u32::to_le_bytes).concat());
        put(&mut exheader, 0x20, &[0x0010_1000u32, 0, 0].map(u32::to_le_bytes).concat());
        put(&mut exheader, 0x30, &[0x0010_1000u32, 1, 0x3000].map(u32::to_le_bytes).concat());
        put(&mut exheader, 0x3C, &0x10u32.to_le_bytes());
        std::fs::write(mods.join("exheader.bin"), &exheader).unwrap();
        let mut code = vec![0; 0x4000];
        put(&mut code, 0x3FF0, &[0x33; 16]);
        std::fs::write(mods.join("code.bin"), &code).unwrap();

        let layout = CodeLayout::of(&ExHeader::parse(&exheader).unwrap()).unwrap();
        assert_eq!((layout.bss_start, layout.bss_size), (0x0010_2000, 0x3000));
        let config = Config { data_dir: Some(data_dir.clone()), ..Config::default() };
        let mut system = load(&rom, config).unwrap();
        let mut read = [0; 16];
        system.memory.read_bytes(0x0010_3FF0, &mut read);
        assert_eq!(read, [0x33; 16]);
        // the BSS after the grown .data is mapped, and zero
        system.memory.read_bytes(0x0010_4000, &mut read);
        assert_eq!(read, [0; 16]);

        std::fs::remove_dir_all(data_dir).unwrap();
        std::fs::remove_file(rom).unwrap();
    }

    /// a game given its update runs the update's code and has its DLC, an update or DLC of another game gets left out
    #[test]
    fn a_game_runs_with_its_update_and_dlc() {
        use zakuro_fs::testing::{cia, ncch, write};
        let update_id = PROGRAM_ID & 0xFFFF_FFFF | 0x0004_000E_0000_0000;
        let dlc_id = PROGRAM_ID & 0xFFFF_FFFF | 0x0004_008C_0000_0000;
        let game = write("loader-update", "game.cxi", &ncch(PROGRAM_ID, Some(&[1; 8]), &[]));
        let update = write("loader-update", "update.cia", &cia(update_id, 0x10, &[(0, Some(&ncch(update_id, Some(&[2; 12]), &[])))]));
        let dlc = write("loader-update", "dlc.cia", &cia(dlc_id, 1, &[(0, Some(&ncch(dlc_id, None, &[("d.bin", b"y")])))]));
        let other = write("loader-update", "other.cia", &cia(0x0004_008C_0000_0001, 1, &[(0, Some(&ncch(0x0004_008C_0000_0001, None, &[])))]));

        let config = Config { update: Some(update.clone()), dlc: vec![dlc.clone(), other.clone()], ..Config::default() };
        let mut system = load(&game, config).unwrap();
        let mut code = [0; 12];
        system.memory.read_bytes(0x0010_0000, &mut code);
        assert_eq!(code, [2; 12]);
        assert!(system.title.as_ref().unwrap().update().is_some());
        assert_eq!(system.dlc.iter().map(|dlc| dlc.title_id).collect::<Vec<_>>(), vec![dlc_id]);

        for path in [game, update, dlc, other] {
            std::fs::remove_file(path).unwrap();
        }
    }

    /// Fates Special Edition's DLC is Birthright's title; its own unique ID
    /// is not, and other games keep their own.
    #[test]
    fn fates_special_takes_birthrights_dlc() {
        const FATES_SPECIAL: u64 = 0x0004_0000_0017_9800;
        assert!(is_dlc_of(0x0004_008C_0017_9400, FATES_SPECIAL));
        assert!(!is_dlc_of(0x0004_008C_0017_9800, FATES_SPECIAL));
        assert!(is_dlc_of(0x0004_008C_000A_0500, 0x0004_0000_000A_0500));
        assert!(is_dlc_of(0x0004_008C_001B_4000, 0x0004_0000_001B_4000));
        assert!(!is_dlc_of(0x0004_008C_0017_9400, 0x0004_0000_001B_4000));
    }

    /// an enhancement that writes where a mod changed the game's code is
    /// left out, one that writes elsewhere and the player's own cheats stay.
    #[test]
    fn an_enhancement_over_code_a_mod_changed_is_left_out() {
        use crate::cheats::Cheat;
        let cheat = |name: &str, line: &str, builtin: bool| {
            let mut cheat = Cheat::new(name, vec![line.to_owned()], Vec::new());
            cheat.builtin = builtin;
            cheat
        };
        // the last byte of the first one's word is the mod's
        let mut cheats = vec![cheat("cave", "00610200 E12FFF1E", true), cheat("hook", "00106190 E3A00001", true), cheat("mine", "00610200 00000000", false)];
        drop_enhancements_over_changed_code(&mut cheats, |addr| addr == 0x0061_0203);
        assert_eq!(cheats.iter().map(|cheat| cheat.name.as_str()).collect::<Vec<_>>(), ["hook", "mine"]);
    }

    /// a game w/ an enhancement for its build has it among its cheats, on when the player turned it on
    /// and an old kernel's game gets its linear heap at 0x14000000
    #[test]
    fn a_game_has_the_enhancements_for_its_build() {
        use zakuro_fs::testing::{ncch, write};
        const SM3DL: u64 = 0x0004_0000_0005_4000;
        let game = write("loader-enhancements", "game.cxi", &ncch(SM3DL, Some(&[1; 8]), &[]));
        let enhancements = [(SM3DL, vec!["60 FPS".to_owned()])].into_iter().collect();
        let system = load(&game, Config { enhancements, ..Config::default() }).unwrap();
        let fps = system.cheats.iter().find(|cheat| cheat.builtin).unwrap();
        assert_eq!(fps.name, "60 FPS");
        assert!(fps.enabled);
        assert_eq!(system.kernel.linear_base, LINEAR_HEAP_VADDR_OLD3DS);

        let system = load(&game, Config::default()).unwrap();
        assert!(!system.cheats.iter().find(|cheat| cheat.builtin).unwrap().enabled);
        std::fs::remove_file(game).unwrap();
    }
}

/// draws through OpenGL ES, when this build has the renderer.
#[cfg(feature = "gles")]
fn enable_gles(gpu: &mut zakuro_gpu::Gpu, scale: u32) -> Result<String, String> {
    gpu.enable_gles_renderer(scale)
}

#[cfg(not(feature = "gles"))]
fn enable_gles(_gpu: &mut zakuro_gpu::Gpu, _scale: u32) -> Result<String, String> {
    Err("this build has no OpenGL ES renderer".into())
}
