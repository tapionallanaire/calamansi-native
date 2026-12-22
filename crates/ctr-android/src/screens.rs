//! JNI for the screens' layout, picture and touch (`ctr_runtime::screens`).

use super::{jstr, ret_jstr, session};
use ctr_runtime::screens::{ScreenSettings, Screens, Touch};
use ctr_runtime::NativeTitleSession;
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jfloat, jint, jstring};
use jni::JNIEnv;
use parking_lot::Mutex;
use std::sync::LazyLock;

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
    SCREENS.lock().settings = settings;
    session::post(move |session| session.set_screens(settings));
}

/// Which display slot is a TV, -1 for none, and the colour around the screens, 0xRRGGBB.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_screens_TvBridge_nativeSetDisplays(_env: JNIEnv, _cls: JClass, tv: jint, border: jint) {
    let (tv, border) = (usize::try_from(tv).ok().filter(|slot| *slot < 2), border as u32 & 0xff_ffff);
    {
        let mut screens = SCREENS.lock();
        (screens.tv, screens.border) = (tv, border);
    }
    session::post(move |session| session.set_displays(tv, border));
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
    let window = (width.max(1) as u32, height.max(1) as u32);
    match SCREENS.lock().touch(slot == 1, window, (x, y), dragging != 0) {
        Touch::Pixel(x, y) => jint::from(x) | jint::from(y) << 16,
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

/// The credit PokeDaisy's licence asks for where the app shows its credits.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeOneScreenCredit(env: JNIEnv, _cls: JClass) -> jstring {
    ret_jstr(&env, ctr_runtime::one_screen::ATTRIBUTION)
}
