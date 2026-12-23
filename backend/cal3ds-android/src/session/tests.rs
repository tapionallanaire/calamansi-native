// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-jni-session`: a whole session without a window, and the calls of the app.

use super::*;
use crate::game_info::tests::{Folder, TITLE, ncch, ncsd, smdh};
use cal3ds_common::files::{UserPath, files_in, scan_tree};
use cal3ds_core::save_state;
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::title_paths::content_folder;
use cal3ds_pica::rasterizer::LoadStage;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// mov r0, #0x100000;  mov r1, #0;  svc SleepThread;  b to the start
const SLEEPER: [u32; 4] = [0xE3A0_0601, 0xE3A0_1000, 0xEF00_000A, 0xEAFF_FFFB];
/// svcBreak(USER), then as above.
const BREAKER: [u32; 6] = [0xE3A0_0002, 0xEF00_003C, SLEEPER[0], SLEEPER[1], SLEEPER[2], SLEEPER[3]];
/// svcKernelSetState(7), which starts the console again, then as above.
const LEAVER: [u32; 6] = [0xE3A0_0007, 0xEF00_007C, SLEEPER[0], SLEEPER[1], SLEEPER[2], SLEEPER[3]];

fn program(code: &[u32]) -> Vec<u8> {
    let mut out = b"3DSX".to_vec();
    // Header and one table of relocations of each kind, which are empty, for each of three segments.
    out.extend([0x20u16, 8].map(u16::to_le_bytes).concat());
    out.extend([0, 0, code.len() as u32 * 4, 4, 4, 0].map(u32::to_le_bytes).concat());
    out.extend([0; 3 * 8]);
    out.extend(code.iter().chain(&[0, 0]).flat_map(|word| word.to_le_bytes()));
    out
}
pub(crate) fn homebrew() -> Vec<u8> {
    program(&SLEEPER)
}

const CONFIG: &str = "[Core]\nuse_cpu_jit = false\n[Renderer]\ngraphics_api = 0\nframe_limit = 0\n\
    [Audio]\noutput_type = 1\nenable_realtime_audio = false\n[System]\nis_new_3ds = false\n[Debugging]\nenable_exception_handler = true\n";

struct App {
    folder: Folder,
    frontend: Frontend,
}
impl App {
    fn new(name: &str) -> Self {
        let folder = Folder::new(name);
        let [user, cache, files, native_libraries] = ["user", "cache", "files", "lib"].map(|name| folder.0.join(name));
        [&cache, &files].into_iter().for_each(|folder| fs::create_dir_all(folder).unwrap());
        let places = Places { user, cache, files, native_libraries, package: "app".into(), api_level: 34 };
        folder.put("user/config/config.ini", CONFIG.as_bytes());
        Self { frontend: Frontend::new(places), folder }
    }
    fn call(&self, call: Value) -> Value {
        serde_json::from_str(&self.frontend.call(&call.to_string())).unwrap()
    }
    fn simple(&self, call: &str) -> Value {
        self.call(json!({ "call": call }))
    }
    fn wait<T>(&self, what: &str, mut look: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(found) = look() {
                return found;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "no {what}");
            sleep(Duration::from_millis(2));
        }
    }
    fn wait_until_loaded(&self) {
        self.wait("title", || (self.simple("running")["loaded"] == true).then_some(()));
    }
    fn wait_for_event(&self, name: &str) -> Value {
        self.wait(name, || Some(self.simple("nextEvent")).filter(|event| event["event"] == name))
    }
    fn dirs(&self) -> cal3ds_common::files::UserDirs {
        self.folder.dirs()
    }
}

#[test]
fn a_title_from_start_to_end() {
    let app = App::new("run");
    let game = app.folder.put("game.3dsx", &homebrew());
    assert_eq!(
        (app.simple("running"), app.simple("stats"), app.simple("states")),
        (Value::Null, Value::Null, Value::Null)
    );
    assert_eq!(app.call(json!({ "call": "saveState", "slot": 1 })), false);
    std::thread::scope(|scope| {
        let run = scope.spawn(|| app.frontend.run(&game, false));
        app.wait_until_loaded();
        assert_eq!(app.simple("running"), json!({ "title": 0, "loaded": true, "paused": false }));
        let stats = app.wait("statistics", || Some(app.simple("stats")).filter(|stats| stats[0].as_f64() > Some(0.0)));
        assert_eq!(stats.as_array().unwrap().len(), 10);

        // Homebrew has no number, and its states no list.
        assert_eq!(app.call(json!({ "call": "saveState", "slot": 1 })), true);
        let state = save_state::path(&app.dirs(), 0, None, 1);
        app.wait("state", || state.exists().then_some(()));
        assert_eq!(app.simple("states"), Value::Null);
        assert_eq!(app.call(json!({ "call": "loadState", "slot": 1 })), true);

        app.call(json!({ "call": "pause", "on": true }));
        assert_eq!(app.simple("running")["paused"], true);
        // Changes reach the title also then.
        app.call(json!({ "call": "turbo", "limit": 300 }));
        app.call(json!({ "call": "pause", "on": false }));

        // Another one takes its place.
        let next = scope.spawn(|| app.frontend.run(&game, false));
        assert_eq!(run.join().unwrap(), RunResult::Success.into());
        app.wait_until_loaded();
        app.simple("stop");
        assert_eq!(next.join().unwrap(), RunResult::Success.into());
    });
    assert_eq!(app.simple("running"), Value::Null);
}

#[test]
fn the_app_hears_how_far_the_shaders_are() {
    let app = App::new("shaders");
    app.folder.put("user/config/config.ini", CONFIG.replace("graphics_api = 0", "graphics_api = 2").as_bytes());
    let game = app.folder.put("game.3dsx", &homebrew());
    std::thread::scope(|scope| {
        let run = scope.spawn(|| app.frontend.run(&game, false));
        let stages: Vec<_> = app.wait("load", || {
            let running = app.simple("running");
            if !run.is_finished() && running["loaded"] != true {
                return None;
            }
            let events = std::iter::from_fn(|| Some(app.simple("nextEvent")).filter(|event| !event.is_null()));
            Some(events.filter(|event| event["event"] == "shaders").map(|event| event["stage"].clone()).collect())
        });
        app.simple("stop");
        match run.join().unwrap().result {
            // Only the last is kept for the app if it does not ask in between.
            RunResult::Success => assert_eq!(stages.last(), Some(&json!(LoadStage::Complete as u8))),
            result => eprintln!("not tested, there is no Vulkan here: {result:?}"),
        }
    });
}

#[test]
fn a_stop_counts_while_the_title_loads() {
    let app = App::new("stop");
    let game = app.folder.put("game.3dsx", &homebrew());
    std::thread::scope(|scope| {
        // Without a window it waits for one, for two seconds.
        let run = scope.spawn(|| app.frontend.run(&game, true));
        app.wait("start", || (!app.simple("running").is_null()).then_some(()));
        assert_eq!(app.simple("running")["loaded"], false);
        app.call(json!({ "call": "pause", "on": true }));
        app.simple("stop");
        assert_eq!(run.join().unwrap(), RunResult::Success.into());
    });
}

#[test]
fn the_last_of_several_starts_counts() {
    let app = App::new("several");
    let game = app.folder.put("game.3dsx", &homebrew());
    std::thread::scope(|scope| {
        // As if a title were still on its way out.
        let old = app.frontend.one_title.lock();
        let start = |slot: u32| {
            let before = app.frontend.live.lock().stops;
            app.call(json!({ "call": "startWithState", "slot": slot }));
            let run = scope.spawn(|| app.frontend.run(&game, false));
            app.wait("start", || (app.frontend.live.lock().stops > before).then_some(()));
            run
        };
        let (first, second) = (start(7), start(8));
        drop(old);
        // It gave its place to the second, and its state did not.
        assert_eq!(first.join().unwrap(), RunResult::Success.into());
        let message = app.wait_for_event("stateDone");
        assert!(message["error"].as_str().unwrap().contains("slot 8"), "{message}");
        app.simple("stop");
        second.join().unwrap();

        // A stop also counts for one that waits.
        let old = app.frontend.one_title.lock();
        let run = start(9);
        app.simple("stop");
        // The state for a later start is still there when this one is over.
        app.call(json!({ "call": "startWithState", "slot": 5 }));
        drop(old);
        assert_eq!(run.join().unwrap(), RunResult::Success.into());
        assert_eq!(app.frontend.live.lock().start_state, Some(5));
    });
}

#[test]
fn a_pause_is_no_play_time() {
    let app = App::new("play-time");
    let game = app.folder.put("game.3dsx", &homebrew());
    let seconds = || app.call(json!({ "call": "playTime", "title": 0 })).as_u64().unwrap();
    std::thread::scope(|scope| {
        for (paused, enough) in [(true, 0), (false, 2)] {
            let run = scope.spawn(|| app.frontend.run(&game, false));
            app.wait("start", || (!app.simple("running").is_null()).then_some(()));
            app.call(json!({ "call": "pause", "on": paused }));
            app.wait_until_loaded();
            sleep(Duration::from_millis(2200));
            app.simple("stop");
            run.join().unwrap();
            assert!(if paused { seconds() == 0 } else { seconds() >= enough }, "{paused}: {}", seconds());
        }
    });
}

#[test]
fn a_program_that_ends_or_fails() {
    let app = App::new("ends");
    let run = |code: &[u32]| app.frontend.run(&app.folder.put("game.3dsx", &program(code)), false).result;
    assert_eq!(run(&LEAVER), RunResult::ShutdownRequested);
    std::thread::scope(|scope| {
        for (go_on, result) in [(false, RunResult::ShutdownRequested), (true, RunResult::Success)] {
            let run = scope.spawn(|| run(&BREAKER));
            app.wait_for_event("error");
            app.call(json!({ "call": "answerError", "goOn": go_on }));
            if go_on {
                // It runs again.
                app.simple("stats");
                app.wait("frame", || (!app.simple("stats").is_null()).then_some(()));
                app.simple("stop");
            }
            assert_eq!(run.join().unwrap(), result);
        }
        // Nobody answers.
        let run = scope.spawn(|| run(&BREAKER));
        app.wait_for_event("error");
        app.simple("stop");
        assert_eq!(run.join().unwrap(), RunResult::Success);
    });
}

#[test]
fn what_does_not_start_says_why() {
    let app = App::new("why");
    app.call(json!({ "call": "startWithState", "slot": 3 }));
    let run = |path: PathBuf| app.frontend.run(&path, false).result;
    assert_eq!(run(PathBuf::new()), RunResult::ErrorLoader);
    assert_eq!(run(app.folder.put("a.txt", b"no game")), RunResult::ErrorLoader_ErrorInvalidFormat);
    assert_eq!(run(app.folder.put("b.cxi", &ncch(TITLE, &[], true, true))), RunResult::ErrorLoader_ErrorEncrypted);
    assert_ne!(run(app.folder.0.join("nothing.cci")), RunResult::Success);
    assert_eq!(app.simple("running"), Value::Null);
    for (error, result) in [
        (OpenError::MissingSystemFiles(vec![1]), "ErrorSystemFiles"),
        (OpenError::GbaTitle, "ErrorLoader_ErrorGbaTitle"),
        (OpenError::Load(cal3ds_fs::LoadError::N3dsApplication), "ErrorN3DSApplication"),
        (OpenError::Load(cal3ds_fs::LoadError::Region), "ErrorLoader"),
    ] {
        assert_eq!(format!("{:?}", Ending::from(error).result), result);
    }
}

#[test]
fn settings_of_the_running_title() {
    let app = App::new("settings");
    let game = app.folder.put("game.3dsx", &homebrew());
    std::thread::scope(|scope| {
        let run = scope.spawn(|| app.frontend.run(&game, false));
        app.wait_until_loaded();
        let now = || app.frontend.settings();
        assert_eq!((now().frame_limit, now().use_cpu_jit), (0.0, false));
        app.call(json!({ "call": "latency", "mode": 9, "runAheadFrames": 9 }));
        assert_eq!((now().latency_mode as i32, now().run_ahead_frames), (2, 2));
        app.call(json!({ "call": "latency", "mode": -1, "runAheadFrames": -1 }));
        assert_eq!((now().latency_mode as i32, now().run_ahead_frames), (0, 0));
        let upscaling = json!({ "call": "upscaling", "filter": 2, "sharpness": 40, "bottom": true, "output": 50, "supersampling": true });
        assert_eq!(app.call(upscaling), Value::Null);
        assert_eq!(
            (now().screen_upscaling as i32, now().screen_upscaling_sharpness, now().output_resolution),
            (2, 40, 50)
        );
        assert!(now().screen_upscaling_bottom && now().screen_supersampling);
        app.call(json!({ "call": "screens", "swap": true, "layout": 1, "rotation": 1, "portrait": true, "secondShown": false }));
        assert_eq!((now().swap_screen, now().layout_option as i32), (true, 1));
        app.call(json!({ "call": "screens", "layout": 99 }));
        assert_eq!((now().swap_screen, now().layout_option as i32), (true, 1), "there is no such layout");
        // Turbo is not one of the settings, and is still there after they were read again.
        app.call(json!({ "call": "turbo", "limit": 250.0 }));
        app.folder.put("user/config/config.ini", format!("{CONFIG}[Audio]\nvolume = 0.5\n").as_bytes());
        app.simple("reloadSettings");
        assert_eq!((now().swap_screen, now().frame_limit), (false, 0.0));
        assert_eq!(app.frontend.live.lock().turbo, Some(250.0));
        app.simple("stop");
        run.join().unwrap();
        // The next title has its own speed, as `System::Load` has it.
        let run = scope.spawn(|| app.frontend.run(&game, false));
        app.wait_until_loaded();
        assert_eq!(app.frontend.live.lock().turbo, None);
        app.simple("stop");
        run.join().unwrap();
    });
    app.call(json!({ "call": "screens", "swap": true }));
    assert!(!app.frontend.settings().swap_screen, "only for a title that runs");
}

#[test]
fn settings_of_a_title_are_on_top() {
    let app = App::new("title-settings");
    let config = app.dirs().path(UserPath::Config);
    fs::create_dir_all(config.join("custom")).unwrap();
    let file = cal3ds_common::settings_files::title_file(&config, TITLE);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, "[Renderer]\nframe_limit = 50\n").unwrap();
    assert_eq!(settings_for(&config, TITLE).unwrap().frame_limit, 50.0);
    assert_eq!(settings_for(&config, 0).unwrap().frame_limit, 0.0);
}

#[test]
fn games_of_the_library() {
    let app = App::new("games");
    let image = ncsd(&ncch(TITLE, &smdh("Name", 0x7F, 1), true, false));
    let game = app.folder.put("game.cci", &image);
    let copy = app.folder.put("copy.cci", &image);
    let other = app.folder.put("other.txt", b"no game");
    assert_eq!(app.simple("knownGames"), json!([]));
    let files =
        json!([{ "path": game }, { "path": other }, { "path": copy }, { "path": game, "size": 5, "modified": 7 }]);
    let games = app.call(json!({ "call": "scanGames", "files": files }));
    let expected = json!({
        "path": game, "title": TITLE, "name": "Name", "company": "Maker é", "regions": "Region free", "kind": "NCSD",
        "hasIcon": true, "new3dsOnly": false, "encrypted": false, "executable": true, "isSystem": false, "visible": true,
        "insertable": true, "installed": false,
    });
    // A copy of a title and the same file again are shown once, as in the list from the last scan.
    assert_eq!(games, json!([expected]));
    assert_eq!(app.simple("knownGames"), json!([expected]));
    assert_eq!(app.call(json!({ "call": "gameInfo", "path": game })), expected);
    assert_eq!(app.frontend.icons.lock()[&game].len(), 48 * 48);
    assert!(app.call(json!({ "call": "gameInfo", "path": other }))["error"].is_string());
    assert_eq!(app.simple("progress"), json!({ "done": 4, "total": 4 }));
    let title = |path| app.call(json!({ "call": "titleId", "path": path }));
    assert_eq!(title(&game), json!({ "title": TITLE, "isSystem": false }));
    assert_eq!(title(&other), json!({ "title": 0, "isSystem": false }));

    // Installed ones: games of the SD card and programs of the console, but no updates and no save data.
    let dirs = app.dirs();
    let system = 0x0004_0010_0002_0000;
    let put = |media, id, name: &str, executable| {
        let folder = content_folder(&dirs, media, id);
        fs::create_dir_all(folder.join("data")).unwrap();
        for path in [folder.join(name), folder.join("data").join(name)] {
            fs::write(path, ncch(id, &[], executable, false)).unwrap();
        }
        folder.join(name)
    };
    let sd = put(MediaType::Sdmc, TITLE, "00000000.app", true);
    let nand = put(MediaType::Nand, system, "00000001.APP", true);
    put(MediaType::Sdmc, TITLE + 0x100, "00000000.app", false);
    put(MediaType::Sdmc, TITLE + 0x200, "00000000.tmd", true);
    put(MediaType::Sdmc, TITLE | 0xE_0000_0000, "00000000.app", true);
    let installed = app.simple("installedGames");
    assert_eq!(installed, json!([{ "path": sd, "media": 1 }, { "path": nand, "media": 0 }]));
    assert_eq!(app.call(json!({ "call": "compress", "from": sd, "to": other })), 7);
    assert_eq!(app.call(json!({ "call": "uninstall", "title": TITLE, "media": 1 })), true);
    assert_eq!(app.simple("installedGames").as_array().unwrap().len(), 1);
    assert_eq!(app.call(json!({ "call": "uninstall", "title": TITLE, "media": 2 })), false);
}

#[test]
fn compression_and_back() {
    let app = App::new("compress");
    let image = ncsd(&ncch(TITLE, &smdh("Name", 1, 1), true, false));
    let (game, small, back) =
        (app.folder.put("a.cci", &image), app.folder.0.join("a.zcci"), app.folder.0.join("b.cci"));
    let convert = |call: &str, from: &PathBuf, to: &PathBuf| app.call(json!({ "call": call, "from": from, "to": to }));
    let extension =
        |path: &PathBuf, compress: bool| app.call(json!({ "call": "extension", "path": path, "compress": compress }));
    assert_eq!((extension(&game, true), extension(&game, false)), (json!("zcci"), json!("cci")));
    assert_eq!(convert("decompress", &game, &back), 5);
    assert_eq!(convert("compress", &game, &small), 0);
    assert!(fs::metadata(&small).unwrap().len() < image.len() as u64);
    assert_eq!(app.simple("progress"), json!({ "done": image.len(), "total": image.len() }));
    assert_eq!(app.call(json!({ "call": "gameInfo", "path": small }))["kind"], "NCSD (Z)");
    assert_eq!(convert("compress", &small, &back), 2);
    assert_eq!(convert("decompress", &small, &back), 0);
    assert_eq!(fs::read(&back).unwrap(), image);

    let text = app.folder.put("text.txt", b"text");
    assert_eq!((convert("compress", &text, &back), convert("decompress", &text, &back)), (json!(1), json!(4)));
    assert_eq!(extension(&text, true), "");
    let encrypted = app.folder.put("c.cxi", &ncch(TITLE, &[], true, true));
    assert_eq!((convert("compress", &encrypted, &back), extension(&encrypted, true)), (json!(1), json!("")));
    // Below a file there can be none.
    let nowhere = game.join("a.zcci");
    let failed = convert("compress", &game, &nowhere);
    assert!(failed == 3 && !nowhere.exists(), "{failed}");
    assert_eq!(app.call(json!({ "call": "installCia", "path": nowhere })), "ErrorFileNotFound");
    assert_eq!(app.call(json!({ "call": "installCia", "path": text })), "ErrorInvalid");
}

#[test]
fn the_console_of_the_user() {
    let app = App::new("console");
    let before = app.simple("systemSave");
    let change = json!({
        "call": "changeSystemSave", "username": "Ünï", "birthday": [2, 29], "language": 3, "soundOutput": 1,
        "country": 110, "setupNeeded": false, "playCoins": 42,
    });
    let mut after = app.call(change);
    assert_eq!(after, app.simple("systemSave"));
    assert_eq!((&after["consoleId"], &after["mac"]), (&before["consoleId"], &before["mac"]));
    let object = after.as_object_mut().unwrap();
    object.remove("consoleId");
    object.remove("mac");
    let expected = json!({
        "username": "Ünï", "birthday": [2, 29], "language": 3, "soundOutput": 1, "country": 110, "setupNeeded": false,
        "playCoins": 42,
    });
    assert_eq!(after, expected);
    let id = 0x5A4B_0000_0000_0002i64;
    assert_eq!(app.call(json!({ "call": "changeSystemSave", "consoleId": id }))["consoleId"], id);
    let new = app.call(json!({ "call": "changeSystemSave", "newConsoleId": true, "newMac": true }));
    assert!(new["consoleId"] != before["consoleId"] && new["mac"] != before["mac"], "{new}");
    assert_eq!((&new["username"], new["mac"].as_str().unwrap().len()), (&json!("Ünï"), 17));

    // 110 is the United Kingdom, for Europe. The console has no region of its own here.
    let problems = |region: i32| app.call(json!({ "call": "countryProblems", "region": region }));
    assert_eq!((problems(-1), problems(2), problems(1)), (json!(0), json!(0), json!(1)));

    assert_eq!(
        (app.simple("isLinked"), app.simple("unlink"), app.simple("hasKeys").is_boolean()),
        (json!(false), Value::Null, true)
    );
    assert_eq!(app.call(json!({ "call": "homeMenu", "region": 2 })), "");
    assert_eq!(app.simple("systemTitlesInstalled"), json!([false, false]));
    let titles =
        |set: &str| app.call(json!({ "call": "systemTitles", "set": set, "region": 2 })).as_array().unwrap().len();
    assert!(0 < titles("minimal") && titles("minimal") < titles("old3ds") && titles("new3ds") > 0);
}

#[test]
fn cheats_of_a_title() {
    let app = App::new("cheats");
    let list = || app.call(json!({ "call": "cheats", "title": TITLE }));
    assert_eq!(list(), json!([]));
    let cheats = json!([
        { "name": "One", "comments": "Of mine\n", "code": "D3000000 00000000\n00000000 00000001\n", "enabled": true },
        { "name": "Two", "comments": "", "code": "12345678 9ABCDEF0\n", "enabled": false },
    ]);
    assert_eq!(app.call(json!({ "call": "saveCheats", "title": TITLE, "cheats": cheats })), Value::Null);
    assert_eq!(list(), cheats);
    let check = |code: &str| app.call(json!({ "call": "checkCheat", "code": code }));
    assert_eq!(check("12345678 9ABCDEF0\n12345678 9ABCDEF0"), 0);
    assert_eq!((check("12345678 9ABCDEF0\nwrong"), check("\n")), (json!(2), json!(1)));
}

#[test]
fn shaders_of_one_title_go() {
    let app = App::new("shader-files");
    let folder = app.dirs().path(UserPath::Shader).join("vulkan");
    let other = TITLE + 0x100;
    for title in [TITLE, other] {
        for name in ["transferable/T_vs.cal3ds", "transferable/T_pl_new.cal3ds", "pipeline/T-1234.bin"] {
            app.folder.put(folder.join(name.replace('T', &format!("{title:016X}"))).to_str().unwrap(), b"x");
        }
    }
    app.call(json!({ "call": "deleteShaderCache", "title": TITLE }));
    let left = scan_tree(&folder, 3, None).unwrap();
    let left = files_in(&left);
    assert_eq!(left.len(), 3);
    assert!(left.iter().all(|file| format!("{file:?}").contains(&format!("{other:016X}"))), "{left:?}");
}

#[test]
fn calls_that_are_wrong() {
    let app = App::new("wrong");
    for call in [
        "",
        "{}",
        r#"{"call":"noSuch"}"#,
        r#"{"call":"pause"}"#,
        r#"{"call":"stop","more":1}"#,
        r#"{"call":"mii","which":-1}"#,
    ] {
        let answer: Value = serde_json::from_str(&app.frontend.call(call)).unwrap();
        assert!(answer["error"].is_string(), "{call}: {answer}");
    }
    for call in
        ["nextEvent", "nextCameraRequest", "nextRoomMessage", "overlay", "reloadCameras", "flushLog", "leaveRoom"]
    {
        let answer = app.simple(call);
        assert!(answer.is_null() || answer == "", "{call}: {answer}");
    }
    assert_eq!(app.call(json!({ "call": "log", "level": "warning", "text": "text" })), Value::Null);
    assert_eq!(app.call(json!({ "call": "fileExists", "path": app.folder.0 })), true);
    assert_eq!(
        app.call(json!({ "call": "checkText", "text": "a", "confirm": true })),
        Value::Null,
        "no keyboard is open"
    );
    let room = json!({ "joined": false, "moderator": false, "hosted": false, "name": "", "slots": 0, "members": [] });
    assert_eq!((app.simple("room"), app.simple("bans")), (room, json!([])));
    assert_eq!(app.call(json!({ "call": "battery", "percent": 50, "charging": true })), Value::Null);
    let driver = json!({ "call": "driver", "custom": null, "builtIn": null, "redirect": null, "build": "1" });
    assert_eq!(app.call(driver), "system");
    assert_eq!(app.call(json!({ "call": "playTime", "title": TITLE })), 0);
}

#[test]
fn shader_presets_are_downloaded() {
    let app = App::new("presets");
    let folder = app.folder.0.join("slang");
    app.call(json!({ "call": "shaderPresetFolder", "path": folder }));
    assert_eq!(app.simple("shaderPresets"), Value::Null);

    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("crt/a.slangp", zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(b"shaders = 1").unwrap();
    let zip = zip.finish().unwrap().into_inner();
    let serve = |status: &'static str, body: Vec<u8>| {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let (mut client, _) = server.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                client.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            write!(client, "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n", body.len()).unwrap();
            client.write_all(&body).unwrap();
        });
        let result = app.frontend.download_shader_presets(&url);
        thread.join().unwrap();
        result
    };
    assert!(serve("404 Not Found", Vec::new()).is_err());
    assert_eq!(app.simple("shaderPresets"), Value::Null);
    assert_eq!(serve("200 OK", zip).unwrap(), json!(["crt/a.slangp"]));
    assert_eq!(app.simple("shaderPresets"), json!(["crt/a.slangp"]));
    // What is no pack leaves the one there.
    assert!(serve("200 OK", b"no zip".to_vec()).is_err());
    assert_eq!(app.simple("shaderPresets"), json!(["crt/a.slangp"]));
    app.call(json!({ "call": "shaderPresetFolder", "path": "" }));
}
