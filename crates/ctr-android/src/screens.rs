//! JNI for the screens' layout, picture and touch (`ctr_runtime::screens`).

use super::{emulated, jstr, session};
use cal3ds_api::settings::{AppLayout, AppPlace};
use ctr_runtime::screens::{ScreenSettings, Screens, Touch};
use ctr_runtime::NativeTitleSession;
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jfloat, jint};
use jni::JNIEnv;
use parking_lot::Mutex;
use std::sync::LazyLock;
use zakuro_gpu::backend::{Shown, StereoMode, Viewport};

/// What touch is read by, apart from the session: its lock is held for as long as a frame takes, and
/// a finger's every move would wait for it on the UI thread.
static SCREENS: LazyLock<Mutex<Screens>> = LazyLock::new(Mutex::default);

/// `nativeMapTouch`'s answers besides a pixel, as in GameActivity.kt.
const NOTHING: jint = -1;
const POPUP: jint = -2;

/// The session's places may have changed, touch follows them.
pub(super) fn follow(session: &NativeTitleSession) {
    SCREENS.lock().clone_from(&session.screens);
}

/// A session that just started gets the settings chosen before it.
pub(super) fn start(session: &mut NativeTitleSession) {
    let (settings, tv, border) = {
        let chosen = SCREENS.lock();
        (chosen.settings, chosen.tv, chosen.border)
    };
    session.set_displays(tv, border);
    session.set_screens(settings);
    follow(session);
}

// ---- for a game that is played with emulation, which draws the screens where these say ----

pub(super) fn set_swap(swap: bool) {
    SCREENS.lock().swap = swap;
}
pub(super) fn swapped() -> bool {
    SCREENS.lock().swap
}

/// Places of the screens on each display that has a window of this size. The emulation makes the 3D picture of them.
pub(super) fn app_layout(sizes: [Option<(u32, u32)>; 2]) -> [Option<AppLayout>; 2] {
    let screens = {
        let mut screens = SCREENS.lock();
        screens.second = sizes[1].is_some();
        flat(&screens)
    };
    [false, true].map(|second| sizes[usize::from(second)].map(|window| layout(&screens, second, window)))
}

fn flat(screens: &Screens) -> Screens {
    let mut screens = screens.clone();
    screens.settings.stereo = StereoMode::Off;
    screens
}

fn layout(screens: &Screens, second: bool, (width, height): (u32, u32)) -> AppLayout {
    let places = screens.places(second, (width, height), false);
    let over = |a: &Viewport, b: &Viewport| a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;
    let covers = matches!(&places[..], [(below, _), (above, _), ..] if over(below, above));
    let place = |(at, shown): &(Viewport, Shown)| AppPlace {
        rect: [at.x / width as f32, at.y / height as f32, (at.x + at.width) / width as f32, (at.y + at.height) / height as f32],
        bottom_screen: *shown == Shown::Bottom,
    };
    AppLayout {
        places: places.iter().map(place).collect(),
        // as in native play, only what lies over the other screen lets it through
        opacity: if covers { screens.settings.second_opacity as f32 / 100.0 } else { 1.0 },
    }
}

/// The display that has the bottom screen, and its left, top, width and height there.
pub(super) fn bottom_place(sizes: [Option<(u32, u32)>; 2]) -> Option<(usize, [f32; 4])> {
    let screens = flat(&SCREENS.lock());
    (0..2).find_map(|slot| {
        let places = screens.places(slot == 1, sizes[slot]?, false);
        let (at, _) = places.into_iter().find(|(_, shown)| *shown == Shown::Bottom)?;
        Some((slot, [at.x, at.y, at.width, at.height]))
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetScreens(
    mut env: JNIEnv,
    _cls: JClass,
    settings: JString,
) {
    let settings = match ScreenSettings::parse(&jstr(&mut env, &settings)) {
        Ok(settings) => settings,
        Err(error) => {
            log::error!("screen settings: {error}");
            return;
        }
    };
    set_settings(settings);
}

pub(super) fn set_settings(settings: ScreenSettings) {
    SCREENS.lock().settings = settings;
    match emulated::playing() {
        Some(game) => game.place_screens(),
        None => session::post(move |session| session.set_screens(settings)),
    }
}

/// Which display slot is a TV, -1 for none, and the colour around the screens, 0xRRGGBB.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_screens_TvBridge_nativeSetDisplays(_env: JNIEnv, _cls: JClass, tv: jint, border: jint) {
    let (tv, border) = (usize::try_from(tv).ok().filter(|slot| *slot < 2), border as u32 & 0xff_ffff);
    {
        let mut screens = SCREENS.lock();
        (screens.tv, screens.border) = (tv, border);
    }
    match emulated::playing() {
        Some(game) => game.place_screens(),
        None => session::post(move |session| session.set_displays(tv, border)),
    }
}

/// The bottom screen's pixel under a finger, x in the low 16 bits and y above them, or why there is none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeMapTouch(
    _env: JNIEnv,
    _cls: JClass,
    slot: jint,
    x: jfloat,
    y: jfloat,
    width: jint,
    height: jint,
    dragging: jboolean,
) -> jint {
    let pixel = |x: u16, y: u16| jint::from(x) | jint::from(y) << 16;
    if let Some(touched) = emulated::playing().and_then(|game| game.touch_in_3d(usize::from(slot == 1), (x, y), dragging != 0)) {
        return touched.map_or(NOTHING, |[x, y]| pixel(x, y));
    }
    let window = (width.max(1) as u32, height.max(1) as u32);
    match SCREENS.lock().touch(slot == 1, window, (x, y), dragging != 0) {
        Touch::Pixel(x, y) => pixel(x, y),
        Touch::Popup => POPUP,
        Touch::Nothing => NOTHING,
    }
}

/// Puts away the touch screen a game brought over the top one by itself; false when none is there, and the
/// player's own choice (`nativeSetSwapScreens`) is what opens and closes it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeDismissTouchScreen(_env: JNIEnv, _cls: JClass) -> jboolean {
    let floated = SCREENS.lock().floated();
    if floated {
        session::post(NativeTitleSession::dismiss_touch_screen);
    }
    jboolean::from(floated)
}
