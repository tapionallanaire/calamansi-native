// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/loader/artic.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-artic`: Artic Base: remote archives, cache, secure values and network loader.
//!
//! A title that a console serves over the network, and the setup title that hands over its keys and files.
//!
//! The connection is made by the first question to the loader and ends with the loader, whoever still has a file open.
//! When it is lost while the title runs, `Hooks::guest_error` hears of it at the next VBlank. No thread of the guest waits
//! longer than the client needs to notice.
//!
//! Where this differs from the C++:
//!
//! - A loader that could not connect does not try again. The next start makes a new one.
//! - The setup writes the files of the console once all of them have come, not one by one.
//! - `code` and `ext_data_id` ask for the extended header themselves. The C++ goes on with an empty one.

use cal3ds_api::regions::PAGE_SIZE;
use cal3ds_api::{KRef, VAddr};
use cal3ds_common::files::{self, UserDirs};
use cal3ds_fs::artic::{ArticRomFs, secure_values};
use cal3ds_fs::ncch::{ExHeader, parse_exheader};
use cal3ds_fs::ncch_archive::SelfNcchData;
use cal3ds_fs::romfs::RomFs;
use cal3ds_fs::smdh::Smdh;
use cal3ds_fs::unique::{self, UniqueData, UniqueFile};
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_hle::am::Am;
use cal3ds_hle::applet_manager::DeliverArg;
use cal3ds_hle::apt::Apt;
use cal3ds_hle::cfg::{Cfg, is_valid_country};
use cal3ds_hle::fs::{Fs, ProductInfo};
use cal3ds_hle::hid::Hid;
use cal3ds_hle::loader_api::{AppLoader, FileType};
use cal3ds_hle::system_titles;
use cal3ds_kernel::Machine;
use cal3ds_kernel::objects::{LimitCategory, LimitType, ResourceLimit};
use cal3ds_kernel::process::{CodeSet, MemoryMode, New3dsCapabilities, New3dsMemoryMode, Process, Segment};
use cal3ds_net::artic::{Callbacks, Client, Request, Response, ServerLog};
use cal3ds_net::room::GameInfo;
use cal3ds_net::room_member::RoomMember;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Weak};

use crate::loader::{MAX_IMAGE, register_program, run, set_limit, title_of};

#[cfg(test)]
#[path = "../../cal3ds-fs/src/artic/fake_server.rs"]
mod fake_server;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Setup {
    None,
    Old3ds,
    New3ds,
}

const SETUP_TOOL_VERSION: u32 = 2;
/// The console's module for updates. The setup title runs with that of the console.
const NIM: u64 = 0x0004_0130_0000_2C02;
/// How `fs` knows the title. `am` takes it for the game card.
const REGISTERED_PATH: &str = "articbase://";
/// `ResultStatus::ErrorArtic`: no connection, or an answer that is none.
const FAILED: LoadError = LoadError::ArticDisconnected;

/// Does not connect yet. `address` may hold a port.
pub fn open(address: &str, setup: Setup, _dirs: &UserDirs) -> LoadResult<Box<dyn AppLoader>> {
    Ok(Box::new(ArticLoader::new(address, setup)))
}

/// What the threads of the client have to say to the machine. In [`Machine::ext`] while the title runs.
#[derive(Default)]
struct News {
    traffic: AtomicU32,
    /// Bits of `PerfArticEventBits`, and whether they turned on.
    events: Mutex<Vec<(u32, bool)>>,
    /// The connection is gone.
    lost: Mutex<Option<String>>,
}
impl News {
    fn callbacks(self: &Arc<Self>) -> Callbacks {
        let (errors, traffic, events) = (self.clone(), self.clone(), self.clone());
        Callbacks {
            error: Some(Box::new(move |text| {
                *errors.lost.lock() = Some(format!("The connection to the console was lost.{text}"));
            })),
            traffic: Some(Box::new(move |bytes| _ = traffic.traffic.fetch_add(bytes, Relaxed))),
            event: Some(Box::new(move |event| events.events.lock().push((event as u32, event >> 32 != 0)))),
        }
    }
    /// At each VBlank.
    fn tell(m: &mut Machine) {
        let Some(news) = m.ext.get::<Arc<Self>>().cloned() else { return };
        m.perf.add_artic_traffic(news.traffic.swap(0, Relaxed));
        for (bits, on) in std::mem::take(&mut *news.events.lock()) {
            m.perf.set_artic_event(bits, on);
        }
        let lost = news.lost.lock().take();
        if let Some(text) = lost {
            for hook in m.hooks.guest_error.clone() {
                hook(m, None, &text);
            }
        }
    }
}

struct ArticLoader {
    path: PathBuf,
    address: String,
    setup: Setup,
    memory_mode: Option<MemoryMode>,
    news: Arc<News>,
    /// `None` before the first try.
    client: Option<LoadResult<Arc<Client>>>,
    exheader: Option<ExHeader>,
    program_id: Option<u64>,
    product: Option<ProductInfo>,
    /// Icon, banner and logo, by method.
    parts: BTreeMap<&'static str, Vec<u8>>,
    /// Weak, so that nobody but their sessions keeps them open.
    romfs: Vec<Weak<ArticRomFs>>,
    is_loaded: bool,
}

/// The answer of a method where every result but 0 is a failure.
fn done(response: Option<Response>) -> LoadResult<Response> {
    response.filter(|response| response.result == 0).ok_or(FAILED)
}

impl ArticLoader {
    fn new(address: &str, setup: Setup) -> Self {
        let scheme = match setup {
            Setup::None => "articbase",
            Setup::Old3ds => "articinio",
            Setup::New3ds => "articinin",
        };
        Self {
            path: format!("{scheme}://{address}").into(),
            address: address.to_owned(),
            setup,
            memory_mode: None,
            news: Arc::default(),
            client: None,
            exheader: None,
            program_id: None,
            product: None,
            parts: BTreeMap::new(),
            romfs: Vec::new(),
            is_loaded: false,
        }
    }

    /// `EnsureClientConnected`
    fn client(&mut self) -> LoadResult<Arc<Client>> {
        if self.client.is_none() {
            self.client = Some(self.connect());
        }
        self.client.clone().unwrap_or(Err(FAILED))
    }
    fn connect(&self) -> LoadResult<Arc<Client>> {
        let client = Client::connect(&self.address, self.news.callbacks()).map_err(|_| FAILED)?;
        if self.setup != Setup::None {
            let version = client.send(Request::new("System_ArticSetupVersion").i32(SETUP_TOOL_VERSION as i32));
            if version.and_then(|version| version.value::<u32>(0)) != Some(SETUP_TOOL_VERSION) {
                log::error!(
                    "Incompatible Artic Setup Tool version. Check for updates to the Artic Setup Tool or Calamansi."
                );
                client.stop();
                return Err(FAILED);
            }
        }
        Ok(client)
    }

    fn exheader(&mut self) -> LoadResult<&ExHeader> {
        if self.exheader.is_none() {
            // The server leaves out the access descriptor, whose second half says the same as the end of what it sends.
            const SENT: usize = 0x400;
            const CAPABILITIES: usize = 0x200;
            let response = self.client()?.send(Request::new("Process_GetExheader")).ok_or(FAILED)?;
            let sent = response.buffer(0).filter(|sent| sent.len() == SENT).ok_or(FAILED)?;
            let raw = [sent, &[0; CAPABILITIES], &sent[CAPABILITIES..]].concat();
            self.exheader = Some(parse_exheader(&raw)?);
        }
        self.exheader.as_ref().ok_or(FAILED)
    }
    fn product(&mut self) -> LoadResult<ProductInfo> {
        if self.product.is_none() {
            let response = self.client()?.send(Request::new("Process_GetProductInfo")).ok_or(FAILED)?;
            let [code @ .., maker, remaster] = response.value::<[[u8; 2]; 10]>(0).ok_or(FAILED)?;
            self.product = Some(ProductInfo {
                code: bytemuck::cast::<[[u8; 2]; 8], _>(code),
                maker: u16::from_le_bytes(maker),
                remaster: u16::from_le_bytes(remaster),
            });
        }
        self.product.ok_or(FAILED)
    }
    fn part(&mut self, method: &'static str) -> LoadResult<Vec<u8>> {
        if let Some(part) = self.parts.get(method) {
            return Ok(part.clone());
        }
        let response = done(self.client()?.send(Request::new(method)))?;
        let part = response.buffer(0).ok_or(FAILED)?.to_vec();
        self.parts.insert(method, part.clone());
        Ok(part)
    }
    fn open_romfs(&mut self, update: bool) -> LoadResult<Arc<dyn RomFs>> {
        let romfs = ArticRomFs::open(&self.client()?, update)?;
        self.romfs.push(Arc::downgrade(&romfs));
        Ok(romfs)
    }

    /// `LoadExecImpl`: the same rules as for an NCCH, but nothing patches the code.
    fn start(&mut self, m: &mut Machine, program_id: u64, exheader: &ExHeader, mut code: Vec<u8>) -> LoadResult<KRef> {
        let category = LimitCategory::ALL.get(usize::from(exheader.resource_limit_category)).copied();
        let category = category.ok_or(LoadError::InvalidFormat)?;
        let is_application = category == LimitCategory::Application;
        let product = self.product()?;
        let old_mode = self.memory_mode()?;

        let segments = place_segments(exheader)?;
        let mapped_end = segments[2].offset + segments[2].size as usize;
        if code.len() > MAX_IMAGE {
            return Err(LoadError::InvalidFormat);
        }
        code.resize(mapped_end.max(code.len()), 0);
        let code = CodeSet { name: exheader.name.clone(), program_id, segments, entry: segments[0].addr, memory: code };

        let process = m.kernel.create_process(&m.timing, code);
        let id = process.id();
        set_limit(m, &process, category);
        if is_application {
            // The process manager goes by the launch flags, but the category is close enough.
            m.kernel.apply_app_max_cpu(&mut m.timing, id, exheader.core1_multi.into(), exheader.core1_max_cpu);
            // To a title that knows nothing of the New 3DS, the process manager lies about how much memory there is:
            // https://github.com/LumaTeam/Luma3DS/blob/e2778a45/sysmodules/pm/source/launch.c#L237
            if m.settings.is_new_3ds && new_3ds_mode(exheader.new_3ds_mode) == New3dsMemoryMode::Legacy {
                const MIB: i32 = 1 << 20;
                let commit = match old_mode {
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
        let new = m.kernel.get_mut::<Process>(id).ok_or(LoadError::Error)?;
        new.ideal_processor = exheader.ideal_processor;
        let process_id = new.id;

        // The console does this with `fs:REG`.
        register_program(m, &process, program_id, ext_data_id(exheader).unwrap_or(0), Path::new(REGISTERED_PATH));
        m.with::<Fs, _>(|fs, _| fs.register_product(process_id, product));
        run(m, &process, exheader.priority.into(), exheader.stack_size)?;
        Ok(process)
    }

    /// What the setup title needs before it runs: the user's console here, and the console's own `nim`.
    fn prepare_setup(&mut self, m: &mut Machine) -> LoadResult {
        let client = self.client()?;
        receive_console(m, &client)?;
        check_country(m, &client)?;
        // System Settings goes to its page for updates.
        m.with::<Apt, _>(|apt, _| {
            let arg = DeliverArg { param: vec![0x7A], hmac: Vec::new(), source_program_id: u64::MAX };
            apt.manager().set_deliver_arg(Some(arg));
        });
        self.start_nim(m, &client)?;
        // So that `nim` asks for the titles of that model.
        m.with::<Am, _>(|am, _| am.force_device_id(self.setup == Setup::New3ds));
        Ok(())
    }
    fn start_nim(&mut self, m: &mut Machine, client: &Client) -> LoadResult {
        let response = done(client.send(Request::new("System_GetNIM")))?;
        let exheader = response.buffer(0).filter(|exheader| exheader.len() == 0x800).ok_or(FAILED)?;
        let code = response.buffer(1).ok_or(FAILED)?.to_vec();
        self.start(m, NIM, &parse_exheader(exheader)?, code).map(drop)
    }

    /// From now on what belongs to the title comes from the console.
    fn connect_services(&self, m: &mut Machine, client: &Arc<Client>) {
        m.with::<Fs, _>(|fs, _| {
            fs.archives().set_artic(client.clone());
            fs.set_secure_values(secure_values(client));
        });
        m.with::<Cfg, _>(|cfg, _| cfg.use_artic_client(client.clone()));
        m.with::<Am, _>(|am, _| am.use_artic_client(client.clone()));
        if m.settings.use_artic_base_controller {
            m.with::<Hid, _>(|hid, m| hid.use_artic_client(m, client));
        }
    }
}

/// Files of the console, its id and its address.
fn receive_console(m: &mut Machine, client: &Client) -> LoadResult {
    // With another console the save data of the accounts would not fit any more.
    let linked = UniqueData::load(&m.dirs);
    if linked.is_linked()
        && let Some(otp) = linked.otp
    {
        done(client.send(Request::new("System_ReportDeviceID").i32(otp.device_id as i32)))?;
    }

    // By the number of the file. A movable.sed that was never used is shorter.
    let get = |number: i8, sizes: &[usize]| {
        let response = done(client.send(Request::new("System_GetSystemFile").i8(number)))?;
        let data = response.buffer(0).filter(|data| sizes.contains(&data.len())).ok_or(FAILED)?;
        Ok(data.to_vec())
    };
    let unique = [
        (UniqueFile::SecureInfo, get(0, &[0x111])?),
        (UniqueFile::LocalFriendCodeSeed, get(1, &[0x110])?),
        (UniqueFile::Movable, get(2, &[0x140, 0x120])?),
        (UniqueFile::Otp, get(3, &[0x100])?),
    ];
    let ids = get(4, &[12])?;
    let mac: [u8; 6] = get(5, &[6])?.try_into().map_err(|_| FAILED)?;

    for (which, data) in unique {
        let path = unique::path(&m.dirs, which);
        files::write_atomic(&path, &data).map_err(|error| {
            log::error!("could not write {}: {error}", path.display());
            FAILED
        })?;
    }
    let (console_id, random) = ids.split_at(8);
    let console_id = u64::from_le_bytes(console_id.try_into().map_err(|_| FAILED)?);
    let random = u32::from_le_bytes(random.try_into().map_err(|_| FAILED)?);
    m.with::<Cfg, _>(|cfg, _| {
        let config = cfg.config();
        config.set_console_id(random, console_id);
        if let Err(code) = config.store() {
            log::error!("could not store the id of the console: {code:?}");
        }
        config.set_mac(mac);
    });
    m.kernel.set_mac_address(mac);

    let console = UniqueData::load(&m.dirs);
    let is_whole = console.console_certificate.is_some()
        && console.movable_key_y.is_some()
        && console.region.is_some()
        && console.friend_code_seed.is_some();
    if !is_whole {
        log::error!("The files of the console are not valid: {:?}", console.statuses);
        client.log_on_server(ServerLog::Error, "Some console unique data is invalid.\n    Aborting...");
        return Err(FAILED);
    }
    Ok(())
}
fn check_country(m: &mut Machine, client: &Client) -> LoadResult {
    let fits = m.with::<Cfg, _>(|cfg, m| {
        let fits = is_valid_country(cfg.region_of_console(m), cfg.config().country());
        if fits {
            cfg.config().set_setup_needed(false);
        }
        fits
    });
    if fits == Some(false) {
        client.log_on_server(
            ServerLog::Error,
            "The country configuration does not match\n    the console region. Please select a valid\n    country from \
             the emulation settings.",
        );
        return Err(FAILED);
    }
    Ok(())
}

impl AppLoader for ArticLoader {
    fn file_type(&self) -> FileType {
        FileType::Artic
    }
    fn path(&self) -> &Path {
        &self.path
    }
    fn load(&mut self, m: &mut Machine) -> LoadResult<KRef> {
        if self.is_loaded {
            return Err(LoadError::AlreadyLoaded);
        }
        let program_id = self.program_id()?;
        log::info!("Program ID: {program_id:016X}");
        if let Some(room) = m.ext.get::<Arc<RoomMember>>().cloned() {
            room.send_game(&GameInfo { name: self.title(true).unwrap_or_default(), id: program_id });
        }
        self.is_loaded = true;
        m.ext.insert(self.news.clone());
        m.hooks.vblank.push(News::tell);

        if self.is_initial_setup() {
            self.prepare_setup(m)?;
        }
        let code = self.code()?;
        let exheader = self.exheader()?.clone();
        let process = self.start(m, program_id, &exheader, code)?;

        let shown = SelfNcchData {
            icon: self.icon(false).ok().map(Arc::new),
            logo: self.logo().ok().map(Arc::new),
            banner: self.banner().ok().map(Arc::new),
            romfs: self.romfs().ok(),
            update_romfs: self.update_romfs().ok(),
        };
        m.with::<Fs, _>(|fs, _| fs.archives().self_ncch().register(program_id, shown));
        if !self.is_initial_setup() {
            let client = self.client()?;
            self.connect_services(m, &client);
        }
        Ok(process)
    }

    fn preferred_regions(&mut self) -> Vec<u32> {
        const REGION_LOCKOUT: usize = 0x2018;
        const REGIONS: u32 = 7;
        if let Ok(icon) = self.icon(false)
            && icon.len() >= Smdh::SIZE
        {
            let lockout = u32::from_le_bytes(*icon[REGION_LOCKOUT..].first_chunk().unwrap());
            return (0..REGIONS).filter(|region| lockout >> region & 1 != 0).collect();
        }
        self.program_id().ok().and_then(system_titles::region_of).into_iter().collect()
    }
    fn core_version(&mut self) -> LoadResult<Option<u32>> {
        Ok(Some(self.exheader()?.core_version))
    }
    fn memory_mode(&mut self) -> LoadResult<Option<MemoryMode>> {
        let raw = self.exheader()?.system_mode;
        let mode = self.memory_mode.or_else(|| MemoryMode::from_raw(raw)).unwrap_or_else(|| {
            log::error!("The title asks for memory mode {raw}, which does not exist");
            MemoryMode::Prod
        });
        Ok(Some(mode))
    }
    fn set_memory_mode(&mut self, mode: MemoryMode) {
        self.memory_mode = Some(mode);
    }
    fn new_3ds_capabilities(&mut self) -> LoadResult<New3dsCapabilities> {
        let exheader = self.exheader()?;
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
    /// All pages of the three segments, without the .bss. It is asked for once, so it is not kept.
    fn code(&mut self) -> LoadResult<Vec<u8>> {
        const OVERHEAD: usize = 0x100;
        let exheader = self.exheader()?;
        place_segments(exheader)?;
        let pages = exheader.text[1] + exheader.rodata[1] + exheader.data[1];
        let mut code = vec![0; pages as usize * PAGE_SIZE as usize];
        let client = self.client()?;
        let piece = client.max_request_size().saturating_sub(OVERHEAD);
        if piece == 0 {
            return Err(FAILED);
        }
        for (i, part) in code.chunks_mut(piece).enumerate() {
            let request = Request::new("Process_ReadCode").i32((i * piece) as i32).i32(part.len() as i32);
            let response = done(client.send(request))?;
            let data = response.buffer(0).filter(|data| data.len() == part.len()).ok_or(FAILED)?;
            part.copy_from_slice(data);
        }
        Ok(code)
    }
    fn icon(&mut self, _prefer_update: bool) -> LoadResult<Vec<u8>> {
        self.part("Process_ReadIcon")
    }
    fn banner(&mut self) -> LoadResult<Vec<u8>> {
        self.part("Process_ReadBanner")
    }
    fn logo(&mut self) -> LoadResult<Vec<u8>> {
        self.part("Process_ReadLogo")
    }
    fn program_id(&mut self) -> LoadResult<u64> {
        if self.program_id.is_none() {
            let response = self.client()?.send(Request::new("Process_GetTitleID")).ok_or(FAILED)?;
            self.program_id = Some(response.value(0).ok_or(FAILED)?);
        }
        self.program_id.ok_or(FAILED)
    }
    fn ext_data_id(&mut self) -> LoadResult<u64> {
        ext_data_id(self.exheader()?)
    }
    fn romfs(&mut self) -> LoadResult<Arc<dyn RomFs>> {
        self.open_romfs(false)
    }
    fn update_romfs(&mut self) -> LoadResult<Arc<dyn RomFs>> {
        self.open_romfs(true)
    }
    fn title(&mut self, prefer_update: bool) -> LoadResult<String> {
        title_of(&self.icon(prefer_update)?)
    }
    fn supports_save_states(&self) -> bool {
        false
    }
    fn is_initial_setup(&self) -> bool {
        self.setup != Setup::None
    }
}
impl Drop for ArticLoader {
    fn drop(&mut self) {
        self.romfs.iter().filter_map(Weak::upgrade).for_each(|romfs| romfs.close());
        if let Some(Ok(client)) = &self.client {
            client.stop();
        }
    }
}

// The next three are those of `loader_ncch` and `Ncch::ext_data_id`, which cannot be used from here.

/// Text, read-only data, and data with the .bss, one behind the other in the image.
fn place_segments(exheader: &ExHeader) -> LoadResult<[Segment; 3]> {
    let bss_pages = u64::from(exheader.bss_size.div_ceil(PAGE_SIZE));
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
fn new_3ds_mode(raw: u8) -> New3dsMemoryMode {
    match raw {
        0 => New3dsMemoryMode::Legacy,
        1 => New3dsMemoryMode::Prod,
        2 => New3dsMemoryMode::Dev1,
        3 => New3dsMemoryMode::Dev2,
        _ => {
            log::error!("The title asks for New 3DS memory mode {raw}, which does not exist");
            New3dsMemoryMode::Prod
        }
    }
}
fn ext_data_id(exheader: &ExHeader) -> LoadResult<u64> {
    if exheader.other_attributes >> 1 == 0 {
        return Ok(exheader.ext_save_data_id);
    }
    // With extended access there are up to six ids of 20 bits. The best guess is that the first is the main save.
    let ids = [0x240, 0x230].map(|at| u64::from_le_bytes(*exheader.raw[at..].first_chunk().unwrap()));
    let ids = ids.into_iter().flat_map(|ids| [40, 20, 0].map(|shift| ids >> shift & 0xF_FFFF));
    ids.into_iter().find(|id| *id != 0).ok_or(LoadError::NotUsed)
}
