//! A game that is played with emulation (`backend/`), behind the calls that `NativeBridge` has for one that is played
//! natively. The process plays one game, in one of the two ways; every call asks [`playing`] which one it is.
//!
//! The emulation has a thread of its own and paces itself there. The app's game thread only hands over what the player
//! does, and learns that the game ended.

use crate::air::Air;
use crate::session::{self, Window, ENDED};
use crate::{input, library, screens};
use anyhow::{anyhow, bail, Context, Result};
use cal3ds_android::host::code;
use cal3ds_android::host::CameraRequest;
use cal3ds_android::session::{Ending, Frontend, Places, RunResult};
use cal3ds_api::host::{Display, HostCommand, HostEvent, KeyboardRequest};
use cal3ds_api::settings::{StereoRenderOption, StereoWhichDisplay};
use cal3ds_common::files::UserDirs;
use cal3ds_common::hitch_tracker;
use cal3ds_common::settings::{Field, Value as Setting};
use cal3ds_core::MovieRequest;
use cal3ds_hle::movie::{Movie, Validation};
use cal3ds_hle::ptm;
use cal3ds_kernel::perf::PerfResults;
use cal3ds_video::frame_output::set_shader_preset_folder;
use ctr_runtime::options::{self, PlayerOptions};
use ctr_runtime::states::StateFiles;
use ctr_runtime::{wireless, CtrInputState, MotionSample};
use zakuro_core::services::mii_selector;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::{sleep, JoinHandle};
use std::time::{Duration, Instant};

const DISPLAYS: [Display; 2] = [Display::Primary, Display::Secondary];
/// What native play is until the player asks for another number: `Config::console_id` of `engine/core`.
const CONSOLE_ID: u64 = 0x5A4B_0000_0000_0001;
/// The buttons of the app, by their bits, as the emulation numbers them.
const BUTTONS: [(u32, i32); 14] = [
    (0, code::A),
    (1, code::B),
    (2, code::SELECT),
    (3, code::START),
    (4, code::RIGHT),
    (5, code::LEFT),
    (6, code::UP),
    (7, code::DOWN),
    (8, code::R),
    (9, code::L),
    (10, code::X),
    (11, code::Y),
    (14, code::ZL),
    (15, code::ZR),
];

/// The emulation's log takes the lines of the process. Apart from [`GAME`], whose lock may be held where something logs.
pub(crate) static LOGS: AtomicBool = AtomicBool::new(false);

/// Percent and whether it charges, as the app told it last. Games come after it.
static BATTERY: Mutex<Option<(u8, bool)>> = Mutex::new(None);

pub(crate) fn set_battery(percent: u8, charging: bool) {
    *BATTERY.lock() = Some((percent, charging));
    if let Some(game) = playing() {
        game.frontend.set_battery(percent, charging);
    }
}

/// The folder with the emulation's console, its settings and its shaders, for the saves in `save_root`. Kotlin has the
/// same one (`EmulatedGame.momentsRoot`).
pub(crate) fn user_folder(save_root: &Path) -> PathBuf {
    save_root.join("emulation")
}
/// The app's moments of this way of playing. The other way cannot load them, so they are apart from its own.
fn states(save_root: &Path, title_id: u64) -> StateFiles {
    StateFiles::new(&save_root.join("emulation"), title_id)
}

/// What `EmulatedGame.kt` says.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    dump: PathBuf,
    save_root: PathBuf,
    /// The game's number, as its folder of moments has it.
    title_id: String,
    title_name: String,
    driver: PathBuf,
    files: PathBuf,
    cache: PathBuf,
    libraries: PathBuf,
    api_level: i32,
    settings: Map<String, Value>,
    swap: bool,
    recording: Option<Recording>,
}

/// A recording of the buttons, from the start of the game.
#[derive(Deserialize)]
struct Recording {
    path: PathBuf,
    /// Makes it, and else plays it.
    records: bool,
}

/// What the game was last told of the player's input.
#[derive(Default)]
struct Told {
    buttons: u32,
    sticks: [[f32; 2]; 2],
    touch: Option<[u16; 2]>,
    paused: bool,
    tilt: Option<([f32; 2], Instant)>,
    tilt_rate: [f32; 3],
}

pub(crate) struct Game {
    frontend: Frontend,
    save_root: PathBuf,
    dirs: UserDirs,
    title: Mutex<Title>,
    /// The windows that the emulation has, with the generation of the view each is of.
    windows: Mutex<[Option<(i32, Window)>; 2]>,
    told: Mutex<Told>,
    run: Mutex<Option<JoinHandle<Result<Ending>>>>,
    keyboard: Mutex<Option<KeyboardRequest>>,
    /// What the app has to show, beside the keyboard.
    asks: Mutex<VecDeque<Value>>,
    state_done: Mutex<Option<Option<String>>>,
    air: Mutex<Option<Air>>,
    /// The buttons are recorded or played.
    recording: AtomicBool,
    /// The game waits to be allowed a camera.
    camera: AtomicBool,
}

#[derive(Default)]
struct Title {
    states_of: u64,
    name: String,
    driver_warning: String,
    started: Option<Instant>,
}

static GAME: Mutex<Option<Arc<Game>>> = Mutex::new(None);

/// The game that is played with emulation, from before it is loaded until the app stops it.
pub(crate) fn playing() -> Option<Arc<Game>> {
    GAME.lock().clone()
}

/// Starts a game, in place of the one that runs. What `nativeGetStatsJson` gives of it, or why it did not start. Blocks
/// for the load, during which [`Game::next_ask`] tells how far it is.
pub(crate) fn start(text: &str) -> Result<String> {
    let start: Start = serde_json::from_str(text).context("The game can't be started")?;
    let game = match playing().filter(|game| game.save_root == start.save_root) {
        Some(game) => game,
        None => {
            stop();
            let game = Arc::new(Game::new(&start)?);
            *GAME.lock() = Some(game.clone());
            game
        }
    };
    game.play(start)
}

/// The activity goes: ends the game and lets go of its windows.
pub(crate) fn stop() {
    let game = GAME.lock().take();
    if let Some(game) = game {
        game.end();
    }
}

/// The player changed the cheats of a title.
pub(crate) fn cheats_changed(save_root: &Path, title_id: u64) {
    if let Some(game) = playing().filter(|game| game.save_root == save_root) {
        game.take_cheats(title_id);
        if game.frontend.running().is_some_and(|(running, ..)| running == title_id) {
            game.frontend.send(HostCommand::ReloadCheats);
        }
    }
}

impl Game {
    fn new(start: &Start) -> Result<Self> {
        let user = user_folder(&start.save_root);
        std::fs::create_dir_all(&user).with_context(|| format!("The folder {} can't be made", user.display()))?;
        cal3ds_common::logging::handed_on(); // before the log starts: this library has the process's logger
        let frontend = Frontend::new(Places {
            user: user.clone(),
            cache: start.cache.clone(),
            files: start.files.clone(),
            native_libraries: start.libraries.clone(),
            package: String::new(), // the app reads the sensors
            api_level: start.api_level,
        });
        // SAFETY: only a build for measuring changes the environment here, and no driver is loaded and no game runs yet
        unsafe { frontend.start() };
        LOGS.store(true, Relaxed);
        Ok(Self {
            frontend,
            save_root: start.save_root.clone(),
            dirs: UserDirs::new(user),
            title: Mutex::default(),
            windows: Mutex::default(),
            told: Mutex::default(),
            run: Mutex::default(),
            keyboard: Mutex::default(),
            asks: Mutex::default(),
            state_done: Mutex::default(),
            air: Mutex::default(),
            recording: AtomicBool::new(false),
            camera: AtomicBool::new(false),
        })
    }

    fn play(self: &Arc<Self>, start: Start) -> Result<String> {
        self.end();
        session::set_ended(None);
        let title_id = u64::from_str_radix(&start.title_id, 16).with_context(|| format!("not a title ID: {:?}", start.title_id))?;
        states(&self.save_root, title_id).recover();
        let driver = Some(start.driver).filter(|path| !path.as_os_str().is_empty());
        let driver_warning = driver.as_deref().and_then(|path| ctr_runtime::driver::check(path).err()).unwrap_or_default();
        let driver = driver.filter(|_| driver_warning.is_empty());
        self.frontend.use_driver(driver, None, None, "").context("The graphics driver can't be used")?;
        self.set_owner(&options::take_next_launch());
        self.take_cheats(title_id);
        self.set_settings(start.settings);
        *self.title.lock() = Title { states_of: title_id, name: start.title_name, driver_warning, started: None };
        *self.told.lock() = Told::default();
        self.display_turned();
        if let Some((percent, charging)) = *BATTERY.lock() {
            self.frontend.set_battery(percent, charging);
        }
        screens::set_swap(start.swap);
        self.take_windows();
        let game = Arc::downgrade(self);
        *self.air.lock() = Some(Air::new(self.frontend.room_member().clone(), self.title.lock().name.clone(), move || {
            if let Some(game) = game.upgrade() {
                game.asks.lock().push_back(json!({ "ask": "say", "text": "The others in this room who play with emulation can't be reached." }));
            }
        }));

        hitch_tracker::forget_game_frame_times();
        set_shader_preset_folder(library::effects(&start.files));
        self.recording.store(start.recording.is_some(), Relaxed);
        if let Some(Recording { path, records: false }) = &start.recording {
            if matches!(Movie::validate(path), Validation::Invalid) {
                bail!("The recording can't be played. It may be damaged.");
            }
        }
        // the name of who made it is for nobody here
        let movie = |Recording { path, records }| MovieRequest { path, record_as: records.then(String::new), read_only: true };
        self.frontend.use_movie(start.recording.map(movie));

        let (game, expects_second) = (self.clone(), self.windows.lock()[1].is_some());
        let run = std::thread::Builder::new()
            .name("Emulation".into())
            .stack_size(8 << 20)
            .spawn(move || session::caught(|| Ok(game.frontend.run(&start.dump, expects_second))))?;
        while !self.frontend.running().is_some_and(|(_, loaded, _)| loaded) {
            if run.is_finished() {
                let ending = joined(run);
                // it was over before anyone saw it loaded
                let ran = matches!(&ending, Ok(ending) if ending.result == RunResult::ShutdownRequested);
                let message = why(ending);
                if !ran {
                    bail!(message);
                }
                session::set_ended(Some(message));
                return Ok(self.stats_json());
            }
            sleep(Duration::from_millis(4));
        }
        self.title.lock().started = Some(Instant::now());
        *self.run.lock() = Some(run);
        Ok(self.stats_json())
    }

    /// Ends the title that runs, with its saves written.
    fn end(&self) {
        self.frontend.stop();
        *self.air.lock() = None;
        if let Some(run) = self.run.lock().take() {
            let _ = joined(run);
        }
        while self.frontend.next_event().is_some() {}
        *self.keyboard.lock() = None;
        input::see_keyboard(false);
        self.asks.lock().clear();
        self.camera.store(false, Relaxed);
    }

    // ---- what a start hands over ----

    /// The console's owner, who is the same in both ways of playing.
    fn set_owner(&self, owner: &PlayerOptions) {
        // games tell the consoles in a room apart by it, as in native play
        let in_room = wireless::place().map(|place| place.console_id).filter(|&id| id != 0);
        let mut call = json!({
            "call": "changeSystemSave",
            "username": owner.username,
            "birthday": [owner.birth_month, owner.birth_day],
            "language": owner.language,
            "soundOutput": owner.sound_output,
            "consoleId": in_room.or(owner.console_id.map(|id| id as u64)).unwrap_or(CONSOLE_ID),
        });
        if owner.country != 0 {
            call["country"] = owner.country.into();
        }
        let answer = self.frontend.call(&call.to_string());
        if answer.contains("\"error\"") {
            log::error!("the console's owner is not set: {answer}");
        }
        if let Err(error) = self.put_miis(owner) {
            log::error!("the Miis were not taken over: {error}");
        }
    }

    /// The imported Miis are in the console's list of Miis, as in native play.
    fn put_miis(&self, owner: &PlayerOptions) -> Result<()> {
        /// The shared data with the play coins.
        const SHARED: u64 = 0x0004_8000_F000_000B;
        // where it is depends on who made it
        let folder = || cal3ds_fs::ext_save::path(&self.dirs, cal3ds_fs::archive::MediaType::Nand, SHARED);
        if !folder().exists() {
            ptm::set_play_coins(&self.dirs, ptm::play_coins(&self.dirs)); // makes it
        }
        let file = folder().join(mii_selector::DATABASE_FILE);
        let there = match std::fs::read(&file) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            there => there?,
        };
        if let Some(database) = mii_selector::database_with_miis(&there, &owner.username, &owner.imported_miis(&self.save_root)) {
            cal3ds_common::files::write_atomic(&file, &database)?;
        }
        Ok(())
    }

    /// The cheats of the title are in one file for both ways of playing, and it is read at the user folder's place.
    fn take_cheats(&self, title_id: u64) {
        let from = zakuro_core::cheats::path(&self.save_root, title_id);
        let to = zakuro_core::cheats::path(&user_folder(&self.save_root), title_id);
        if from == to {
            return;
        }
        let taken = if from.is_file() {
            std::fs::create_dir_all(to.parent().expect("in a folder")).and_then(|()| std::fs::copy(&from, &to)).map(|_| ())
        } else if to.exists() {
            std::fs::remove_file(&to)
        } else {
            Ok(())
        };
        if let Err(error) = taken {
            log::error!("the cheats of {title_id:016X} were not taken over: {error}");
        }
    }

    /// `EmulationSettings.json`, all of them each time.
    pub(crate) fn set_settings(&self, mut settings: Map<String, Value>) {
        let muted = settings.remove("audio_muted") == Some(Value::Bool(true));
        let value = |(key, value): (String, Value)| {
            // Kotlin writes 1.0 as 1
            let is_float = Field::by_key(&key).is_some_and(|field| matches!(field.get(&Default::default()), Setting::Float(_)));
            let value = match value {
                Value::Bool(value) => Setting::Bool(value),
                Value::String(value) => Setting::Text(value),
                Value::Number(value) if is_float => Setting::Float(value.as_f64()?),
                Value::Number(value) => Setting::Int(value.as_i64()?.into()),
                other => {
                    log::error!("the setting {key} can't be {other}");
                    return None;
                }
            };
            Some((key, value))
        };
        self.frontend.set_app_settings(settings.into_iter().filter_map(value).collect(), muted);
        self.place_screens();
    }

    /// In percent, 0 for no limit.
    pub(crate) fn set_speed(&self, percent: u32) {
        self.frontend.set_turbo(Some(percent.into()));
    }

    /// The cameras' pictures turn with it.
    pub(crate) fn display_turned(&self) {
        self.frontend.set_rotation(input::rotation());
    }

    // ---- windows ----

    /// Gives the emulation the windows that came since. Any thread.
    pub(crate) fn take_windows(&self) {
        // held throughout, so that a window from another thread cannot come in between with an older one
        let mut windows = self.windows.lock();
        for (slot, given) in session::waiting_windows().into_iter().enumerate() {
            let Some((generation, window)) = given else { continue };
            #[cfg(target_os = "android")]
            if let Some(handle) = std::ptr::NonNull::new(window.ptr) {
                // SAFETY: `window` has a reference to it
                let native = unsafe { cal3ds_android::runtime::Window::from_native(handle, (window.width, window.height)) };
                self.frontend.surfaces.change(DISPLAYS[slot], Some(native));
            }
            windows[slot] = Some((generation, window));
        }
        drop(windows);
        self.place_screens();
    }

    /// Takes a window away. Nothing draws to it once this returns.
    pub(crate) fn detach_window(&self, slot: usize, generation: i32) {
        let mut windows = self.windows.lock();
        if windows[slot].as_ref().is_some_and(|(attached, _)| *attached == generation) {
            self.frontend.surfaces.change(DISPLAYS[slot], None);
            windows[slot] = None;
            drop(windows);
            self.place_screens();
        }
    }

    fn sizes(&self) -> [Option<(u32, u32)>; 2] {
        self.windows.lock().each_ref().map(|window| window.as_ref().map(|(_, window)| (window.width, window.height)))
    }

    /// Puts the screens where the app has them, after any of what decides it changed.
    pub(crate) fn place_screens(&self) {
        let sizes = self.sizes();
        self.frontend.surfaces.show_second(sizes[1].is_some());
        self.frontend.set_app_layout(screens::app_layout(sizes));
    }

    pub(crate) fn bottom_place(&self) -> Option<(usize, [f32; 4])> {
        screens::bottom_place(self.sizes())
    }

    /// The pixel of the touch screen under a finger, for the 3D pictures that the emulation lays out itself. `None` where
    /// the app's own places count.
    pub(crate) fn touch_in_3d(&self, slot: usize, at: (f32, f32), dragging: bool) -> Option<Option<[u16; 2]>> {
        let settings = self.frontend.settings();
        use StereoRenderOption::{CardboardVr, SideBySide, SideBySideFull};
        let beside = matches!(settings.render_3d, SideBySide | SideBySideFull) && settings.render_3d_which_display != StereoWhichDisplay::None;
        if !beside && settings.render_3d != CardboardVr {
            return None;
        }
        Some(self.frontend.surfaces.touch(DISPLAYS[slot], [at.0 as i32, at.1 as i32], dragging, &settings))
    }

    // ---- the game thread ----

    /// Hands over what the player does. [`ENDED`] once the game is over.
    pub(crate) fn step(&self, input: &CtrInputState, motion: Option<MotionSample>) -> i32 {
        if self.over() {
            return ENDED;
        }
        let host = self.frontend.host();
        let told = &mut *self.told.lock();
        if std::mem::take(&mut told.paused) {
            self.frontend.pause(false);
        }
        let changed = told.buttons ^ input.buttons_mask;
        for (bit, code) in BUTTONS {
            if changed >> bit & 1 != 0 {
                host.controller_button(code, input.buttons_mask >> bit & 1 != 0);
            }
        }
        told.buttons = input.buttons_mask;
        let sticks = [[input.stick_x, input.stick_y], [input.cstick_x, input.cstick_y]];
        for ((code, now), before) in [code::CIRCLE_PAD, code::C_STICK].into_iter().zip(sticks).zip(told.sticks) {
            if now != before {
                host.controller_axis(code, now[0], now[1]);
            }
        }
        told.sticks = sticks;
        let touch = input.touch_pressed.then_some([input.touch_x, input.touch_y]);
        if touch != told.touch {
            host.touch(touch);
            told.touch = touch;
        }
        let (acceleration, rate) = match motion {
            // from the axes of a display that is held upright to those of a console on a table
            Some(MotionSample { acceleration, angular_velocity }) => {
                let turned = |[x, y, z]: [f32; 3]| [-x, z, y];
                (turned(acceleration), turned(angular_velocity))
            }
            None => (pull([input.tilt_x, input.tilt_y]), told.turn([input.tilt_x, input.tilt_y])),
        };
        host.motion_of_console(acceleration, rate);
        self.pump();
        0
    }

    /// The game thread's turn while the game is paused.
    pub(crate) fn idle(&self) -> i32 {
        if self.over() {
            return ENDED;
        }
        if !std::mem::replace(&mut self.told.lock().paused, true) {
            self.frontend.pause(true);
        }
        self.pump();
        0
    }

    /// Whether the game ended, for a reason `session::take_ended` has.
    fn over(&self) -> bool {
        let mut run = self.run.lock();
        if let Some(run) = run.take_if(|run| run.is_finished()) {
            let message = why(joined(run));
            log::error!("the game ended: {message}");
            session::set_ended(Some(message));
            *self.keyboard.lock() = None;
            input::see_keyboard(false);
        }
        run.is_none() && session::has_ended()
    }

    // ---- what the game asks of the player ----

    /// Sorts what the emulation has to say.
    fn pump(&self) {
        let mut asks = self.asks.lock(); // throughout, so that two threads keep the order
        while let Some(event) = self.frontend.next_event() {
            let ask = match event {
                HostEvent::Keyboard(request) => {
                    *self.keyboard.lock() = Some(request);
                    // one after another without a pause between them are two
                    input::see_keyboard(false);
                    input::see_keyboard(true);
                    continue;
                }
                HostEvent::CloseDialog => {
                    *self.keyboard.lock() = None;
                    input::see_keyboard(false);
                    json!({ "ask": "close" })
                }
                HostEvent::StateDone { error } => {
                    *self.state_done.lock() = Some(error);
                    continue;
                }
                HostEvent::MiiSelector { title, cancel, names, initial } => {
                    json!({ "ask": "mii", "title": title, "cancel": cancel, "names": names, "initial": initial })
                }
                // the text is a report for whoever looks into it
                HostEvent::GuestError { code, text } => {
                    log::error!("the game has an error {code:X?}: {text}");
                    let code = code.map(|code| format!("{code:08X}"));
                    json!({ "ask": "error", "code": code, "text": code.is_some().then_some(text) })
                }
                HostEvent::ShaderCacheCrash { .. } => json!({ "ask": "shaders" }),
                HostEvent::Message(text) => json!({ "ask": "say", "text": text }),
                HostEvent::ShaderProgress { done, total, .. } => {
                    json!({ "ask": "progress", "percent": (total != 0).then(|| u64::from(done) * 100 / u64::from(total)) })
                }
                HostEvent::MovieOver => {
                    self.recording.store(false, Relaxed);
                    json!({ "ask": "recorded" })
                }
                HostEvent::Refresh(rate) => json!({ "ask": "rate", "rate": rate }),
                HostEvent::InfoLed(_) | HostEvent::Exited => continue,
            };
            asks.push_back(ask);
        }
        match self.frontend.host().next_camera_request() {
            Some(CameraRequest::Permission) => self.camera.store(true, Relaxed),
            Some(CameraRequest::Picture) => asks.push_back(json!({ "ask": "picture" })),
            None => {}
        }
    }

    /// The next thing to show or to ask, as `EmulatedGame.kt` reads it. Also while the game loads.
    pub(crate) fn next_ask(&self) -> Option<Value> {
        self.pump();
        self.asks.lock().pop_front()
    }

    /// The answer to a question of [`Self::next_ask`]: a Mii by its place in the list or -1 for none, else 1 to go on.
    pub(crate) fn answer(&self, ask: &str, answer: i32) {
        match ask {
            "mii" => {
                self.frontend.send(HostCommand::Mii(usize::try_from(answer).ok()));
            }
            "error" | "shaders" => self.frontend.answer_error(answer == 1),
            _ => log::error!("nobody asked {ask:?}"),
        }
    }

    pub(crate) fn scan_amiibo(&self, path: PathBuf) {
        self.frontend.send(HostCommand::Amiibo(Some(path)));
    }

    /// The picture for the camera: width, height and RGBA.
    pub(crate) fn answer_picture(&self, picture: Option<(u32, u32, Vec<u8>)>) {
        self.frontend.host().still_picture(picture);
    }

    /// As `ctr_runtime::KeyboardPrompt`, with what only this way of playing knows.
    pub(crate) fn keyboard_json(&self) -> String {
        let keyboard = self.keyboard.lock();
        let Some(request) = &*keyboard else { return String::new() };
        let own = [["OK"].as_slice(), &["Cancel", "OK"], &["Cancel", "I forgot", "OK"]];
        let own = own[request.buttons.len().clamp(1, 3) - 1];
        let label = |(given, own): (&String, &&str)| if given.trim().is_empty() { (*own).to_owned() } else { given.clone() };
        json!({
            "hint": request.hint,
            "text": request.initial,
            "max_length": request.max_length,
            "buttons": request.buttons.iter().zip(own).map(label).collect::<Vec<_>>(),
            "password": request.password,
            "multiline": request.multiline,
            "error": request.error,
        })
        .to_string()
    }

    /// False when the game does not take the text, which only the last button asks for.
    pub(crate) fn answer_keyboard(&self, text: &str, button: usize) -> bool {
        let mut keyboard = self.keyboard.lock();
        let Some(request) = &*keyboard else { return true };
        if button + 1 >= request.buttons.len() && self.frontend.host().validate_input(text).is_err() {
            return false;
        }
        self.frontend.send(HostCommand::Keyboard { text: text.to_owned(), button });
        *keyboard = None;
        input::see_keyboard(false);
        true
    }

    /// As `ctr_runtime::capture::wanted`: 1 for the microphone, 2 for a camera, which waits for the permission only.
    pub(crate) fn captures_wanted(&self) -> u32 {
        u32::from(cal3ds_audio::output::microphone_listens()) | u32::from(self.camera.load(Relaxed)) << 1
    }
    /// What Android allows. The microphone notices by itself.
    pub(crate) fn allow_captures(&self, captures: u32) {
        if self.camera.swap(false, Relaxed) {
            self.frontend.host().camera_permission(captures & 2 != 0);
        }
    }

    // ---- moments ----

    fn emulation_state(&self, slot: u8) -> PathBuf {
        let title_id = self.frontend.running().map_or(0, |(title_id, ..)| title_id);
        cal3ds_core::save_state::path(&self.dirs, title_id, None, slot.into())
    }

    /// The game goes on without the recording that is made or played. False when it was not written.
    pub(crate) fn end_recording(&self) -> bool {
        const PATIENCE: Duration = Duration::from_secs(5);
        let since = Instant::now();
        self.frontend.send(HostCommand::StopMovie);
        // one that was over before is written
        while self.recording.load(Relaxed) && !self.run.lock().as_ref().is_none_or(|run| run.is_finished()) {
            if since.elapsed() > PATIENCE {
                return false;
            }
            self.pump();
            sleep(Duration::from_millis(2));
        }
        true
    }

    /// A recording ends before this: a moment kept in one could only be loaded in that one.
    pub(crate) fn save_state(&self, slot: u8) -> Result<(), String> {
        self.end_recording();
        self.until_state_done(HostCommand::SaveState(slot.into()))?;
        states(&self.save_root, self.title.lock().states_of).take(slot, &self.emulation_state(slot))
    }

    pub(crate) fn load_state(&self, slot: u8, previous: bool) -> Result<(), String> {
        self.end_recording();
        let files = states(&self.save_root, self.title.lock().states_of);
        let given = self.emulation_state(slot);
        let copied = std::fs::create_dir_all(given.parent().expect("in a folder")).and_then(|()| std::fs::copy(files.path(slot, previous), &given));
        let loaded = match copied {
            Ok(_) => self.until_state_done(HostCommand::LoadState(slot.into())),
            Err(error) => Err(format!("Could not open saved state: {error}")),
        };
        let _ = std::fs::remove_file(&given);
        loaded?;
        *self.keyboard.lock() = None;
        input::see_keyboard(false); // one still open is another than before
        if previous {
            if let Err(error) = files.swap_quick() {
                log::warn!("could not switch the quick states: {error}");
            }
        }
        Ok(())
    }

    /// The emulation does it between two frames, or as soon as the game's own code lets it, for which a paused game has to
    /// run a moment.
    fn until_state_done(&self, command: HostCommand) -> Result<(), String> {
        const PAUSED: Duration = Duration::from_millis(300);
        const PATIENCE: Duration = Duration::from_secs(30);
        self.pump();
        *self.state_done.lock() = None;
        if !self.frontend.send(command) {
            return Err("Game has not started yet".to_owned());
        }
        let (since, paused) = (Instant::now(), self.told.lock().paused);
        let mut woken = false;
        let done = loop {
            self.pump();
            if let Some(error) = self.state_done.lock().take() {
                break error.map_or(Ok(()), Err);
            }
            if self.run.lock().as_ref().is_none_or(|run| run.is_finished()) {
                break Err("The game ended.".to_owned());
            }
            if since.elapsed() > PATIENCE {
                break Err("The game did not get to a moment that can be kept. Try again.".to_owned());
            }
            if paused && !woken && since.elapsed() > PAUSED {
                woken = true;
                self.frontend.pause(false);
            }
            sleep(Duration::from_millis(2));
        };
        if woken {
            self.frontend.pause(true);
        }
        done
    }

    // ---- numbers ----

    /// `ctr_runtime::RuntimeStats` as far as it has a meaning here.
    pub(crate) fn stats_json(&self) -> String {
        let stats = self.frontend.stats().unwrap_or_default();
        let (settings, title) = (self.frontend.settings(), self.title.lock());
        let ms = |seconds: f64| seconds * 1000.0;
        json!({
            "way": "emulation",
            "title_id_hex": format!("{:016X}", title.states_of),
            "title_name": title.name,
            "res_scale": settings.resolution_factor,
            "swap_screens": screens::swapped(),
            "dual_screen": self.windows.lock()[1].is_some(),
            "fps": stats.game_fps,
            "present_fps": stats.game_fps,
            "speed_pct": stats.emulation_speed * 100.0,
            "frame_ms": ms(stats.time_vblank_interval),
            "emu_ms": ms(stats.time_svc + stats.time_ipc + stats.time_remaining),
            "present_ms": ms(stats.time_gpu + stats.time_swap),
            // ponytail: by the clock. The app only asks whether the game got through its first seconds.
            "frame_count": title.started.map_or(0, |started| (started.elapsed().as_secs_f64() * 59.83) as u64),
            "bg_pause": true,
            "driver_warning": title.driver_warning,
            "perf": perf(&hitch_tracker::game_frame_times(300), &stats),
        })
        .to_string()
    }
}

/// The numbers beside the graph, of those that native play has (`ctr_runtime::performance::PerfStats`).
fn perf(times: &[u32], stats: &PerfResults) -> Value {
    let mut times: Vec<f64> = times.iter().map(|&time| f64::from(time) / 1000.0).collect();
    times.sort_by(f64::total_cmp);
    let part = |percent: usize| times.get(times.len() * percent / 100).copied().unwrap_or_default();
    json!({
        "speed_pct": stats.emulation_speed * 100.0,
        "game_fps": stats.game_fps,
        "worst_ms": times.last().copied().unwrap_or_default(),
        "frame_ms": [part(50), part(95), part(99)],
    })
}

impl Told {
    /// Degrees per second of a console that is tilted by hand, as [`pull`] has it: over a frame or more, as the tilt comes
    /// in steps.
    fn turn(&mut self, tilt: [f32; 2]) -> [f32; 3] {
        let now = Instant::now();
        let (before, at) = *self.tilt.get_or_insert((tilt, now));
        let seconds = (now - at).as_secs_f32();
        if seconds >= 1.0 / 60.0 {
            let rate = |axis: usize| ((tilt[axis] - before[axis]) / seconds).to_degrees();
            self.tilt_rate = [-rate(1), 0.0, rate(0)];
            self.tilt = Some((tilt, now));
        }
        self.tilt_rate
    }
}

/// What pulls at a console that is tilted to the right and to the bottom by so many radians, in g, on its axes. As the
/// tilt of native play (`services/hid.rs` of `engine/core`).
fn pull([x, y]: [f32; 2]) -> [f32; 3] {
    let angle = x.hypot(y);
    if angle == 0.0 {
        return [0.0, -1.0, 0.0];
    }
    // (0, -1, 0) turned back by `angle` about (-y, 0, x) / angle
    let (sin, cos) = angle.sin_cos();
    [-x / angle * sin, -cos, -y / angle * sin]
}

fn joined(run: JoinHandle<Result<Ending>>) -> Result<Ending> {
    run.join().unwrap_or_else(|_| Err(anyhow!("The game stopped by an internal error.")))
}

/// The sentence for a player whose game ended or did not start.
fn why(ending: Result<Ending>) -> String {
    use RunResult::*;
    let ending = match ending {
        Ok(ending) => ending,
        Err(error) => return format!("{error:#}"),
    };
    match ending.result {
        Success => "The game was stopped.",
        ShutdownRequested => "The game closed itself.",
        ErrorGetLoader => "The game file can't be opened. Choose it again on the game's page.",
        ErrorLoader => "The game file can't be read. It may be damaged.",
        ErrorLoader_ErrorEncrypted => "The game file is encrypted and can't be played. Use a decrypted copy.",
        ErrorLoader_ErrorInvalidFormat => "This file is not a 3DS game, or it is damaged.",
        ErrorLoader_ErrorGbaTitle => "Game Boy Advance games from the 3DS can't be played.",
        ErrorLoader_ErrorPatches => "A mod's code patch does not fit this game. Turn the mod off.",
        ErrorLoader_ErrorPatchesInvalidTitle => "A mod's code patch is for another version of this game. Turn the mod off.",
        ErrorSystemFiles => "The game needs system files of a 3DS that are not there.",
        ErrorArticDisconnected => "The connection to the console was lost.",
        ErrorN3DSApplication => "This game needs a New 3DS. Choose that console in the game's settings.",
        ErrorUnknown => "The game could not start: there is no graphics driver it can use, or not enough memory.",
    }
    .to_owned()
}

#[cfg(test)]
mod tests;
