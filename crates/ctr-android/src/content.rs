//! JNI for a game's update, DLC and ROM hack identity (`org.calamansi.native3ds.content.ContentBridge`), over
//! `ctr_runtime::content`. Every call answers JSON, `{"error": ...}` when it failed.

use super::{android_log, jstr, ret_jstr};
use ctr_runtime::content::{self, Hack};
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use jni::JNIEnv;
use std::path::PathBuf;

fn answer<T: serde::Serialize>(env: &JNIEnv, result: anyhow::Result<T>) -> jstring {
    let json = match result {
        Ok(value) => serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_owned()),
        Err(e) => serde_json::json!({ "error": format!("{e:#}") }).to_string(),
    };
    ret_jstr(env, &json)
}

fn path(env: &mut JNIEnv, value: &JString) -> PathBuf {
    PathBuf::from(jstr(env, value))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_content_ContentBridge_nativeStatus(
    mut env: JNIEnv,
    _cls: JClass,
    data_dir: JString,
    title_id: jlong,
    build_dir: JString,
) -> jstring {
    let (data, build) = (path(&mut env, &data_dir), path(&mut env, &build_dir));
    ret_jstr(&env, &content::status(&data, title_id as u64, &build).to_string())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_content_ContentBridge_nativeAdd(
    mut env: JNIEnv,
    _cls: JClass,
    data_dir: JString,
    title_id: jlong,
    file: JString,
    name: JString,
    keys: JString,
) -> jstring {
    android_log::init();
    let (data, file, keys) = (path(&mut env, &data_dir), path(&mut env, &file), path(&mut env, &keys));
    let name = jstr(&mut env, &name);
    answer(&env, content::add(&data, title_id as u64, &file, &name, Some(&keys)))
}

/// `dlc_index` below 0 removes the update.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_content_ContentBridge_nativeRemove(
    mut env: JNIEnv,
    _cls: JClass,
    data_dir: JString,
    title_id: jlong,
    dlc_index: jint,
) -> jstring {
    let data = path(&mut env, &data_dir);
    answer(&env, content::remove(&data, title_id as u64, usize::try_from(dlc_index).ok()))
}

/// `needs_update` below 0 takes any.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_content_ContentBridge_nativeSetHack(
    mut env: JNIEnv,
    _cls: JClass,
    data_dir: JString,
    title_id: jlong,
    name: JString,
    old3ds: jboolean,
    needs_update: jint,
) -> jstring {
    let data = path(&mut env, &data_dir);
    let hack = Hack { name: jstr(&mut env, &name), old3ds: old3ds != 0, needs_update: u16::try_from(needs_update).ok() };
    answer(&env, content::set_hack(&data, title_id as u64, hack))
}

/// The file to play for a game's .cia, decrypted to `kept` when it has to be: `{"path": ...}`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_content_ContentBridge_nativeGameFile(
    mut env: JNIEnv,
    _cls: JClass,
    file: JString,
    kept: JString,
    keys: JString,
) -> jstring {
    android_log::init();
    let (file, kept, keys) = (path(&mut env, &file), path(&mut env, &kept), path(&mut env, &keys));
    answer(&env, content::game_file(&file, &kept, Some(&keys)).map(|path| serde_json::json!({ "path": path })))
}

/// The paths of the files in a game's RomFS, for placing a mod's loose files: `{"files": [...]}`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_content_ContentBridge_nativeRomFiles(
    mut env: JNIEnv,
    _cls: JClass,
    dump: JString,
) -> jstring {
    let dump = path(&mut env, &dump);
    answer(&env, content::rom_files(&dump).map(|files| serde_json::json!({ "files": files })))
}
