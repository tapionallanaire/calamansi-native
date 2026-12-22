//! JNI for frame generation: the player's choice, and the import of their Lossless.dll.

use crate::{android_log, jstr, ret_jstr};
use ctr_runtime::framegen;
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jstring};
use jni::JNIEnv;
use std::path::PathBuf;

/// A multiplier of 0 is off. Takes effect with the next picture, before or during a session.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetFrameGeneration(
    mut env: JNIEnv,
    _cls: JClass,
    multiplier: jint,
    flow_percent: jint,
    dir: JString,
) {
    let dir = PathBuf::from(jstr(&mut env, &dir));
    framegen::configure(multiplier.max(0) as u32, flow_percent.max(0) as u32, dir);
}

/// Translates the shaders of the copy of Lossless.dll at `library` into `dir` and deletes the copy.
/// Empty when it worked, else why not.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeImportLossless(
    mut env: JNIEnv,
    _cls: JClass,
    library: JString,
    dir: JString,
) -> jstring {
    android_log::init();
    let library = PathBuf::from(jstr(&mut env, &library));
    let dir = PathBuf::from(jstr(&mut env, &dir));
    let error = framegen::import(&library, &dir).err().unwrap_or_default();
    if !error.is_empty() {
        log::warn!("the import of Lossless.dll failed: {error}");
    }
    ret_jstr(&env, &error)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeFrameGenerationReady(
    mut env: JNIEnv,
    _cls: JClass,
    dir: JString,
) -> jboolean {
    framegen::shaders_ready(&PathBuf::from(jstr(&mut env, &dir))).into()
}
