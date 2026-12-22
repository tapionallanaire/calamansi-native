//! JNI for the screens' layout, picture and touch (`ctr_runtime::screens`).

use super::{jstr, state};
use ctr_runtime::screens::{ScreenSettings, Screens, Touch};
use ctr_runtime::NativeTitleSession;
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jfloat, jint};
use jni::JNIEnv;
use parking_lot::Mutex;
use std::sync::LazyLock;

/// What touch is read by, apart from the session: its lock is held for as long as a frame takes, and
/// a finger's every move would wait for it on the UI thread.
static SCREENS: LazyLock<Mutex<Screens>> = LazyLock::new(Mutex::default);

/// `nativeMapTouch`'s answers besides a pixel, as in GameActivity.kt.
const NOTHING: jint = -1;
const POPUP: jint = -2;

/// The session's places changed, touch follows them.
pub(super) fn follow(session: &NativeTitleSession) {
    *SCREENS.lock() = session.screens;
}

/// A session that just started gets the settings chosen before it.
pub(super) fn start(session: &mut NativeTitleSession) {
    let settings = SCREENS.lock().settings;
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
    let mut holder = state().lock();
    SCREENS.lock().settings = settings;
    if let Some(session) = holder.session.as_mut() {
        session.set_screens(settings);
        follow(session);
    }
}

/// The last picture again, where the screens are now, without the paused game running on.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeRedraw(_env: JNIEnv, _cls: JClass) {
    if let Some(session) = state().lock().session.as_mut() {
        session.redraw();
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
    let window = (width.max(1) as u32, height.max(1) as u32);
    let screens = *SCREENS.lock();
    match screens.touch(slot == 1, window, (x, y), dragging != 0) {
        Touch::Pixel(x, y) => jint::from(x) | jint::from(y) << 16,
        Touch::Popup => POPUP,
        Touch::Nothing => NOTHING,
    }
}
