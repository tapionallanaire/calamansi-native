// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/savestate.cpp and core.cpp (`System::serialize`). Copyright Citra / Azahar Emulator
// Project contributors.
//! Unit `core-root-system`: System object: boot, run loop, reset, shutdown and save states.
//!
//! Save states in files: slots, a header that can be read without the title running, zstd, and a write that a crash
//! cannot break. The format is new; states of the C++ emulator do not load.
//!
//! What is compressed: the length of the state without RAM (`u64`), that state, and the regions of RAM. RAM is never held
//! twice: a copy of it took so much memory that Android ended the app on devices with little.

use cal3ds_api::{State, StateError, StateMode, StateReader, StateWriter};
use cal3ds_common::container::{ZstdWriter, zstd_reader};
use cal3ds_common::files::{self, HostFile, OpenMode, UserDirs, UserPath};
use cal3ds_common::settings::build;
use cal3ds_cpu::interface::{load_core, save_core};
use cal3ds_hle::boot_code;
use cal3ds_hle::movie::{Movie, PlayMode};
use cal3ds_hle::services::{self, LleModules};
use cal3ds_hle::sm::HostStateTransfer;
use cal3ds_kernel::framework::ModuleId;
use cal3ds_kernel::process::MemoryMode;
use cal3ds_mem::GuestMemory;
use cal3ds_net::room_member::RoomMember;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::system::{Backend, events, regions};

/// Goes up with every change of what a module writes.
pub const VERSION: u32 = 1;

/// The app shows ten slots and one for a quick save. The C++ looks at one more.
const LAST_SLOT: u32 = 11;
const MAGIC: [u8; 4] = *b"CNST";
const HEADER_SIZE: usize = 256;
const BUILD_SIZE: usize = 64;
const COPY_SIZE: usize = 1 << 20;

#[derive(Clone, Debug)]
pub struct StateInfo {
    pub slot: u32,
    pub time: SystemTime,
    pub build: String,
    /// `false` for another format or another title.
    pub loads: bool,
}

struct Header {
    version: u32,
    title_id: u64,
    time: SystemTime,
    build: String,
}

impl Header {
    fn of_now(title_id: u64) -> Self {
        Self { version: VERSION, title_id, time: SystemTime::now(), build: build::FULL_NAME.into() }
    }
    fn to_bytes(&self) -> [u8; HEADER_SIZE] {
        let seconds = self.time.duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
        // A zero ends it.
        let build = &self.build.as_bytes()[..self.build.len().min(BUILD_SIZE - 1)];
        let mut bytes = [0; HEADER_SIZE];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&self.version.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.title_id.to_le_bytes());
        bytes[16..24].copy_from_slice(&seconds.to_le_bytes());
        bytes[24..24 + build.len()].copy_from_slice(build);
        bytes
    }
    /// `None` if it is something else.
    fn parse(bytes: &[u8; HEADER_SIZE]) -> Option<Self> {
        let mut r = StateReader::new(bytes, StateMode::SaveState);
        if r.pod::<[u8; 4]>().ok()? != MAGIC {
            return None;
        }
        let (version, title_id, seconds) = (r.pod().ok()?, r.pod().ok()?, r.pod().ok()?);
        let build = r.bytes(BUILD_SIZE).ok()?.split(|byte| *byte == 0).next()?;
        let time = UNIX_EPOCH.checked_add(Duration::from_secs(seconds))?;
        Some(Self { version, title_id, time, build: String::from_utf8_lossy(build).into() })
    }
    fn read(file: &mut impl Read) -> io::Result<Option<Self>> {
        let mut bytes = [0; HEADER_SIZE];
        file.read_exact(&mut bytes)?;
        Ok(Self::parse(&bytes))
    }
    fn loads(&self, title_id: u64) -> bool {
        self.version == VERSION && self.title_id == title_id
    }
}

pub fn list(dirs: &UserDirs, title_id: u64, movie: Option<u64>) -> Vec<StateInfo> {
    let info = |slot| {
        let path = path(dirs, title_id, movie, slot);
        if !files::exists(&path) {
            return None;
        }
        let header = HostFile::open(&path, OpenMode::Read).and_then(|mut file| Header::read(&mut file));
        match header {
            Ok(Some(header)) => {
                let loads = header.loads(title_id);
                Some(StateInfo { slot, time: header.time, build: header.build, loads })
            }
            // Such as one of the C++ emulator, which has the same name.
            Ok(None) => Some(StateInfo { slot, time: UNIX_EPOCH, build: String::new(), loads: false }),
            Err(error) => {
                log::error!("Cannot read {}: {error}", path.display());
                None
            }
        }
    };
    (0..=LAST_SLOT).filter_map(info).collect()
}

pub fn path(dirs: &UserDirs, title_id: u64, movie: Option<u64>, slot: u32) -> PathBuf {
    let movie = movie.map(|movie| format!(".movie{movie:016X}")).unwrap_or_default();
    dirs.get(UserPath::States).join(format!("{title_id:016X}{movie}.{slot:02}.cst"))
}

/// The console that a state was saved on.
struct Console {
    mode: MemoryMode,
    title_process: u32,
    lle: LleModules,
}

impl Console {
    fn read(r: &mut StateReader<'_>) -> Result<Self, StateError> {
        r.section(*b"CONS", |r, _| {
            let mode = match r.pod::<u8>()? {
                0 => MemoryMode::Prod,
                2 => MemoryMode::Dev1,
                3 => MemoryMode::Dev2,
                4 => MemoryMode::Dev3,
                5 => MemoryMode::Dev4,
                6 => MemoryMode::NewProd,
                7 => MemoryMode::NewDev1,
                _ => return Err(StateError::Invalid("unknown memory mode")),
            };
            let title_process = r.pod()?;
            let mut lle = LleModules::default();
            lle.load(r)?;
            Ok(Self { mode, title_process, lle })
        })
    }
}

/// How long each part of a load took, for the log.
struct Phases {
    since: Instant,
    text: String,
}
impl Phases {
    fn start() -> Self {
        Self { since: Instant::now(), text: String::new() }
    }
    /// The part that ends now, and began when the last one ended.
    fn end(&mut self, name: &str) {
        let now = Instant::now();
        let comma = if self.text.is_empty() { "" } else { ", " };
        self.text += &format!("{comma}{name} {} ms", (now - self.since).as_millis());
        self.since = now;
    }
}

impl Backend {
    /// The states of the title, or those of the movie that is open.
    pub fn states(&self) -> Vec<StateInfo> {
        list(&self.machine.dirs, self.machine.title_id, self.movie_id())
    }

    /// Why no state can be taken now, or nothing. Work of the host in flight goes away by itself; the console's own
    /// DSP program and Artic sessions never save.
    pub fn save_blocker(&self) -> Option<&'static str> {
        if !self.loader.supports_save_states() {
            Some("save states are not supported by the current application loader (Artic Base)")
        } else if self.has_lle_dsp {
            Some("LLE audio is not supported for save states")
        } else {
            None
        }
    }

    /// Whether nothing of the host is in flight, such as the read of a file. Before that there is no state to be had:
    /// `write_state` would lose what a program waits for.
    pub fn is_settled(&self) -> bool {
        self.machine.kernel.async_pending == 0
    }
    /// The whole console, if it [`Self::is_settled`]. `RunAhead` leaves out what Run-Ahead keeps in another way.
    pub fn write_state(&mut self, mode: StateMode, out: &mut Vec<u8>) {
        match mode {
            StateMode::RunAhead => {
                let slot = self.checkpoints;
                self.checkpoints = (slot + 1) % HostStateTransfer::SLOTS as u8;
                let modules = self.transfer.checkpoint(&self.machine, slot.into()).to_vec();
                StateWriter::new(out, mode).pod(&slot);
                self.write_machine(mode, &modules, out);
            }
            StateMode::SaveState => self.write_all(out).expect("a Vec takes everything"),
        }
    }
    fn write_all(&mut self, out: &mut impl Write) -> io::Result<()> {
        let modules: Vec<ModuleId> = self.machine.modules_by_id().map(|(id, _)| id).collect();
        let mut state = Vec::new();
        self.write_machine(StateMode::SaveState, &modules, &mut state);
        out.write_all(&(state.len() as u64).to_le_bytes())?;
        out.write_all(&state)?;
        let mut buffer = vec![0; COPY_SIZE];
        for (_, region) in regions(&self.machine.mem, self.machine.kernel.memory.mode) {
            for at in (0..region.len()).step_by(COPY_SIZE) {
                let part = &mut buffer[..COPY_SIZE.min(region.len() - at)];
                assert!(region.copy_to(at, part));
                out.write_all(part)?;
            }
        }
        Ok(())
    }
    /// Without RAM. The GPU has brought that up to date when this returns.
    fn write_machine(&mut self, mode: StateMode, modules: &[ModuleId], out: &mut Vec<u8>) {
        let m = &mut self.machine;
        m.run_deferred();
        m.collect();
        let mut w = StateWriter::new(out, mode);
        w.section(*b"CONS", 1, |w| {
            w.pod(&(m.kernel.memory.mode as u8));
            w.pod(&self.title_process);
            m.ext.get::<LleModules>().cloned().unwrap_or_default().save(w);
        });
        // The others refer to its objects.
        m.kernel.save(&mut w);
        m.timing.save(&mut w);
        for core in &self.cores {
            save_core(&core.state, &mut w);
        }
        w.pod(&(modules.len() as u32));
        for id in modules {
            w.text(m.module_name(*id));
            w.section(*b"MODL", 1, |w| {
                m.with_dyn(*id, |module, _| module.save(w));
            });
        }
        // The DSP may be a slice ahead on its own thread and still write to RAM.
        m.dsp.save(&mut w);
        m.gpu.save(&mut w);
        let movie = m.ext.get::<Movie>();
        w.flag(movie.is_some());
        if let Some(movie) = movie {
            movie.save(&mut w);
        }
        // In this mode that is all but RAM itself.
        m.mem.save(&mut StateWriter::new(out, StateMode::RunAhead));
    }

    /// Checks the payload before it touches the running title. After an error in the middle the title is reset.
    pub fn read_state(&mut self, mode: StateMode, data: &[u8]) -> Result<(), StateError> {
        match mode {
            StateMode::RunAhead => self.or_start_over(|backend| backend.roll_back(data)),
            StateMode::SaveState => {
                let mut phases = Phases::start();
                check_payload(&self.machine.mem, &mut &*data)?;
                phases.end("check");
                self.read_all(&mut &*data, &mut phases)
            }
        }
    }
    fn or_start_over(&mut self, load: impl FnOnce(&mut Self) -> Result<(), StateError>) -> Result<(), StateError> {
        load(self).inspect_err(|error| {
            log::error!("The state did not load, so the title starts again: {error}");
            self.start_over();
        })
    }

    fn roll_back(&mut self, data: &[u8]) -> Result<(), StateError> {
        let mut r = StateReader::new(data, StateMode::RunAhead);
        let slot = r.pod::<u8>()?.into();
        self.transfer.before_restore(&self.machine, slot);
        let modules = self.transfer.modules(slot).to_vec();
        let result = Console::read(&mut r).and_then(|_| self.read_machine(&mut r, &modules));
        if result.is_err() {
            self.transfer.drop_restore();
            return result;
        }
        self.transfer.after_restore(&mut self.machine);
        events::after_load(&mut self.machine, false);
        Ok(())
    }

    /// `check_payload` has seen it.
    fn read_all(&mut self, data: &mut impl Read, phases: &mut Phases) -> Result<(), StateError> {
        let state = read_part(data)?;
        let mut r = StateReader::new(&state, StateMode::SaveState);
        let Console { mode, title_process, lle } = Console::read(&mut r)?;
        self.or_start_over(|backend| {
            let m = &backend.machine;
            let modules = m.ext.get::<LleModules>().map_or(&[][..], |lle| &lle.0);
            let is_new = mode != m.kernel.memory.mode || lle.0 != modules;
            if is_new {
                backend.rebuild(Some((mode, lle))).map_err(|error| {
                    log::error!("Cannot make the console of the state: {error}");
                    StateError::Invalid("the console of the state cannot be made")
                })?;
            }
            phases.end(if is_new { "new console" } else { "same console" });
            backend.replace_console(&mut r, title_process, data, phases)?;
            log::info!("Load of a state: {}", phases.text);
            Ok(())
        })
    }

    /// Loads into the live console: the renderer with its shaders, the output of the sound and the devices stay.
    fn replace_console(
        &mut self,
        r: &mut StateReader<'_>,
        title_process: u32,
        ram: &mut impl Read,
        phases: &mut Phases,
    ) -> Result<(), StateError> {
        let modules: Vec<ModuleId> = self.machine.modules_by_id().map(|(id, _)| id).collect();
        // Nothing may be mixed from memory that is half replaced.
        self.machine.dsp.allow_mix_ahead(false);
        self.video.clear_all(false);
        self.machine.mem.reset_for_state_load();
        self.read_machine(r, &modules)?;
        phases.end("kernel, services and GPU");
        read_ram(&self.machine.mem, self.machine.kernel.memory.mode, ram)?;
        phases.end("memory");
        let plays_movie = self.movie().is_some();
        self.machine.dsp.allow_mix_ahead(!plays_movie);

        self.title_process = title_process;
        self.clear_code();
        self.connect_cheats();
        // The game's code as this boot made it, with the mod chosen now, not as the boot that saved the state did.
        boot_code::restore(&mut self.machine);
        events::after_load(&mut self.machine, true);
        // The titles that are installed are not in a state; they come from the files.
        self.find_titles();
        services::after_state_load(&mut self.machine);
        self.apply_plugin_settings();
        self.tell_notice();
        self.limiter.sync(self.machine.timing.global_time_us());
        phases.end("rest");
        Ok(())
    }

    fn read_machine(&mut self, r: &mut StateReader<'_>, modules: &[ModuleId]) -> Result<(), StateError> {
        let m = &mut self.machine;
        m.kernel.load(r)?;
        m.timing.load(r)?;
        m.kernel.after_load(&mut m.timing);
        for core in &mut self.cores {
            load_core(&mut core.state, r)?;
        }
        self.monitor.clear_all();
        self.watch.forget_processes();
        if r.pod::<u32>()? as usize != modules.len() {
            return Err(StateError::Invalid("another number of services"));
        }
        for id in modules {
            if r.text()? != m.module_name(*id) {
                return Err(StateError::Invalid("another service"));
            }
            r.section(*b"MODL", |r, _| {
                m.with_dyn(*id, |module, _| module.load(r)).ok_or(StateError::Invalid("a service is busy"))?
            })?;
        }
        m.dsp.load(r)?;
        m.gpu.load(r)?;
        if r.flag()? {
            m.ext.get_mut::<Movie>().ok_or(StateError::Invalid("the state is of a movie"))?.load(r)?;
        }
        let rest = r.bytes(r.remaining())?;
        m.mem.load(&mut StateReader::new(rest, StateMode::RunAhead))
    }

    fn movie(&self) -> Option<&Movie> {
        self.machine.ext.get::<Movie>().filter(|movie| movie.mode() != PlayMode::None)
    }
    /// Movies have states of their own.
    fn movie_id(&self) -> Option<u64> {
        self.movie()?.id()
    }

    pub fn save_slot(&mut self, slot: u32) -> io::Result<()> {
        if let Some(why) = self.save_blocker() {
            return Err(io::Error::other(why));
        }
        let title_id = self.machine.title_id;
        let path = path(&self.machine.dirs, title_id, self.movie_id(), slot);
        files::replace_file(&path, |file| {
            file.write_all(&Header::of_now(title_id).to_bytes())?;
            let mut out = ZstdWriter::new(file)?;
            self.write_all(&mut out)?;
            out.finish()?;
            Ok(())
        })
    }

    pub fn load_slot(&mut self, slot: u32) -> Result<(), StateError> {
        if let Some(why) = self.save_blocker() {
            return Err(StateError::Invalid(why));
        }
        if self.machine.ext.get::<Arc<RoomMember>>().is_some_and(|room| room.is_connected()) {
            return Err(StateError::Invalid("unable to load while connected to multiplayer"));
        }
        let mut phases = Phases::start();
        let title_id = self.machine.title_id;
        let path = path(&self.machine.dirs, title_id, self.movie_id(), slot);
        if !files::exists(&path) {
            return Err(StateError::Invalid("there is no state in this slot"));
        }
        let mut file = open_payload(&path, title_id)?;
        // First all of it for the checksum: a damaged file must not cost the user the game that runs.
        check_payload(&self.machine.mem, &mut zstd_reader(&mut file).map_err(damaged)?)?;
        file.seek(SeekFrom::Start(HEADER_SIZE as u64)).map_err(damaged)?;
        phases.end("check of the file");
        self.read_all(&mut zstd_reader(file).map_err(damaged)?, &mut phases)
    }
}

/// The file behind its header.
fn open_payload(path: &Path, title_id: u64) -> Result<HostFile, StateError> {
    let mut file = HostFile::open(path, OpenMode::Read).map_err(damaged)?;
    match Header::read(&mut file).map_err(damaged)? {
        Some(header) if header.loads(title_id) => Ok(file),
        Some(header) if header.title_id != title_id => Err(StateError::Invalid("the state is of another title")),
        Some(header) => {
            log::error!("The state is of {} and has version {}, this is {VERSION}", header.build, header.version);
            Err(StateError::Invalid("the state is of another version of the app"))
        }
        None => Err(StateError::Invalid("the file is no save state of this app")),
    }
}

fn damaged(error: io::Error) -> StateError {
    log::error!("Save state: {error}");
    match error.kind() {
        io::ErrorKind::UnexpectedEof => StateError::Truncated,
        _ => StateError::Invalid("the save state is damaged"),
    }
}

/// The state without RAM.
fn read_part(data: &mut impl Read) -> Result<Vec<u8>, StateError> {
    let mut len = [0; 8];
    data.read_exact(&mut len).map_err(damaged)?;
    let len = u64::from_le_bytes(len);
    let mut part = Vec::new();
    data.take(len).read_to_end(&mut part).map_err(damaged)?;
    if part.len() as u64 == len { Ok(part) } else { Err(StateError::Truncated) }
}

/// Reads to the end, where a compressed file has its checksum.
fn check_payload(mem: &GuestMemory, data: &mut impl Read) -> Result<(), StateError> {
    let state = read_part(data)?;
    let console = Console::read(&mut StateReader::new(&state, StateMode::SaveState))?;
    let ram = io::copy(data, &mut io::sink()).map_err(damaged)?;
    let size: usize = regions(mem, console.mode).iter().map(|(_, region)| region.len()).sum();
    if ram == size as u64 { Ok(()) } else { Err(StateError::Truncated) }
}

fn read_ram(mem: &GuestMemory, mode: MemoryMode, data: &mut impl Read) -> Result<(), StateError> {
    let mut buffer = vec![0; COPY_SIZE];
    for (addr, region) in regions(mem, mode) {
        for at in (0..region.len()).step_by(COPY_SIZE) {
            let part = &mut buffer[..COPY_SIZE.min(region.len() - at)];
            data.read_exact(part).map_err(damaged)?;
            mem.write_phys(addr.offset(at as u32), part);
        }
    }
    Ok(())
}
