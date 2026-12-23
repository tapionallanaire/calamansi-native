//! JNI for `OptionsBridge.kt`: the console's settings, a game's enhancements and cheats, and the files the player
//! imports from their console. Each answer is JSON, `{"error": ...}` when it went wrong.

use super::{android_log, jstr, ret_jstr, state};
use anyhow::{anyhow, Context, Result};
use ctr_runtime::{cheat_list, console_files, options};
use jni::objects::{JClass, JString};
use jni::sys::{jint, jstring};
use jni::JNIEnv;
use serde::Serialize;
use serde_json::{json, Value};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};

/// Runs a request; the files it reads are the player's, so a panic over one is an error like any other.
fn answer<T: Serialize>(env: &JNIEnv, run: impl FnOnce() -> Result<T>) -> jstring {
    android_log::init();
    let result = catch_unwind(AssertUnwindSafe(run))
        .unwrap_or_else(|_| Err(anyhow!("The file can't be read; the log has the details.")))
        .and_then(|value| Ok(serde_json::to_value(value)?));
    let json = result.unwrap_or_else(|error| {
        log::warn!("options: {error:#}");
        json!({ "error": format!("{error:#}") })
    });
    ret_jstr(env, &json.to_string())
}

/// Keeps the player's options for the next nativeStartSession.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_OptionsBridge_nativeSetLaunchOptions(mut env: JNIEnv, _cls: JClass, options: JString) -> jstring {
    let options = jstr(&mut env, &options);
    answer(&env, || options::set_next_launch(&options).map(|()| json!({})))
}

/// The enhancements for the build in a dump. `chosen` has a name on each line, and is null for no choice.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_OptionsBridge_nativeEnhancementsInDump(mut env: JNIEnv, _cls: JClass, dump: JString, data_dir: JString, chosen: JString) -> jstring {
    let dump = jstr(&mut env, &dump);
    let data_dir = jstr(&mut env, &data_dir);
    let chosen = (!chosen.is_null()).then(|| lines(&jstr(&mut env, &chosen)));
    answer(&env, || Ok(json!({ "enhancements": options::enhancements_in_dump(Path::new(&dump), Path::new(&data_dir), chosen)? })))
}

/// The running game's enhancements, turned to `chosen` first unless it is null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_OptionsBridge_nativeLiveEnhancements(mut env: JNIEnv, _cls: JClass, chosen: JString) -> jstring {
    let chosen = (!chosen.is_null()).then(|| lines(&jstr(&mut env, &chosen)));
    answer(&env, || {
        let mut holder = state().lock();
        let session = holder.session.as_mut().context("No game is running.")?;
        if let Some(chosen) = chosen {
            session.set_enhancements(chosen);
        }
        Ok(json!({ "enhancements": session.enhancements() }))
    })
}

/// A cheat_list request for a title. The game takes a change at once when it is the one running.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_OptionsBridge_nativeCheats(mut env: JNIEnv, _cls: JClass, data_dir: JString, title_id: JString, request: JString) -> jstring {
    let data_dir = jstr(&mut env, &data_dir);
    let title_id = jstr(&mut env, &title_id);
    let request = jstr(&mut env, &request);
    answer(&env, || {
        let title_id = u64::from_str_radix(&title_id, 16).with_context(|| format!("not a title ID: {title_id:?}"))?;
        let request = serde_json::from_str(&request).context("the cheat request can't be read")?;
        let list_only = matches!(request, cheat_list::CheatRequest::List);
        let answer = cheat_list::run(Path::new(&data_dir), title_id, request)?;
        if !list_only {
            if let Some(session) = state().lock().session.as_mut().filter(|session| session.is_game(title_id, Path::new(&data_dir))) {
                session.reload_cheats();
            }
            crate::emulated::cheats_changed(Path::new(&data_dir), title_id);
        }
        Ok(answer)
    })
}

/// The Miis and system files imported so far, once the Mii named `remove` (unless empty) is gone.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_OptionsBridge_nativeConsoleFiles(mut env: JNIEnv, _cls: JClass, data_dir: JString, remove: JString) -> jstring {
    let data_dir = PathBuf::from(jstr(&mut env, &data_dir));
    let remove = jstr(&mut env, &remove);
    answer(&env, || {
        if !remove.is_empty() {
            console_files::remove_mii(&data_dir, &remove)?;
        }
        Ok(console_files::list(&data_dir))
    })
}

/// Takes a Mii, Mii assets or the shared font from an open file, which is closed here.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_OptionsBridge_nativeImportConsoleFile(mut env: JNIEnv, _cls: JClass, file: jint, data_dir: JString) -> jstring {
    let data_dir = PathBuf::from(jstr(&mut env, &data_dir));
    answer(&env, || import(file, &data_dir))
}

#[cfg(unix)]
fn import(file: jint, data_dir: &Path) -> Result<Value> {
    use std::os::fd::FromRawFd;
    anyhow::ensure!(file >= 0, "The file can't be opened.");
    // SAFETY: the app detached the descriptor from its ParcelFileDescriptor, so it is ours alone
    let file = unsafe { std::fs::File::from_raw_fd(file) };
    let image = zakuro_fs::RomImage::from_file(file, PathBuf::from("the file")).context("The file can't be opened")?;
    Ok(json!({ "said": console_files::import(data_dir, image)? }))
}

#[cfg(not(unix))]
fn import(_file: jint, _data_dir: &Path) -> Result<Value> {
    anyhow::bail!("Files are handed over by descriptor on Android only.")
}

fn lines(names: &str) -> Vec<String> {
    names.lines().filter(|name| !name.is_empty()).map(str::to_owned).collect()
}
