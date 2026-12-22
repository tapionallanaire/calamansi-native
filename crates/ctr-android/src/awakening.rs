//! Fire Emblem Awakening's extras for the launcher's game sheet (`ctr_runtime::awakening`).

use crate::{android_log, jstr, ret_jstr, state};
use ctr_runtime::awakening::{set, states, Extra};
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jstring};
use jni::JNIEnv;
use std::path::Path;

/// `[{"id": "feet", "on": false}, ...]`, empty for a game without extras.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeGetExtrasJson(
    mut env: JNIEnv,
    _cls: JClass,
    save_root: JString,
    title_id: JString,
) -> jstring {
    let (save_root, title_id) = (jstr(&mut env, &save_root), jstr(&mut env, &title_id));
    let extras = u64::from_str_radix(&title_id, 16)
        .map(|id| states(Path::new(&save_root), id))
        .unwrap_or_default();
    ret_jstr(&env, &serde_json::to_string(&extras).unwrap_or_else(|_| "[]".to_owned()))
}

/// Turns an extra on or off, which can take a while; gives what went wrong, or "".
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetExtra(
    mut env: JNIEnv,
    _cls: JClass,
    save_root: JString,
    dump_path: JString,
    title_id: JString,
    extra: JString,
    on: jboolean,
) -> jstring {
    android_log::init();
    let [save_root, dump_path, title_id, extra] =
        [&save_root, &dump_path, &title_id, &extra].map(|s| jstr(&mut env, s));
    // the running game reads the files an extra would take away
    let running = state()
        .lock()
        .session
        .as_ref()
        .is_some_and(|s| s.manifest.info.title_id_hex.eq_ignore_ascii_case(&title_id));
    let result = match (u64::from_str_radix(&title_id, 16), Extra::from_id(&extra)) {
        _ if running => Err("Close the game first.".to_owned()),
        (Ok(id), Some(extra)) => {
            set(Path::new(&save_root), Path::new(&dump_path), id, extra, on != 0)
        }
        _ => Err(format!("{title_id} has no extra called {extra}")),
    };
    if let Err(error) = &result {
        log::error!("extra {extra} of {title_id}: {error}");
    }
    ret_jstr(&env, &result.err().unwrap_or_default())
}
