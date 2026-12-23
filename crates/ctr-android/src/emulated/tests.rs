//! Whole games on this computer, through what `NativeBridge` calls: made-up programs, no window and no sound.

use super::*;
use crate::{screens, session, states};
use cal3ds_api::host::{button, Host};
use ctr_runtime::screens::ScreenSettings;

/// The process plays one game.
static ONE: Mutex<()> = Mutex::new(());

/// mov r0, #0x100000;  mov r1, #0;  svc SleepThread;  b to the start
const SLEEPER: [u32; 4] = [0xE3A0_0601, 0xE3A0_1000, 0xEF00_000A, 0xEAFF_FFFB];
/// svcBreak(USER), then as above
const BREAKER: [u32; 6] = [0xE3A0_0002, 0xEF00_003C, SLEEPER[0], SLEEPER[1], SLEEPER[2], SLEEPER[3]];
/// svcKernelSetState(7), which starts the console again, then as above
const LEAVER: [u32; 6] = [0xE3A0_0007, 0xEF00_007C, SLEEPER[0], SLEEPER[1], SLEEPER[2], SLEEPER[3]];
const TITLE: u64 = 0x0004_0000_0FF3_DE99;

fn program(code: &[u32]) -> Vec<u8> {
    let mut out = b"3DSX".to_vec();
    out.extend([0x20u16, 8].map(u16::to_le_bytes).concat());
    out.extend([0, 0, code.len() as u32 * 4, 4, 4, 0].map(u32::to_le_bytes).concat());
    out.extend([0; 3 * 8]);
    out.extend(code.iter().chain(&[0, 0]).flat_map(|word| word.to_le_bytes()));
    out
}

struct App {
    folder: PathBuf,
    _one: parking_lot::MutexGuard<'static, ()>,
}
impl App {
    fn new(name: &str) -> Self {
        let _one = ONE.lock();
        let folder = std::env::temp_dir().join(format!("ctr-android-{}-{name}", std::process::id()));
        for part in ["data", "cache", "files", "lib"] {
            std::fs::create_dir_all(folder.join(part)).unwrap();
        }
        Self { folder, _one }
    }
    fn data(&self) -> PathBuf {
        self.folder.join("data")
    }
    /// What `nativeStart` answers.
    fn start(&self, game: &[u8]) -> Result<Value> {
        let dump = self.folder.join("game.3dsx");
        std::fs::write(&dump, game).unwrap();
        let at = |part: &str| self.folder.join(part);
        let start = json!({
            "dump": dump, "saveRoot": self.data(), "titleId": format!("{TITLE:016X}"), "titleName": "Made up", "driver": "",
            "files": at("files"), "cache": at("cache"), "libraries": at("lib"), "apiLevel": 34, "settings": settings(100), "swap": false,
        });
        session::caught(|| start_text(&start)).map(|stats| serde_json::from_str(&stats).unwrap())
    }
}
impl Drop for App {
    fn drop(&mut self) {
        session::stop();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn start_text(start: &Value) -> Result<String> {
    super::start(&start.to_string())
}
fn settings(speed: u32) -> Value {
    json!({
        "use_cpu_jit": false, "graphics_api": 0, "output_type": 1, "enable_realtime_audio": false, "is_new_3ds": false,
        "enable_exception_handler": true, "frame_limit": speed, "volume": 1, "audio_muted": true, "resolution_factor": 2,
    })
}
fn wait<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let since = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(since.elapsed() < Duration::from_secs(60), "no {what}");
        sleep(Duration::from_millis(2));
    }
}
fn window(width: u32, height: u32) -> Window {
    Window { ptr: std::ptr::null_mut(), width, height }
}
fn stats() -> Value {
    serde_json::from_str(&session::stats_json()).unwrap()
}

#[test]
fn a_game_is_played_paused_kept_and_stopped() {
    let app = App::new("play");
    screens::set_settings(ScreenSettings::parse(r#"{"layout": "picture_in_picture", "second_opacity": 40}"#).unwrap());
    session::attach_surface(0, 1, window(800, 480));
    let first = app.start(&program(&SLEEPER)).unwrap();
    assert_eq!((&first["title_name"], &first["res_scale"], &first["driver_warning"]), (&json!("Made up"), &json!(2.0), &json!("")));
    assert!(user_folder(&app.data()).join("config").is_dir());
    let game = playing().unwrap();
    let now = || game.frontend.settings();
    assert_eq!((now().frame_limit, now().audio_muted, now().use_cpu_jit), (100.0, true, false));

    // the owner's console is the one of native play
    let console: Value = serde_json::from_str(&game.frontend.call(r#"{"call":"systemSave"}"#)).unwrap();
    assert_eq!(console["username"], "Cal", "{console}");

    // the screens go where the app has them, the small one over the large one
    let layout = |display: usize| now().app_layout[display].clone();
    let places = layout(0).unwrap();
    assert_eq!(places.places.iter().map(|place| place.bottom_screen).collect::<Vec<_>>(), [false, true]);
    assert_eq!((places.places[0].rect, places.opacity, layout(1)), ([0.0, 0.0, 1.0, 1.0], 0.4, None));
    let (slot, [x, y, width, height]) = game.bottom_place().unwrap();
    assert!(slot == 0 && x + width <= 800.0 && y + height <= 480.0 && width < 400.0);
    assert_eq!(game.touch_in_3d(0, (x, y), false), None, "the app's own places count");
    // a second display takes the bottom screen, and gives it back
    session::attach_surface(1, 2, window(640, 480));
    assert!(layout(1).unwrap().places[0].bottom_screen && !layout(0).unwrap().places[0].bottom_screen);
    assert_eq!((game.bottom_place().unwrap().0, &stats()["dual_screen"]), (1, &json!(true)));
    session::detach_surface(1, 1); // of an older view
    assert!(layout(1).is_some());
    session::detach_surface(1, 2);
    assert_eq!((layout(1), layout(0).unwrap().places.len()), (None, 2));

    // input
    let held = CtrInputState { buttons_mask: 1 | 1 << 9 | 1 << 14, stick_x: 0.5, touch_pressed: true, touch_x: 12, touch_y: 34, ..Default::default() };
    assert_eq!(session::step(held), 0);
    let input = game.frontend.host().input();
    assert_eq!((input.buttons, input.circle, input.touch), (button::A | button::L | button::ZL, [0.5, 0.0], Some([12, 34])));
    assert_eq!(input.accel, [0.0, -1.0, 0.0]);
    assert_eq!(session::step(CtrInputState::default()), 0);
    let _short = game.frontend.host().input(); // may still have what was short
    let input = game.frontend.host().input();
    assert_eq!((input.buttons, input.circle, input.touch), (0, [0.0; 2], None));

    // it runs, at the speed the player chose
    wait("speed", || (stats()["speed_pct"].as_f64() > Some(50.0)).then_some(()));
    game.set_speed(300);
    game.set_settings(settings(50).as_object().unwrap().clone());
    assert_eq!(now().frame_limit, 50.0);

    // moments, also of a paused game, which is paused afterwards
    states::save(3).unwrap();
    let kept = app.data().join(format!("emulation/states/{TITLE:016X}/3.state"));
    assert!(kept.metadata().unwrap().len() > 0);
    assert_eq!(session::idle(), 0);
    states::save(0).unwrap();
    states::save(0).unwrap();
    states::load(0, true, false).unwrap_or_else(|_| panic!("the older quick state"));
    states::load(3, false, false).unwrap_or_else(|_| panic!("slot 3"));
    assert!(kept.is_file() && states::load(4, false, false).is_err());
    assert_eq!(game.frontend.running().map(|(.., paused)| paused), Some(true));
    let left = std::fs::read_dir(app.data().join("emulation/states")).unwrap().flatten().filter(|entry| entry.path().is_file()).count();
    assert_eq!(left, 0, "copies for the emulation");
    assert_eq!(session::step(CtrInputState::default()), 0);
    assert_eq!(game.frontend.running().map(|(.., paused)| paused), Some(false));

    drop(game);
    session::stop();
    assert!(playing().is_none());
    assert_eq!((session::stats_json(), session::idle(), session::take_ended()), ("{}".to_owned(), 0, String::new()));
}

#[test]
fn a_game_that_ends_says_why_and_starts_again() {
    let app = App::new("ends");
    app.start(&program(&LEAVER)).unwrap();
    wait("end", || (session::step(CtrInputState::default()) == ENDED).then_some(()));
    assert_eq!(session::idle(), ENDED);
    assert_eq!(session::take_ended(), "The game closed itself.");

    // an error is the player's to decide
    app.start(&program(&BREAKER)).unwrap();
    let game = playing().unwrap();
    let ask = |name: &str| wait(name, || game.next_ask().filter(|ask| ask["ask"] == name));
    ask("error");
    game.answer("error", 1);
    wait("frames", || (stats()["speed_pct"].as_f64() > Some(0.0)).then_some(()));
    assert_eq!(session::step(CtrInputState::default()), 0);
    app.start(&program(&BREAKER)).unwrap();
    ask("error");
    game.answer("error", 0);
    wait("end", || (session::step(CtrInputState::default()) == ENDED).then_some(()));
    session::take_ended();

    let error = app.start(b"no game at all").unwrap_err().to_string();
    assert_eq!(error, "The game file can't be read. It may be damaged.");
    app.start(&program(&SLEEPER)).unwrap();
}

#[test]
fn what_the_game_asks_reaches_the_player() {
    let app = App::new("asks");
    app.start(&program(&SLEEPER)).unwrap();
    let game = playing().unwrap();
    let host = game.frontend.host();
    let request = |hint: &str| KeyboardRequest {
        hint: hint.into(),
    set_battery(40, true);
        max_length: 10,
        accepted: cal3ds_api::host::AcceptedInput::NotEmpty,
        buttons: vec![String::new(), "Take it".into()],
    assert_eq!(host.battery(), Some((40, true)));
    set_battery(39, false);
    assert_eq!(host.battery(), Some((39, false)));
        ..Default::default()
    };
    let serial = input::keyboard_serial;
    let before = serial();
    host.event(HostEvent::Keyboard(request("Name")));
    session::step(CtrInputState::default());
    let first = serial();
    assert!(before == 0 && first != 0);
    let prompt: Value = serde_json::from_str(&session::keyboard_json()).unwrap();
    assert_eq!((&prompt["hint"], &prompt["max_length"], &prompt["buttons"]), (&json!("Name"), &json!(10), &json!(["Cancel", "Take it"])));
    // the button that confirms has rules, the other has none
    assert!(!session::answer_keyboard("", 1) && serial() == first);
    assert!(session::answer_keyboard("Cal", 1) && serial() == 0);
    host.event(HostEvent::Keyboard(request("Again")));
    session::step(CtrInputState::default());
    assert!(![0, first].contains(&serial()));
    assert!(session::answer_keyboard("", 0));

    host.event(HostEvent::MiiSelector { title: "Who?".into(), cancel: true, names: vec!["A".into()], initial: 0 });
    host.event(HostEvent::ShaderProgress { stage: 1, done: 1, total: 4 });
    let asks: Vec<_> = std::iter::from_fn(|| game.next_ask()).collect();
    assert!(asks.contains(&json!({ "ask": "mii", "title": "Who?", "cancel": true, "names": ["A"], "initial": 0 })), "{asks:?}");
    assert!(asks.contains(&json!({ "ask": "progress", "percent": 25 })), "{asks:?}");
}

    host.event(HostEvent::Refresh(120.0));
#[test]
fn cheats_are_the_same_in_both_ways() {
    assert!(asks.contains(&json!({ "ask": "rate", "rate": 120.0 })), "{asks:?}");
    let app = App::new("cheats");
    let file = |root: &Path| zakuro_core::cheats::path(root, TITLE);
    let (native, own) = (file(&app.data()), file(&user_folder(&app.data())));
    std::fs::create_dir_all(native.parent().unwrap()).unwrap();
    std::fs::write(&native, "[One]\n00000000 00000001\n").unwrap();
    app.start(&program(&SLEEPER)).unwrap();
    assert!(std::fs::read_to_string(&own).unwrap().contains("[One]"));
    std::fs::remove_file(&native).unwrap();
    cheats_changed(&app.data(), TITLE);
    assert!(!own.exists());
}

#[test]
fn a_tilted_console_is_pulled_to_that_side() {
    let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-5);
    let quarter = std::f32::consts::FRAC_PI_2;
    assert!(near(pull([0.0, 0.0]), [0.0, -1.0, 0.0]));
    assert!(near(pull([quarter, 0.0]), [-1.0, 0.0, 0.0]));
    assert!(near(pull([0.0, quarter]), [0.0, 0.0, -1.0]));
}
