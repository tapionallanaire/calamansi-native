// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/{native,system_save_game,multiplayer,native_log}.cpp and
// jni/cheats. Copyright Citra / Azahar Emulator Project contributors, Mandarine Project.
//! Unit `rf-delta-jni-session`: what the app asks for in JSON, which is all that is not asked many times in a second.
//!
//! A call is an object with the name of a [`Call`] in `call` and its fields: `{"call": "saveState", "slot": 1}`. The
//! answer is a value of JSON, or `{"error": "text"}` for a call that is wrong or did not work.

use cal3ds_api::host::{HostCommand, HostEvent, KeyboardRequest};
use cal3ds_common::container::{Z3dsMetadata, compress_z3ds_with, decompress_z3ds};
use cal3ds_common::files::{self, UserDirs, UserPath};
use cal3ds_common::{hitch_tracker, host, logging};
use cal3ds_core::cheats::{Cheat, Cheats};
use cal3ds_core::{loader, save_state};
use cal3ds_fs::aes_keys::{self, slot};
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::title_paths::media_title_path;
use cal3ds_fs::unique::{UniqueData, unlink_console};
use cal3ds_hle::am_install::{self, InstallStatus};
use cal3ds_hle::cfg::{Config, console_id_hash, is_valid_country, mac_text};
use cal3ds_hle::fs::installed_on;
use cal3ds_hle::{ptm, system_titles};
use cal3ds_net::room::{MessageType, RoomInfo};
use cal3ds_net::room_member::{JoinOptions, MemberState};
use cal3ds_net::web::WebClient;
use cal3ds_video::frame_output::{post_shader_list, set_shader_preset_folder, shader_preset_folder};
use cal3ds_vulkan::shader_pack::{self, Step};
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, UNIX_EPOCH};

use super::Frontend;
use crate::game_info::{self, GameInfo, MetadataCache, is_system_title};
use crate::host::CameraRequest;
use crate::runtime::{DriverChoice, is_adreno};

const LOG: &str = "Frontend";

#[derive(Deserialize)]
#[serde(tag = "call", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
enum Call {
    // The running title. Those that need one say whether there is one.
    Running {},
    Stop {},
    Pause {
        on: bool,
    },
    /// After the events `error` and `shaderCacheCrash`.
    AnswerError {
        go_on: bool,
    },
    Home {},
    Reset {},
    SaveState {
        slot: u32,
    },
    LoadState {
        slot: u32,
    },
    /// Of the running title without `title`. `null` if there is none, or it has no number.
    States {
        title: Option<u64>,
    },
    /// The next title starts with this state.
    StartWithState {
        slot: Option<u32>,
    },
    /// For the HOME menu, from the next start on.
    InsertCard {
        path: Option<PathBuf>,
    },
    /// That it did not work comes as a message.
    Amiibo {
        path: Option<PathBuf>,
    },
    /// Picture and sound to a file, or the end of that.
    Record {
        path: Option<PathBuf>,
    },
    /// Ten numbers: frames per second of the system and of the game, speed, then seconds in a frame, for a VBlank, `svc`,
    /// IPC, the GPU, the swap and what is left, and the frames of Run-Ahead.
    Stats {},
    Overlay {},

    // What the title asks of the user.
    NextEvent {},
    /// Whether the text may change to this one, or is right with `confirm`. `null`, or the name of the error.
    CheckText {
        text: String,
        confirm: bool,
    },
    Keyboard {
        text: String,
        button: usize,
    },
    Mii {
        which: Option<usize>,
    },
    NextCameraRequest {},
    CameraPermission {
        granted: bool,
    },
    ReloadCameras {},

    // Settings, which the app has in files.
    ReloadSettings {},
    Turbo {
        limit: Option<f64>,
    },
    Upscaling {
        filter: i32,
        sharpness: u32,
        bottom: bool,
        output: u32,
        supersampling: bool,
    },
    Latency {
        mode: i32,
        run_ahead_frames: i32,
    },
    /// What is left out stays.
    Screens {
        swap: Option<bool>,
        layout: Option<i32>,
        rotation: Option<u8>,
        portrait: Option<bool>,
        second_shown: Option<bool>,
    },

    // The device.
    Battery {
        percent: u8,
        charging: bool,
    },
    DisplayRates {
        active: f32,
        highest: f32,
        second: bool,
    },
    Driver {
        custom: Option<PathBuf>,
        built_in: Option<PathBuf>,
        redirect: Option<PathBuf>,
        build: String,
    },
    DriverSupport {},
    Shaders {},
    ShaderPresetFolder {
        path: PathBuf,
    },
    /// Of the pack in that folder. `null` if there is none.
    ShaderPresets {},
    /// libretro's pack, in place of the one there. The answer is that of `shaderPresets`, or `null` if it was cancelled with
    /// `progress`, which counts bytes and then files.
    DownloadShaderPresets {},
    DeleteShaderCache {
        title: u64,
    },
    Log {
        level: LogLevel,
        text: String,
    },
    FlushLog {},

    // Games.
    /// Of the last scan, for the start of the app.
    KnownGames {},
    /// All files of the library. The answer has the games among them.
    ScanGames {
        files: Vec<ScannedFile>,
    },
    GameInfo {
        path: PathBuf,
    },
    TitleId {
        path: PathBuf,
    },
    InstalledGames {},
    PlayTime {
        title: u64,
    },
    FileExists {
        path: PathBuf,
    },
    /// How far the scan, compression or installation is that runs. Ends it with `cancel`.
    Progress {
        #[serde(default)]
        cancel: bool,
    },
    Compress {
        from: PathBuf,
        to: PathBuf,
    },
    Decompress {
        from: PathBuf,
        to: PathBuf,
    },
    /// Without a dot, empty for a file that cannot be compressed.
    Extension {
        path: PathBuf,
        compress: bool,
    },
    InstallCia {
        path: PathBuf,
    },
    Uninstall {
        title: u64,
        media: u32,
    },

    // The console.
    HasKeys {},
    HomeMenu {
        region: u32,
    },
    SystemTitles {
        set: TitleSet,
        region: u32,
    },
    /// Whether those of an Old and of a New 3DS are there.
    SystemTitlesInstalled {},
    UninstallSystemTitles {
        set: TitleSet,
    },
    IsLinked {},
    Unlink {},
    SystemSave {},
    ChangeSystemSave(SystemSave),
    /// Bit 0: the country does not go with this region. Bit 1: nor with that of the console.
    CountryProblems {
        region: i32,
    },

    // Cheats.
    Cheats {
        title: u64,
    },
    /// The whole list. The running title takes it at once.
    SaveCheats {
        title: u64,
        cheats: Vec<CheatData>,
    },
    /// 0, or the first line that is no code.
    CheckCheat {
        code: String,
    },

    // Rooms.
    CreateRoom {
        name: String,
        address: String,
        port: u16,
        nickname: String,
        password: String,
        game: String,
        game_id: u64,
        members: u32,
    },
    JoinRoom {
        address: String,
        port: u16,
        nickname: String,
        password: String,
    },
    LeaveRoom {},
    Room {},
    PublicRooms {},
    Chat {
        text: String,
    },
    Kick {
        name: String,
    },
    Ban {
        name: String,
    },
    Unban {
        name: String,
    },
    Bans {},
    /// Number and text, or `null`.
    NextRoomMessage {},
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum LogLevel {
    Debug,
    Info,
    Warning,
    Error,
    Critical,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum TitleSet {
    Minimal,
    Old3ds,
    New3ds,
}
impl From<TitleSet> for system_titles::SystemTitleSet {
    fn from(set: TitleSet) -> Self {
        match set {
            TitleSet::Minimal => Self::Minimal,
            TitleSet::Old3ds => Self::Old3ds,
            TitleSet::New3ds => Self::New3ds,
        }
    }
}

/// For a file of Android's storage the app has to say size and time, or it is read each time.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScannedFile {
    path: PathBuf,
    size: Option<u64>,
    /// Milliseconds since 1970.
    modified: Option<u64>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct CheatData {
    name: String,
    #[serde(default)]
    comments: String,
    code: String,
    enabled: bool,
}

/// What to change of the system save. (The C++ app sets one after the other and then saves all.)
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
struct SystemSave {
    username: Option<String>,
    /// Month and day.
    birthday: Option<(u8, u8)>,
    language: Option<u8>,
    sound_output: Option<u8>,
    country: Option<u8>,
    setup_needed: Option<bool>,
    play_coins: Option<u16>,
    /// The number of the console, which native play has too.
    console_id: Option<u64>,
    new_console_id: bool,
    new_mac: bool,
}

/// The app has texts for these numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum CompressionStatus {
    Success,
    CompressUnsupported,
    CompressAlreadyCompressed,
    CompressFailed,
    DecompressUnsupported,
    DecompressNotCompressed,
    DecompressFailed,
    InstalledApplication,
}

fn text_of(error: impl ToString) -> String {
    error.to_string()
}

impl Frontend {
    /// Some calls take long: `scanGames`, `compress`, `decompress`, `installCia`, `downloadShaderPresets`, `publicRooms`,
    /// `createRoom`, `joinRoom` and `leaveRoom`. Not on the thread of the user interface.
    pub fn call(&self, call: &str) -> String {
        let answer = serde_json::from_str(call).map_err(text_of).and_then(|call| self.answer(call));
        answer.unwrap_or_else(|error| json!({ "error": error })).to_string()
    }

    #[expect(clippy::unit_arg, reason = "a call without an answer is one line this way")]
    fn answer(&self, call: Call) -> Result<Value, String> {
        let dirs = &self.dirs;
        Ok(match call {
            Call::Running {} => self.running().map_or(
                Value::Null,
                |(title, loaded, paused)| json!({ "title": title, "loaded": loaded, "paused": paused }),
            ),
            Call::Stop {} => done(self.stop()),
            Call::Pause { on } => done(self.pause(on)),
            Call::AnswerError { go_on } => done(self.answer_error(go_on)),
            Call::Home {} => self.send(HostCommand::Home).into(),
            Call::Reset {} => self.send(HostCommand::Reset).into(),
            Call::SaveState { slot } => self.send(HostCommand::SaveState(slot)).into(),
            Call::LoadState { slot } => self.send(HostCommand::LoadState(slot)).into(),
            Call::States { title } => {
                let title = title.or_else(|| self.running().map(|(title, ..)| title));
                title.filter(|&title| title != 0).map_or(Value::Null, |title| self.states(title))
            }
            Call::StartWithState { slot } => done(self.set_start_state(slot)),
            Call::InsertCard { path } => done(self.set_game_card(path.filter(|path| !path.as_os_str().is_empty()))),
            Call::Amiibo { path } => self.send(HostCommand::Amiibo(path)).into(),
            Call::Record { path } => self.send(HostCommand::Record(path)).into(),
            Call::Stats {} => self.stats().map_or(Value::Null, |stats| {
                json!([
                    stats.system_fps,
                    stats.game_fps,
                    stats.emulation_speed,
                    stats.time_vblank_interval,
                    stats.time_svc,
                    stats.time_ipc,
                    stats.time_gpu,
                    stats.time_swap,
                    stats.time_remaining,
                    f64::from(stats.run_ahead_depth),
                ])
            }),
            Call::Overlay {} => hitch_tracker::take_report().unwrap_or_default().into(),

            Call::NextEvent {} => self.next_event().map_or(Value::Null, event_data),
            Call::CheckText { text, confirm } => {
                let host = self.host();
                let checked = if confirm { host.validate_input(&text) } else { host.validate_filters(&text) };
                checked.err().map_or(Value::Null, |error| format!("{error:?}").into())
            }
            Call::Keyboard { text, button } => self.send(HostCommand::Keyboard { text, button }).into(),
            Call::Mii { which } => self.send(HostCommand::Mii(which)).into(),
            Call::NextCameraRequest {} => match self.host().next_camera_request() {
                Some(CameraRequest::Picture) => "picture".into(),
                Some(CameraRequest::Permission) => "permission".into(),
                None => Value::Null,
            },
            Call::CameraPermission { granted } => done(self.host().camera_permission(granted)),
            Call::ReloadCameras {} => done(self.host().reload_cameras()),

            Call::ReloadSettings {} => done(self.reload_settings()),
            Call::Turbo { limit } => done(self.set_turbo(limit)),
            Call::Upscaling { filter, sharpness, bottom, output, supersampling } => {
                done(self.set_upscaling(filter, sharpness, bottom, output, supersampling))
            }
            Call::Latency { mode, run_ahead_frames } => done(self.set_latency(mode, run_ahead_frames)),
            Call::Screens { swap, layout, rotation, portrait, second_shown } => {
                rotation.into_iter().for_each(|rotation| self.set_rotation(rotation));
                portrait.into_iter().for_each(|portrait| self.surfaces.set_portrait(portrait));
                second_shown.into_iter().for_each(|shown| self.surfaces.show_second(shown));
                swap.into_iter().for_each(|swap| self.swap_screens(swap));
                done(layout.into_iter().for_each(|layout| self.set_layout(layout)))
            }

            Call::Battery { percent, charging } => done(self.set_battery(percent, charging)),
            Call::DisplayRates { active, highest, second } => {
                done(self.host().set_display_rates(active, highest, second))
            }
            Call::Driver { custom, built_in, redirect, build } => {
                match self.use_driver(custom, built_in, redirect, &build).map_err(text_of)? {
                    DriverChoice::Custom(_) => "custom".into(),
                    DriverChoice::BuiltIn(_) => "builtIn".into(),
                    DriverChoice::System => "system".into(),
                }
            }
            Call::DriverSupport {} => json!({
                "custom": cfg!(target_arch = "aarch64") && self.places.api_level >= 28,
                "adreno": is_adreno(),
            }),
            Call::Shaders {} => {
                let shaders = post_shader_list(&dirs.path(UserPath::Shader), false);
                json!({ "shaders": shaders, "presets": runs_shader_presets() })
            }
            Call::ShaderPresetFolder { path } => done(set_shader_preset_folder(path)),
            Call::ShaderPresets {} => {
                let folder = shader_preset_folder(&dirs.path(UserPath::Shader));
                if shader_pack::is_downloaded(&folder) { shader_pack::presets(&folder).into() } else { Value::Null }
            }
            Call::DownloadShaderPresets {} => self.download_shader_presets(shader_pack::URL).map_err(text_of)?,
            Call::DeleteShaderCache { title } => done(delete_shader_cache(&self.dirs, title)),
            Call::Log { level, text } => {
                match level {
                    LogLevel::Debug => log::debug!(target: LOG, "{text}"),
                    LogLevel::Info => log::info!(target: LOG, "{text}"),
                    LogLevel::Warning => log::warn!(target: LOG, "{text}"),
                    LogLevel::Error => log::error!(target: LOG, "{text}"),
                    LogLevel::Critical => {
                        logging::log_critical_at(LOG, file!(), line!(), module_path!(), format_args!("{text}"));
                    }
                }
                Value::Null
            }
            Call::FlushLog {} => done(logging::flush()),

            Call::KnownGames {} => {
                let games = MetadataCache::open(&self.games_file()).games(dirs);
                games.into_iter().map(|game| self.game_data(game)).collect()
            }
            Call::ScanGames { files } => self.scan_games(files),
            Call::GameInfo { path } => self.game_data(game_info::read(&path, dirs).map_err(text_of)?),
            Call::TitleId { path } => {
                let title = loader::open(&path, dirs).ok().and_then(|mut title| title.program_id().ok()).unwrap_or(0);
                json!({ "title": title, "isSystem": is_system_title(title) })
            }
            Call::InstalledGames {} => self.installed_games(),
            Call::PlayTime { title } => self.play_time.lock().seconds(title).into(),
            Call::FileExists { path } => files::exists(&path).into(),
            Call::Progress { cancel } => {
                if cancel {
                    self.job.cancel.store(true, Relaxed);
                }
                json!({ "done": self.job.done.load(Relaxed), "total": self.job.total.load(Relaxed) })
            }
            Call::Compress { from, to } => (self.convert(&from, &to, true) as u8).into(),
            Call::Decompress { from, to } => (self.convert(&from, &to, false) as u8).into(),
            Call::Extension { path, compress } => self.extension(&path, compress).into(),
            Call::InstallCia { path } => {
                let compress = self.settings().compress_cia_installs;
                let status = self.job.run(|progress| am_install::install_cia_with(dirs, &path, compress, progress));
                install_status(status).into()
            }
            Call::Uninstall { title, media } => {
                let media = match media {
                    0 => MediaType::Nand,
                    1 => MediaType::Sdmc,
                    _ => MediaType::GameCard,
                };
                let result = am_install::uninstall(dirs, media, title);
                if let Err(error) = &result {
                    log::error!(target: LOG, "Failed to uninstall {title:016X}: {error:?}");
                }
                result.is_ok().into()
            }

            Call::HasKeys {} => {
                aes_keys::init_keys(dirs);
                [slot::NCCH_SECURE1, slot::NCCH_SECURE2].into_iter().all(|slot| aes_keys::keys().has_x(slot)).into()
            }
            Call::HomeMenu { region } => {
                let path = system_titles::home_menu_path(dirs, region).filter(|path| files::exists(path));
                path.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default().into()
            }
            Call::SystemTitles { set, region } => system_titles::title_ids(set.into(), region).into(),
            Call::SystemTitlesInstalled {} => {
                let (old, new) = system_titles::installed(dirs);
                json!([old, new])
            }
            Call::UninstallSystemTitles { set } => done(system_titles::uninstall(dirs, set.into())),
            Call::IsLinked {} => UniqueData::load(dirs).is_linked().into(),
            Call::Unlink {} => done(unlink_console(dirs).map_err(text_of)?),
            Call::SystemSave {} => self.system_save(),
            Call::ChangeSystemSave(change) => {
                self.change_system_save(change)?;
                self.system_save()
            }
            Call::CountryProblems { region } => {
                let config = Config::open(dirs);
                let is_wrong = |region: u32| !is_valid_country(region, config.country());
                // A negative one is the choice "of the title".
                let of_settings = u32::try_from(region).is_ok_and(is_wrong);
                let of_console = config.console_region().is_some_and(|region| is_wrong(region.into()));
                (u8::from(of_settings) | (u8::from(of_console) << 1)).into()
            }

            Call::Cheats { title } => {
                let data = |cheat: Cheat| {
                    let Cheat { name, comments, code, enabled } = cheat;
                    json!(CheatData { name, comments, code, enabled })
                };
                Cheats::load(dirs, title).map_err(text_of)?.into_iter().map(data).collect()
            }
            Call::SaveCheats { title, cheats } => {
                let cheat = |CheatData { name, comments, code, enabled }| Cheat { name, comments, code, enabled };
                let cheats: Vec<_> = cheats.into_iter().map(cheat).collect();
                Cheats::save(dirs, title, &cheats).map_err(text_of)?;
                if self.running().is_some_and(|(running, ..)| running == title) {
                    self.send(HostCommand::ReloadCheats);
                }
                Value::Null
            }
            Call::CheckCheat { code } => {
                let cheat = Cheat { name: String::new(), comments: String::new(), code, enabled: false };
                cheat.first_error().unwrap_or(0).into()
            }

            Call::CreateRoom { name, address, port, nickname, password, game, game_id, members } => {
                let info = RoomInfo {
                    name,
                    member_slots: members,
                    port,
                    preferred_game: game,
                    preferred_game_id: game_id,
                    host_username: nickname.clone(),
                    ..Default::default()
                };
                (self.rooms.create(info, self.join_options(address, port, nickname, password)) as u8).into()
            }
            Call::JoinRoom { address, port, nickname, password } => {
                (self.rooms.join(self.join_options(address, port, nickname, password)) as u8).into()
            }
            Call::LeaveRoom {} => done(self.rooms.leave()),
            Call::Room {} => {
                let member = &self.rooms.member;
                let room = member.room();
                let names: Vec<_> = member.members().into_iter().map(|member| member.nickname).collect();
                json!({
                    "joined": member.is_connected(),
                    "moderator": member.state() == MemberState::Moderator,
                    "hosted": self.rooms.is_hosted(),
                    "name": room.name,
                    "slots": room.member_slots,
                    "members": names,
                })
            }
            Call::PublicRooms {} => {
                let settings = self.settings();
                let client = WebClient {
                    host: settings.web_api_url.clone(),
                    username: Config::open(dirs).username(),
                    token: settings.network_token.clone(),
                };
                json!(client.rooms().map_err(|error| format!("{error:?}"))?)
            }
            Call::Chat { text } => done(self.rooms.send_chat(&text)),
            Call::Kick { name } => done(self.rooms.moderate(MessageType::ModKick, &name)),
            Call::Ban { name } => done(self.rooms.moderate(MessageType::ModBan, &name)),
            Call::Unban { name } => done(self.rooms.moderate(MessageType::ModUnban, &name)),
            Call::Bans {} => self.rooms.bans().into(),
            Call::NextRoomMessage {} => {
                self.rooms.next_message().map_or(Value::Null, |(status, text)| json!([status as u8, text]))
            }
        })
    }

    fn states(&self, title: u64) -> Value {
        // A movie has states of its own, which it alone can load.
        let states = save_state::list(&self.dirs, title, None).into_iter().map(|state| {
            let time = state.time.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
            json!({ "slot": state.slot, "time": time, "loads": state.loads })
        });
        states.collect()
    }

    pub(super) fn download_shader_presets(&self, url: &str) -> std::io::Result<Value> {
        let folder = shader_preset_folder(&self.dirs.path(UserPath::Shader));
        match self.job.run(|progress| download_shader_pack(url, &folder, &self.places.cache, progress)) {
            Err(error) if error.kind() == ErrorKind::Interrupted => Ok(Value::Null),
            result => result.map(Value::from),
        }
    }

    fn games_file(&self) -> PathBuf {
        self.places.cache.join("games.bin")
    }
    /// The icon stays here, for `nativeIcon`.
    fn game_data(&self, mut game: GameInfo) -> Value {
        let has_icon = !game.icon.is_empty();
        let data = json!({
            "path": game.path.to_string_lossy(),
            "title": game.title_id,
            "name": game.title,
            "company": game.company,
            "regions": game.regions_text(),
            "kind": game.kind_text(),
            "hasIcon": has_icon,
            "new3dsOnly": game.new_3ds_only,
            "encrypted": game.encrypted,
            "executable": game.executable,
            "isSystem": game.is_system_title(),
            "visible": game.visible,
            "insertable": game.is_insertable(),
            "installed": installed_on(&self.dirs, &game.path).is_some(),
        });
        let icon = std::mem::take(&mut game.icon);
        self.icons.lock().insert(game.path, icon);
        data
    }
    fn scan_games(&self, files: Vec<ScannedFile>) -> Value {
        let mut cache = MetadataCache::open(&self.games_file());
        let total = files.len() as u64;
        let games = self.job.run(|progress| {
            let mut games = Vec::new();
            for (done, file) in (1..).zip(files) {
                let game = match (file.size, file.modified) {
                    (Some(size), Some(modified)) => cache.get_known(&file.path, size, modified, &self.dirs),
                    _ => cache.get(&file.path, &self.dirs),
                };
                games.extend(game.ok());
                if !progress(done, total) {
                    // What was not looked at is not gone.
                    return Err(games);
                }
            }
            Ok(games)
        });
        if games.is_ok()
            && let Err(error) = cache.store()
        {
            log::error!(target: LOG, "The list of games cannot be written: {error}");
        }
        let (Ok(games) | Err(games)) = games;
        let is_shown = game_info::shown_once(&self.dirs);
        games.into_iter().filter(is_shown).map(|game| self.game_data(game)).collect()
    }
    /// Titles that the user can start, of the SD card and then of the console's own memory.
    fn installed_games(&self) -> Value {
        let folders = [(MediaType::Sdmc, "00040000"), (MediaType::Nand, "00040010")];
        let mut games = Vec::new();
        for (media, folder) in folders {
            let mut found = Vec::new();
            find_programs(&media_title_path(&self.dirs, media).join(folder), &mut found);
            for path in found {
                let is_game = loader::open(&path, &self.dirs).is_ok_and(|mut title| title.is_executable() == Ok(true));
                if is_game {
                    games.push(json!({ "path": path.to_string_lossy(), "media": media as u32 }));
                }
            }
        }
        games.into()
    }

    fn convert(&self, from: &Path, to: &Path, compress: bool) -> CompressionStatus {
        use CompressionStatus::*;
        if installed_on(&self.dirs, from).is_some() {
            return InstalledApplication;
        }
        let (name, unsupported, is_so_already, failed) = match compress {
            true => ("compress", CompressUnsupported, CompressAlreadyCompressed, CompressFailed),
            false => ("decompress", DecompressUnsupported, DecompressNotCompressed, DecompressFailed),
        };
        let from_name = from.display();
        let Some(info) = loader::file_info(from).ok().filter(|info| info.can_compress) else {
            log::error!(
                target: LOG,
                "Cannot {name} {from_name}: the file is not a compatible 3DS ROM format or is encrypted"
            );
            return unsupported;
        };
        if info.compressed == compress {
            log::error!(target: LOG, "Cannot {name} {from_name}: there is nothing to do");
            return is_so_already;
        }
        let result = files::open_random(from).and_then(|file| {
            self.job.run(|progress| match compress {
                true => {
                    let mut metadata = Z3dsMetadata::default();
                    info.metadata.iter().for_each(|(name, value)| metadata.add(name, value));
                    compress_z3ds_with(&*file, to, info.underlying_magic, &metadata, progress)
                }
                false => decompress_z3ds(file, to, progress),
            })
        });
        // Nothing is left of a new file then, and an old one is as it was.
        result.map_or_else(
            |error| {
                log::error!(target: LOG, "Cannot {name} {from_name}: {error}");
                failed
            },
            |()| Success,
        )
    }
    fn extension(&self, path: &Path, compress: bool) -> &'static str {
        let (compressed, plain) = if loader::open(path, &self.dirs).is_ok() {
            match loader::file_info(path) {
                Ok(info) if info.can_compress => (info.compressed_extension, info.plain_extension),
                _ => ("", ""),
            }
        } else if am_install::check_cia(path).0 == InstallStatus::Success {
            ("zcia", "cia")
        } else {
            ("", "")
        };
        match compress {
            _ if compressed.is_empty() => "",
            true => compressed,
            false => plain,
        }
    }

    fn system_save(&self) -> Value {
        let config = Config::open(&self.dirs);
        json!({
            "username": config.username(),
            "birthday": config.birthday(),
            "language": config.language(),
            "soundOutput": config.sound_output(),
            "country": config.country(),
            "setupNeeded": config.setup_needed(),
            "playCoins": ptm::play_coins(&self.dirs),
            // A `long` for the app, so the number may be negative there.
            "consoleId": config.console_id().1 as i64,
            "mac": mac_text(config.mac()),
        })
    }
    fn change_system_save(&self, change: SystemSave) -> Result<(), String> {
        let mut config = Config::open(&self.dirs);
        change.username.iter().for_each(|name| config.set_username(name));
        change.birthday.into_iter().for_each(|(month, day)| config.set_birthday(month, day));
        change.language.into_iter().for_each(|language| config.set_language(language));
        change.sound_output.into_iter().for_each(|mode| config.set_sound_output(mode));
        change.country.into_iter().for_each(|country| config.set_country(country));
        change.setup_needed.into_iter().for_each(|needed| config.set_setup_needed(needed));
        change.console_id.into_iter().for_each(|id| config.set_console_id(0, id));
        if change.new_console_id {
            let (random, id) = config.generate_console_id();
            config.set_console_id(random, id);
        }
        config.store().map_err(|error| format!("{error:?}"))?;
        change.play_coins.into_iter().for_each(|coins| ptm::set_play_coins(&self.dirs, coins));
        if change.new_mac {
            config.set_mac(Config::random_mac());
        }
        Ok(())
    }

    fn join_options(&self, server: String, port: u16, nickname: String, password: String) -> JoinOptions {
        let console_id_hash = console_id_hash(&Config::open(&self.dirs));
        JoinOptions { nickname, console_id_hash, server, port, password, ..Default::default() }
    }
}

fn done((): ()) -> Value {
    Value::Null
}

/// The names of `CiaInstallWorker.InstallStatus`.
fn install_status(status: InstallStatus) -> &'static str {
    match status {
        InstallStatus::Success => "Success",
        InstallStatus::FailedToOpen => "ErrorFailedToOpenFile",
        InstallStatus::NotFound => "ErrorFileNotFound",
        InstallStatus::Aborted => "ErrorAborted",
        InstallStatus::Invalid | InstallStatus::CannotCheckBundle => "ErrorInvalid",
        InstallStatus::Encrypted => "ErrorEncrypted",
    }
}

fn find_programs(folder: &Path, found: &mut Vec<PathBuf>) {
    for name in files::list(folder).unwrap_or_default() {
        let path = folder.join(&name);
        if files::is_dir(&path) {
            // Save data, which has no titles.
            if name != "data" {
                find_programs(&path, found);
            }
        } else if name.ends_with(".app") || name.ends_with(".APP") {
            // The others need no look inside.
            found.push(path);
        }
    }
}

fn event_data(event: HostEvent) -> Value {
    match event {
        HostEvent::Keyboard(request) => keyboard_data(request),
        HostEvent::MiiSelector { title, cancel, names, initial } => {
            json!({ "event": "mii", "title": title, "cancel": cancel, "names": names, "initial": initial })
        }
        HostEvent::CloseDialog => json!({ "event": "closeDialog" }),
        HostEvent::GuestError { code, text } => json!({ "event": "error", "code": code, "text": text }),
        HostEvent::InfoLed(color) => json!({ "event": "led", "color": color }),
        HostEvent::Refresh(rate) => json!({ "event": "refresh", "rate": rate }),
        HostEvent::ShaderCacheCrash { title_id } => json!({ "event": "shaderCacheCrash", "title": title_id }),
        HostEvent::MovieOver => json!({ "event": "message", "text": "The movie is over" }),
        HostEvent::Message(text) => json!({ "event": "message", "text": text }),
        HostEvent::StateDone { error } => json!({ "event": "stateDone", "error": error }),
        HostEvent::ShaderProgress { stage, done, total } => {
            json!({ "event": "shaders", "stage": stage, "done": done, "total": total })
        }
        HostEvent::Exited => json!({ "event": "exited" }),
    }
}
fn keyboard_data(request: KeyboardRequest) -> Value {
    json!({
        "event": "keyboard",
        "kind": format!("{:?}", request.kind),
        "accepted": format!("{:?}", request.accepted),
        "maxLength": request.max_length,
        "multiline": request.multiline,
        "password": request.password,
        "hint": request.hint,
        "initial": request.initial,
        "buttons": request.buttons,
        "maxDigits": request.max_digits,
        "preventDigit": request.prevent_digit,
        "preventAt": request.prevent_at,
        "preventPercent": request.prevent_percent,
        "preventBackslash": request.prevent_backslash,
        "preventProfanity": request.prevent_profanity,
        "error": request.error,
    })
}

/// Whether the app has the library that runs shader presets, which is not in every build of it.
pub fn runs_shader_presets() -> bool {
    static PRESETS: OnceLock<bool> = OnceLock::new();
    *PRESETS.get_or_init(|| host::open_library(&["librashader.so"]).is_some())
}

/// Puts libretro's shader pack at `folder` and returns its presets. `progress` counts bytes and then files, and says
/// whether to go on: [`ErrorKind::Interrupted`] if not.
pub fn download_shader_pack(
    url: &str,
    folder: &Path,
    cache: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> std::io::Result<Vec<String>> {
    // No limit for the whole, which may take minutes: only for a server that says nothing.
    let config = cal3ds_net::http_config()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(30)));
    let mut answer = config.build().new_agent().get(url).call().map_err(std::io::Error::other)?;
    if answer.status() != 200 {
        return Err(std::io::Error::other(answer.status().to_string()));
    }
    let total = answer.body().content_length();
    let progress = RefCell::new(progress);
    let note = |step| match step {
        Step::Downloading { done, total } => progress.borrow_mut()(done, total.unwrap_or(0)),
        Step::Unpacking { done, total } => progress.borrow_mut()(done, total),
    };
    shader_pack::download(&mut answer.body_mut().as_reader(), total, &cache.join("shaders_slang.zip"), folder, &note)
}

/// The files with the shaders that a title was seen to use.
pub fn shader_cache(dirs: &UserDirs, title: u64) -> Vec<PathBuf> {
    let folder = dirs.path(UserPath::Shader).join("vulkan");
    let title = format!("{title:016X}");
    let of_title = |folder: PathBuf| {
        let names = files::list(&folder).unwrap_or_default().into_iter().filter(|name| name.starts_with(&title));
        names.map(|name| folder.join(name)).collect::<Vec<_>>()
    };
    [folder.join("transferable"), folder.join("pipeline")].into_iter().flat_map(of_title).collect()
}

/// The title must not run.
pub fn delete_shader_cache(dirs: &UserDirs, title: u64) {
    for path in shader_cache(dirs, title) {
        log::info!(target: LOG, "Deleting shader file: {}", path.display());
        if let Err(error) = files::delete(&path) {
            log::error!(target: LOG, "{} is still there: {error}", path.display());
        }
    }
}
