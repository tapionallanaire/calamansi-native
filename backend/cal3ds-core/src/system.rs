// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/core.cpp and core.h. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-system`: System object: boot, run loop, reset, shutdown and save states.
//!
//! Boot, run loop, reset and shutdown (`core.cpp`). Owns everything; there are no globals.
//!
//! - `schedule` gives the cores their slices.
//! - `events` is what the console does at a VBlank and at a tick of the DSP.
//!
//! - `pending_work` is what GDB and scripts ask while the limiter waits.
//!
//! A reset makes a new [`Machine`], but keeps the memory and the GPU, which are put back to how they were before the
//! first boot: a [`BackendHandle`] has the GPU, and the GPU has the windows of the app. The memory is that of a New 3DS
//! also for an Old one, as in the C++, so that a reset or a state can change the model; see [`regions`].

pub(crate) mod events;
pub(crate) mod pending_work;
mod schedule;
#[cfg(test)]
mod tests;

use cal3ds_api::gpu::{GpuPort, Screenshot};
use cal3ds_api::host::{Display, Host, HostCommand, HostEvent, NativeWindow};
use cal3ds_api::pacing::Pacing;
use cal3ds_api::regions::{FCRAM_PADDR, FCRAM_SIZE, N3DS_EXTRA_RAM_PADDR};
use cal3ds_api::settings::AudioEmulation;
use cal3ds_api::{CpuState, KResult, PAddr, Settings, StateMode, StateReader, StateWriter};
use cal3ds_common::files::{self, UserDirs, UserPath};
use cal3ds_common::hitch_tracker;
use cal3ds_common::settings;
use cal3ds_cpu::fast_exec_arm::FastInterpreter;
use cal3ds_cpu::interface::exception::ExceptionHandler;
use cal3ds_cpu::interface::{CpuCore, ExclusiveMonitor};
use cal3ds_cpu::jit_glue::JitCore;
use cal3ds_cpu::nce_host::{NceCore, NceSession, native_execution_wanted};
use cal3ds_cpu::ref_exec::RefInterpreter;
use cal3ds_fs::LoadError;
use cal3ds_fs::unique::UniqueData;
use cal3ds_hle::am::Am;
use cal3ds_hle::applet_manager::{DeliverArg, InitialSetup};
use cal3ds_hle::applets::HostReply;
use cal3ds_hle::apt::Apt;
use cal3ds_hle::bundled_mods::BundledMods;
use cal3ds_hle::cam::Cam;
use cal3ds_hle::cfg::PreferredRegions;
use cal3ds_hle::fs::Fs;
use cal3ds_hle::gsp::ShaderCacheCrash;
use cal3ds_hle::hid::Hid;
use cal3ds_hle::loader_api::{AppLoader, Chainload, Loaders};
use cal3ds_hle::mic::Mic;
use cal3ds_hle::movie::{Movie, PlayMode};
use cal3ds_hle::nfc::Nfc;
use cal3ds_hle::plgldr::{MemoryStrategy, Plgldr, PluginContext};
use cal3ds_hle::services::{self, LleModules};
use cal3ds_hle::sm::HostStateTransfer;
use cal3ds_kernel::ipc::IpcRecord;
use cal3ds_kernel::machine::{MachineParts, ShutdownRequest};
use cal3ds_kernel::perf::{FrameLimiter, PerfResults, PerfStats};
use cal3ds_kernel::process::{MemoryMode, New3dsCapabilities, New3dsMemoryMode, Process, initial_time};
use cal3ds_kernel::timing::{Timing, initial_ticks};
use cal3ds_kernel::{Kernel, Machine};
use cal3ds_mem::{GuestMemory, GuestSlice};
use cal3ds_net::room::GameInfo;
use cal3ds_net::room_member::RoomMember;
use cal3ds_pica::rasterizer::LoadProgress;
use cal3ds_video::frame_liveness::FrameLiveness;
use cal3ds_video::frame_output::create_renderer;
use cal3ds_video::gpu::{Decoder, Gpu};
use cal3ds_video::layout::FramebufferLayout;
use cal3ds_vulkan::renderer::{VulkanParts, VulkanRenderer};
use parking_lot::Mutex;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use crate::cheats::Cheats;
use crate::dumping::Dumper;
use crate::gdbstub::GdbStub;
use crate::loader::LOADERS;
use crate::rpc::RpcServer;
use crate::run_ahead::RunAhead;
use crate::session::{BackendHandle, MovieRequest, OpenError, OpenRequest, RunOutcome};
use pending_work::PendingWork;
use schedule::MAX_CORES;
use schedule::tally::SliceTally;
use schedule::{DebugNotes, Rounds, Watch};

/// How long a paused or stopped console waits for a command in one call of `run_frame`.
const PAUSED_WAIT: Duration = Duration::from_millis(10);
/// How long a save state waits for work in flight.
const STATE_PATIENCE: Duration = Duration::from_secs(5);
/// A press of HOME lasts this many VBlanks. `apt` asks for the button at about the same rate.
const HOME_VBLANKS: u8 = 6;

/// One ARM11 core. Beside the machine, not in it, so that a core can run while it borrows the machine.
pub struct CoreSlot {
    pub cpu: Box<dyn CpuCore>,
    pub state: CpuState,
}

/// What `Backend` takes from units above the kernel, so that a test can boot with a part of it.
#[derive(Clone, Copy)]
pub(crate) struct Parts {
    pub loaders: Loaders,
    /// `services::init`
    pub services: fn(&mut Machine, u64, bool, bool) -> KResult,
    pub cheats: fn(&mut Machine),
}

const PARTS: Parts = Parts { loaders: LOADERS, services: services::init, cheats: Cheats::install };

/// What makes the console and stays the same over a reset.
struct Setup {
    parts: Parts,
    path: PathBuf,
    game_card: Option<PathBuf>,
    room: Option<Arc<RoomMember>>,
    nce_runner: Option<PathBuf>,
    dirs: UserDirs,
    cache_dir: PathBuf,
    bundled_mods: PathBuf,
    driver: Option<Arc<libloading::Library>>,
    host: Arc<dyn Host>,
}

/// The console a title asks for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Plan {
    pub program_id: u64,
    pub mode: MemoryMode,
    /// What the title was made for. A New 3DS shows it that much memory.
    app_mode: MemoryMode,
    caps: New3dsCapabilities,
}

/// What a title leaves for the next one.
#[derive(Default)]
struct Carried {
    deliver_arg: Option<DeliverArg>,
    sys_menu_arg: Option<[u8; 0x40]>,
    wireless_reboot: Vec<u8>,
    plugin: Option<PluginContext>,
    records: Option<(bool, Vec<IpcRecord>)>,
    /// Globals of the C++, so they are the same before and after.
    mods: Option<Box<BundledMods>>,
    movie: Option<Box<Movie>>,
    cheats: Option<Box<Cheats>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StateOp {
    Save,
    Load,
}

/// In [`Machine::ext`]: a program ended with an error (`Hooks::guest_error`), its code and what it said.
struct GuestFailure(Option<u32>, String);

/// Pictures and sound that wait for the video file.
#[derive(Default)]
struct Recorded {
    frames: Vec<Screenshot>,
    samples: Vec<[i16; 2]>,
}

pub struct Backend {
    /// 2 on an Old 3DS, 4 on a New 3DS.
    pub(crate) cores: Vec<CoreSlot>,
    pub(crate) machine: Machine,
    /// One for all cores: a store by one breaks the reservation of the others.
    pub(crate) monitor: Arc<ExclusiveMonitor>,
    pub(crate) commands: Receiver<HostCommand>,
    pub(crate) sender: Sender<HostCommand>,
    pub(crate) limiter: FrameLimiter,
    pub(crate) run_ahead: RunAhead,
    pub(crate) gdb: Option<GdbStub>,
    pub(crate) rpc: Option<RpcServer>,
    pub(crate) dumper: Option<Dumper>,
    /// Tells the wait for the next frame that `gdb` or `rpc` have something to do.
    pub(crate) work: Arc<PendingWork>,
    pub(crate) paused: bool,

    /// After the machine: the modules are gone before the GPU is.
    pub(crate) video: Arc<Gpu>,
    /// Its state before the first boot.
    video_at_start: Vec<u8>,
    pub(crate) loader: Box<dyn AppLoader>,
    setup: Setup,
    /// As the machine was made; the setting only counts for the next one.
    pub(crate) has_lle_dsp: bool,
    /// Number of the title's process, which the cheats go to.
    pub(crate) title_process: u32,
    /// For checkpoints of Run-Ahead.
    pub(crate) transfer: HostStateTransfer,
    pub(crate) checkpoints: u8,
    /// Shares the memory with the process that runs code of the guest, so it is there from the start of the session, or
    /// not at all. Its cores are only used while the settings ask for it.
    nce: Option<Arc<NceSession>>,
    rounds: Rounds,
    /// Of the host. Those of the machine may have another speed limit, and always have the model that it is.
    base_settings: Arc<Settings>,
    pub(crate) exceptions: ExceptionHandler,
    pub(crate) watch: Watch,
    tally: SliceTally,
    recorded: Arc<Mutex<Recorded>>,
    /// Run-Ahead had a turn since it was last taken back. Until then nobody asks it anything.
    pub(crate) run_ahead_engaged: bool,
    pub(crate) pending_state: Option<(StateOp, u32, Instant)>,
    home_vblanks: u8,
    /// A program stopped with an error in this slice, which nobody was told yet.
    failed: Option<GuestFailure>,
    /// The session is over.
    over: bool,
}

impl Backend {
    /// Second window: the bottom screen on a device with two.
    pub fn open(
        request: OpenRequest,
        host: Arc<dyn Host>,
        windows: [Option<NativeWindow>; 2],
    ) -> Result<Self, OpenError> {
        Self::open_with(request, host, windows, PARTS)
    }

    pub(crate) fn open_with(
        request: OpenRequest,
        host: Arc<dyn Host>,
        [window, second_window]: [Option<NativeWindow>; 2],
        parts: Parts,
    ) -> Result<Self, OpenError> {
        let settings = request.settings;
        let dirs = UserDirs::new(request.user_dir);
        cal3ds_fs::aes_keys::init_keys(&dirs);
        // Sets the console that the files on the SD card belong to.
        UniqueData::load(&dirs);
        settings::log_settings(&settings);
        settings::log_storage(&settings, &dirs);
        cal3ds_audio::output::on_report(hitch_tracker::note_audio_output);

        let setup = Setup {
            parts,
            path: request.dump,
            game_card: request.game_card,
            room: request.room,
            nce_runner: request.nce_runner,
            dirs,
            cache_dir: request.cache_dir,
            bundled_mods: request.bundled_mods.unwrap_or_default(),
            driver: request.driver,
            host,
        };
        let mut loader = setup.open_loader(&setup.path, &settings)?;
        let plan = Plan::of(&mut *loader, &settings, None, None)?;

        let pacing = Arc::<Pacing>::default();
        let (mem, video, nce) = setup.make_hardware(&plan, &settings, &pacing, window)?;
        if second_window.is_some() {
            video.set_window(Display::Secondary, second_window);
        }
        let mut video_at_start = Vec::new();
        video.save(&mut StateWriter::new(&mut video_at_start, StateMode::SaveState));

        let mut movie = Movie::new();
        if let Some(MovieRequest { path, record_as, read_only }) = &request.movie {
            movie.set_read_only(*read_only);
            match record_as {
                Some(_) => movie.prepare_recording(&settings),
                None => movie.prepare_playback(path),
            }
        }
        let ticks = movie.start_time().map(|(_, ticks)| ticks);

        let mut limiter = FrameLimiter::new(pacing.clone());
        limiter.configure(&settings);
        let (sender, commands) = channel();
        let (cores, rounds) = setup.make_cores(&plan, &settings, nce.as_ref());
        let mut backend = Self {
            cores,
            machine: setup.bare_machine(&plan, &settings, mem, video.clone(), pacing, ticks),
            monitor: Arc::new(ExclusiveMonitor::new(core_count(plan.mode))),
            commands,
            sender,
            limiter,
            run_ahead: RunAhead::default(),
            gdb: None,
            rpc: None,
            dumper: None,
            work: Arc::default(),
            paused: false,
            video,
            video_at_start,
            loader,
            setup,
            has_lle_dsp: false,
            title_process: 0,
            transfer: HostStateTransfer::new(),
            checkpoints: 0,
            nce,
            rounds,
            base_settings: settings,
            exceptions: ExceptionHandler::default(),
            watch: Watch::default(),
            tally: SliceTally::default(),
            recorded: Arc::default(),
            run_ahead_engaged: false,
            pending_state: request.start_state.map(|slot| (StateOp::Load, slot, Instant::now())),
            home_vblanks: 0,
            failed: None,
            over: false,
        };
        backend.toggle_debugger();
        let carried = Carried { movie: Some(Box::new(movie)), ..Carried::default() };
        backend.start(&plan, carried, None)?;
        if let Some(movie) = request.movie {
            backend.start_movie(movie)?;
        }
        Ok(backend)
    }

    /// The title is loaded, and nothing of it has run.
    fn start_movie(&mut self, request: MovieRequest) -> io::Result<()> {
        let m = &mut self.machine;
        let (host, title_id) = (m.host.clone(), m.title_id);
        m.dsp.allow_mix_ahead(false);
        let movie = m.ext.get_mut::<Movie>().expect("put there by `start`");
        movie.on_finished(move || host.event(HostEvent::MovieOver));
        match request.record_as {
            Some(author) => {
                movie.record(&request.path, &author);
                movie.set_program(title_id);
            }
            None => movie.play(&request.path)?,
        }
        Ok(())
    }

    pub fn handle(&self) -> BackendHandle {
        BackendHandle::new(self.sender.clone(), self.machine.gpu.clone())
    }
    /// Once after [`Self::open`], for a host that shows how far it is: see [`Gpu::load_disk_resources`]. The settings of the
    /// title are in force. `progress` may be called on any thread.
    pub fn load_shader_cache(&self, stop: &AtomicBool, progress: LoadProgress<'_>) {
        self.video.load_disk_resources(stop, progress);
    }
    pub fn machine(&mut self) -> &mut Machine {
        &mut self.machine
    }
    pub fn cheats(&mut self) -> Option<&mut Cheats> {
        self.machine.ext.get_mut()
    }

    /// Builds the console in the bare machine and starts the title in it (`System::Init` and the rest of `Load`). With
    /// `state` the modules are made for a state that is about to be read. The title is loaded for that as well: the state
    /// replaces its process, but not what the loader leaves with `fs` (the title's own RomFS) and in [`Machine::ext`]
    /// (`BootCode`).
    fn start(&mut self, plan: &Plan, carried: Carried, state: Option<LleModules>) -> Result<(), OpenError> {
        let m = &mut self.machine;
        let loading = state.is_some();
        self.has_lle_dsp = m.settings.audio_emulation != AudioEmulation::Hle;
        m.register_kernel_events();
        m.kernel.scheduler.on_thread_waits = Some(hitch_tracker::note_guest_thread_waits);
        let movie_time = carried.movie.as_ref().and_then(|movie| movie.start_time()).map(|(time, _)| time);
        m.kernel.init_memory(plan.mode, Some(initial_time(&m.settings, movie_time)));
        m.kernel.init_resource_limits();
        m.start_shared_page();
        events::register(m);
        m.hooks.guest_error.push(|m, code, text| m.ext.insert(GuestFailure(code, text.into())));
        schedule::hook_debugger(m);
        if self.gdb.is_some() {
            m.ext.insert(DebugNotes::default());
        }

        m.ext.insert(self.setup.parts.loaders);
        m.ext.insert(PreferredRegions(self.loader.preferred_regions()));
        m.ext.insert(self.video.clone());
        let mods = carried.mods.map_or_else(|| BundledMods::new(self.setup.bundled_mods.clone()), |mods| *mods);
        m.ext.insert(mods);
        if let Some(cheats) = carried.cheats {
            m.ext.insert(*cheats);
        }
        if let Some(room) = &self.setup.room {
            m.ext.insert(room.clone());
        }
        if self.loader.is_initial_setup() {
            m.ext.insert(InitialSetup);
        }
        let plays_movie = carried.movie.as_ref().is_some_and(|movie| movie.mode() != PlayMode::None);
        m.dsp.allow_mix_ahead(!plays_movie);
        if let Some(movie) = carried.movie {
            m.ext.insert(*movie);
        }
        if let Some(lle) = state {
            m.ext.insert(lle);
        }
        let allows_lle = !self.loader.is_initial_setup();
        (self.setup.parts.services)(m, plan.program_id, allows_lle, loading)
            .map_err(|_| OpenError::Load(LoadError::Error))?;
        m.with::<Fs, _>(|fs, _| fs.set_gamecard(self.setup.game_card.clone()));

        m.kernel.apply_memory_layout(plan.program_id, plan.app_mode, plan.caps);
        if plan.mode.is_new_3ds() {
            m.kernel.set_running_804mhz(&mut m.timing, plan.caps.clock_804mhz);
        }

        self.apply_plugin_settings();
        let m = &mut self.machine;
        // What is carried through a reset. The plugin loader as the title left it, which may have changed its settings.
        m.with::<Apt, _>(|apt, _| {
            let manager = apt.manager();
            if carried.deliver_arg.is_some() {
                manager.set_deliver_arg(carried.deliver_arg);
            }
            if carried.sys_menu_arg.is_some() {
                manager.set_sys_menu_arg(carried.sys_menu_arg);
            }
            apt.set_wireless_reboot_info(carried.wireless_reboot);
        });
        if let Some(plugin) = carried.plugin {
            m.with::<Plgldr, _>(|plgldr, _| *plgldr.context() = plugin);
        }
        if let Some((recording, records)) = carried.records {
            (m.kernel.ipc.recording, m.kernel.ipc.records) = (recording, records);
        }
        self.find_titles();

        let m = &mut self.machine;
        let process = self.loader.load(m).map_err(|error| {
            log::error!("Failed to load the title: {error:?}");
            open_error(error)
        })?;
        self.title_process = m.kernel.get::<Process>(process.id()).map_or(0, |process| process.id);
        m.kernel.set_process_on(0, process);
        m.title_id = self.loader.program_id().unwrap_or_else(|error| {
            log::error!("Failed to find the title id: {error:?}");
            0
        });
        (self.setup.parts.cheats)(m);
        self.connect_cheats();

        self.tell_notice();
        let m = &mut self.machine;
        m.perf = PerfStats::new(m.title_id, m.pacing.clone());
        m.perf.record_to(m.settings.record_frame_times.then(|| m.dirs.get(UserPath::Log)));
        m.perf.begin_system_frame();
        self.limiter.sync(m.timing.global_time_us());

        // Last: its requests use all of the rest.
        if !self.base_settings.enable_rpc_server {
            self.rpc = None;
        } else if self.rpc.is_none() {
            self.rpc =
                RpcServer::listen(self.work.clone()).inspect_err(|error| log::error!("RPC server: {error}")).ok();
        }
        self.listen_in_waits();
        Ok(())
    }

    /// What the bundled mods have to say to the user.
    pub(crate) fn tell_notice(&mut self) {
        let m = &mut self.machine;
        if let Some(notice) = m.ext.get_mut::<BundledMods>().and_then(BundledMods::take_notice) {
            m.host.event(HostEvent::Message(notice));
        }
    }

    pub(crate) fn connect_cheats(&mut self) {
        if let Some(cheats) = self.machine.ext.get_mut::<Cheats>() {
            cheats.connect(self.title_process);
        }
    }

    /// `LoadAMTitles`: what comes with the title counts as installed.
    pub(crate) fn find_titles(&mut self) {
        let is_bundle = |path: &PathBuf| {
            let archive = files::open_random(path).and_then(cal3ds_common::container::TarArchive::open);
            archive.is_ok_and(|archive| archive.is_some())
        };
        let bundle = self.setup.game_card.iter().chain([&self.setup.path]).find(|path| is_bundle(path));
        self.machine.with::<Am, _>(|am, m| {
            if let Some(bundle) = bundle {
                am.register_bundle(bundle);
            }
            am.scan_for_all_titles(m);
        });
    }

    /// Handles commands, runs to the next VBlank and waits for its time. With Run-Ahead it also runs the frames
    /// ahead and takes them back.
    ///
    /// After [`RunOutcome::Fault`] it can be called again, if the user wants to go on. An instruction that the
    /// processor does not have fails again then.
    pub fn run_frame(&mut self) -> RunOutcome {
        while let Ok(command) = self.commands.try_recv() {
            self.handle_command(command);
        }
        if self.over {
            return RunOutcome::Exited;
        }
        self.poll_rpc();
        if self.paused {
            self.poll_gdb();
            self.handle_pending_state();
            return self.wait_for_command();
        }
        self.follow_speed_limit();
        loop {
            self.poll_gdb();
            self.handle_pending_state();
            let goes_on = self.run_slice(false);
            // What the slice left, before more events.
            if let Some(GuestFailure(code, text)) = self.failed.take() {
                if self.take_back_fault() {
                    continue;
                }
                self.machine.host.event(HostEvent::GuestError { code, text });
                return RunOutcome::Fault;
            }
            if let Some(crash) = self.machine.ext.take::<ShaderCacheCrash>() {
                self.machine.host.event(HostEvent::ShaderCacheCrash { title_id: crash.title_id });
                return RunOutcome::Fault;
            }
            if self.machine.ext.take::<ShutdownRequest>().is_some() {
                self.finish();
                return RunOutcome::Exited;
            }
            if self.machine.ext.get::<Chainload>().is_some() {
                self.reset_or_fail();
                return if self.over { RunOutcome::Fault } else { RunOutcome::Frame };
            }
            if !goes_on {
                self.finish_wait();
                if self.uses_run_ahead() {
                    self.run_ahead_engaged = true;
                    self.run_ahead_boundary();
                }
                return RunOutcome::Frame;
            }
        }
    }

    fn wait_for_command(&mut self) -> RunOutcome {
        if self.has_listener() {
            // A debugger asks many small things in a row. The commands of the app are looked at right after.
            self.work.wait_until(Instant::now() + PAUSED_WAIT);
            return if self.over { RunOutcome::Exited } else { RunOutcome::Paused };
        }
        match self.commands.recv_timeout(PAUSED_WAIT) {
            Ok(command) => self.handle_command(command),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => unreachable!("the backend has a sender"),
        }
        if self.over { RunOutcome::Exited } else { RunOutcome::Paused }
    }

    fn handle_command(&mut self, command: HostCommand) {
        if self.over {
            return;
        }
        match command {
            HostCommand::Keyboard { text, button } => self.reply(HostReply::Keyboard { text, button }),
            HostCommand::Mii(which) => self.reply(HostReply::Mii(which)),
            HostCommand::Settings(settings) => self.apply_settings(settings),
            HostCommand::SaveState(slot) => self.ask_for_state(StateOp::Save, slot),
            HostCommand::LoadState(slot) => self.ask_for_state(StateOp::Load, slot),
            HostCommand::Amiibo(Some(dump)) => {
                if self.machine.with::<Nfc, _>(|nfc, m| nfc.put_tag_file(m, &dump)) != Some(true) {
                    self.tell("The amiibo cannot be used now".into());
                }
            }
            HostCommand::Amiibo(None) => {
                self.machine.with::<Nfc, _>(|nfc, m| nfc.take_tag(m));
            }
            HostCommand::ReloadCheats => self.reload_cheats(),
            HostCommand::Pause(on) => self.pause(on),
            HostCommand::IgnoreErrors(on) => self.exceptions.ignore = on,
            HostCommand::Record(Some(path)) => {
                if let Err(error) = self.start_dumping(&path) {
                    self.tell(format!("Cannot record: {error}"));
                }
            }
            HostCommand::Record(None) => self.stop_dumping(),
            HostCommand::StopMovie => {
                if let Some(movie) = self.machine.ext.get_mut::<Movie>().filter(|movie| movie.mode() != PlayMode::None)
                {
                    movie.stop();
                    self.machine.dsp.allow_mix_ahead(true);
                    self.machine.host.event(HostEvent::MovieOver);
                }
            }
            HostCommand::Home => {
                self.home_vblanks = HOME_VBLANKS;
                self.hold_home(true);
            }
            HostCommand::Reset => {
                // The setup of an Artic console cannot be done twice.
                if self.loader.is_initial_setup() {
                    self.finish();
                } else {
                    self.reset_or_fail();
                }
            }
            HostCommand::Stop => self.finish(),
        }
    }

    fn reply(&mut self, reply: HostReply) {
        self.machine.with::<Apt, _>(|apt, _| apt.manager().host_reply(reply));
    }
    fn state_done(&self, error: Option<String>) {
        if let Some(error) = &error {
            log::error!("{error}");
        }
        self.machine.host.event(HostEvent::StateDone { error });
    }
    fn tell(&self, text: String) {
        log::warn!("{text}");
        self.machine.host.event(HostEvent::Message(text));
    }
    fn hold_home(&mut self, on: bool) {
        self.machine.with::<Hid, _>(|hid, _| {
            let mut input = hid.input_override();
            input.home = on;
            hid.set_input_override(input);
        });
    }
    fn reload_cheats(&mut self) {
        let m = &mut self.machine;
        if let Some(cheats) = m.ext.get_mut::<Cheats>() {
            cheats.reload(&m.dirs, m.title_id);
        }
    }
    fn pause(&mut self, on: bool) {
        if std::mem::replace(&mut self.paused, on) == on {
            return;
        }
        hitch_tracker::note_paused(on);
        // What is left in the output must not go on sounding.
        let mut settings = Settings::clone(&self.machine.settings);
        if on {
            settings.volume = 0.0;
        }
        self.machine.dsp.apply_settings(&settings);
        self.machine.dsp.pause(on);
        self.machine.with::<Mic, _>(|mic, m| mic.pause(m, on));
        if !on {
            self.machine.perf.begin_system_frame();
            // Nothing came to an end meanwhile, so what it waits for has all of its time.
            if let Some((_, _, since)) = &mut self.pending_state {
                *since = Instant::now();
            }
        }
    }
    /// The end of the session. The next calls do nothing.
    fn finish(&mut self) {
        self.over = true;
        self.machine.host.event(HostEvent::Exited);
    }

    pub(crate) fn ask_for_state(&mut self, what: StateOp, slot: u32) {
        if self.pending_state.is_some() {
            self.state_done(Some("A pending save state operation has not finished yet".into()));
        } else {
            self.pending_state = Some((what, slot, Instant::now()));
        }
    }
    /// Saves or loads once nothing of the host is in flight. The game goes on meanwhile, or that would never end.
    fn handle_pending_state(&mut self) {
        let Some((what, slot, since)) = self.pending_state else { return };
        if !self.is_settled() {
            if !self.paused && since.elapsed() > STATE_PATIENCE {
                self.pending_state = None;
                self.state_done(Some("Cannot perform save state operation due to pending async operations".into()));
            }
            return;
        }
        self.pending_state = None;
        self.take_back_run_ahead();
        log::info!("Begin to {what:?} slot {slot}");
        let result = match what {
            StateOp::Save => self.save_slot(slot).map_err(|error| error.to_string()),
            StateOp::Load => self.load_slot(slot).map_err(|error| error.to_string()),
        };
        match result {
            Ok(()) => {
                log::info!("{what:?} of slot {slot} completed");
                self.state_done(None);
            }
            Err(error) => self.state_done(Some(format!("{what:?} of slot {slot} failed: {error}"))),
        }
        self.limiter.wait_once();
        self.machine.perf.begin_system_frame();
    }

    /// Whether the end of a frame belongs to Run-Ahead.
    pub(crate) fn uses_run_ahead(&self) -> bool {
        self.run_ahead_engaged || self.machine.settings.run_ahead_frames > 0
    }
    fn take_back_run_ahead(&mut self) {
        if std::mem::take(&mut self.run_ahead_engaged) {
            self.run_ahead_disengage();
        }
    }

    /// After a state that broke the console.
    pub(crate) fn start_over(&mut self) {
        let result = self.rebuild(None);
        self.end_unless(result);
    }
    fn reset_or_fail(&mut self) {
        let result = self.reset();
        self.end_unless(result);
    }
    fn end_unless(&mut self, started: Result<(), OpenError>) {
        if let Err(error) = started {
            log::error!("The title did not start again: {error}");
            self.machine.host.event(HostEvent::GuestError { code: None, text: error.to_string() });
            self.over = true;
        }
    }
    /// Starts the title again, or the one of a `Chainload` in the machine, and keeps what outlives a reset.
    pub fn reset(&mut self) -> Result<(), OpenError> {
        self.take_back_run_ahead();
        let chainload = self.machine.ext.take::<Chainload>().map(|chainload| *chainload).unwrap_or_default();
        if !chainload.path.as_os_str().is_empty() {
            self.setup.path = chainload.path;
        }
        let carried = self.carry();
        self.restart(chainload.memory_mode, carried, None)
    }
    /// (The C++ keeps these because it cannot jump between titles in another way.)
    fn carry(&mut self) -> Carried {
        let m = &mut self.machine;
        let mut carried = Carried::default();
        m.with::<Apt, _>(|apt, _| {
            carried.deliver_arg = apt.manager().take_deliver_arg();
            carried.sys_menu_arg = apt.manager().sys_menu_arg();
            carried.wireless_reboot = apt.wireless_reboot_info().to_vec();
        });
        carried.plugin = m.with::<Plgldr, _>(|plgldr, _| plgldr.context().clone());
        self.carry_globals(carried)
    }
    fn carry_globals(&mut self, carried: Carried) -> Carried {
        let m = &mut self.machine;
        Carried {
            records: Some((m.kernel.ipc.recording, std::mem::take(&mut m.kernel.ipc.records))),
            mods: m.ext.take(),
            movie: m.ext.take(),
            cheats: m.ext.take(),
            ..carried
        }
    }

    /// For a state: `mode` and `lle` are of the console it was saved on. `None` starts the title anew, without what the
    /// last one left.
    pub(crate) fn rebuild(&mut self, state: Option<(MemoryMode, LleModules)>) -> Result<(), OpenError> {
        let carried = self.carry_globals(Carried::default());
        let (mode, lle) = state.unzip();
        self.restart(mode, carried, lle)
    }

    fn restart(
        &mut self,
        mode: Option<MemoryMode>,
        carried: Carried,
        state: Option<LleModules>,
    ) -> Result<(), OpenError> {
        self.stop_dumping();
        // The loader says which title comes next, if that has a name.
        self.setup.tell_title_is_over();
        // A program can switch the plugin loader for good.
        let plugins = self.machine.settings.plugin_loader_enabled;
        if self.base_settings.plugin_loader_enabled != plugins {
            Arc::make_mut(&mut self.base_settings).plugin_loader_enabled = plugins;
        }
        // A state has the model it was saved on. Any other start takes the one of the settings, and takes back the speed
        // that a program chose.
        let model = mode.filter(|_| state.is_some()).map_or(self.base_settings.is_new_3ds, MemoryMode::is_new_3ds);
        let settings = with_model(&self.base_settings, model);
        self.loader = self.setup.open_loader(&self.setup.path, &settings)?;
        let plan = Plan::of(&mut *self.loader, &settings, mode, carried.plugin.as_ref())?;
        let (mem, pacing, video) = (self.machine.mem.clone(), self.machine.pacing.clone(), self.video.clone());
        let ticks = carried.movie.as_ref().and_then(|movie| movie.start_time()).map(|(_, ticks)| ticks);
        let machine = self.setup.bare_machine(&plan, &settings, mem.clone(), video.clone(), pacing, ticks);
        // The old one closes its files before the title opens them again.
        drop(std::mem::replace(&mut self.machine, machine));
        video.clear_all(false);
        let mut start = StateReader::new(&self.video_at_start, StateMode::SaveState);
        video.load(&mut start).expect("the GPU reads what it wrote");
        video.apply_settings(&settings, plan.program_id);
        mem.reset_for_state_load();
        clear_memory(&mem, plan.mode);
        // The recompiler is there once in the process, so the old cores go first.
        self.cores.clear();
        (self.cores, self.rounds) = self.setup.make_cores(&plan, &settings, self.nce.as_ref());
        self.monitor = Arc::new(ExclusiveMonitor::new(self.cores.len()));
        self.watch.forget_processes();
        self.home_vblanks = 0;
        self.start(&plan, carried, state)
    }

    /// Between frames only.
    pub fn apply_settings(&mut self, settings: Arc<Settings>) {
        self.take_back_run_ahead();
        let before = std::mem::replace(&mut self.base_settings, settings.clone());
        let m = &mut self.machine;
        if before.frame_limit != settings.frame_limit {
            m.frame_limit_override = None;
        }
        // Another model counts from the next reset on.
        m.settings = with_model(&settings, m.settings.is_new_3ds);
        self.follow_speed_limit();

        self.toggle_debugger();
        self.listen_in_waits();
        // The handlers for bad accesses follow `enable_exception_handler`.
        self.watch.forget_processes();
        let m = &mut self.machine;
        let settings = m.settings.clone();
        self.limiter.configure(&settings);
        m.gpu.apply_settings(&settings, m.title_id);
        m.timing.set_clock_percent(settings.cpu_clock_percentage as u32);
        if !self.paused {
            m.dsp.apply_settings(&settings);
        }
        if before.factor_3d != settings.factor_3d {
            m.kernel.set_3d_slider_value(settings.factor_3d as f32 / 100.0);
        }
        // `hid`, `ir` and `apt` ask the host each time, so only these two have devices of their own.
        // They are opened anew for that, so not for the settings of others: turbo speed is one.
        let cameras = |settings: &Settings| settings.cameras.clone();
        if cameras(&before) != cameras(&settings) {
            m.with::<Cam, _>(|cam, m| cam.reload(m));
        }
        let microphone = |settings: &Settings| (settings.input_type, settings.input_device.clone());
        if microphone(&before) != microphone(&settings) {
            m.with::<Mic, _>(|mic, m| mic.reload(m));
        }
        self.apply_plugin_settings();
    }
    pub(crate) fn apply_plugin_settings(&mut self) {
        self.machine.with::<Plgldr, _>(|plgldr, m| {
            let context = plgldr.context();
            context.enabled = m.settings.plugin_loader_enabled;
            context.allow_game_change = m.settings.allow_plugin_loader;
        });
    }
    /// The speed a program chose counts instead of that of the user until it takes it back.
    fn follow_speed_limit(&mut self) {
        let m = &mut self.machine;
        let limit = m.frame_limit_override.unwrap_or(self.base_settings.frame_limit);
        if m.settings.frame_limit != limit {
            m.settings = Arc::new(Settings { frame_limit: limit, ..Settings::clone(&m.settings) });
        }
    }
    fn toggle_debugger(&mut self) {
        let settings = &self.base_settings;
        if !settings.use_gdbstub {
            self.close_gdb();
            self.machine.ext.take::<DebugNotes>();
        } else if self.gdb.is_none() {
            let gdb = GdbStub::listen(settings.gdbstub_port, self.work.clone());
            self.gdb = gdb.inspect_err(|error| log::error!("GDB stub: {error}")).ok();
            if self.gdb.is_some() {
                self.machine.ext.insert(DebugNotes::default());
            }
        }
    }

    /// Since the last call.
    pub fn perf(&mut self) -> PerfResults {
        let m = &mut self.machine;
        // Emulated time goes back with Run-Ahead; that of what was shown does not.
        let now = m.perf.last_presented_us().unwrap_or_else(|| m.timing.global_time_us());
        let depth = if self.run_ahead_engaged { self.run_ahead.depth() } else { 0 };
        PerfResults { run_ahead_depth: depth, ..m.perf.take(now) }
    }

    /// Records picture and sound to a file until [`Self::stop_dumping`] or the end of the session.
    pub fn start_dumping(&mut self, path: &Path) -> Result<(), String> {
        self.stop_dumping();
        let m = &mut self.machine;
        // Vulkan draws them for the file, in a size of its own.
        let layout = self.video.with_core(|core| {
            let scale = core.renderer.frame_state()?.resolution_scale(&m.settings).rounded_up().max(1);
            Some(FramebufferLayout::from_scale(scale, false, false, &m.settings))
        });
        let (width, height) = match layout {
            Some(layout) => (layout.width, layout.height),
            None => m.gpu.screenshot().map(|shot| (shot.width, shot.height)).ok_or("the renderer gives no pictures")?,
        };
        self.dumper = Some(Dumper::start(path, &m.settings.video_encoder, width, height)?);
        let recorded = self.recorded.clone();
        m.dsp.set_recording(Some(Box::new(move |samples| recorded.lock().samples.extend_from_slice(samples))));
        let recorded = self.recorded.clone();
        self.video.with_core(|core| {
            core.renderer.set_frame_sink(Some(Box::new(move |frame| recorded.lock().frames.push(frame))));
        });
        Ok(())
    }
    pub fn stop_dumping(&mut self) {
        if self.dumper.is_none() {
            return;
        }
        self.machine.dsp.set_recording(None);
        self.video.with_core(|core| core.renderer.set_frame_sink(None));
        self.pass_on_recorded();
        if let Some(dumper) = self.dumper.take() {
            dumper.finish();
        }
    }
    fn pass_on_recorded(&mut self) {
        let Some(dumper) = &mut self.dumper else { return };
        let Recorded { frames, samples } = std::mem::take(&mut *self.recorded.lock());
        frames.into_iter().for_each(|frame| dumper.video(frame));
        if !samples.is_empty() {
            dumper.audio(&samples);
        }
    }

    /// For profiling: what `CpuCore::dump_block_locations` and `dump_translated_code` say of each core.
    pub fn dump_translated_code(&self, blocks: &mut dyn io::Write, code: &mut dyn io::Write) -> io::Result<()> {
        for (index, core) in self.cores.iter().enumerate() {
            core.cpu.dump_block_locations(index, blocks)?;
            core.cpu.dump_translated_code(index, code)?;
        }
        Ok(())
    }

    /// Every translated block of every core is out of date: a state was loaded.
    pub(crate) fn clear_code(&mut self) {
        for core in &mut self.cores {
            core.cpu.clear_code();
        }
    }
}

impl Drop for Backend {
    /// Modules go first, while the GPU and the memory they use still exist. The fields do that by their order; here is
    /// what still needs all of them.
    fn drop(&mut self) {
        self.take_back_run_ahead();
        self.rpc = None;
        self.close_gdb();
        self.stop_dumping();
        // A recording is saved.
        if let Some(movie) = self.machine.ext.get_mut::<Movie>() {
            movie.stop();
        }
        self.setup.tell_title_is_over();
        // Whoever waits for the next frame by hand waits no more.
        self.limiter.set_frame_advancing(false);
        if self.paused {
            hitch_tracker::note_paused(false);
        }
    }
}

impl Setup {
    /// What others show of the title goes away with it.
    fn tell_title_is_over(&self) {
        if let Some(room) = &self.room {
            room.send_game(&GameInfo::default());
        }
        // `mcu` of the next title takes the LED for dark, and only tells of changes.
        self.host.event(HostEvent::InfoLed([0, 0, 0, 0xFF]));
    }

    fn open_loader(&self, path: &Path, settings: &Settings) -> Result<Box<dyn AppLoader>, OpenError> {
        if !is_address(path) && !files::exists(path) {
            return Err(OpenError::NoDump);
        }
        (self.parts.loaders.open)(path, &self.dirs, settings).map_err(open_error)
    }

    fn make_hardware(
        &self,
        plan: &Plan,
        settings: &Arc<Settings>,
        pacing: &Arc<Pacing>,
        window: Option<NativeWindow>,
    ) -> Result<(Arc<GuestMemory>, Arc<Gpu>, Option<Arc<NceSession>>), OpenError> {
        let runner = self.nce_runner.as_deref().filter(|runner| native_execution_wanted(settings, runner));
        let memory = match runner {
            Some(_) => GuestMemory::with_descriptor(true)?,
            None => GuestMemory::new(true)?,
        };
        // For the model with the most cores, which a reset can bring.
        let nce = runner.and_then(|runner| NceSession::start(&memory, runner, MAX_CORES));
        // The driver of an Adreno takes no memory whose file is open.
        memory.close_backing_descriptor();
        let liveness = Arc::<FrameLiveness>::default();
        let vulkan = || {
            let renderer = VulkanRenderer::new(VulkanParts {
                memory: memory.clone(),
                settings: settings.clone(),
                pacing: pacing.clone(),
                liveness: liveness.clone(),
                dirs: Arc::new(self.dirs.clone()),
                title_id: plan.program_id,
                window,
                driver: self.driver.clone(),
            })?;
            Ok(Box::new(renderer) as _)
        };
        let renderer = create_renderer(&memory, settings, vulkan).map_err(OpenError::Vulkan)?;
        let gpu = Gpu::with_decoder(
            memory.clone(),
            renderer,
            settings.clone(),
            pacing.clone(),
            plan.program_id,
            Decoder::of(settings),
            liveness.clone(),
        );
        memory.bind_rasterizer(gpu.hooks());
        gpu.set_load_dir(self.dirs.path(UserPath::LoadDir));
        Ok((memory, gpu, nce))
    }

    fn make_cores(&self, plan: &Plan, settings: &Settings, nce: Option<&Arc<NceSession>>) -> (Vec<CoreSlot>, Rounds) {
        // The cores run in turns and share one recompiler.
        let jit = settings.use_cpu_jit.then(|| JitCore::new(Some(self.cache_dir.join("jit")))).flatten();
        let jit = jit.map(|jit| jit.for_title(plan.program_id));
        if settings.use_cpu_jit && jit.is_none() {
            log::warn!("The recompiler was asked for, but does not run here");
        }
        let nce = nce.filter(|nce| settings.use_native_execution && jit.is_some() && !nce.host().is_dead());
        if settings.use_native_execution && nce.is_none() {
            log::warn!("Native execution was asked for, but does not run in this session");
        }
        let make_emulated = || -> Box<dyn CpuCore> {
            match &jit {
                Some(jit) => Box::new(jit.clone()),
                None if settings.use_fastinterp => Box::new(FastInterpreter::new()),
                None => Box::new(RefInterpreter::new()),
            }
        };
        let make = || -> Box<dyn CpuCore> {
            match nce {
                Some(nce) => Box::new(NceCore::with_session(nce.clone(), make_emulated())),
                None => make_emulated(),
            }
        };
        let make = |_| CoreSlot { cpu: make(), state: CpuState::default() };
        ((0..core_count(plan.mode)).map(make).collect(), Rounds::new(nce.is_some()))
    }

    /// With nothing in it yet, not even memory layout or events: the one before it may still exist.
    fn bare_machine(
        &self,
        plan: &Plan,
        settings: &Arc<Settings>,
        mem: Arc<GuestMemory>,
        gpu: Arc<Gpu>,
        pacing: Arc<Pacing>,
        movie_ticks: Option<i64>,
    ) -> Machine {
        let cores = core_count(plan.mode);
        let ticks = movie_ticks.unwrap_or_else(|| initial_ticks(settings));
        let timing = Timing::new(cores, settings.cpu_clock_percentage as u32, ticks);
        let perf = PerfStats::new(plan.program_id, pacing.clone());
        let parts = MachineParts {
            kernel: Kernel::new(mem.clone(), cores),
            dsp: cal3ds_audio::open(mem.clone(), settings, pacing.clone()),
            mem,
            gpu,
            host: self.host.clone(),
            settings: settings.clone(),
            pacing,
            dirs: self.dirs.clone(),
        };
        Machine::new(parts, timing, perf)
    }
}

impl Plan {
    /// `firm_mode` is the memory layout that a program chose for the next one (a launch through FIRM). `plugin` is what it
    /// left for the plugin loader.
    fn of(
        loader: &mut dyn AppLoader,
        settings: &Settings,
        firm_mode: Option<MemoryMode>,
        plugin: Option<&PluginContext>,
    ) -> Result<Self, OpenError> {
        let program_id = loader.program_id().unwrap_or(0);
        let user = plugin.filter(|plugin| plugin.enabled).and_then(|plugin| plugin.user.as_ref());
        if user.is_some_and(|user| user.low_title_id == program_id as u32 && user.strategy == MemoryStrategy::Mode3) {
            loader.set_memory_mode(MemoryMode::Dev2);
        }
        let app_mode = match loader.memory_mode() {
            Ok(mode) => mode.unwrap_or(MemoryMode::Prod),
            Err(error) => {
                log::error!("Failed to determine the memory mode: {error:?}");
                return Err(open_error(error));
            }
        };
        let caps = loader.new_3ds_capabilities().map_err(open_error)?;
        if !settings.is_new_3ds && loader.is_new_3ds_exclusive() {
            return Err(OpenError::Load(LoadError::N3dsApplication));
        }
        // On the console the HOME menu goes through FIRM to start a title that needs another layout. Nobody does that
        // here, so it is made as if that had happened. The layout of a New 3DS serves all titles of the Old one.
        let same_model = |mode: &MemoryMode| mode.is_new_3ds() == settings.is_new_3ds;
        let mode = firm_mode.filter(same_model).unwrap_or(match (settings.is_new_3ds, caps.memory_mode) {
            (false, _) => app_mode,
            // Only the console's own ageing test is known to need it.
            (true, New3dsMemoryMode::Dev1) => MemoryMode::NewDev1,
            (true, _) => MemoryMode::NewProd,
        });
        Ok(Self { program_id, mode, app_mode, caps })
    }
}

fn core_count(mode: MemoryMode) -> usize {
    if mode.is_new_3ds() { MAX_CORES } else { 2 }
}

/// A console that serves the title, and no file.
fn is_address(path: &Path) -> bool {
    path.to_str().is_some_and(|path| path.starts_with("artic") && path.contains(":/"))
}

fn open_error(error: LoadError) -> OpenError {
    match error {
        LoadError::Encrypted => OpenError::Encrypted,
        LoadError::InvalidFormat => OpenError::BadFormat,
        LoadError::GbaTitle => OpenError::GbaTitle,
        LoadError::ArticDisconnected => OpenError::ArticDisconnected,
        error => OpenError::Load(error),
    }
}

fn with_model(settings: &Arc<Settings>, is_new_3ds: bool) -> Arc<Settings> {
    if settings.is_new_3ds == is_new_3ds {
        settings.clone()
    } else {
        Arc::new(Settings { is_new_3ds, ..Settings::clone(settings) })
    }
}

/// The RAM that a console of this mode has: an Old 3DS has half of the main memory, and not the extra one.
pub(crate) fn regions(mem: &GuestMemory, mode: MemoryMode) -> Vec<(PAddr, GuestSlice<'_>)> {
    let all = mem.regions().into_iter();
    all.filter_map(|(at, region)| match at.0 {
        _ if mode.is_new_3ds() => Some((at, region)),
        FCRAM_PADDR => Some((at, region.sub(0, FCRAM_SIZE as usize)?)),
        N3DS_EXTRA_RAM_PADDR => None,
        _ => Some((at, region)),
    })
    .collect()
}

/// As after switching the console on. What an Old 3DS does not have is left alone, or it would cost the host memory.
fn clear_memory(mem: &GuestMemory, mode: MemoryMode) {
    static ZEROES: [u8; 1 << 20] = [0; 1 << 20];
    for (at, region) in regions(mem, mode) {
        for offset in (0..region.len()).step_by(ZEROES.len()) {
            mem.write_phys(at.offset(offset as u32), &ZEROES[..ZEROES.len().min(region.len() - offset)]);
        }
    }
}
