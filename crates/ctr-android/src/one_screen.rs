//! JNI for the one-screen layout (`ctr_runtime::one_screen`).

use super::state;
use ctr_runtime::one_screen::window_touch;
use jni::objects::JClass;
use jni::sys::{jboolean, jfloat, jint, jstring};
use jni::JNIEnv;

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetOneScreen(
    _env: JNIEnv,
    _cls: JClass,
    enabled: jboolean,
    popup_percent: jint,
    popup_place: jint,
) {
    if let Some(sess) = state().lock().session.as_mut() {
        sess.one_screen.set(enabled != 0, popup_percent.max(0) as u32, popup_place.max(0) as u32);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeToggleTouchScreen(
    _env: JNIEnv,
    _cls: JClass,
) {
    if let Some(sess) = state().lock().session.as_mut() {
        sess.one_screen.toggle();
    }
}

/// The touch screen's pixel under a point of the game's view as `x << 16 | y`, -1 for none. Does
/// not wait for the frame that is running.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeOneScreenTouch(
    _env: JNIEnv,
    _cls: JClass,
    x: jfloat,
    y: jfloat,
    view_w: jint,
    view_h: jint,
    began: jboolean,
) -> jint {
    let size = (view_w.max(1) as u32, view_h.max(1) as u32);
    window_touch(x, y, size, began != 0).map_or(-1, |(x, y)| jint::from(x) << 16 | jint::from(y))
}

/// The credit PokeDaisy's licence asks for where the app shows its credits.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeOneScreenCredit(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    super::ret_jstr(&env, ctr_runtime::one_screen::ATTRIBUTION)
}
