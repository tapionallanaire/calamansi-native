// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/native.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `rf-delta-jni-session`: runs titles, one at a time, and what the app can do to the one that runs.

use cal3ds_api::Settings;
use cal3ds_api::host::{Display, HostCommand, HostEvent};
use cal3ds_api::settings::AppLayout;
use cal3ds_common::files::{UserDirs, UserPath};
use cal3ds_common::logging::{self, LogConfig, PROFILING, diagnostics};
use cal3ds_common::settings::{Field, PlayTime, Value, build, for_title};
use cal3ds_common::settings_files::{SettingsFiles, reset_native_execution_once};
use cal3ds_common::{hitch_tracker, host};
use cal3ds_core::host_input::GcAdapter;
use cal3ds_core::{
    BackendHandle, MovieRequest, OpenError, OpenRequest, RunOutcome, bundled_mods, loader, run_ahead_policy,
};
use cal3ds_cpu::nce_host::runner_path;
use cal3ds_fs::LoadError;
use cal3ds_hle::loader_api::FileType;
use cal3ds_kernel::perf::PerfResults;
use cal3ds_net::room_member::RoomMember;
use parking_lot::{Condvar, Mutex};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use super::rooms::Rooms;
use super::{BackendSession, settings_for};
use crate::host::AndroidHost;
use crate::runtime::{DebugHooks, DriverChoice, Surfaces, choose_driver, open_driver_redirected};

const LOG: &str = "Frontend";

/// Where things are on this device.
#[derive(Clone, Debug, Default)]
pub struct Places {
    /// The folder of the user: saves, settings, keys, states.
    pub user: PathBuf,
    pub cache: PathBuf,
    /// The app's own files, that the user does not see.
    pub files: PathBuf,
    pub native_libraries: PathBuf,
    /// Name of the app. Empty if the app listens to the sensors itself (`AndroidHost::motion_of_console`).
    pub package: String,
    pub api_level: i32,
}

/// How a run ended. The names are those of `Core::System::ResultStatus`, which the app has texts for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum RunResult {
    /// The app stopped it.
    Success,
    /// The program ended, or the user did not want to go on after an error.
    ShutdownRequested,
    ErrorGetLoader,
    ErrorLoader,
    ErrorLoader_ErrorEncrypted,
    ErrorLoader_ErrorInvalidFormat,
    ErrorLoader_ErrorGbaTitle,
    ErrorLoader_ErrorPatches,
    ErrorLoader_ErrorPatchesInvalidTitle,
    ErrorSystemFiles,
    ErrorArticDisconnected,
    ErrorN3DSApplication,
    /// No graphics, or no memory.
    ErrorUnknown,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ending {
    pub result: RunResult,
    /// For the log and the curious; the app has its own words for `result`.
    pub details: String,
}
impl From<RunResult> for Ending {
    fn from(result: RunResult) -> Self {
        Self { result, details: String::new() }
    }
}
impl From<OpenError> for Ending {
    fn from(error: OpenError) -> Self {
        use RunResult::*;
        let result = match &error {
            OpenError::NoDump => ErrorGetLoader,
            OpenError::Encrypted => ErrorLoader_ErrorEncrypted,
            OpenError::BadFormat => ErrorLoader_ErrorInvalidFormat,
            OpenError::GbaTitle => ErrorLoader_ErrorGbaTitle,
            OpenError::MissingSystemFiles(_) => ErrorSystemFiles,
            OpenError::ArticDisconnected => ErrorArticDisconnected,
            OpenError::Load(LoadError::Patches) => ErrorLoader_ErrorPatches,
            OpenError::Load(LoadError::PatchesInvalidTitle) => ErrorLoader_ErrorPatchesInvalidTitle,
            OpenError::Load(LoadError::N3dsApplication) => ErrorN3DSApplication,
            OpenError::Load(_) => ErrorLoader,
            OpenError::Vulkan(_) | OpenError::Io(_) => ErrorUnknown,
        };
        Self { result, details: error.to_string() }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Touch {
    Down([f32; 2]),
    Move([f32; 2]),
    Up,
}

/// The title that runs, from before it is loaded.
#[derive(Default)]
struct Running {
    title_id: u64,
    /// Of the files, with what the app changed since. Without the turbo speed.
    settings: Arc<Settings>,
    /// `None` while the title loads.
    handle: Option<BackendHandle>,
    stop: Arc<AtomicBool>,
    paused: bool,
    /// Whether to go on after an error.
    answer: Option<bool>,
    stats_wanted: bool,
    stats: Option<PerfResults>,
}

/// What the app says about settings, on top of the files.
#[derive(Clone, Default)]
struct OfTheApp {
    values: Vec<(String, Value)>,
    muted: bool,
    layout: [Option<AppLayout>; 2],
}
impl OfTheApp {
    fn over(&self, settings: &Settings) -> Settings {
        let mut settings = for_title(settings, self.values.iter().map(|(key, value)| (key.as_str(), value.clone())));
        settings.audio_muted |= self.muted;
        settings.app_layout = self.layout.clone();
        settings
    }
}

pub(super) struct Live {
    /// Of the title that runs, or ran last: what it had to say at the end is still there.
    host: Arc<AndroidHost>,
    running: Option<Running>,
    /// How often a stop was asked for. It counts for all runs before it, also for one that still waits for its turn.
    pub(super) stops: u64,
    /// State to start the next title with.
    pub(super) start_state: Option<u32>,
    game_card: Option<PathBuf>,
    pub(super) turbo: Option<f64>,
    // A new host does not know these.
    rotation: u8,
    battery: Option<(u8, bool)>,
    /// A finger came down on the touch screen, and has not been lifted.
    touching: bool,
    of_the_app: OfTheApp,
}
impl Live {
    fn given(&self, settings: &Arc<Settings>) -> Arc<Settings> {
        match self.turbo {
            Some(frame_limit) if frame_limit != settings.frame_limit => {
                Arc::new(Settings { frame_limit, ..Settings::clone(settings) })
            }
            _ => settings.clone(),
        }
    }
    fn stop(&mut self) {
        self.stops += 1;
        if let Some(running) = &mut self.running {
            running.stop.store(true, Relaxed);
        }
    }
    fn send(&self, command: HostCommand) -> bool {
        let handle = self.running.as_ref().and_then(|running| running.handle.as_ref());
        handle.inspect(|handle| handle.send(command)).is_some()
    }
    fn send_settings(&self) {
        if let Some(running) = &self.running {
            self.send(HostCommand::Settings(self.given(&running.settings)));
        }
    }
}

/// How far a long piece of work is. One at a time.
#[derive(Default)]
pub(super) struct Job {
    one: Mutex<()>,
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}
impl Job {
    /// `work` gets a function that it tells what is done and how much there is, and that says whether to go on.
    pub fn run<R>(&self, work: impl FnOnce(&mut dyn FnMut(u64, u64) -> bool) -> R) -> R {
        let _one = self.one.lock();
        self.done.store(0, Relaxed);
        self.total.store(0, Relaxed);
        self.cancel.store(false, Relaxed);
        work(&mut |done, total| {
            self.done.store(done, Relaxed);
            self.total.store(total, Relaxed);
            !self.cancel.load(Relaxed)
        })
    }
}

pub struct Frontend {
    pub(super) places: Places,
    pub(super) dirs: UserDirs,
    pub surfaces: Surfaces,
    pub gc_adapter: Arc<GcAdapter>,
    pub(super) rooms: Rooms,
    movie: Mutex<Option<MovieRequest>>,
    pub(super) play_time: Mutex<PlayTime>,
    pub(super) job: Job,
    /// 48x48 in RGB565, of the games that the app was told of.
    pub(super) icons: Mutex<HashMap<PathBuf, Vec<u16>>>,
    /// Held while a title runs.
    pub(super) one_title: Mutex<()>,
    pub(super) live: Arc<Mutex<Live>>,
    /// An answer came, or the title has to stop.
    changed: Condvar,
    /// The driver, and the folder in which it finds its files instead of the system's.
    driver: Mutex<(DriverChoice, Option<PathBuf>)>,
    hooks: Mutex<DebugHooks>,
    logs: AtomicBool,
}

impl Frontend {
    pub fn new(places: Places) -> Self {
        let dirs = UserDirs::new(places.user.clone());
        let live = Arc::new(Mutex::new(Live {
            host: AndroidHost::new(),
            running: None,
            stops: 0,
            start_state: None,
            game_card: None,
            turbo: None,
            rotation: 0,
            battery: None,
            touching: false,
            of_the_app: OfTheApp::default(),
        }));
        let (config, running) = (dirs.path(UserPath::Config), live.clone());
        let hooks = DebugHooks::new(move || {
            let title_id = running.lock().running.as_ref().map_or(0, |running| running.title_id);
            settings_for(&config, title_id)
        });
        Self {
            play_time: Mutex::new(PlayTime::open_in(&dirs)),
            places,
            dirs,
            surfaces: Surfaces::new(),
            gc_adapter: Arc::new(GcAdapter::fed()),
            rooms: Rooms::new(),
            movie: Mutex::default(),
            job: Job::default(),
            icons: Mutex::default(),
            one_title: Mutex::default(),
            live,
            changed: Condvar::new(),
            driver: Mutex::new((DriverChoice::System, None)),
            hooks: Mutex::new(hooks),
            logs: AtomicBool::new(false),
        }
    }

    /// Once, at the start of the app, before a driver is loaded: the log, and what a profiling build needs. Makes the
    /// file of settings if there is none.
    ///
    /// # Safety
    /// No other thread may read or write the environment meanwhile.
    pub unsafe fn start(&self) {
        let config = self.dirs.get(UserPath::Config);
        match reset_native_execution_once(&config, &self.places.files.join("native_execution_reset")) {
            Ok(0) | Err(_) => {}
            Ok(count) => log::info!(target: LOG, "Native execution was turned off for {count} titles"),
        }
        let settings = self.files(0).map(|files| files.settings()).unwrap_or_default();
        self.logs.store(true, Relaxed);
        self.set_up_log(&settings);
        log::info!(target: LOG, "Version: {} | {}-{}", build::FULL_NAME, build::BRANCH, build::DESCRIPTION);
        log::info!(target: LOG, "Host CPU: {}", host::cpu_name());
        // There is no decent way to get the OS version, so this is the API level instead.
        log::info!(target: LOG, "Host OS: Android API level {}", self.places.api_level);
        log::info!(target: LOG, "User directory path: {}", self.places.user.display());
        if PROFILING {
            // The driver reads its environment as it comes in. What the last run left is put with the logs, as the
            // driver starts its log anew. Then `diag.txt` counts, and the driver is told where to write.
            diagnostics::load_control_file(&self.places.user);
            diagnostics::collect_files(&self.dirs.get(UserPath::Log));
            // SAFETY: the caller's promise.
            unsafe { diagnostics::prepare_driver_environment() };
            logging::trace_markers::refresh_settings();
            diagnostics::log_device_report();
        }
    }
    fn set_up_log(&self, settings: &Settings) {
        if self.logs.load(Relaxed) {
            logging::init(LogConfig {
                file: Some(self.dirs.get(UserPath::Log).join("azahar_log.txt")),
                filter: settings.log_filter.clone(),
                regex: settings.log_regex_filter.clone(),
                instant: settings.instant_debug_log,
            });
        }
    }

    fn files(&self, title_id: u64) -> Option<SettingsFiles> {
        SettingsFiles::open(&self.dirs.path(UserPath::Config), Some(title_id))
            .inspect_err(
                |error| log::error!(target: LOG, "The settings cannot be read, so the defaults count: {error}"),
            )
            .ok()
    }
    /// The settings of a title from the files, after telling them to all who are not the backend.
    fn read_settings(&self, title_id: u64, host: &AndroidHost) -> Arc<Settings> {
        let files = self.files(title_id);
        let of_the_app = self.live.lock().of_the_app.clone();
        let settings = of_the_app.over(&files.as_ref().map(SettingsFiles::settings).unwrap_or_default());
        let is_on = |name| files.as_ref().and_then(|files| files.app_value(name)) == Some(Value::Bool(true));
        let lines = files.as_ref().map(SettingsFiles::input_lines).unwrap_or_default();
        host.configure(&settings, &lines, Some(self.gc_adapter.clone()));
        host.set_stick_dpad_swap(is_on("swap_left_stick_dpad"));
        hitch_tracker::set_enabled(is_on("hitch_overlay_enable"));
        self.set_up_log(&settings);
        Arc::new(settings)
    }
    /// Of the running title, or those of the app.
    pub fn settings(&self) -> Arc<Settings> {
        let running = self.live.lock().running.as_ref().map(|running| running.settings.clone());
        running.unwrap_or_else(|| Arc::new(self.files(0).map(|files| files.settings()).unwrap_or_default()))
    }

    /// Runs a title until it ends or the app stops it, on a thread that the app has for it. `expects_second` if the app
    /// brings a second window, which may come a moment later. A title that runs is stopped first.
    pub fn run(&self, path: &Path, expects_second: bool) -> Ending {
        // The state is for this start alone, also if it fails. The app may have one for the next before this ends.
        let (stops, start_state) = {
            let mut live = self.live.lock();
            live.stop();
            (live.stops, live.start_state.take())
        };
        self.changed.notify_all();
        let _one = self.one_title.lock();
        log::info!(target: LOG, "Starting {}", path.display());
        let ending = if path.as_os_str().is_empty() {
            log::error!(target: LOG, "Failed to load ROM: No ROM specified");
            RunResult::ErrorLoader.into()
        } else {
            let host = AndroidHost::new();
            {
                let mut live = self.live.lock();
                if live.stops != stops {
                    return RunResult::Success.into();
                }
                host.set_rotation(live.rotation);
                if let Some((percent, charging)) = live.battery {
                    host.set_battery(percent, charging);
                }
                live.host = host.clone();
                live.touching = false;
                live.turbo = None;
                live.running = Some(Running::default());
            }
            self.open_and_play(path, expects_second, start_state, host).unwrap_or_else(Ending::from)
        };
        self.live.lock().running = None;
        if ending.result != RunResult::Success {
            log::info!(target: LOG, "The title ended: {:?} {}", ending.result, ending.details);
        }
        if PROFILING {
            // The driver's log and what else was written for this game, to where the user finds it.
            diagnostics::collect_files(&self.dirs.get(UserPath::Log));
        }
        ending
    }

    fn open_and_play(
        &self,
        path: &Path,
        expects_second: bool,
        start_state: Option<u32>,
        host: Arc<AndroidHost>,
    ) -> Result<Ending, OpenError> {
        // An Artic server would take the question for its number for the session, and is gone after it.
        let mut title = loader::open(path, &self.dirs).ok();
        let is_artic = title.as_ref().is_some_and(|title| title.file_type() == FileType::Artic);
        let title_id = title.as_mut().filter(|_| !is_artic).and_then(|title| title.program_id().ok()).unwrap_or(0);
        drop(title);
        let settings = self.read_settings(title_id, &host);
        let (game_card, opened_with, stop) = {
            let mut live = self.live.lock();
            let given = live.given(&settings);
            let running = live.running.as_mut().expect("put there by `run`");
            (running.title_id, running.settings) = (title_id, settings.clone());
            let stop = running.stop.clone();
            (live.game_card.clone(), given, stop)
        };
        if let Some(slot) = start_state {
            log::info!(target: LOG, "Loading startup save state slot {slot}");
        }

        let windows = self.surfaces.for_open(expects_second);
        let driver = {
            let (choice, redirect) = &*self.driver.lock();
            let redirect = redirect.as_deref().filter(|folder| settings.renderer_debug && folder.is_dir());
            open_driver_redirected(choice, &self.places.native_libraries, redirect)
        };
        let request = OpenRequest {
            dump: path.into(),
            game_card,
            user_dir: self.places.user.clone(),
            cache_dir: self.places.cache.clone(),
            bundled_mods: Some(bundled_mods::install(&self.places.files)),
            settings: opened_with.clone(),
            driver,
            start_state,
            nce_runner: runner_path(),
            room: Some(self.rooms.member.clone()),
            movie: self.movie.lock().take(),
        };
        let mut session = BackendSession::open(request, host.clone(), windows)?;
        // Before the windows are given to the renderer, as the app would wait for it to have time for them.
        session.load_shaders(&stop);
        self.surfaces.attach(session.handle().gpu().clone());

        let title_id = session.title_id();
        let of_artic = is_artic.then(|| self.read_settings(title_id, &host));
        {
            let mut live = self.live.lock();
            let running = live.running.as_mut().expect("put there by `run`");
            (running.title_id, running.handle) = (title_id, Some(session.handle()));
            if let Some(settings) = of_artic {
                running.settings = settings;
            }
            // What the app did meanwhile.
            let paused = running.paused;
            if !paused {
                self.listen_to_sensors(&host);
            }
            live.send(HostCommand::Pause(paused));
            let given = live.given(&live.running.as_ref().expect("as above").settings);
            if *given != *opened_with {
                live.send(HostCommand::Settings(given));
            }
        }
        let result = self.play(&mut session, &host);
        self.play_time.lock().stop();
        self.hooks.lock().end_session();
        self.surfaces.detach();
        // Before the session, so that nobody has a handle to one that is not there.
        self.live.lock().running = None;
        Ok(result.into())
    }

    fn play(&self, session: &mut BackendSession, host: &AndroidHost) -> RunResult {
        // The time counts for the title that the user chose, and stands still in a pause.
        let (chosen, mut counts) = (session.title_id(), false);
        loop {
            let title_id = session.title_id();
            let paused = {
                let mut live = self.live.lock();
                let running = live.running.as_mut().expect("there until this returns");
                if running.stop.load(Relaxed) {
                    return RunResult::Success;
                }
                running.title_id = title_id;
                // One that nobody asked for. The next question comes from `step_frame`.
                running.answer = None;
                if std::mem::take(&mut running.stats_wanted) {
                    running.stats = Some(session.stats());
                }
                running.paused
            };
            if counts == paused {
                counts = !paused;
                match counts {
                    true => self.play_time.lock().start(chosen),
                    false => self.play_time.lock().stop(),
                }
            }
            match session.step_frame() {
                RunOutcome::Frame | RunOutcome::Paused => self.poll_hooks(session),
                RunOutcome::Exited => return RunResult::ShutdownRequested,
                RunOutcome::Fault => {
                    host.disable_sensors();
                    let mut live = self.live.lock();
                    let wait = |live: &mut Live| {
                        live.running
                            .as_ref()
                            .is_some_and(|running| running.answer.is_none() && !running.stop.load(Relaxed))
                    };
                    self.changed.wait_while(&mut live, wait);
                    let running = live.running.as_ref().expect("there until this returns");
                    if !running.stop.load(Relaxed) && running.answer != Some(true) {
                        return RunResult::ShutdownRequested;
                    }
                    if !running.paused {
                        self.listen_to_sensors(host);
                    }
                }
            }
        }
    }
    fn poll_hooks(&self, session: &mut BackendSession) {
        if !PROFILING {
            return;
        }
        let Some(before) = self.live.lock().running.as_ref().map(|running| running.settings.clone()) else { return };
        let mut settings = before.clone();
        // ponytail: these come without the turbo speed, which ends when somebody changes a setting over adb.
        self.hooks.lock().poll(&mut session.backend, &mut settings);
        if !Arc::ptr_eq(&before, &settings)
            && let Some(running) = &mut self.live.lock().running
        {
            running.settings = settings;
        }
    }

    fn listen_to_sensors(&self, host: &AndroidHost) {
        if !self.places.package.is_empty() {
            host.enable_sensors(&self.places.package);
        }
    }

    // From any thread of the app.

    /// The one of the running title, for input and the answers of the user.
    pub fn host(&self) -> Arc<AndroidHost> {
        self.live.lock().host.clone()
    }
    /// A finger on a window, in its pixels. `false` if that is not the touch screen.
    pub fn touch(&self, display: Display, touch: Touch) -> bool {
        // The windows are asked without the lock, as they may be waiting for the renderer.
        let (settings, host, touching) = {
            let live = self.live.lock();
            let Some(running) = &live.running else { return false };
            (running.settings.clone(), live.host.clone(), live.touching)
        };
        let position = match touch {
            Touch::Down([x, y]) => self.surfaces.touch(display, [(x + 0.5) as i32, (y + 0.5) as i32], false, &settings),
            // Off the screen it stays at its edge.
            Touch::Move([x, y]) if touching => self.surfaces.touch(display, [x as i32, y as i32], true, &settings),
            Touch::Move(_) => return false,
            Touch::Up => {
                self.live.lock().touching = false;
                host.touch(None);
                return true;
            }
        };
        if position.is_some() {
            self.live.lock().touching = true;
            host.touch(position);
        }
        position.is_some()
    }
    pub fn next_event(&self) -> Option<HostEvent> {
        self.host().next_event()
    }
    /// Also counts for a title that still loads, or waits for the one before it to end.
    pub fn stop(&self) {
        self.live.lock().stop();
        self.changed.notify_all();
    }
    /// The user's place in a room, which stays when a title ends.
    pub fn room_member(&self) -> &Arc<RoomMember> {
        &self.rooms.member
    }
    /// The next title is played with it.
    pub fn use_movie(&self, movie: Option<MovieRequest>) {
        *self.movie.lock() = movie;
    }
    pub fn pause(&self, on: bool) {
        let mut live = self.live.lock();
        let Some(running) = &mut live.running else { return };
        running.paused = on;
        hitch_tracker::note_paused(on);
        // While the title loads, it hears of this when it is there.
        if live.send(HostCommand::Pause(on)) {
            match on {
                true => live.host.disable_sensors(),
                false => self.listen_to_sensors(&live.host),
            }
        }
        let host = live.host.clone();
        drop(live);
        if on {
            host.pause_cameras();
        }
    }
    /// After [`HostEvent::GuestError`] or `ShaderCacheCrash`. The title stands still until then.
    pub fn answer_error(&self, go_on: bool) {
        if let Some(running) = &mut self.live.lock().running {
            running.answer = Some(go_on);
        }
        self.changed.notify_all();
    }
    /// The number of the title that runs, 0 for homebrew, and whether it is loaded and paused.
    pub fn running(&self) -> Option<(u64, bool, bool)> {
        self.live.lock().running.as_ref().map(|running| (running.title_id, running.handle.is_some(), running.paused))
    }
    /// `false` if no title is there that could do it.
    pub fn send(&self, command: HostCommand) -> bool {
        self.live.lock().send(command)
    }
    /// Of the time between the last two frames in which somebody asked. The answer is the last one there is, so the user
    /// interface does not wait for a frame.
    pub fn stats(&self) -> Option<PerfResults> {
        let mut live = self.live.lock();
        let running = live.running.as_mut()?;
        running.stats_wanted = true;
        running.stats
    }
    pub fn set_start_state(&self, slot: Option<u32>) {
        self.live.lock().start_state = slot;
    }
    pub fn set_game_card(&self, card: Option<PathBuf>) {
        self.live.lock().game_card = card;
    }

    /// Settings by their keys, which count more than those of the files, for the title that runs and the next ones. They
    /// replace all that came this way before.
    pub fn set_app_settings(&self, values: Vec<(String, Value)>, muted: bool) {
        {
            let of_the_app = &mut self.live.lock().of_the_app;
            (of_the_app.values, of_the_app.muted) = (values, muted);
        }
        self.reload_settings();
    }
    /// Where the screens go on each display, as [`Settings::app_layout`].
    pub fn set_app_layout(&self, layout: [Option<AppLayout>; 2]) {
        self.live.lock().of_the_app.layout = layout.clone();
        self.change_settings(|settings| settings.app_layout = layout);
    }
    /// The files were changed.
    pub fn reload_settings(&self) {
        let title = |live: &Live| (live.running.as_ref().map(|running| running.title_id), live.host.clone());
        let mut now = title(&self.live.lock());
        loop {
            let settings = self.read_settings(now.0.unwrap_or(0), &now.1);
            let mut live = self.live.lock();
            let before = std::mem::replace(&mut now, title(&live));
            // The title became known meanwhile, or is another one. It has settings of its own.
            if before.0 != now.0 || !Arc::ptr_eq(&before.1, &now.1) {
                continue;
            }
            if let Some(running) = &mut live.running {
                running.settings = settings;
                live.send_settings();
            }
            return;
        }
    }
    /// For the running title, without a look at the files.
    fn change_settings(&self, change: impl FnOnce(&mut Settings)) {
        let mut live = self.live.lock();
        if let Some(running) = &mut live.running {
            let before = running.settings.clone();
            change(Arc::make_mut(&mut running.settings));
            if before != running.settings {
                live.send_settings();
            }
        }
    }
    /// Instead of `frame_limit`, in percent, until it is taken back or the next title starts; 0 is without a limit.
    pub fn set_turbo(&self, limit: Option<f64>) {
        let mut live = self.live.lock();
        live.turbo = limit;
        live.send_settings();
    }
    pub fn set_upscaling(&self, upscaling: i32, sharpness: u32, bottom: bool, output: u32, supersampling: bool) {
        self.change_settings(|settings| {
            set_number(settings, "screen_upscaling", upscaling);
            settings.screen_upscaling_sharpness = sharpness;
            settings.screen_upscaling_bottom = bottom;
            settings.output_resolution = output;
            settings.screen_supersampling = supersampling;
        });
        log::info!(
            target: LOG,
            "Screen upscaling set to {upscaling} at {sharpness}%{}, output resolution to {output}%, supersampling {}",
            if bottom { ", the bottom screen too" } else { "" }, if supersampling { "on" } else { "off" }
        );
    }
    pub fn set_latency(&self, mode: i32, run_ahead_frames: i32) {
        let (mode, frames) = (mode.clamp(0, 2), run_ahead_frames.clamp(0, run_ahead_policy::MAX_FRAMES as i32));
        self.change_settings(|settings| {
            set_number(settings, "latency_mode", mode);
            settings.run_ahead_frames = frames;
        });
        log::info!(target: LOG, "Latency mode set to {mode}, run-ahead frames set to {frames}");
    }
    pub fn swap_screens(&self, swap: bool) {
        self.change_settings(|settings| settings.swap_screen = swap);
    }
    pub fn set_layout(&self, layout: i32) {
        self.change_settings(|settings| set_number(settings, "layout_option", layout));
    }
    /// `Display.getRotation`: quarter turns, for the sensors and the cameras.
    pub fn set_rotation(&self, rotation: u8) {
        let mut live = self.live.lock();
        live.rotation = rotation;
        live.host.set_rotation(rotation);
    }
    pub fn set_battery(&self, percent: u8, charging: bool) {
        let mut live = self.live.lock();
        live.battery = Some((percent, charging));
        live.host.set_battery(percent, charging);
    }

    /// For the titles that start from now on. See [`choose_driver`]; `redirect` counts with `renderer_debug`.
    pub fn use_driver(
        &self,
        custom: Option<PathBuf>,
        built_in: Option<PathBuf>,
        redirect: Option<PathBuf>,
        build: &str,
    ) -> io::Result<DriverChoice> {
        // The driver of a title that runs must not go.
        let Some(_one) = self.one_title.try_lock() else {
            return Err(io::Error::other("a title runs"));
        };
        let choice = choose_driver(custom, built_in, &self.places.files, build);
        *self.driver.lock() = (choice.clone(), redirect);
        Ok(choice)
    }
}

/// For the enums that the app knows by their numbers.
fn set_number(settings: &mut Settings, key: &str, value: i32) {
    let is_set = Field::by_key(key).is_some_and(|field| field.set(settings, Value::Int(value.into())));
    if !is_set {
        log::error!(target: LOG, "The setting {key} cannot be {value}");
    }
}
