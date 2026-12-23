//! JNI for save states. The app calls both on the game thread, between frames; the files are read
//! and written with the session unlocked, so its stats keep being served meanwhile.

use crate::{android_log, emulated, ret_jstr, session, state};
use ctr_runtime::states::{LoadError, SLOTS};
use jni::objects::JClass;
use jni::sys::{jboolean, jint, jstring};
use jni::JNIEnv;

const NO_GAME: &str = "Game has not started yet";

fn slot(slot: jint) -> Result<u8, String> {
    u8::try_from(slot).ok().filter(|slot| *slot < SLOTS).ok_or_else(|| format!("There is no slot {slot}"))
}

pub(crate) fn save(number: jint) -> Result<(), String> {
    let slot = slot(number)?;
    if let Some(game) = emulated::playing() {
        return game.save_state(slot);
    }
    let (files, bytes) = {
        let mut holder = state().lock();
        let session = holder.session.as_mut().ok_or(NO_GAME)?;
        (session.state_files(), session.save_state()?)
    };
    files.save(slot, &bytes)
}

pub(crate) fn load(number: jint, previous: bool, anyway: bool) -> Result<(), LoadError> {
    let slot = slot(number).map_err(LoadError::Refused)?;
    if let Some(game) = emulated::playing() {
        return game.load_state(slot, previous).map_err(LoadError::Refused);
    }
    let refused = |why: &str| LoadError::Refused(why.to_owned());
    let files = state().lock().session.as_ref().map(|s| s.state_files()).ok_or_else(|| refused(NO_GAME))?;
    let bytes = files.load(slot, previous).map_err(LoadError::Refused)?;
    state().lock().session.as_mut().ok_or_else(|| refused(NO_GAME))?.load_state(&bytes, anyway)?;
    crate::input::see_keyboard(false); // one still open is another than before
    if previous {
        // the one being played on is the quick state now, and the newer one is kept
        if let Err(error) = files.swap_quick() {
            log::warn!("could not switch the quick states: {error}");
        }
    }
    Ok(())
}

/// `{}`, or `{"error": why}`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSaveState(
    env: JNIEnv,
    _cls: JClass,
    slot: jint,
) -> jstring {
    android_log::init();
    let out = match session::caught(|| Ok(save(slot))) {
        Ok(Ok(())) => serde_json::json!({}),
        Ok(Err(why)) => serde_json::json!({ "error": why }),
        Err(panic) => serde_json::json!({ "error": format!("{panic:#}") }),
    };
    ret_jstr(&env, &out.to_string())
}

/// `{}`, `{"error": why}`, or `{"files_changed": why}` for a state that `anyway` would load.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeLoadState(
    env: JNIEnv,
    _cls: JClass,
    slot: jint,
    previous: jboolean,
    anyway: jboolean,
) -> jstring {
    android_log::init();
    let out = match session::caught(|| Ok(load(slot, previous != 0, anyway != 0))) {
        Ok(Ok(())) => serde_json::json!({}),
        Ok(Err(LoadError::FilesChanged(why))) => serde_json::json!({ "files_changed": why }),
        Ok(Err(LoadError::Refused(why))) => serde_json::json!({ "error": why }),
        Err(panic) => serde_json::json!({ "error": format!("{panic:#}") }),
    };
    ret_jstr(&env, &out.to_string())
}
