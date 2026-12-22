//! Shader warm-up for the app: the precompile (ShaderPrecompile.kt, in the `:shaders`
//! process), the hold of a game's start and the player's switches (ShaderWarmup.kt).
//! None of it takes the session's lock.

use crate::{android_log, jstr, ret_jstr};
use ctr_runtime::{player, precompile, warmup};
use jni::objects::{JClass, JString};
use jni::sys::{jintArray, jlong, jstring};
use jni::JNIEnv;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

/// The precompile's pipelines made and their number, and whether it was asked to stop.
static DONE: AtomicI32 = AtomicI32::new(0);
static TOTAL: AtomicI32 = AtomicI32::new(0);
static CANCEL: AtomicBool = AtomicBool::new(false);

fn pair(env: &JNIEnv, values: [i32; 2]) -> jintArray {
    let Ok(array) = env.new_int_array(2) else {
        return std::ptr::null_mut();
    };
    let _ = env.set_int_array_region(&array, 0, &values);
    array.into_raw()
}

/// Blocks until the game's shaders are made. `{"message": ..}` or `{"error": ..}`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_ShaderPrecompile_nativeRun(
    mut env: JNIEnv,
    _cls: JClass,
    build_dir: JString,
    save_root: JString,
    custom_driver: JString,
    system_build: JString,
    switches: JString,
) -> jstring {
    android_log::init();
    let [build_dir, save_root, custom_driver, system_build, switches] =
        [&build_dir, &save_root, &custom_driver, &system_build, &switches].map(|s| jstr(&mut env, s));
    let driver = (!custom_driver.is_empty()).then(|| Path::new(&custom_driver));
    let result = player::set(&switches).map_err(Into::into).and_then(|()| {
        precompile::run(
            Path::new(&build_dir),
            Path::new(&save_root),
            driver,
            &system_build,
            &CANCEL,
            &mut |done, total| {
                TOTAL.store(total as i32, Ordering::Relaxed);
                DONE.store(done as i32, Ordering::Relaxed);
            },
        )
    });
    let out = match result {
        Ok(message) => serde_json::json!({ "message": message }),
        Err(e) => {
            log::error!("shader precompile: {e:#}");
            serde_json::json!({ "error": format!("{e:#}") })
        }
    };
    ret_jstr(&env, &out.to_string())
}

/// `[pipelines made, of how many]`
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_ShaderPrecompile_nativeProgress(
    env: JNIEnv,
    _cls: JClass,
) -> jintArray {
    pair(&env, [DONE.load(Ordering::Relaxed), TOTAL.load(Ordering::Relaxed)])
}

/// Stops the precompile at the next pipeline, keeping what it made.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_ShaderPrecompile_nativeCancel(
    _env: JNIEnv,
    _cls: JClass,
) {
    CANCEL.store(true, Ordering::Relaxed);
}

/// `[shaders left, of how many]` for a start held `held_ms` so far; none left lets it start.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_ShaderWarmup_nativeHeld(
    env: JNIEnv,
    _cls: JClass,
    held_ms: jlong,
) -> jintArray {
    let held = warmup::held(Duration::from_millis(held_ms.max(0) as u64));
    pair(&env, [held.left as i32, held.queued as i32])
}

/// The player's switches for the next start, a JSON object of names and values.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_ShaderWarmup_nativeSetSwitches(
    mut env: JNIEnv,
    _cls: JClass,
    json: JString,
) {
    android_log::init();
    if let Err(e) = player::set(&jstr(&mut env, &json)) {
        log::error!("the player's switches were not read: {e}");
    }
}
